//! Inspect to Source: point at anything on the browser panel's page and
//! land in the code that produced it.
//!
//! * `INSPECT_JS` (injected into every page) draws the highlight — an
//!   outline and a label with tag, classes, size and React component —
//!   inside a closed shadow root on `<html>` (the page is a native view;
//!   the IDE can't draw over it). While inspecting, it swallows the page's
//!   pointer events at the window's capture phase (its listeners are
//!   registered before any page script, so nothing of the page fires), and
//!   a click posts the element's description (`describe`: path from the
//!   root, box, outer HTML, computed styles, the CSS rules that match, and
//!   what React knows — `LIVE_JS`'s `__ide2lv.react`). Esc and ⌘⇧C work
//!   from inside the page too. Shadow DOM: the host element is picked;
//!   iframes: the `<iframe>` element (scripts run in the main frame only).
//! * Where it was written (`inspect_locate`):
//!   - React dev builds: the element's creation stack, source-mapped
//!     through Live Values' script maps (`live_values_locate_at`), points
//!     at the JSX (`inspect_match::JsxDoc::exact_at`). A component's
//!     directly returned element is made by a tail call, which WebKit
//!     drops from the stack: then a child it created inside the element
//!     finds it (`enclosing`), then the owner component's body by tag and
//!     class (`in_range`); failing that, the component's definition.
//!   - Plain HTML (Live Preview, any static server): the element's path
//!     from `<html>` matched against the file's parsed tree
//!     (`HtmlDoc::match_path`, which mimics the browser's normalizations).
//! * CSS rules (`resolve_rules`, on a worker): a stylesheet's text is found
//!   (Vite's `data-vite-dev-id` style tags, a workspace file, Bun's bundled
//!   CSS by its `/* src/x.css */` section comments, or a source map) and
//!   the rule found in it by its selector. Tailwind utilities (rules in
//!   `@layer utilities`) jump to the element's `className` instead.
//! * The Element tab of the browser strip shows the breadcrumb (component
//!   chain for React, element chain for HTML; each crumb jumps), the
//!   source, and the styles. "Ask Claude" (or ⌥-click while inspecting)
//!   attaches the element to the Claude prompt as a chip: location, chain,
//!   outer HTML, styles, box, and a screenshot cropped to it.
//! * Claude's own tool: `browser_source_of {selector}` (`tool_list`).
//! * Reveal in Page: the element(s) the HTML tag / JSX at the caret made,
//!   scrolled to and flashed.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use serde_json::{json, Value};

use crate::inspect_match::{self as m, HtmlDoc, JsxDoc, Lines, Step};
use crate::{App, BrowserTab, ToastKind, UserEvent};

/// Injected into every page (after the console capture and Live Values).
pub const INSPECT_JS: &str = r#"
(() => {
  if (window.__ide2insp) return;
  const S = window.__ide2insp = { on: false };
  const post = (o) => { try { window.ipc.postMessage(JSON.stringify(o)); } catch (_) {} };
  const CSS = `
    .box { position: fixed; box-sizing: border-box; display: none; border-radius: 2px; pointer-events: none; }
    .hov { border: 2px solid #3b82f6; background: rgba(59,130,246,.14); }
    .pick { border: 2px dashed #f59e0b; }
    .flash { display: block; border: 2px solid #22c55e; background: rgba(34,197,94,.20); animation: fl 1.8s ease-out forwards; }
    @keyframes fl { 0%, 55% { opacity: 1; } 100% { opacity: 0; } }
    .label { position: fixed; display: none; font: 12px/18px -apple-system, BlinkMacSystemFont, system-ui, sans-serif; color: #e5e7eb;
      background: #0b1220; border: 1px solid #334155; border-radius: 6px; padding: 2px 8px; white-space: nowrap; max-width: 92vw;
      overflow: hidden; text-overflow: ellipsis; box-shadow: 0 6px 18px rgba(0,0,0,.5); pointer-events: none; }
    .t { color: #93c5fd; font-weight: 600; } .d { color: #94a3b8; } .r { color: #c4b5fd; }
    .hint { position: fixed; display: none; left: 50%; bottom: 10px; transform: translateX(-50%); font: 12px/18px -apple-system, system-ui, sans-serif;
      color: #e2e8f0; background: rgba(15,23,42,.94); border: 1px solid #3b82f6; border-radius: 12px; padding: 4px 14px;
      box-shadow: 0 6px 20px rgba(0,0,0,.45); width: max-content; max-width: calc(100vw - 24px); box-sizing: border-box;
      text-align: center; pointer-events: none; }`;
  let host = null, P = null, cur = null, picked = null, raf = 0, tmo = 0, cursorSheet = null, hidden = false, mo = null;
  const mk = (cls) => { const d = document.createElement('div'); d.className = cls; return d; };
  const ensure = () => {
    if (host && host.isConnected) return true;
    const de = document.documentElement;
    if (!de) return false;
    host = document.createElement('ide2-inspector');
    host.setAttribute('aria-hidden', 'true');
    host.style.cssText = 'all: initial !important; position: fixed !important; left: 0 !important; top: 0 !important; width: 0 !important; height: 0 !important; overflow: visible !important; pointer-events: none !important; z-index: 2147483647 !important; display: block !important;';
    const root = host.attachShadow({ mode: 'closed' });
    try { const sh = new CSSStyleSheet(); sh.replaceSync(CSS); root.adoptedStyleSheets = [sh]; }
    catch (_) { const st = document.createElement('style'); st.textContent = CSS; root.appendChild(st); }
    P = { root, hov: mk('box hov'), pick: mk('box pick'), label: mk('label'), hint: mk('hint') };
    for (const k of ['pick', 'hov', 'label', 'hint']) root.appendChild(P[k]);
    if (hidden) host.style.setProperty('visibility', 'hidden', 'important');
    de.appendChild(host);
    return true;
  };
  const cls = (el) => { const c = typeof el.className === 'string' ? el.className : (el.getAttribute && el.getAttribute('class')) || ''; return c.trim().split(/\s+/).filter(Boolean); };
  const short = (el) => { let s = el.tagName.toLowerCase(); if (el.id) s += '#' + el.id; const c = cls(el); if (c.length) s += '.' + c.slice(0, 3).join('.') + (c.length > 3 ? '…' : ''); return s; };
  const COMP = { 0: 1, 1: 1, 11: 1, 15: 1 };
  const compOf = (el) => {
    const lv = window.__ide2lv;
    if (!lv || !lv.fiberOf) return '';
    const f = lv.fiberOf(el);
    for (let p = f && f.return; p; p = p.return) if (COMP[p.tag]) return lv.compName(p);
    return '';
  };
  const place = (d, r) => { d.style.display = 'block'; d.style.left = r.left + 'px'; d.style.top = r.top + 'px'; d.style.width = Math.max(r.width, 2) + 'px'; d.style.height = Math.max(r.height, 2) + 'px'; };
  const draw = () => {
    if (raf) { cancelAnimationFrame(raf); raf = 0; }
    if (tmo) { clearTimeout(tmo); tmo = 0; }
    if (!S.on || !ensure()) return;
    if (picked && picked.isConnected && picked !== cur) place(P.pick, picked.getBoundingClientRect()); else P.pick.style.display = 'none';
    if (!cur || !cur.isConnected) { P.hov.style.display = 'none'; P.label.style.display = 'none'; return; }
    const r = cur.getBoundingClientRect();
    place(P.hov, r);
    const L = P.label;
    L.textContent = '';
    const add = (t, c) => { const s = document.createElement('span'); s.className = c; s.textContent = t; L.appendChild(s); };
    add(short(cur), 't');
    add('  ' + Math.round(r.width) + ' × ' + Math.round(r.height), 'd');
    const c = compOf(cur);
    if (c) add('  ‹' + c + '›', 'r');
    L.style.display = 'block';
    const lh = L.offsetHeight || 24, lw = L.offsetWidth || 120;
    let top = r.top - lh - 4;
    if (top < 2) top = r.bottom + 4;
    if (top + lh > innerHeight - 2) top = Math.max(2, Math.min(innerHeight - lh - 2, r.top + 2));
    L.style.top = top + 'px';
    L.style.left = Math.max(2, Math.min(r.left, innerWidth - lw - 2)) + 'px';
  };
  // Next frame; a timer too, for a window that gets no frames (hidden).
  const soon = () => { if (!raf) raf = requestAnimationFrame(draw); if (!tmo) tmo = setTimeout(draw, 100); };
  const cursor = (on) => {
    try {
      if (on) {
        if (!cursorSheet) { cursorSheet = new CSSStyleSheet(); cursorSheet.replaceSync('*, *::before, *::after { cursor: crosshair !important; }'); }
        if (!document.adoptedStyleSheets.includes(cursorSheet)) document.adoptedStyleSheets = [...document.adoptedStyleSheets, cursorSheet];
      } else if (cursorSheet) document.adoptedStyleSheets = document.adoptedStyleSheets.filter((s) => s !== cursorSheet);
    } catch (_) {}
  };
  S.set = (on) => {
    S.on = !!on;
    if (S.on) {
      ensure();
      P.hint.textContent = 'Inspecting — click an element to open its code  ·  ⌥ click: ask Claude  ·  Esc: stop';
      P.hint.style.display = 'block';
      cursor(true);
      // The page changing under the pointer (a hot update, a re-render)
      // moves the box with it.
      try { if (!mo) { mo = new MutationObserver(() => { if (S.on && (cur || picked)) soon(); }); mo.observe(document.documentElement, { subtree: true, childList: true, attributes: true, characterData: true }); } } catch (_) {}
      soon();
    } else {
      cursor(false);
      if (mo) { mo.disconnect(); mo = null; }
      cur = null;
      if (host) { host.remove(); host = null; P = null; }
    }
    return S.on;
  };
  const target = (e) => { let t = e.target; if (t && t.nodeType !== 1) t = t.parentElement; return t && t !== host ? t : null; };
  const swallow = (e) => { e.preventDefault(); e.stopPropagation(); e.stopImmediatePropagation(); };
  addEventListener('mousemove', (e) => { if (!S.on) return; const t = target(e); if (t !== cur) { cur = t; soon(); } }, true);
  addEventListener('mouseout', (e) => { if (S.on && !e.relatedTarget) { cur = null; soon(); } }, true);
  for (const type of ['pointerdown', 'mousedown', 'pointerup', 'mouseup', 'dblclick', 'auxclick', 'contextmenu', 'touchstart', 'touchend', 'submit']) {
    addEventListener(type, (e) => { if (S.on) swallow(e); }, true);
  }
  addEventListener('click', (e) => {
    if (!S.on) return;
    swallow(e);
    const t = target(e);
    if (t) S.pick(t, e.altKey, !!(e.composedPath && e.composedPath()[0] !== e.target));
  }, true);
  addEventListener('keydown', (e) => {
    if ((e.metaKey || e.ctrlKey) && e.shiftKey && !e.altKey && (e.key === 'c' || e.key === 'C')) { swallow(e); post({ k: 'insp', ev: 'toggle' }); return; }
    if (S.on && e.key === 'Escape') { swallow(e); S.set(false); post({ k: 'insp', ev: 'exit' }); }
  }, true);
  addEventListener('scroll', () => { if (S.on) soon(); }, true);
  addEventListener('resize', () => { if (S.on) soon(); });
  // ---- What the IDE is told about an element ----
  const KEEP = ['display', 'position', 'top', 'right', 'bottom', 'left', 'z-index', 'box-sizing', 'width', 'height', 'max-width', 'margin', 'padding',
    'border', 'border-radius', 'color', 'background-color', 'background-image', 'font-family', 'font-size', 'font-weight', 'line-height', 'text-align',
    'flex-direction', 'flex-wrap', 'justify-content', 'align-items', 'gap', 'grid-template-columns', 'overflow', 'opacity', 'transform', 'box-shadow', 'visibility'];
  const DULL = { 'z-index': 'auto', 'background-image': 'none', 'opacity': '1', 'transform': 'none', 'box-shadow': 'none', 'visibility': 'visible', 'border-radius': '0px',
    'margin': '0px', 'padding': '0px', 'max-width': 'none', 'overflow': 'visible', 'text-align': 'start', 'gap': 'normal', 'flex-wrap': 'nowrap',
    'position': 'static', 'box-sizing': 'content-box', 'background-color': 'rgba(0, 0, 0, 0)' };
  const styles = (el) => {
    const cs = getComputedStyle(el), out = [];
    const flex = /flex|grid/.test(cs.display), pos = cs.position !== 'static';
    for (const p of KEEP) {
      let v = cs.getPropertyValue(p);
      if (p === 'border') { const w = cs.borderTopWidth; if (w === '0px' || cs.borderTopStyle === 'none') continue; v = w + ' ' + cs.borderTopStyle + ' ' + cs.borderTopColor; }
      if (!v || DULL[p] === v) continue;
      if (/^(top|right|bottom|left|z-index)$/.test(p) && !pos) continue;
      if (/^(flex-direction|flex-wrap|justify-content|align-items|gap|grid-template-columns)$/.test(p) && !flex) continue;
      if (p === 'grid-template-columns' && v === 'none') continue;
      out.push([p, v.length > 160 ? v.slice(0, 160) + '…' : v]);
    }
    return out;
  };
  const PSEUDO = /::?(before|after|marker|placeholder|selection|first-line|first-letter|backdrop|file-selector-button)\b/g;
  const nest = (outer, sel) => sel.includes('&') ? sel.replace(/&/g, ':is(' + outer + ')') : ':is(' + outer + ') ' + sel;
  const rules = (el) => {
    const sheets = [], out = [];
    const styleEls = [...document.querySelectorAll('style:not([data-vite-dev-id])')];
    let budget = 6000;
    [...document.styleSheets].forEach((sh) => {
      let list;
      try { list = sh.cssRules; } catch (_) { return; }
      const node = sh.ownerNode;
      const dev = node && node.getAttribute && node.getAttribute('data-vite-dev-id');
      const si = sheets.length;
      sheets.push({ href: sh.href || null, dev: dev || null, style: node && node.tagName === 'STYLE' && !dev ? styleEls.indexOf(node) : -1 });
      const counts = new Map();
      const walk = (list, chain, full, layer, media, live) => {
        for (const r of list) {
          if (--budget < 0) return;
          if (r.selectorText !== undefined && r.style) {
            const sel = r.selectorText, ch = chain.concat([sel]), f = full ? nest(full, sel) : sel;
            const key = ch.join('\u0001'), n = counts.get(key) || 0;
            counts.set(key, n + 1);
            if (live) {
              let hit = false, pseudo = '';
              try { hit = el.matches(f); } catch (_) {}
              if (!hit && PSEUDO.test(f)) { PSEUDO.lastIndex = 0; const base = f.replace(PSEUDO, (m) => { pseudo = m; return ''; }); try { hit = !!base.trim() && el.matches(base); } catch (_) {} }
              PSEUDO.lastIndex = 0;
              if (hit) out.push({ sel, chain: ch, n, s: si, layer, media, pseudo, decl: r.style.cssText.slice(0, 400) });
            }
            if (r.cssRules && r.cssRules.length) walk(r.cssRules, ch, f, layer, media, live);
          } else if (r.cssRules) {
            let lay = layer, med = media, ok = live;
            if (typeof CSSLayerBlockRule !== 'undefined' && r instanceof CSSLayerBlockRule) lay = r.name || layer;
            if (typeof CSSMediaRule !== 'undefined' && r instanceof CSSMediaRule) { med = r.conditionText || (r.media && r.media.mediaText) || ''; try { ok = live && matchMedia(med).matches; } catch (_) {} }
            walk(r.cssRules, chain, full, lay, med, ok);
          }
        }
      };
      walk(list, [], '', '', '', true);
    });
    return { sheets, rules: out.slice(-80) };
  };
  const pathOf = (el) => {
    const out = [];
    for (let n = el; n && n.nodeType === 1; n = n.parentElement) {
      const p = n.parentElement;
      let idx = 0, same = 0;
      if (p) { const kids = p.children; for (let i = 0; i < kids.length; i++) { if (kids[i] === n) { idx = i; break; } if (kids[i].tagName === n.tagName) same++; } }
      out.push([n.tagName.toLowerCase(), idx, same, n.id || '', cls(n).slice(0, 2).join('.')]);
    }
    return out.reverse();
  };
  const outer = (el) => {
    const o = el.outerHTML || '';
    if (o.length <= 1600) return o;
    const shallow = el.cloneNode(false).outerHTML;
    const cut = shallow.lastIndexOf('</');
    const inner = el.innerHTML;
    return (cut > 0 ? shallow.slice(0, cut) : shallow) + inner.slice(0, 1200) + '… (' + (inner.length - 1200) + ' more characters)' + (cut > 0 ? shallow.slice(cut) : '');
  };
  S.describe = (el) => {
    const r = el.getBoundingClientRect();
    const lv = window.__ide2lv;
    let react = null;
    try { react = lv && lv.react ? lv.react(el) : null; } catch (_) {}
    const x = rules(el);
    return {
      url: location.href, tag: el.tagName.toLowerCase(), id: el.id || '', cls: cls(el), label: short(el),
      text: (el.innerText || el.textContent || '').trim().replace(/\s+/g, ' ').slice(0, 100),
      rect: [Math.round(r.left), Math.round(r.top), Math.round(r.width), Math.round(r.height)], vw: innerWidth, vh: innerHeight,
      sx: Math.round(scrollX), sy: Math.round(scrollY), dpr: devicePixelRatio,
      path: pathOf(el), outer: outer(el), styles: styles(el), style: el.getAttribute('style') || '',
      sheets: x.sheets, rules: x.rules, react, frame: el.tagName === 'IFRAME' || el.tagName === 'FRAME',
    };
  };
  S.pick = (el, alt, inShadow) => {
    picked = el;
    if (S.on) draw();
    const info = S.describe(el);
    info.shadow = !!inShadow || !!el.shadowRoot;
    post({ k: 'insp', ev: 'pick', alt: !!alt, info });
    return 'picked ' + short(el);
  };
  // ---- For the IDE (Ask Claude, Claude's tool, Reveal in Page, tests) ----
  const vis = (on) => { hidden = !on; if (host) { if (on) host.style.removeProperty('visibility'); else host.style.setProperty('visibility', 'hidden', 'important'); } };
  S.forShot = () => {
    if (!picked || !picked.isConnected) return null;
    const r = picked.getBoundingClientRect();
    if (r.bottom < 0 || r.top > innerHeight || r.right < 0 || r.left > innerWidth) picked.scrollIntoView({ block: 'center', inline: 'nearest' });
    vis(false);
    return S.describe(picked);
  };
  S.afterShot = () => { vis(true); soon(); };
  S.query = (sel, i) => { try { const all = document.querySelectorAll(sel); return all[i || 0] || null; } catch (_) { return null; } };
  S.describeSel = (sel, i) => { let el; try { el = document.querySelectorAll(sel); } catch (e) { return { error: 'Not a valid CSS selector: ' + sel }; } if (!el.length) return { error: 'No element matches ' + sel }; const t = el[Math.min(i || 0, el.length - 1)]; const d = S.describe(t); d.matches = el.length; return d; };
  S.describeAt = (x, y) => { const el = document.elementFromPoint(x, y); return el ? S.describe(el) : { error: 'No element at ' + x + ', ' + y }; };
  S.pickSel = (sel, alt) => { const el = S.query(sel, 0); return el ? S.pick(el, alt, false) : 'no element matches ' + sel; };
  S.pickAt = (x, y, alt) => { const el = document.elementFromPoint(x, y); return el ? S.pick(el, alt, false) : 'nothing at ' + x + ',' + y; };
  S.hover = (el) => { if (!el) return 'none'; cur = el; draw(); return short(el); };
  S.state = () => {
    const box = P && P.hov.style.display === 'block' ? [P.hov.style.left, P.hov.style.top, P.hov.style.width, P.hov.style.height].map((v) => parseFloat(v)) : null;
    return { on: S.on, overlay: !!(host && host.isConnected), hover: cur ? short(cur) : null, picked: picked ? short(picked) : null, box, label: P ? P.label.textContent : '', hint: P ? P.hint.style.display === 'block' : false, cursor: !!cursorSheet && document.adoptedStyleSheets.includes(cursorSheet), flashes: P ? P.root.querySelectorAll('.flash').length : 0, flashBox: P && P.root.querySelector('.flash') ? [P.root.querySelector('.flash').style.left, P.root.querySelector('.flash').style.top, P.root.querySelector('.flash').style.width, getComputedStyle(P.root.querySelector('.flash')).display, getComputedStyle(P.root.querySelector('.flash')).opacity] : null };
  };
  S.byPath = (path) => {
    let n = document.documentElement;
    for (let d = 1; n && d < path.length; d++) {
      const [tag, idx, same] = path[d];
      const kids = [...n.children].filter((k) => k !== host);
      n = (kids[idx] && kids[idx].tagName.toLowerCase() === tag) ? kids[idx] : kids.filter((k) => k.tagName.toLowerCase() === tag)[same] || null;
    }
    return n;
  };
  S.flash = (els) => {
    els = els.filter(Boolean);
    if (!els.length) return 0;
    ensure();
    // Synchronously: the scroll has laid the page out already (and a
    // window in the background gets no animation frames).
    els[0].scrollIntoView({ block: 'center', inline: 'nearest' });
    for (const el of els.slice(0, 50)) { const d = mk('box flash'); P.root.appendChild(d); place(d, el.getBoundingClientRect()); d.style.display = ''; setTimeout(() => d.remove(), 1900); }
    if (!S.on) setTimeout(() => { if (!S.on && host) { host.remove(); host = null; P = null; } }, 2000);
    return els.length;
  };
  S.flashPath = (path) => { const el = S.byPath(path); return el ? S.flash([el]) : 0; };
  S.candidates = (tag) => {
    const lv = window.__ide2lv, out = [];
    if (!lv || !lv.react) return out;
    const all = document.getElementsByTagName(tag);
    for (let i = 0; i < all.length && out.length < 300; i++) {
      const el = all[i];
      let react = null;
      try { react = lv.react(el); } catch (_) {}
      if (react) out.push({ i, tag, id: el.id || '', cls: cls(el), react });
    }
    return out;
  };
  S.flashIdx = (tag, idx) => { const all = document.getElementsByTagName(tag); return S.flash(idx.map((i) => all[i])); };
})();
"#;

/// What a pick is shown with: where it was written, and how that was found.
#[derive(Clone, Debug)]
pub struct SrcLoc {
    pub path: PathBuf,
    /// The text the page runs (the positions refer to it).
    pub text: Arc<str>,
    pub start: usize,
    pub end: usize,
}

impl SrcLoc {
    fn line(&self) -> u32 {
        Lines::new(&self.text).pos(self.start).line
    }
    fn col(&self) -> u32 {
        Lines::new(&self.text).pos(self.start).col
    }
    /// `src/App.tsx:12` (1-based line), relative to `root`.
    pub fn short(&self, root: &Path) -> String {
        format!("{}:{}", self.path.strip_prefix(root).unwrap_or(&self.path).display(), self.line() + 1)
    }
    /// The start of what it selects, as written (one line).
    pub fn snippet(&self) -> String {
        let s = self.text.get(self.start..self.end.min(self.start + 240)).unwrap_or("");
        let one: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
        if one.chars().count() > 120 { one.chars().take(119).collect::<String>() + "…" } else { one }
    }
}

/// One breadcrumb: a component (React) or element (HTML) above the pick.
#[derive(Clone, Debug)]
pub struct Crumb {
    pub label: String,
    pub comp: bool,
    pub loc: Option<SrcLoc>,
}

/// A CSS rule that applies to the pick.
#[derive(Clone, Debug)]
pub struct Rule {
    pub selector: String,
    pub decl: String,
    pub media: String,
    /// Tailwind-style utility (in `@layer utilities`).
    pub util: bool,
    /// Matches everything (`*`, `:root`, preflight): listed last, dimmed.
    pub base: bool,
    /// The stylesheet, as a short name (when no file was found).
    pub sheet: String,
    pub loc: Option<SrcLoc>,
    /// Index of the rule in the page's list (`info.rules`).
    idx: usize,
}

/// The element last picked, as the Element tab shows it.
#[derive(Clone, Debug)]
pub struct Pick {
    pub seq: u64,
    pub page: String,
    /// `li.todo`
    pub label: String,
    pub info: Value,
    pub resolving: bool,
    pub source: Option<SrcLoc>,
    /// How the source was found ("JSX", "JSX, found from a child", …).
    pub how: String,
    /// Why it is only an approximation, when it is one.
    pub note: String,
    /// `className` / `class` attribute of the source (utility classes).
    pub class_attr: Option<SrcLoc>,
    pub crumbs: Vec<Crumb>,
    pub rules: Vec<Rule>,
    pub styles_pending: bool,
    pub utilities: Vec<String>,
    pub react: bool,
    /// Ask Claude once it is resolved.
    ask: bool,
}

/// The element attached to the Claude prompt (`ChatPanel::elements`).
#[derive(Clone, Debug)]
pub struct ElementChip {
    pub label: String,
    /// What is sent to Claude, besides the screenshot.
    pub context: String,
    /// The screenshot cropped to the element (PNG, base64), and its size.
    pub png: Option<String>,
    pub size: (u32, u32),
    pub source: Option<SrcLoc>,
}

/// Clicks in the Element tab, the toolbar and the chat chips.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hit {
    Toggle,
    Crumb(u16),
    Source,
    Rule(u16),
    ClassName,
    Ask,
    ChipOpen(u16),
    ChipRemove(u16),
}

/// Messages back to the app (`UserEvent::Inspect`).
#[derive(Clone, Debug)]
pub enum Msg {
    /// From the page script (`{k: "insp", …}`).
    Ipc(String),
    /// CSS rule locations for pick / job `seq`.
    Styles { seq: u64, locs: Vec<Option<SrcLoc>> },
    /// A page script's answer for `purpose`.
    Eval { purpose: Purpose, json: String },
    /// The page snapshot for Ask Claude (`info`: the element, then).
    Shot { seq: u64, info: Box<Value>, png: Result<Vec<u8>, String> },
    /// Pick `seq` has waited long enough for the page's scripts.
    Timeout { seq: u64 },
}

#[derive(Clone, Debug)]
pub enum Purpose {
    /// Ask Claude about pick `seq`: the fresh description before the snapshot.
    Ask(u64),
    /// `browser_source_of`.
    Tool { request_id: String, rpc_id: Value },
    /// Reveal in Page (JSX): the page's elements with the caret's tag.
    Reveal { path: PathBuf, start: usize, tag: String },
    /// Test hook: an element's centre, for a native mouse event there.
    Native { kind: String, alt: bool },
}

enum JobKind {
    Tool { request_id: String, rpc_id: Value },
    Reveal { path: PathBuf, start: usize, tag: String },
}

struct Job {
    seq: u64,
    kind: JobKind,
    /// Element descriptions (one; several for Reveal).
    infos: Vec<Value>,
    located: Option<Vec<Located>>,
    styles: Option<Vec<Option<SrcLoc>>>,
    started: Instant,
}

#[derive(Default)]
pub struct Inspect {
    /// Inspect mode is on.
    pub on: bool,
    pub pick: Option<Pick>,
    /// Rows scrolled in the Element tab.
    pub scroll: usize,
    seq: u64,
    jobs: Vec<Job>,
    /// Last Reveal in Page result (state dump).
    pub reveal: String,
    /// Stop waiting for scripts that may never resolve (name lookups).
    impatient: bool,
    /// The workspace root (paths are shown relative to it).
    pub root: PathBuf,
}

/// Where an element was written, and its breadcrumb.
#[derive(Clone, Debug, Default)]
struct Located {
    source: Option<SrcLoc>,
    class_attr: Option<SrcLoc>,
    how: String,
    note: String,
    crumbs: Vec<Crumb>,
}

/// Still waiting for a page script to be resolved.
struct Wait;

/// The editor's tool for Claude (added to the `ide2` MCP server's list).
pub fn tool_list() -> Vec<Value> {
    vec![json!({
        "name": "browser_source_of",
        "description": "Find the source code that produced an element of the page in the editor's browser panel: the file and line where it is written (the JSX for a React dev build, the tag for a plain HTML page), its component chain (React) or element chain, the CSS rules that apply with their files, and its box. Give a CSS selector (index picks among several matches) or viewport coordinates x, y.",
        "inputSchema": {"type": "object", "properties": {
            "selector": {"type": "string", "description": "CSS selector of the element, e.g. \"li.todo\" or \"#buy\""},
            "index": {"type": "integer", "description": "Which match of the selector (0-based, default 0)"},
            "x": {"type": "number", "description": "Viewport x in CSS pixels (instead of a selector)"},
            "y": {"type": "number", "description": "Viewport y in CSS pixels"}
        }, "required": []},
    })]
}

fn s(v: &Value) -> String {
    v.as_str().unwrap_or("").to_string()
}

fn rel(root: &Path, p: &Path) -> String {
    p.strip_prefix(root).unwrap_or(p).display().to_string()
}

/// The DOM path of a description (`[[tag, idx, same, id, cls], …]`).
fn steps(info: &Value) -> Vec<Step> {
    info["path"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| Some(Step { tag: p.get(0)?.as_str()?.to_string(), idx: p.get(1)?.as_u64()? as usize, same: p.get(2)?.as_u64()? as usize, id: p.get(3).and_then(|i| i.as_str()).filter(|i| !i.is_empty()).map(str::to_string) }))
        .collect()
}

fn classes(info: &Value) -> Vec<String> {
    info["cls"].as_array().into_iter().flatten().filter_map(|c| c.as_str().map(str::to_string)).collect()
}

/// A selector of only universal / root parts: matches nearly everything.
fn is_base_selector(sel: &str) -> bool {
    sel.split(',').all(|p| {
        let p = p.trim();
        p.is_empty() || p.starts_with('*') || p.starts_with(":root") || p.starts_with(":host") || p.starts_with("::") || p == "html" || p == "body" || p.starts_with("html ") || p.starts_with(":where(")
    })
}

/// A JSX element as a location.
fn loc_of(path: &Path, text: &Arc<str>, el: &m::JsxEl) -> SrcLoc {
    SrcLoc { path: path.to_path_buf(), text: text.clone(), start: el.start, end: el.open_end }
}

impl App {
    // ---------------------------------------------------------- mode

    /// Inspect Element to Source (⌘⇧C, the toolbar's crosshair).
    pub(crate) fn inspect_toggle(&mut self) {
        let on = !self.browser.inspect.on;
        self.inspect_set(on);
    }

    pub(crate) fn inspect_set(&mut self, on: bool) {
        if on && !self.web.is_open() {
            self.toast(ToastKind::Info, "Open a page in the browser panel first (Live Preview, a dev server, or any URL) — then ⌘⇧C picks an element of it");
            if !self.browser.visible {
                self.set_browser_visible(true);
            }
            return;
        }
        if on && !self.browser.visible {
            self.set_browser_visible(true);
        }
        self.browser.inspect.on = on;
        self.web.run_js(&format!("window.__ide2insp && window.__ide2insp.set({on})"));
        if on {
            self.browser.tab = BrowserTab::Element;
            self.browser.strip_collapsed = false;
        }
        self.request_redraw();
    }

    /// A page started loading (navigation or reload): jobs about the old
    /// page are answered; inspect mode is re-armed once it has loaded.
    pub(crate) fn inspect_page_started(&mut self) {
        let jobs = std::mem::take(&mut self.browser.inspect.jobs);
        for j in jobs {
            if let JobKind::Tool { request_id, rpc_id } = j.kind {
                self.claude.respond_ide_tool(&request_id, &rpc_id, vec![json!({"type": "text", "text": "The page navigated away before the element could be resolved. Try again."})], true);
            }
        }
    }

    pub(crate) fn inspect_page_loaded(&mut self) {
        if self.browser.inspect.on {
            self.web.run_js("window.__ide2insp && window.__ide2insp.set(true)");
        }
    }

    // ---------------------------------------------------------- events

    pub(crate) fn inspect_event(&mut self, msg: Msg) {
        match msg {
            Msg::Ipc(body) => self.inspect_ipc(&body),
            Msg::Styles { seq, locs } => self.inspect_styles(seq, locs),
            Msg::Eval { purpose, json } => self.inspect_eval(purpose, &json),
            Msg::Shot { seq, info, png } => self.inspect_shot(seq, *info, png),
            Msg::Timeout { seq } => {
                let ins = &self.browser.inspect;
                if ins.pick.as_ref().is_some_and(|p| p.seq == seq && p.resolving) || ins.jobs.iter().any(|j| j.seq == seq) {
                    // Answer with what is known: scripts still pending are skipped.
                    self.browser.inspect.impatient = true;
                    self.inspect_retry();
                    self.browser.inspect.impatient = false;
                }
            }
        }
        self.request_redraw();
    }

    fn inspect_ipc(&mut self, body: &str) {
        let Ok(v) = serde_json::from_str::<Value>(body) else { return };
        match v["ev"].as_str() {
            Some("toggle") => self.inspect_toggle(),
            Some("exit") => {
                self.browser.inspect.on = false;
            }
            Some("pick") => {
                let info = v["info"].clone();
                self.inspect_new_pick(info, v["alt"].as_bool().unwrap_or(false));
            }
            _ => {}
        }
    }

    fn next_seq(&mut self) -> u64 {
        self.browser.inspect.seq += 1;
        self.browser.inspect.seq
    }

    fn inspect_new_pick(&mut self, info: Value, ask: bool) {
        let seq = self.next_seq();
        self.browser.inspect.root = self.workspace_root.clone();
        let label = s(&info["label"]);
        let utilities: Vec<String> = Vec::new();
        let react = info["react"].is_object();
        self.browser.inspect.pick = Some(Pick {
            seq,
            page: s(&info["url"]),
            label,
            info: info.clone(),
            resolving: true,
            source: None,
            how: String::new(),
            note: String::new(),
            class_attr: None,
            crumbs: Vec::new(),
            rules: Vec::new(),
            styles_pending: true,
            utilities,
            react,
            ask,
        });
        self.browser.inspect.scroll = 0;
        self.browser.tab = BrowserTab::Element;
        self.browser.strip_collapsed = false;
        self.inspect_fill_rules(seq, &info);
        self.inspect_spawn_styles(seq, &info);
        self.inspect_retry();
        if self.browser.inspect.pick.as_ref().is_some_and(|p| p.seq == seq && p.resolving) {
            self.inspect_timeout(seq, 10);
        }
    }

    /// Scripts that never resolve must not leave `seq` waiting forever.
    fn inspect_timeout(&self, seq: u64, secs: u64) {
        let proxy = self.proxy.clone();
        let _ = std::thread::Builder::new().name("ide2-inspect-wait".into()).spawn(move || {
            std::thread::sleep(std::time::Duration::from_secs(secs));
            let _ = proxy.send_event(UserEvent::Inspect(Box::new(Msg::Timeout { seq })));
        });
    }

    /// The page's scripts were resolved a step further: finish what waited.
    pub(crate) fn inspect_retry(&mut self) {
        // The pick.
        let pending = self.browser.inspect.pick.as_ref().filter(|p| p.resolving).map(|p| (p.seq, p.info.clone()));
        if let Some((seq, info)) = pending {
            if let Ok(loc) = self.inspect_locate(&info) {
                self.inspect_apply(seq, loc);
            }
        }
        // Claude's tool calls and Reveal in Page.
        let mut i = 0;
        while i < self.browser.inspect.jobs.len() {
            if self.browser.inspect.jobs[i].located.is_none() {
                let infos = self.browser.inspect.jobs[i].infos.clone();
                let mut out = Vec::new();
                let mut waiting = false;
                for info in &infos {
                    match self.inspect_locate(info) {
                        Ok(l) => out.push(l),
                        Err(Wait) => {
                            waiting = true;
                            break;
                        }
                    }
                }
                // Scripts that never resolve don't hold a tool call forever.
                if waiting && !self.browser.inspect.impatient && self.browser.inspect.jobs[i].started.elapsed().as_secs() < 25 {
                    i += 1;
                    continue;
                }
                while out.len() < infos.len() {
                    out.push(Located { note: "its scripts could not be resolved in time".into(), ..Default::default() });
                }
                self.browser.inspect.jobs[i].located = Some(out);
            }
            if self.inspect_finish_job(i) {
                continue;
            }
            i += 1;
        }
    }

    /// The pick's source was found (or not): show it and jump there.
    fn inspect_apply(&mut self, seq: u64, loc: Located) {
        let root = self.workspace_root.clone();
        let Some(p) = self.browser.inspect.pick.as_mut().filter(|p| p.seq == seq) else { return };
        let frame = p.info["frame"].as_bool() == Some(true);
        let shadow = p.info["shadow"].as_bool() == Some(true);
        let mut why = loc.note.clone();
        if frame && why.is_empty() {
            why = "a frame's page can't be looked into, so the <iframe> element itself was picked".into();
        } else if shadow && why.is_empty() {
            why = "it has a shadow root; the element the page wrote (its host) was picked".into();
        }
        p.resolving = false;
        p.source = loc.source.clone();
        p.how = loc.how.clone();
        p.note = why.clone();
        p.class_attr = loc.class_attr.clone();
        p.crumbs = loc.crumbs.clone();
        let ask = std::mem::take(&mut p.ask);
        let label = p.label.clone();
        match &loc.source {
            Some(src) => {
                self.inspect_open(src);
                if !why.is_empty() {
                    // A note that names the element already reads as a sentence.
                    let text = if why.starts_with(&format!("<{label}> ")) { format!("{why} ({})", src.short(&root)) } else { format!("<{label}> → {} — {why}", src.short(&root)) };
                    self.toast(ToastKind::Info, text);
                }
            }
            None => {
                let why = if loc.note.is_empty() { "no source could be found for it".to_string() } else { loc.note.clone() };
                self.toast(ToastKind::Error, format!("Can't tell where <{label}> comes from: {why}"));
            }
        }
        if ask {
            self.inspect_ask();
        }
    }

    // ---------------------------------------------------------- locating

    /// Resolve the first frame of `frames` that maps into the workspace:
    /// `(file, line, col, text)`. `Err(Wait)` while a script of an earlier
    /// frame is still being resolved.
    fn inspect_frame(&mut self, frames: &Value) -> Result<Option<(PathBuf, u32, u32, Arc<str>)>, Wait> {
        let mut first: Result<Option<(PathBuf, u32, u32, Arc<str>)>, Wait> = Ok(None);
        let mut decided = false;
        for f in frames.as_array().into_iter().flatten() {
            let (Some(url), Some(line)) = (f.get(0).and_then(|u| u.as_str()), f.get(1).and_then(|l| l.as_u64())) else { continue };
            let col = f.get(2).and_then(|c| c.as_u64()).unwrap_or(1);
            if App::live_values_skips(url) {
                continue;
            }
            // Every frame's script is asked for at once; the first that maps wins.
            match self.live_values_locate_at(url, line as u32, col as u32) {
                None if !decided && !self.browser.inspect.impatient => {
                    first = Err(Wait);
                    decided = true;
                }
                Some(Some(l)) if !decided => {
                    first = Ok(Some(l));
                    decided = true;
                }
                _ => {}
            }
        }
        first
    }

    /// Where the element `info` describes was written.
    fn inspect_locate(&mut self, info: &Value) -> Result<Located, Wait> {
        let tag = s(&info["tag"]);
        if info["react"].is_object() {
            let r = self.inspect_locate_react(info, &tag)?;
            if r.source.is_some() {
                return Ok(r);
            }
            // Not React's (outside the root, or no dev info): try the HTML.
            let mut h = self.inspect_locate_html(info);
            if h.source.is_none() || h.how.contains("nearest") {
                h.note = if h.source.is_some() { format!("{}; showing the closest element of the page's HTML", r.note) } else { r.note };
            }
            if r.crumbs.iter().any(|c| c.comp) {
                h.crumbs = r.crumbs;
            }
            return Ok(h);
        }
        Ok(self.inspect_locate_html(info))
    }

    fn inspect_locate_react(&mut self, info: &Value, tag: &str) -> Result<Located, Wait> {
        let react = &info["react"];
        let cls = classes(info);
        let id = s(&info["id"]);
        let id = (!id.is_empty()).then_some(id);
        let mut out = Located::default();
        // The component chain (outermost first), each crumb at its definition.
        let comps: Vec<Value> = react["comps"].as_array().cloned().unwrap_or_default();
        let mut crumbs = Vec::new();
        // Reveal in Page's candidates (they carry their index) need no crumbs.
        let want_crumbs = info.get("i").is_none();
        for c in comps.iter().rev().filter(|_| want_crumbs) {
            let name = s(&c["name"]);
            if name.is_empty() {
                continue;
            }
            let loc = self.inspect_component(&name, &c["def"])?;
            // A bundler's rename (`App2`) shows as the name in the source.
            let written = loc.as_ref().and_then(|l| l.text.get(l.start..l.end)).filter(|w| !w.is_empty() && name.starts_with(*w) && name[w.len()..].chars().all(|c| c.is_ascii_digit()));
            let label = written.map(str::to_string).unwrap_or(name);
            crumbs.push(Crumb { label, comp: true, loc });
        }
        let mut source: Option<(SrcLoc, Option<SrcLoc>, String, String)> = None;
        let with_class = |path: &Path, text: &Arc<str>, el: &m::JsxEl| el.class_attr.map(|(a, b)| SrcLoc { path: path.to_path_buf(), text: text.clone(), start: a, end: b });
        // 1. Its own creation stack.
        if let Some((path, line, col, text)) = self.inspect_frame(&react["own"])? {
            let doc = JsxDoc::parse(&text, JsxDoc::is_tsx(&path));
            let byte = Lines::new(&text).byte(line, col);
            if let Some(d) = doc.as_ref() {
                if let Some(el) = d.exact_at(byte, tag) {
                    source = Some((loc_of(&path, &text, &el), with_class(&path, &text, &el), "JSX".into(), String::new()));
                } else if let Some(el) = d.near(byte, tag) {
                    source = Some((loc_of(&path, &text, &el), with_class(&path, &text, &el), "JSX (from the call that made it)".into(), String::new()));
                }
            }
        }
        // 2. A child its component created inside it.
        if source.is_none() {
            for a in react["anchors"].as_array().cloned().unwrap_or_default() {
                let Some((path, line, col, text)) = self.inspect_frame(&a)? else { continue };
                let Some(d) = JsxDoc::parse(&text, JsxDoc::is_tsx(&path)) else { continue };
                let byte = Lines::new(&text).byte(line, col);
                if let Some(el) = d.enclosing(byte, tag) {
                    source = Some((loc_of(&path, &text, &el), with_class(&path, &text, &el), "JSX (found from a child)".into(), String::new()));
                    break;
                }
            }
        }
        // 3. The owner component's body, by tag and class.
        if source.is_none() {
            let owner = s(&react["owner"]);
            let owner_comp = comps.iter().find(|c| c["owner"].as_bool() == Some(true)).cloned();
            if !owner.is_empty() {
                let def = owner_comp.as_ref().map(|c| c["def"].clone()).unwrap_or(Value::Null);
                if let Some(def_loc) = self.inspect_component(&owner, &def)? {
                    if let Some(d) = JsxDoc::parse(&def_loc.text, JsxDoc::is_tsx(&def_loc.path)) {
                        let span = d.component_around(def_loc.start, &owner);
                        if let Some((a, b, _)) = span {
                            let (el, n) = d.in_range(a, b, tag, &cls, id.as_deref());
                            if let Some(el) = el {
                                let how = if n == 1 { format!("JSX (the only <{tag}> in {owner})") } else { format!("JSX (best of {n} <{tag}>s in {owner}, by class)") };
                                let note = if n == 1 { String::new() } else { format!("matched by tag and class among {n} <{tag}> elements in {owner}") };
                                source = Some((loc_of(&def_loc.path, &def_loc.text, &el), with_class(&def_loc.path, &def_loc.text, &el), how, note));
                            }
                        }
                    }
                    if source.is_none() {
                        source = Some((def_loc, None, format!("{owner}'s definition"), format!("its JSX location isn't available, so this is the definition of {owner}, the component that rendered it")));
                    }
                }
            }
        }
        let leaf = s(&info["label"]);
        match source {
            Some((src, class_attr, how, note)) => {
                crumbs.push(Crumb { label: leaf, comp: false, loc: Some(src.clone()) });
                out.source = Some(src);
                out.class_attr = class_attr;
                out.how = how;
                out.note = note;
            }
            None => {
                crumbs.push(Crumb { label: leaf, comp: false, loc: None });
                out.note = if react["own"].as_array().is_none_or(|a| a.is_empty()) {
                    "this React build has no dev info (production build?)".into()
                } else {
                    "its scripts have no source map into this workspace".into()
                };
            }
        }
        out.crumbs = crumbs;
        Ok(out)
    }

    /// Where component `name` is defined: from frames inside its body
    /// (`def`), else by its name in the files the page's scripts come from.
    fn inspect_component(&mut self, name: &str, def: &Value) -> Result<Option<SrcLoc>, Wait> {
        if let Some((path, line, col, text)) = self.inspect_frame(def)? {
            if let Some(d) = JsxDoc::parse(&text, JsxDoc::is_tsx(&path)) {
                let byte = Lines::new(&text).byte(line, col);
                if let Some((_, _, name_at)) = d.component_around(byte, name) {
                    let end = name_at + name.trim_end_matches(|c: char| c.is_ascii_digit()).len();
                    return Ok(Some(SrcLoc { path, text: text.clone(), start: name_at, end: end.min(text.len()) }));
                }
            }
        }
        if !self.browser.inspect.impatient && self.live_values_resolving() && self.live_values_find_component(name).is_none() {
            return Err(Wait);
        }
        let Some((path, line, text)) = self.live_values_find_component(name) else { return Ok(None) };
        let lines = Lines::new(&text);
        let base = name.trim_end_matches(|c: char| c.is_ascii_digit());
        if let Some(d) = JsxDoc::parse(&text, JsxDoc::is_tsx(&path)) {
            if let Some((_, _, name_at)) = d.component_on_line(line, name) {
                return Ok(Some(SrcLoc { path, text: text.clone(), start: name_at, end: (name_at + base.len()).min(text.len()) }));
            }
        }
        let start = lines.byte(line, 0);
        let end = text[start..].find('\n').map(|e| start + e).unwrap_or(text.len());
        Ok(Some(SrcLoc { path, text: text.clone(), start, end }))
    }

    /// Whether the page is served from this workspace: a file, Live
    /// Preview, a dev server the IDE knows of, or scripts built from it.
    fn inspect_page_is_ours(&self, url: &str) -> bool {
        if url.starts_with("file://") {
            return true;
        }
        let origin = |u: &str| reqwest::Url::parse(u).ok().map(|u| (u.port_or_known_default(), u.host_str().map(|h| if h == "localhost" { "127.0.0.1".to_string() } else { h.to_string() })));
        let page = origin(url);
        if page.is_none() {
            return false;
        }
        if self.preview.as_ref().is_some_and(|p| page == origin(&format!("http://127.0.0.1:{}/", p.port))) {
            return true;
        }
        if self.dev_urls.iter().any(|d| origin(d) == page) {
            return true;
        }
        self.live_values_page_is_ours()
    }

    /// The HTML file the page was served from, if it is in the workspace.
    fn inspect_page_file(&self, url: &str) -> Option<PathBuf> {
        if !self.inspect_page_is_ours(url) {
            return None;
        }
        let roots = self.live_roots();
        if let Some(p) = crate::source_map::url_to_path(url, &roots) {
            if p.extension().is_some_and(|e| e == "html" || e == "htm") {
                return Some(p);
            }
        }
        // A dev server's index page (`/` → src/index.html, as Bun serves it),
        // when the page's scripts are this workspace's.
        let path = reqwest::Url::parse(url).ok()?.path().to_string();
        if path == "/" || path.is_empty() {
            for r in &roots {
                for c in ["index.html", "src/index.html", "public/index.html"] {
                    if r.join(c).is_file() {
                        return Some(r.join(c));
                    }
                }
            }
        }
        None
    }

    fn inspect_locate_html(&mut self, info: &Value) -> Located {
        let mut out = Located::default();
        let path = steps(info);
        // The element chain, for the breadcrumb.
        let chain: Vec<String> = info["path"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|p| {
                let tag = p.get(0).and_then(|t| t.as_str()).unwrap_or("");
                let id = p.get(3).and_then(|t| t.as_str()).unwrap_or("");
                let c = p.get(4).and_then(|t| t.as_str()).unwrap_or("");
                format!("{tag}{}{}", if id.is_empty() { String::new() } else { format!("#{id}") }, if c.is_empty() { String::new() } else { format!(".{c}") })
            })
            .collect();
        let url = s(&info["url"]);
        let Some(file) = self.inspect_page_file(&url) else {
            out.note = "the page isn't a file of this workspace (and has no React dev info to go by)".into();
            out.crumbs = chain.into_iter().map(|label| Crumb { label, comp: false, loc: None }).collect();
            return out;
        };
        let Ok(text) = std::fs::read_to_string(&file) else {
            out.note = format!("{} could not be read", rel(&self.workspace_root, &file));
            return out;
        };
        let text: Arc<str> = text.into();
        let Some(doc) = HtmlDoc::parse(&text) else { return out };
        // Each crumb is the match of the path up to it.
        for (d, label) in chain.iter().enumerate() {
            let loc = doc.match_path(&path[..=d.min(path.len().saturating_sub(1))]).filter(|mm| mm.exact).map(|mm| {
                let (a, b) = doc.select_range(mm.node);
                SrcLoc { path: file.clone(), text: text.clone(), start: a, end: b }
            });
            out.crumbs.push(Crumb { label: label.clone(), comp: false, loc });
        }
        match doc.match_path(&path) {
            Some(mm) => {
                let (a, b) = doc.select_range(mm.node);
                let node = &doc.nodes[mm.node];
                out.source = Some(SrcLoc { path: file.clone(), text: text.clone(), start: a, end: b });
                // Its class attribute (for utility classes).
                if let Some(i) = text[a..b].find("class=") {
                    let end = text[a + i..b].find(['"', '\'']).and_then(|q| {
                        let qc = text.as_bytes()[a + i + q];
                        text[a + i + q + 1..b].find(qc as char).map(|e| a + i + q + 1 + e + 1)
                    });
                    out.class_attr = Some(SrcLoc { path: file.clone(), text: text.clone(), start: a + i, end: end.unwrap_or(b) });
                }
                if mm.exact {
                    out.how = match mm.how {
                        "id" => "HTML (by its id)".into(),
                        _ if node.implied => format!("HTML (implied <{}>)", node.tag),
                        _ => "HTML".into(),
                    };
                    if node.implied {
                        out.note = format!("the browser added this <{}> itself; showing where its content starts", node.tag);
                    }
                } else {
                    out.how = "HTML (nearest ancestor)".into();
                    out.note = format!("<{}> isn't in {} — a script made it; showing <{}>, the closest element the file has", s(&info["label"]), rel(&self.workspace_root, &file), node.tag);
                }
            }
            None => out.note = "its path from <html> couldn't be read".into(),
        }
        out
    }

    // ---------------------------------------------------------- jumping

    /// Open `loc` in the editor with its range selected and in view.
    pub(crate) fn inspect_open(&mut self, loc: &SrcLoc) {
        if !loc.path.is_file() {
            self.toast(ToastKind::Error, format!("{} is not a file of this workspace", loc.path.display()));
            return;
        }
        self.record_nav();
        self.open_file(loc.path.clone());
        let lines = Lines::new(&loc.text);
        let (a, b) = (lines.pos(loc.start), lines.pos(loc.end));
        let f = self.active_file_mut();
        if f.path != loc.path {
            return;
        }
        // The buffer may have changed since the page loaded: carry the
        // lines over to where they are now.
        let buf_text = f.editor.buffer.text();
        let (la, lb) = if *buf_text == *loc.text {
            (a.line, b.line)
        } else {
            let map = crate::line_notes::Origin::from_text(&loc.text).map_to(&crate::line_notes::Origin::from_text(&buf_text));
            let at = |l: u32| map.get(l as usize).copied().flatten().unwrap_or(l);
            (at(a.line), at(b.line))
        };
        let buf = &f.editor.buffer;
        let last = buf.line_count().saturating_sub(1);
        let oa = buf.line_col_to_offset((la as usize).min(last), a.col as usize).or_else(|| buf.line_col_to_offset((la as usize).min(last), 0));
        let ob = buf.line_col_to_offset((lb as usize).min(last), b.col as usize).or(oa);
        if let (Some(oa), Some(ob)) = (oa, ob) {
            // The caret at the start, so the start is what is revealed.
            f.editor.set_selection(ide_buffer::selection::Selection::new(ob, oa));
            f.editor.scroll_cursor(ide_editor::editor::ScrollTo::Center);
            f.editor.reveal_cursor();
        }
        self.focus_editor();
        self.web.focus_parent();
        self.request_redraw();
    }

    pub(crate) fn inspect_click(&mut self, hit: Hit) {
        let pick = self.browser.inspect.pick.clone();
        match hit {
            Hit::Toggle => self.inspect_toggle(),
            Hit::Ask => self.inspect_ask(),
            Hit::Source => match pick.as_ref().and_then(|p| p.source.clone()) {
                Some(l) => self.inspect_open(&l),
                None => self.toast(ToastKind::Info, "No source was found for this element"),
            },
            Hit::Crumb(i) => match pick.as_ref().and_then(|p| p.crumbs.get(i as usize)) {
                Some(Crumb { loc: Some(l), .. }) => {
                    let l = l.clone();
                    self.inspect_open(&l);
                }
                Some(c) => {
                    let label = c.label.clone();
                    self.toast(ToastKind::Info, format!("{label} isn't in this workspace's code"));
                }
                None => {}
            },
            Hit::Rule(i) => match pick.as_ref().and_then(|p| p.rules.get(i as usize)) {
                Some(r) if r.util => match pick.as_ref().and_then(|p| p.class_attr.clone().or(p.source.clone())) {
                    Some(l) => self.inspect_open(&l),
                    None => self.toast(ToastKind::Info, "Utility classes are generated CSS; the element's class attribute wasn't found"),
                },
                Some(Rule { loc: Some(l), .. }) => {
                    let l = l.clone();
                    self.inspect_open(&l);
                }
                Some(r) => {
                    let msg = format!("{} comes from {} — not a file of this workspace", r.selector, if r.sheet.is_empty() { "a stylesheet" } else { &r.sheet });
                    self.toast(ToastKind::Info, msg);
                }
                None => {}
            },
            Hit::ClassName => match pick.as_ref().and_then(|p| p.class_attr.clone().or(p.source.clone())) {
                Some(l) => self.inspect_open(&l),
                None => self.toast(ToastKind::Info, "The element's class attribute wasn't found in the source"),
            },
            Hit::ChipOpen(i) => {
                if let Some(l) = self.chat.elements.get(i as usize).and_then(|c| c.source.clone()) {
                    self.inspect_open(&l);
                }
            }
            Hit::ChipRemove(i) => {
                if (i as usize) < self.chat.elements.len() {
                    self.chat.elements.remove(i as usize);
                }
            }
        }
        self.request_redraw();
    }

    // ---------------------------------------------------------- styles

    /// The rules the page reported for pick `seq` (locations come later).
    fn inspect_fill_rules(&mut self, seq: u64, info: &Value) {
        let sheets = info["sheets"].as_array().cloned().unwrap_or_default();
        let mut rules: Vec<Rule> = Vec::new();
        let mut utilities: Vec<String> = Vec::new();
        let el_classes = classes(info);
        for (idx, r) in info["rules"].as_array().map(|a| a.as_slice()).unwrap_or(&[]).iter().enumerate().rev() {
            let sel = s(&r["sel"]);
            let layer = s(&r["layer"]);
            let util = layer == "utilities" || layer.ends_with(".utilities");
            let base = !util && (is_base_selector(&sel) || layer == "base" || layer == "theme" || layer == "properties");
            let sheet = sheets.get(r["s"].as_u64().unwrap_or(0) as usize).map(|sh| {
                let href = s(&sh["href"]);
                let dev = s(&sh["dev"]);
                if !dev.is_empty() {
                    rel(&self.workspace_root, Path::new(&dev))
                } else if !href.is_empty() {
                    href.rsplit('/').next().unwrap_or(&href).split('?').next().unwrap_or("").to_string()
                } else {
                    "<style>".to_string()
                }
            });
            if util {
                // The utility class(es) of the element this rule is for.
                for c in &el_classes {
                    let esc = css_escape(c);
                    if sel.contains(&format!(".{esc}")) && !utilities.contains(c) {
                        utilities.push(c.clone());
                    }
                }
            }
            let pseudo = s(&r["pseudo"]);
            rules.push(Rule {
                selector: sel,
                decl: s(&r["decl"]),
                media: if pseudo.is_empty() { s(&r["media"]) } else { pseudo },
                util,
                base,
                sheet: sheet.unwrap_or_default(),
                loc: None,
                idx,
            });
        }
        // Author rules first (most recent first, as the cascade reads), the
        // utilities as one group, the catch-all base rules last.
        let mut ordered: Vec<Rule> = rules.iter().filter(|r| !r.util && !r.base).cloned().collect();
        ordered.extend(rules.iter().filter(|r| r.util).cloned());
        ordered.extend(rules.iter().filter(|r| r.base).cloned());
        // Keep utilities in the order the element lists them.
        utilities.sort_by_key(|u| el_classes.iter().position(|c| c == u).unwrap_or(usize::MAX));
        if let Some(p) = self.browser.inspect.pick.as_mut().filter(|p| p.seq == seq) {
            p.rules = ordered;
            p.utilities = utilities;
        }
    }

    /// Find each rule's file and line on a worker (stylesheets are fetched).
    fn inspect_spawn_styles(&mut self, seq: u64, info: &Value) {
        let roots = self.live_roots();
        let page_file = self.inspect_page_file(&s(&info["url"]));
        let info = info.clone();
        let proxy = self.proxy.clone();
        let _ = std::thread::Builder::new().name("ide2-inspect-css".into()).spawn(move || {
            let locs = resolve_rules(&info, &roots, page_file.as_deref());
            let _ = proxy.send_event(UserEvent::Inspect(Box::new(Msg::Styles { seq, locs })));
        });
    }

    fn inspect_styles(&mut self, seq: u64, locs: Vec<Option<SrcLoc>>) {
        if let Some(j) = self.browser.inspect.jobs.iter_mut().find(|j| j.seq == seq) {
            j.styles = Some(locs);
            self.inspect_retry();
            return;
        }
        let Some(p) = self.browser.inspect.pick.as_mut().filter(|p| p.seq == seq) else { return };
        p.styles_pending = false;
        // `locs` are in the page's order; the rows were reordered.
        for row in p.rules.iter_mut() {
            row.loc = locs.get(row.idx).cloned().flatten();
        }
    }

    // ---------------------------------------------------------- Claude

    /// Attach the pick to the Claude prompt: fresh box, a screenshot
    /// cropped to it, then the chip.
    pub(crate) fn inspect_ask(&mut self) {
        let Some(p) = self.browser.inspect.pick.as_mut() else {
            self.toast(ToastKind::Info, "Pick an element first (⌘⇧C, then click it on the page)");
            return;
        };
        if p.resolving {
            p.ask = true;
            return;
        }
        let seq = p.seq;
        let proxy = self.proxy.clone();
        let ran = self.web.eval_with("JSON.stringify(window.__ide2insp ? window.__ide2insp.forShot() : null)", move |json| {
            let _ = proxy.send_event(UserEvent::Inspect(Box::new(Msg::Eval { purpose: Purpose::Ask(seq), json })));
        });
        if !ran {
            self.inspect_make_chip(seq, None, None);
        }
    }

    fn inspect_eval(&mut self, purpose: Purpose, json: &str) {
        // WebKit hands back the JSON string we made, JSON-encoded.
        let v: Value = serde_json::from_str::<Value>(json).ok().and_then(|v| v.as_str().and_then(|s| serde_json::from_str(s).ok()).or(Some(v))).unwrap_or(Value::Null);
        match purpose {
            Purpose::Ask(seq) => {
                if !v.is_object() {
                    // The element is gone from the page: chip without a picture.
                    self.inspect_make_chip(seq, None, None);
                    return;
                }
                let proxy = self.proxy.clone();
                let info = Box::new(v);
                self.web.snapshot(move |png| {
                    let _ = proxy.send_event(UserEvent::Inspect(Box::new(Msg::Shot { seq, info: info.clone(), png })));
                });
            }
            Purpose::Tool { request_id, rpc_id } => {
                if let Some(e) = v["error"].as_str() {
                    self.claude.respond_ide_tool(&request_id, &rpc_id, vec![json!({"type": "text", "text": e})], true);
                    return;
                }
                if !v.is_object() {
                    self.claude.respond_ide_tool(&request_id, &rpc_id, vec![json!({"type": "text", "text": "The page didn't answer (is it still loading?)"})], true);
                    return;
                }
                let seq = self.next_seq();
                self.inspect_spawn_styles(seq, &v);
                self.browser.inspect.jobs.push(Job { seq, kind: JobKind::Tool { request_id, rpc_id }, infos: vec![v], located: None, styles: None, started: Instant::now() });
                self.inspect_retry();
                if self.browser.inspect.jobs.iter().any(|j| j.seq == seq) {
                    self.inspect_timeout(seq, 12);
                }
            }
            Purpose::Native { kind, alt } => {
                let (Some(x), Some(y)) = (v[0].as_f64(), v[1].as_f64()) else {
                    eprintln!("STATE inspect-native: no element");
                    return;
                };
                let r = match kind.as_str() {
                    "click" => self.web.native_mouse("move", x, y, alt).and_then(|_| self.web.native_mouse("down", x, y, alt)).and_then(|_| self.web.native_mouse("up", x, y, alt)),
                    k => self.web.native_mouse(k, x, y, alt),
                };
                eprintln!("STATE inspect-native: {kind} at {x:.0},{y:.0} → {r:?}");
            }
            Purpose::Reveal { path, start, tag } => {
                let infos: Vec<Value> = v.as_array().cloned().unwrap_or_default();
                if infos.is_empty() {
                    self.browser.inspect.reveal = format!("no <{tag}> on the page has React dev info");
                    self.toast(ToastKind::Info, format!("No <{tag}> on the page was rendered by React in dev mode"));
                    return;
                }
                let seq = self.next_seq();
                self.browser.inspect.jobs.push(Job { seq, kind: JobKind::Reveal { path, start, tag }, infos, located: None, styles: Some(Vec::new()), started: Instant::now() });
                self.inspect_retry();
                if self.browser.inspect.jobs.iter().any(|j| j.seq == seq) {
                    self.inspect_timeout(seq, 12);
                }
            }
        }
    }

    fn inspect_shot(&mut self, seq: u64, info: Value, png: Result<Vec<u8>, String>) {
        self.web.run_js("window.__ide2insp && window.__ide2insp.afterShot()");
        let crop = png.ok().and_then(|bytes| crop_png(&bytes, &info));
        self.inspect_make_chip(seq, Some(info), crop);
    }

    fn inspect_make_chip(&mut self, seq: u64, fresh: Option<Value>, png: Option<(Vec<u8>, u32, u32)>) {
        let Some(p) = self.browser.inspect.pick.clone().filter(|p| p.seq == seq) else { return };
        let info = fresh.unwrap_or_else(|| p.info.clone());
        let context = chip_context(&p, &info, &self.workspace_root, png.is_some());
        use base64::Engine;
        let (png, size) = match png {
            Some((bytes, w, h)) => (Some(base64::engine::general_purpose::STANDARD.encode(&bytes)), (w, h)),
            None => (None, (0, 0)),
        };
        let label = match &p.source {
            Some(src) => format!("{} · {}", p.label, src.short(Path::new("")).rsplit('/').next().unwrap_or("")),
            None => p.label.clone(),
        };
        // One chip per element: asking again replaces it.
        self.chat.elements.retain(|c| c.label != label);
        self.chat.elements.push(ElementChip { label, context, png, size, source: p.source.clone() });
        if !self.chat.visible {
            self.chat.visible = true;
            self.sync_right_layout();
        }
        self.chat.focused = true;
        self.web.focus_parent();
        self.chat_warm_up();
        self.request_redraw();
    }

    /// `browser_source_of`: describe the element in the page, then resolve it.
    pub(crate) fn inspect_tool_call(&mut self, request_id: String, rpc_id: Value, args: &Value) {
        if !self.web.is_open() {
            self.claude.respond_ide_tool(&request_id, &rpc_id, vec![json!({"type": "text", "text": "No page is open in the editor's browser panel. Call browser_navigate first."})], true);
            return;
        }
        let js = match (args["selector"].as_str(), args["x"].as_f64(), args["y"].as_f64()) {
            (Some(sel), _, _) if !sel.trim().is_empty() => format!("JSON.stringify(window.__ide2insp ? window.__ide2insp.describeSel({}, {}) : {{error: 'The page is still loading'}})", serde_json::to_string(sel).unwrap_or_default(), args["index"].as_u64().unwrap_or(0)),
            (_, Some(x), Some(y)) => format!("JSON.stringify(window.__ide2insp ? window.__ide2insp.describeAt({x}, {y}) : {{error: 'The page is still loading'}})"),
            _ => {
                self.claude.respond_ide_tool(&request_id, &rpc_id, vec![json!({"type": "text", "text": "browser_source_of needs a selector (or x and y)"})], true);
                return;
            }
        };
        let proxy = self.proxy.clone();
        let (rid, pid) = (request_id.clone(), rpc_id.clone());
        let ran = self.web.eval_with(&js, move |json| {
            let _ = proxy.send_event(UserEvent::Inspect(Box::new(Msg::Eval { purpose: Purpose::Tool { request_id: rid.clone(), rpc_id: pid.clone() }, json })));
        });
        if !ran {
            self.claude.respond_ide_tool(&request_id, &rpc_id, vec![json!({"type": "text", "text": "No page is open in the editor's browser panel."})], true);
        }
    }

    /// Job `i` is answered once it has what it needs; true if it was removed.
    fn inspect_finish_job(&mut self, i: usize) -> bool {
        let j = &self.browser.inspect.jobs[i];
        if j.located.is_none() || j.styles.is_none() {
            return false;
        }
        let j = self.browser.inspect.jobs.remove(i);
        let located = j.located.unwrap_or_default();
        match j.kind {
            JobKind::Tool { request_id, rpc_id } => {
                let text = tool_answer(&j.infos[0], &located[0], j.styles.as_deref().unwrap_or(&[]), &self.workspace_root);
                self.claude.respond_ide_tool(&request_id, &rpc_id, vec![json!({"type": "text", "text": text})], false);
            }
            JobKind::Reveal { path, start, tag } => {
                let hits: Vec<u64> = j
                    .infos
                    .iter()
                    .zip(&located)
                    .filter(|(_, l)| l.source.as_ref().is_some_and(|s| s.path == path && s.start == start))
                    .filter_map(|(info, _)| info["i"].as_u64())
                    .collect();
                let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("").to_string();
                if hits.is_empty() {
                    self.browser.inspect.reveal = format!("none of {} <{tag}> on the page comes from that line", j.infos.len());
                    self.toast(ToastKind::Info, format!("None of the {} <{tag}> elements on the page was made by this JSX in {name}", j.infos.len()));
                } else {
                    self.browser.inspect.reveal = format!("flashed {} <{tag}> of {}", hits.len(), j.infos.len());
                    let js = format!("window.__ide2insp && window.__ide2insp.flashIdx({}, {})", serde_json::to_string(&tag).unwrap_or_default(), serde_json::to_string(&hits).unwrap_or_default());
                    self.web.run_js(&js);
                    if !self.browser.visible {
                        self.set_browser_visible(true);
                    }
                }
            }
        }
        true
    }

    // ---------------------------------------------------------- Reveal in Page

    /// Reveal in Page: scroll to and flash the element(s) the tag at the
    /// caret made (an HTML page of Live Preview, or JSX of a React dev app).
    pub(crate) fn inspect_reveal(&mut self) {
        if !self.web.is_open() {
            self.toast(ToastKind::Info, "Open the page in the browser panel first (Live Preview or a dev server)");
            return;
        }
        let f = self.active_file();
        let path = f.path.clone();
        let text: Arc<str> = f.editor.buffer.text().into();
        let head = f.editor.buffer.selections.primary().head;
        let (line, col) = f.editor.buffer.offset_to_line_col(head);
        let byte = Lines::new(&text).byte(line as u32, col as u32);
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
        if ext == "html" || ext == "htm" {
            let page = self.browser.current_url.clone();
            if self.inspect_page_file(&page).as_deref() != Some(path.as_path()) {
                self.toast(ToastKind::Info, "The browser panel isn't showing this file — open it with Live Preview first");
                return;
            }
            let Some(doc) = HtmlDoc::parse(&text) else { return };
            let Some(n) = doc.node_at(byte) else {
                self.toast(ToastKind::Info, "Put the caret in an element's tag");
                return;
            };
            let steps: Vec<Value> = doc.path_of(n).iter().map(|s| json!([s.tag, s.idx, s.same])).collect();
            let tag = doc.nodes[n].tag.clone();
            self.browser.inspect.reveal = format!("html <{tag}> path {}", steps.len());
            self.web.run_js(&format!("window.__ide2insp && window.__ide2insp.flashPath({})", Value::Array(steps)));
            return;
        }
        if !matches!(ext.as_str(), "jsx" | "tsx" | "js" | "ts" | "mjs") {
            self.toast(ToastKind::Info, "Reveal in Page works in HTML files and in JSX");
            return;
        }
        let Some(doc) = JsxDoc::parse(&text, JsxDoc::is_tsx(&path)) else { return };
        let Some(el) = doc.exact_at(byte, "").or_else(|| doc.enclosing(byte, "")) else {
            self.toast(ToastKind::Info, "Put the caret in a JSX element");
            return;
        };
        if el.name.is_empty() || !el.name.starts_with(|c: char| c.is_ascii_lowercase()) {
            self.toast(ToastKind::Info, format!("<{}> is a component — put the caret in an HTML element it renders (div, li, …)", el.name));
            return;
        }
        // The page runs the text on disk / in its source map; the buffer is
        // what the caret is in — the same while nothing was edited.
        let tag = el.name.clone();
        let proxy = self.proxy.clone();
        let js = format!("JSON.stringify(window.__ide2insp ? window.__ide2insp.candidates({}) : [])", serde_json::to_string(&tag).unwrap_or_default());
        let start = el.start;
        let purpose = Purpose::Reveal { path, start, tag };
        self.web.eval_with(&js, move |json| {
            let _ = proxy.send_event(UserEvent::Inspect(Box::new(Msg::Eval { purpose: purpose.clone(), json })));
        });
    }

    /// The Element tab as text (Copy All).
    pub(crate) fn inspect_summary(&self) -> String {
        match self.browser.inspect.pick.as_ref() {
            Some(p) => chip_context(p, &p.info, &self.workspace_root, false),
            None => String::new(),
        }
    }

    // ---------------------------------------------------------- harness

    /// `STATE inspect…` lines.
    pub(crate) fn inspect_state_lines(&self) -> Vec<String> {
        let ins = &self.browser.inspect;
        let root = &self.workspace_root;
        let mut out = Vec::new();
        let p = ins.pick.as_ref();
        out.push(format!(
            "STATE inspect: on={} tab={:?} pick={} resolving={} source={} how={:?} note={:?} crumbs=[{}] rules={} utilities={:?} chips={} jobs={} reveal={:?}",
            ins.on,
            self.browser.tab,
            p.map(|p| format!("<{}>", p.label)).unwrap_or_else(|| "-".into()),
            p.is_some_and(|p| p.resolving),
            p.and_then(|p| p.source.as_ref()).map(|s| format!("{}:{}-{}", rel(root, &s.path), Lines::new(&s.text).pos(s.start).line + 1, Lines::new(&s.text).pos(s.end).line + 1)).unwrap_or_else(|| "-".into()),
            p.map(|p| p.how.as_str()).unwrap_or(""),
            p.map(|p| p.note.as_str()).unwrap_or(""),
            p.map(|p| p.crumbs.iter().map(|c| c.label.clone()).collect::<Vec<_>>().join(" › ")).unwrap_or_default(),
            p.map(|p| p.rules.len()).unwrap_or(0),
            p.map(|p| p.utilities.clone()).unwrap_or_default(),
            self.chat.elements.len(),
            ins.jobs.len(),
            ins.reveal,
        ));
        if let Some(p) = p {
            if let Some(s) = &p.source {
                out.push(format!("STATE inspect-source: {} col {} {:?}", s.short(root), s.col() + 1, s.snippet()));
            }
            for (i, c) in p.crumbs.iter().enumerate() {
                out.push(format!("STATE inspect-crumb: {i} {}{} → {}", c.label, if c.comp { " (component)" } else { "" }, c.loc.as_ref().map(|l| format!("{} {:?}", l.short(root), l.snippet())).unwrap_or_else(|| "-".into())));
            }
            for (i, r) in p.rules.iter().enumerate() {
                out.push(format!(
                    "STATE inspect-rule: {i} {}{}{} [{}] → {}",
                    r.selector,
                    if r.util { " (utility)" } else { "" },
                    if r.base { " (base)" } else { "" },
                    r.sheet,
                    r.loc.as_ref().map(|l| l.short(root)).unwrap_or_else(|| if p.styles_pending { "…".into() } else { "-".into() })
                ));
            }
            if let Some(c) = &p.class_attr {
                out.push(format!("STATE inspect-class: {} {:?}", c.short(root), c.snippet()));
            }
        }
        for c in &self.chat.elements {
            out.push(format!("STATE inspect-chip: {:?} png={}x{} ({} bytes b64) context={} chars", c.label, c.size.0, c.size.1, c.png.as_ref().map(|p| p.len()).unwrap_or(0), c.context.len()));
        }
        // The editor's selection (where a jump landed).
        let f = self.active_file();
        let sel = f.editor.buffer.selections.primary();
        let (a, b) = (sel.anchor.min(sel.head), sel.anchor.max(sel.head));
        let (la, ca) = f.editor.buffer.offset_to_line_col(a);
        let (lb, cb) = f.editor.buffer.offset_to_line_col(b);
        let text: String = f.editor.buffer.text().chars().skip(a).take((b - a).min(120)).collect();
        out.push(format!("STATE inspect-editor: {} {}:{}-{}:{} {:?}", rel(root, &f.path), la + 1, ca + 1, lb + 1, cb + 1, text));
        out
    }

    /// Test hooks (`cmd inspect:…`): `on` / `off` / `toggle`; `pick:SEL`,
    /// `alt:SEL` (⌥-click), `at:X:Y` (page CSS px); `hover:SEL`; `click:SEL`
    /// (a real click event dispatched at the element — what the page's own
    /// handlers would see); `esc` (Escape pressed in the page); `crumb:N`,
    /// `rule:N`, `class`, `source`, `ask` (the Element tab's buttons);
    /// `overlay` (the page script's state); `send` (prints what would be
    /// sent to Claude for the attached chips); `reveal` (Reveal in Page).
    pub(crate) fn inspect_test_hook(&mut self, rest: &str) {
        let (verb, arg) = rest.split_once(':').unwrap_or((rest, ""));
        let q = |s: &str| serde_json::to_string(s).unwrap_or_default();
        let report = |label: &'static str| move |v: String| eprintln!("STATE inspect-{label}: {v}");
        match verb {
            "on" => self.inspect_set(true),
            "off" => self.inspect_set(false),
            "toggle" => self.inspect_toggle(),
            "pick" | "alt" => {
                let js = format!("window.__ide2insp ? window.__ide2insp.pickSel({}, {}) : 'no inspector'", q(arg), verb == "alt");
                self.web.eval_with(&js, report("js"));
            }
            "at" => {
                let (x, y) = arg.split_once(':').unwrap_or((arg, "0"));
                let js = format!("window.__ide2insp ? window.__ide2insp.pickAt({}, {}, false) : 'no inspector'", x.parse::<f64>().unwrap_or(0.0), y.parse::<f64>().unwrap_or(0.0));
                self.web.eval_with(&js, report("js"));
            }
            "hover" => {
                let js = format!("window.__ide2insp ? window.__ide2insp.hover(window.__ide2insp.query({}, 0)) : 'no inspector'", q(arg));
                self.web.eval_with(&js, report("js"));
            }
            "click" => {
                // As the pointer would: mousedown, mouseup, click at its centre.
                // `click:js:EXPR` clicks the element EXPR evaluates to (inside a shadow root…).
                let find = match arg.strip_prefix("js:") {
                    Some(expr) => format!("(() => {{ try {{ return {expr}; }} catch (_) {{ return null; }} }})()"),
                    None => format!("document.querySelector({})", q(arg)),
                };
                let js = format!(
                    "(() => {{ const el = {find}; if (!el) return 'no element'; const r = el.getBoundingClientRect(); const o = {{bubbles: true, cancelable: true, composed: true, clientX: r.left + r.width / 2, clientY: r.top + r.height / 2, view: window}}; const t = el; for (const k of ['pointerdown', 'mousedown', 'pointerup', 'mouseup']) t.dispatchEvent(new (k.startsWith('pointer') ? PointerEvent : MouseEvent)(k, o)); const ok = t.dispatchEvent(new MouseEvent('click', o)); return 'clicked ' + t.tagName.toLowerCase() + (ok ? '' : ' (default prevented)'); }})()"
                );
                self.web.eval_with(&js, report("js"));
            }
            "esc" => {
                self.web.eval_with("(() => { const ok = document.dispatchEvent(new KeyboardEvent('keydown', {key: 'Escape', bubbles: true, cancelable: true})); return 'escape ' + (ok ? 'passed' : 'taken'); })()", report("js"));
            }
            "overlay" => {
                self.web.eval_with("JSON.stringify(window.__ide2insp ? window.__ide2insp.state() : null)", report("overlay"));
            }
            "crumb" => self.inspect_click(Hit::Crumb(arg.parse().unwrap_or(0))),
            "rule" => self.inspect_click(Hit::Rule(arg.parse().unwrap_or(0))),
            "class" => self.inspect_click(Hit::ClassName),
            "source" => self.inspect_click(Hit::Source),
            "ask" => self.inspect_click(Hit::Ask),
            "reveal" => self.inspect_reveal(),
            "nativesel" => {
                // `nativesel:move|click|altclick:SEL`: the same at an element's centre.
                let (kind, sel) = arg.split_once(':').unwrap_or((arg, ""));
                let (kind, alt) = match kind.strip_prefix("alt") {
                    Some(k) => (k.to_string(), true),
                    None => (kind.to_string(), false),
                };
                let js = format!("JSON.stringify((() => {{ const el = document.querySelector({}); if (!el) return null; el.scrollIntoView({{block: 'center'}}); const r = el.getBoundingClientRect(); return [r.left + r.width / 2, r.top + r.height / 2]; }})())", q(sel));
                let proxy = self.proxy.clone();
                self.web.eval_with(&js, move |json| {
                    let _ = proxy.send_event(UserEvent::Inspect(Box::new(Msg::Eval { purpose: Purpose::Native { kind: kind.clone(), alt }, json })));
                });
            }
            "native" => {
                // `native:move:X:Y`, `native:click:X:Y[:alt]`: AppKit mouse
                // events handed to the page view (the real pointer stays put).
                let parts: Vec<&str> = arg.split(':').collect();
                let (x, y) = (parts.get(1).and_then(|v| v.parse::<f64>().ok()).unwrap_or(0.0), parts.get(2).and_then(|v| v.parse::<f64>().ok()).unwrap_or(0.0));
                let alt = parts.get(3) == Some(&"alt");
                let r = match parts.first().copied() {
                    Some("click") => self.web.native_mouse("move", x, y, alt).and_then(|_| self.web.native_mouse("down", x, y, alt)).and_then(|_| self.web.native_mouse("up", x, y, alt)),
                    Some(k) => self.web.native_mouse(k, x, y, alt),
                    None => Err("native:KIND:X:Y".into()),
                };
                eprintln!("STATE inspect-native: {arg} → {r:?}");
            }
            "chippng" => {
                // `chippng:PATH`: the newest chip's screenshot, as sent.
                use base64::Engine;
                let png = self.chat.elements.last().and_then(|c| c.png.as_ref()).and_then(|b| base64::engine::general_purpose::STANDARD.decode(b).ok());
                match png {
                    Some(bytes) => {
                        let ok = std::fs::write(arg, bytes).is_ok();
                        eprintln!("STATE inspect-chippng: {arg} written={ok}");
                    }
                    None => eprintln!("STATE inspect-chippng: no chip with a screenshot"),
                }
            }
            "send" => {
                let (text, images) = elements_prompt(&self.chat.elements);
                eprintln!("STATE inspect-send: {} image(s); text:\n{text}\nSTATE inspect-send: end", images.len());
            }
            _ => eprintln!("SCRIPT ! unknown inspect hook {rest:?}"),
        }
        self.request_redraw();
    }
}

/// The text and images the attached element chips add to a message.
pub fn elements_prompt(chips: &[ElementChip]) -> (String, Vec<Value>) {
    let mut text = String::new();
    let mut images = Vec::new();
    for c in chips {
        text.push_str("\n\n");
        text.push_str(&c.context);
        if let Some(png) = &c.png {
            images.push(json!({"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": png}}));
        }
    }
    (text, images)
}

/// What Claude is told about a picked element.
fn chip_context(p: &Pick, info: &Value, root: &Path, shot: bool) -> String {
    let mut t = format!("[Element picked in the browser panel — {}]\n", s(&info["url"]));
    let txt = s(&info["text"]);
    t.push_str(&format!("Element: <{}>{}\n", p.label, if txt.is_empty() { String::new() } else { format!(" — text “{txt}”") }));
    match &p.source {
        Some(src) => {
            let lines = Lines::new(&src.text);
            let pos = lines.pos(src.start);
            t.push_str(&format!("Written at: {}:{}:{} — `{}` (found as: {})\n", rel(root, &src.path), pos.line + 1, pos.col + 1, src.snippet(), p.how));
            if !p.note.is_empty() {
                t.push_str(&format!("(Note: {})\n", p.note));
            }
        }
        None => t.push_str(&format!("Written at: unknown ({})\n", if p.note.is_empty() { "not found" } else { &p.note })),
    }
    if !p.crumbs.is_empty() {
        let chain: Vec<&str> = p.crumbs.iter().map(|c| c.label.as_str()).collect();
        t.push_str(&format!("{} (outermost first): {}\n", if p.react { "Component chain" } else { "Element chain" }, chain.join(" › ")));
        if p.react {
            let defs: Vec<String> = p.crumbs.iter().filter(|c| c.comp).filter_map(|c| c.loc.as_ref().map(|l| format!("{} at {}", c.label, l.short(root)))).collect();
            if !defs.is_empty() {
                t.push_str(&format!("Component definitions: {}\n", defs.join(", ")));
            }
        }
    }
    let r = &info["rect"];
    t.push_str(&format!(
        "Box: {}×{} CSS px at ({}, {}) in a {}×{} viewport (page scrolled to {}, {})\n",
        r[2], r[3], r[0], r[1], info["vw"], info["vh"], info["sx"], info["sy"]
    ));
    let styles: Vec<String> = info["styles"].as_array().into_iter().flatten().filter_map(|p| Some(format!("{}: {}", p.get(0)?.as_str()?, p.get(1)?.as_str()?))).collect();
    if !styles.is_empty() {
        t.push_str(&format!("Computed style: {}\n", styles.join("; ")));
    }
    let inline = s(&info["style"]);
    if !inline.is_empty() {
        t.push_str(&format!("Inline style attribute: {inline}\n"));
    }
    let author: Vec<String> = p
        .rules
        .iter()
        .filter(|r| !r.util && !r.base)
        .take(12)
        .map(|r| format!("`{}` ({}) {{ {} }}", r.selector, r.loc.as_ref().map(|l| l.short(root)).unwrap_or_else(|| r.sheet.clone()), r.decl.chars().take(200).collect::<String>()))
        .collect();
    if !author.is_empty() {
        t.push_str(&format!("CSS rules that apply (most specific/latest first):\n- {}\n", author.join("\n- ")));
    }
    if !p.utilities.is_empty() {
        t.push_str(&format!("Utility classes (Tailwind): {}{}\n", p.utilities.join(" "), p.class_attr.as_ref().map(|c| format!(" — written in the className at {}", c.short(root))).unwrap_or_default()));
    }
    let html = s(&info["outer"]);
    if !html.is_empty() {
        t.push_str(&format!("Outer HTML (trimmed):\n```html\n{}\n```\n", html.chars().take(2400).collect::<String>()));
    }
    if shot {
        t.push_str("A screenshot of the page cropped to this element is attached.\n");
    }
    t
}

/// The reply to `browser_source_of`.
fn tool_answer(info: &Value, l: &Located, styles: &[Option<SrcLoc>], root: &Path) -> String {
    let mut t = format!("<{}>", s(&info["label"]));
    let txt = s(&info["text"]);
    if !txt.is_empty() {
        t.push_str(&format!(" “{}”", txt.chars().take(80).collect::<String>()));
    }
    if let Some(n) = info["matches"].as_u64().filter(|n| *n > 1) {
        t.push_str(&format!(" (one of {n} matches)"));
    }
    t.push('\n');
    match &l.source {
        Some(src) => {
            let pos = Lines::new(&src.text).pos(src.start);
            t.push_str(&format!("Written at: {}:{}:{} — `{}` (found as: {})\n", rel(root, &src.path), pos.line + 1, pos.col + 1, src.snippet(), l.how));
            if !l.note.is_empty() {
                t.push_str(&format!("Note: {}\n", l.note));
            }
        }
        None => t.push_str(&format!("Written at: not found — {}\n", if l.note.is_empty() { "no source map or workspace file for it" } else { &l.note })),
    }
    if !l.crumbs.is_empty() {
        let react = info["react"].is_object();
        t.push_str(&format!("{}: {}\n", if react { "Component chain" } else { "Element chain" }, l.crumbs.iter().map(|c| c.label.as_str()).collect::<Vec<_>>().join(" › ")));
        for c in l.crumbs.iter().filter(|c| c.comp) {
            if let Some(loc) = &c.loc {
                t.push_str(&format!("  {} — defined at {}\n", c.label, loc.short(root)));
            }
        }
    }
    let r = &info["rect"];
    t.push_str(&format!("Box: {}×{} at ({}, {}) in a {}×{} viewport\n", r[2], r[3], r[0], r[1], info["vw"], info["vh"]));
    let rules: Vec<String> = info["rules"]
        .as_array()
        .map(|a| a.as_slice())
        .unwrap_or(&[])
        .iter()
        .enumerate()
        .rev()
        .filter(|(_, r)| !is_base_selector(r["sel"].as_str().unwrap_or("")) && r["layer"].as_str() != Some("utilities"))
        .take(10)
        .map(|(i, r)| format!("{} ({})", s(&r["sel"]), styles.get(i).cloned().flatten().map(|l| l.short(root)).unwrap_or_else(|| "generated / not in the workspace".into())))
        .collect();
    if !rules.is_empty() {
        t.push_str(&format!("CSS rules: {}\n", rules.join("; ")));
    }
    t
}

/// CSS.escape for the characters utility classes use (`hover:bg-x`, `w-1/2`, `p-[3px]`).
fn css_escape(c: &str) -> String {
    let mut out = String::new();
    for (i, ch) in c.chars().enumerate() {
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' || !ch.is_ascii() {
            if i == 0 && ch.is_ascii_digit() {
                out.push_str(&format!("\\3{ch} "));
            } else {
                out.push(ch);
            }
        } else {
            out.push('\\');
            out.push(ch);
        }
    }
    out
}

/// The snapshot cropped to the element (`info`'s box), as PNG, with its size.
fn crop_png(bytes: &[u8], info: &Value) -> Option<(Vec<u8>, u32, u32)> {
    let (w, h, rgba) = crate::decode_png(bytes)?;
    let vw = info["vw"].as_f64().filter(|v| *v > 0.0)?;
    let k = w as f64 / vw;
    let r = info["rect"].as_array()?;
    let f = |i: usize| r.get(i).and_then(|v| v.as_f64()).unwrap_or(0.0);
    const PAD: f64 = 8.0;
    let x0 = ((f(0) - PAD) * k).floor().clamp(0.0, w as f64) as u32;
    let y0 = ((f(1) - PAD) * k).floor().clamp(0.0, h as f64) as u32;
    let x1 = ((f(0) + f(2) + PAD) * k).ceil().clamp(0.0, w as f64) as u32;
    let y1 = ((f(1) + f(3) + PAD) * k).ceil().clamp(0.0, h as f64) as u32;
    if x1 <= x0 + 4 || y1 <= y0 + 4 {
        return None;
    }
    let (cw, ch) = (x1 - x0, y1 - y0);
    let mut out = Vec::with_capacity((cw * ch * 4) as usize);
    for y in y0..y1 {
        let row = (y * w + x0) as usize * 4;
        out.extend_from_slice(&rgba[row..row + cw as usize * 4]);
    }
    let (mut cw, mut ch, mut out) = (cw, ch, out);
    let shrink = (cw.max(ch) as f32 / 1200.0).ceil().max(1.0) as u32;
    if shrink > 1 {
        (cw, ch, out) = crate::box_shrink(&out, cw, ch, shrink);
    }
    let mut png_bytes = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut png_bytes, cw, ch);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut wr = enc.write_header().ok()?;
        wr.write_image_data(&out).ok()?;
    }
    Some((png_bytes, cw, ch))
}

// ---------------------------------------------------------- CSS (worker)

/// A stylesheet's text and how positions in it map to the workspace.
enum SheetText {
    /// A workspace file (positions are its own).
    File(PathBuf, Arc<str>),
    /// Built CSS with a source map (served, or a file of the workspace —
    /// a Sass / PostCSS output): its text, the map, and where the map is
    /// (an URL, or a file's directory as `file://…`).
    Mapped(Arc<str>, crate::source_map::SourceMap, String),
    /// Served text without a map (Bun names each file's section).
    Served(Arc<str>, String),
    /// Part of an HTML file (`<style>` element): the file, and the range.
    Inline(PathBuf, Arc<str>, usize, usize),
    Missing,
}

fn fetch(url: &str) -> Option<String> {
    static CLIENT: std::sync::OnceLock<Option<reqwest::blocking::Client>> = std::sync::OnceLock::new();
    let c = CLIENT.get_or_init(|| reqwest::blocking::Client::builder().timeout(std::time::Duration::from_secs(8)).build().ok()).as_ref()?;
    let r = c.get(url).send().ok()?;
    r.status().is_success().then(|| r.text().ok()).flatten()
}

/// A workspace CSS file: through its source map when it is built output.
fn file_sheet(p: PathBuf, t: String) -> SheetText {
    if let Some(map_ref) = crate::source_map::find_map_url(&t) {
        let json = if map_ref.starts_with("data:") {
            crate::source_map::decode_data_url(&map_ref)
        } else {
            p.parent().and_then(|d| std::fs::read_to_string(d.join(crate::source_map::percent_decode(&map_ref))).ok())
        };
        if let Some(map) = json.and_then(|j| crate::source_map::SourceMap::parse(&j).ok()) {
            let base = format!("file://{}/", p.parent().map(|d| d.display().to_string()).unwrap_or_default());
            return SheetText::Mapped(t.into(), map, base);
        }
    }
    SheetText::File(p, t.into())
}

fn load_sheet(sh: &Value, roots: &[PathBuf], page_file: Option<&Path>) -> SheetText {
    let dev = s(&sh["dev"]);
    if !dev.is_empty() {
        let p = PathBuf::from(&dev);
        if let Ok(t) = std::fs::read_to_string(&p) {
            return SheetText::File(p, t.into());
        }
    }
    let href = s(&sh["href"]);
    if !href.is_empty() {
        if let Some(p) = crate::source_map::url_to_path(&href, roots) {
            if let Ok(t) = std::fs::read_to_string(&p) {
                return file_sheet(p, t);
            }
        }
        let Some(text) = fetch(&href) else { return SheetText::Missing };
        if let Some(map_ref) = crate::source_map::find_map_url(&text) {
            let json = if map_ref.starts_with("data:") { crate::source_map::decode_data_url(&map_ref) } else { crate::source_map::join_url(&href, &map_ref).and_then(|u| fetch(&u)) };
            if let Some(map) = json.and_then(|j| crate::source_map::SourceMap::parse(&j).ok()) {
                return SheetText::Mapped(text.into(), map, href);
            }
        }
        return SheetText::Served(text.into(), href);
    }
    let k = sh["style"].as_i64().unwrap_or(-1);
    if let (true, Some(file)) = (k >= 0, page_file) {
        if let Ok(t) = std::fs::read_to_string(file) {
            let t: Arc<str> = t.into();
            if let Some(doc) = HtmlDoc::parse(&t) {
                if let Some(n) = doc.nodes.iter().filter(|n| n.tag == "style" && !n.implied).nth(k as usize) {
                    let body_end = t[n.tag_end..n.end].rfind("</").map(|e| n.tag_end + e).unwrap_or(n.end);
                    return SheetText::Inline(file.to_path_buf(), t.clone(), n.tag_end, body_end);
                }
            }
        }
    }
    SheetText::Missing
}

/// The location of each rule of `info` (in its order), where one is found.
fn resolve_rules(info: &Value, roots: &[PathBuf], page_file: Option<&Path>) -> Vec<Option<SrcLoc>> {
    let sheets: Vec<Value> = info["sheets"].as_array().cloned().unwrap_or_default();
    let rules: Vec<Value> = info["rules"].as_array().cloned().unwrap_or_default();
    let mut loaded: Vec<Option<SheetText>> = (0..sheets.len()).map(|_| None).collect();
    let mut originals: std::collections::HashMap<PathBuf, Option<Arc<str>>> = std::collections::HashMap::new();
    let mut read = |p: &Path| -> Option<Arc<str>> { originals.entry(p.to_path_buf()).or_insert_with(|| std::fs::read_to_string(p).ok().map(Into::into)).clone() };
    rules
        .iter()
        .map(|r| {
            if r["layer"].as_str() == Some("utilities") {
                return None;
            }
            let si = r["s"].as_u64()? as usize;
            let chain: Vec<String> = r["chain"].as_array()?.iter().filter_map(|c| c.as_str().map(str::to_string)).collect();
            let nth = r["n"].as_u64().unwrap_or(0) as usize;
            if loaded.get(si)?.is_none() {
                loaded[si] = Some(load_sheet(sheets.get(si)?, roots, page_file));
            }
            match loaded[si].as_ref()? {
                SheetText::File(p, t) => m::find_rule(t, &chain, nth).map(|(a, b)| SrcLoc { path: p.clone(), text: t.clone(), start: a, end: b }),
                SheetText::Inline(p, t, a0, b0) => {
                    let (a, b) = m::find_rule(&t[*a0..*b0], &chain, nth)?;
                    Some(SrcLoc { path: p.clone(), text: t.clone(), start: a0 + a, end: a0 + b })
                }
                SheetText::Mapped(t, map, base) => {
                    let (a, _) = m::find_rule(t, &chain, nth)?;
                    let pos = Lines::new(t).pos(a);
                    let (src, line, _) = map.lookup(pos.line, pos.col)?;
                    let source = map.sources.get(src as usize)?;
                    // A map next to a workspace file names its sources relative to itself.
                    let beside = base.strip_prefix("file://").map(|d| crate::source_map::normalize_path(&Path::new(d).join(source))).filter(|p| p.is_file());
                    let path = beside.or_else(|| crate::source_map::source_to_path(source, base, roots))?;
                    if path.components().any(|c| c.as_os_str() == "node_modules") {
                        return None;
                    }
                    let orig = read(&path)?;
                    // The mapped line; the rule's selector when it is right there
                    // (Sass nesting writes it differently: then the line itself).
                    let lines = Lines::new(&orig);
                    let near = m::find_rules(&orig, &chain).into_iter().filter(|(x, _)| (lines.pos(*x).line as i64 - line as i64).abs() <= 3).min_by_key(|(x, _)| (lines.pos(*x).line as i64 - line as i64).abs());
                    let (x, y) = near.unwrap_or_else(|| {
                        let st = lines.byte(line, 0);
                        let text_start = st + orig[st..].len() - orig[st..].trim_start_matches([' ', '\t']).len();
                        let end = orig[st..].find('\n').map(|e| st + e).unwrap_or(orig.len());
                        (text_start.min(end), end)
                    });
                    Some(SrcLoc { path, text: orig, start: x, end: y })
                }
                SheetText::Served(t, href) => {
                    let (a, _) = m::find_rule(t, &chain, nth)?;
                    let section = m::css_section_source(t, a)?;
                    let path = crate::source_map::source_to_path(&section, href, roots)?;
                    let orig = read(&path)?;
                    // Which of the section's rules with this selector it is.
                    let sec_start = t[..a].rfind(&format!("/* {section} */")).unwrap_or(0);
                    let k = m::find_rules(t, &chain).into_iter().filter(|(x, _)| *x >= sec_start && *x < a).count();
                    let (x, y) = m::find_rule(&orig, &chain, k)?;
                    Some(SrcLoc { path, text: orig, start: x, end: y })
                }
                SheetText::Missing => None,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utility_class_escapes_match_tailwind_selectors() {
        assert_eq!(css_escape("flex"), "flex");
        assert_eq!(css_escape("hover:bg-blue-500"), "hover\\:bg-blue-500");
        assert_eq!(css_escape("bg-[#1a1a1a]"), "bg-\\[\\#1a1a1a\\]");
        assert_eq!(css_escape("w-1/2"), "w-1\\/2");
        assert_eq!(css_escape("border-white/10"), "border-white\\/10");
    }

    #[test]
    fn base_selectors_are_told_apart() {
        assert!(is_base_selector("*, ::after, ::before"));
        assert!(is_base_selector(":root, :host"));
        assert!(!is_base_selector(".todo"));
        assert!(!is_base_selector("li, .x"));
    }

    #[test]
    fn snapshots_are_cropped_to_the_element() {
        // A 200×100 snapshot of a 100×50 CSS px viewport (2 px per CSS px).
        let (w, h) = (200u32, 100u32);
        let mut rgba = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let i = ((y * w + x) * 4) as usize;
                rgba[i] = x as u8;
                rgba[i + 1] = y as u8;
                rgba[i + 3] = 255;
            }
        }
        let mut png_bytes = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut png_bytes, w, h);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            enc.write_header().unwrap().write_image_data(&rgba).unwrap();
        }
        let info = json!({"vw": 100, "vh": 50, "rect": [20, 10, 30, 10]});
        let (out, cw, ch) = crop_png(&png_bytes, &info).unwrap();
        // (20 - 8, 10 - 8) .. (50 + 8, 20 + 8) CSS px, doubled.
        assert_eq!((cw, ch), (92, 52));
        let (_, _, px) = crate::decode_png(&out).unwrap();
        assert_eq!((px[0], px[1]), (24, 4));
        // An element off the page has nothing to show.
        assert!(crop_png(&png_bytes, &json!({"vw": 100, "vh": 50, "rect": [300, 10, 30, 10]})).is_none());
    }

    #[test]
    fn inspect_icon_is_the_codicon() {
        assert_eq!(crate::icons::codicon("inspect"), Some('\u{ebd1}'));
    }
}
