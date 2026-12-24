//! Live Values: what the page in the browser panel does, shown in the code
//! that did it. Editor and browser are one process, so a `console.log`, an
//! uncaught error, a `fetch` or a React component's renders appear at the
//! end of the source line responsible — as line notes (`line_notes.rs`).
//!
//! * `LIVE_JS` is injected into every page at document start. It wraps
//!   `console.*`, `fetch`, `XMLHttpRequest`, listens for uncaught errors and
//!   rejections, and installs a `__REACT_DEVTOOLS_GLOBAL_HOOK__` that counts
//!   renders per component on each commit. Each event carries the stack
//!   frames of its call site (`url:line:col`). Events are coalesced per call
//!   site and posted over ipc at most every 60 ms (`{k:"lv", ev, rc}`).
//! * A frame's script URL is resolved on a worker thread (`resolve`): the
//!   script is fetched; with a `sourceMappingURL` (inline `data:` or a
//!   `.map` file) the map is decoded and each original source mapped to a
//!   workspace file (`source_map::source_to_path`); without one, the URL is
//!   taken as a file under the served root (Live Preview, any static
//!   server). Cached per URL for the page; dropped on reload/navigation.
//! * The first frame that lands in a workspace file (not `node_modules`)
//!   wins. Each file keeps the text the page actually runs (the map's
//!   `sourcesContent`, or the fetched script) as the notes' origin, so
//!   `LineNotes` can keep notes on their lines as the buffer is edited, and
//!   hide the ones whose line changed.
//! * React components are placed at their definition: the JSX elements a
//!   component returns carry a `_debugStack` (React 19.1+ dev builds) whose
//!   first workspace frame is inside the component's body; the nearest
//!   declaration of that name above it is the definition. Without one, the
//!   name is looked up (`function Name`, `const Name =`, `class Name`) in
//!   every workspace file the page's scripts were built from.
//!
//! Commands: Toggle Live Values (setting `live_values`), Clear Live Values;
//! the browser panel's strip shows a chip with the count (click toggles).
//! A note's hover popup shows the full value and recent history; clicking
//! it selects the entry in the Console / Network tab.
//!
//! For other features: `ScriptMap::locate` maps a page location to a file
//! (`App::live_values_locate` answers from the cache and starts resolving
//! an unknown URL; `live_values_resolved` runs when one is ready).

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::line_notes::{LineNote, NoteKind, NoteSource, Origin};

#[path = "live_text_match.rs"]
mod text_match;
use crate::source_map::{self, SourceMap};
use crate::{App, BrowserTab, LogFilter, NetFilter, ToastKind, UserEvent};

/// Injected into every page (after the console/network capture script).
pub const LIVE_JS: &str = r#"
(() => {
  if (window.__ide2lv) return;
  const S = window.__ide2lv = { on: true, quiet: 0 };
  // What the browser panel's console input line runs is the user's, not
  // the page's: it isn't reported (the capture script defines it first).
  const ev0 = window.__ide2eval;
  if (typeof ev0 === 'function') window.__ide2eval = function () { S.quiet++; try { return ev0.apply(this, arguments); } finally { S.quiet--; } };
  const live = () => S.on && !S.quiet;
  const post = (o) => { try { window.ipc.postMessage(JSON.stringify(o)); } catch (_) {} };
  const T0 = Date.now();
  // Stack frames as [url, line, column] (WebKit: `fn@url:l:c`, V8: `at fn (url:l:c)`).
  const FR = /((?:blob:)?(?:https?|file):\/\/[^\s()]*?):(\d+):(\d+)\)?\s*$/;
  const frames = (stack) => {
    const out = [];
    if (typeof stack !== 'string') return out;
    for (const l of stack.split('\n')) {
      const m = l.match(FR);
      if (m) { out.push([m[1], +m[2], +m[3]]); if (out.length >= 10) break; }
    }
    return out;
  };
  const here = () => frames(new Error().stack);
  // A call site's key: the whole stack, since the top frames can be a
  // wrapper every call goes through (Bun's dev server wraps console.*).
  const site = (fr) => fr.map((f) => f.join(':')).join(' ');
  // Values as text: one line for the note, indented for the popup.
  const ID = /^[A-Za-z_$][\w$]*$/;
  const tag = (x) => { try { return Object.prototype.toString.call(x).slice(8, -1); } catch (_) { return 'Object'; } };
  const fmt = (x, d, o, seen, ind) => {
    const t = typeof x;
    if (t === 'string') return d === 0 ? x : JSON.stringify(x.length > o.str ? x.slice(0, o.str) + '…' : x);
    if (t === 'number') return Object.is(x, -0) ? '-0' : String(x);
    if (t === 'boolean' || t === 'undefined') return String(x);
    if (t === 'bigint') return x + 'n';
    if (t === 'symbol') return String(x);
    if (t === 'function') return 'ƒ ' + (x.name || 'anonymous') + '()';
    if (x === null) return 'null';
    try {
      if (x instanceof Error) return (x.name || 'Error') + ': ' + x.message + (o.nl && x.stack ? '\n' + x.stack : '');
      if (typeof Element !== 'undefined' && x instanceof Element) return '<' + x.tagName.toLowerCase() + (x.id ? '#' + x.id : '') + (typeof x.className === 'string' && x.className.trim() ? '.' + x.className.trim().split(/\s+/).slice(0, 3).join('.') : '') + '>';
      if (x instanceof Date) return isNaN(x) ? 'Invalid Date' : x.toISOString();
      if (x instanceof RegExp) return String(x);
      if (x instanceof Promise) return 'Promise';
    } catch (_) {}
    if (seen.includes(x)) return '[Circular]';
    const arr = Array.isArray(x) || ArrayBuffer.isView(x);
    if (d >= o.depth) return arr ? '[…]' : '{…}';
    seen.push(x);
    try {
      let parts = [], pre = '', open = '{', close = '}', more = 0;
      if (arr) {
        open = '['; close = ']';
        const n = x.length;
        pre = Array.isArray(x) ? (n > o.items ? '(' + n + ') ' : '') : tag(x) + '(' + n + ') ';
        for (let i = 0; i < Math.min(n, o.items); i++) parts.push(fmt(x[i], d + 1, o, seen, ind + '  '));
        more = n - Math.min(n, o.items);
      } else if (x instanceof Map || x instanceof Set) {
        pre = (x instanceof Map ? 'Map(' : 'Set(') + x.size + ') ';
        let i = 0;
        for (const e of x) {
          if (i++ >= o.items) { more = x.size - o.items; break; }
          parts.push(x instanceof Map ? fmt(e[0], d + 1, o, seen, ind) + ' => ' + fmt(e[1], d + 1, o, seen, ind + '  ') : fmt(e, d + 1, o, seen, ind + '  '));
        }
      } else {
        const c = x.constructor && x.constructor.name;
        if (c && c !== 'Object') pre = c + ' ';
        const keys = Object.keys(x);
        for (const k of keys.slice(0, o.items)) {
          let v; try { v = x[k]; } catch (_) { v = '[error]'; }
          parts.push((ID.test(k) ? k : JSON.stringify(k)) + ': ' + fmt(v, d + 1, o, seen, ind + '  '));
        }
        more = keys.length - Math.min(keys.length, o.items);
      }
      if (more > 0) parts.push('… ' + more + ' more');
      if (!parts.length) return pre + open + close;
      const one = pre + open + parts.join(', ') + close;
      if (!o.nl || (one.length + ind.length <= 72 && !one.includes('\n'))) return one;
      return pre + open + '\n' + parts.map((p) => ind + '  ' + p).join(',\n') + '\n' + ind + close;
    } catch (_) { return String(x); } finally { seen.pop(); }
  };
  const ONE = { depth: 2, items: 6, str: 60, nl: false };
  const FULL = { depth: 5, items: 50, str: 2000, nl: true };
  const cap = (s, n) => s.length > n ? s.slice(0, n) + '…' : s;
  const line1 = (a) => cap(a.map((x) => fmt(x, 0, ONE, [], '')).join(' ').replace(/\s*\n\s*/g, ' '), 300);
  const full = (a) => cap(a.map((x) => fmt(x, 0, FULL, [], '')).join(' '), 4000);
  // Events coalesced per call site until the next flush.
  const q = new Map();
  let timer = 0;
  const add = (key, e) => {
    const h = [e.at, e.v, e.lvl];
    const old = q.get(key);
    if (old) {
      old.n++; old.v = e.v; old.full = e.full; old.lvl = e.lvl; old.u = e.u;
      old.h.push(h); if (old.h.length > 8) old.h.shift();
    } else { e.n = 1; e.h = [h]; q.set(key, e); }
    soon();
  };
  const soon = () => { if (!timer) timer = setTimeout(flush, 60); };
  const flush = () => {
    timer = 0;
    if (!q.size && !dirty.size) return;
    const msg = { k: 'lv', ev: [...q.values()] };
    q.clear();
    if (dirty.size) msg.rc = rc();
    post(msg);
  };
  addEventListener('pagehide', flush);
  // A module run from a blob: URL (Bun's hot updates): the editor can't
  // fetch it, so say where its source map is.
  S.blob = (u) => fetch(u).then((r) => r.text()).then((t) => {
    const i = t.lastIndexOf('sourceMappingURL=');
    let m = i < 0 ? null : t.slice(i + 17).split(/\s/)[0];
    if (m && !m.startsWith('data:')) { try { m = new URL(m, location.href).href; } catch (_) { m = null; } }
    post({ k: 'lv', blob: u, map: m });
  }, () => post({ k: 'lv', blob: u, map: null }));
  for (const lvl of ['log', 'info', 'warn', 'error', 'debug']) {
    const orig = console[lvl];
    if (typeof orig !== 'function') continue;
    console[lvl] = function (...a) {
      if (live()) {
        try {
          const fr = here();
          // `ac` / `a0` / `ev`: for placing a call whose caller the
          // browser's stack dropped (a tail call) by its text instead.
          const e = { t: 'log', lvl, fr, v: line1(a), full: full(a), at: Date.now() - T0, ac: a.length };
          if (typeof a[0] === 'string') e.a0 = a[0].length > 300 ? a[0].slice(0, 300) : a[0];
          const we = window.event;
          if (we && typeof Node !== 'undefined' && we.target instanceof Node) e.ev = 1;
          add('l' + (fr.length ? site(fr) : '~' + lvl + '|' + a.length + '|' + (e.a0 || '')), e);
        } catch (_) {}
      }
      return orig.apply(this, a);
    };
  }
  addEventListener('error', (e) => {
    if (!live() || (e.target && e.target !== window)) return;
    try {
      const err = e.error, fr = [];
      if (e.filename && e.lineno) fr.push([e.filename, e.lineno, e.colno || 1]);
      for (const f of frames(err && err.stack)) fr.push(f);
      if (!fr.length) return;
      const v = 'Uncaught ' + (err instanceof Error ? (err.name || 'Error') + ': ' + err.message : String(e.message || err));
      add('e' + site(fr), { t: 'log', lvl: 'error', err: 1, fr, v: cap(v, 300), full: cap(v + (err && err.stack ? '\n' + err.stack : ''), 4000), at: Date.now() - T0 });
    } catch (_) {}
  }, true);
  addEventListener('unhandledrejection', (e) => {
    if (!live()) return;
    try {
      const r = e.reason, fr = frames(r && r.stack);
      if (!fr.length) return;
      const v = 'Unhandled rejection: ' + (r instanceof Error ? (r.name || 'Error') + ': ' + r.message : fmt(r, 1, ONE, [], ''));
      add('e' + site(fr), { t: 'log', lvl: 'error', err: 1, fr, v: cap(v, 300), full: cap(v + (r && r.stack ? '\n' + r.stack : ''), 4000), at: Date.now() - T0 });
    } catch (_) {}
  });
  // Requests: the line that made them, and how they went.
  const kb = (n) => n < 1024 ? n + ' B' : n < 1048576 ? (n / 1024).toFixed(1) + ' kB' : (n / 1048576).toFixed(1) + ' MB';
  const addNet = (fr, m, u, s, ms, sz, err) => {
    const what = (s ? String(s) : 'failed') + ' · ' + Math.round(ms) + ' ms' + (sz != null && !isNaN(sz) ? ' · ' + kb(sz) : '');
    const v = (m !== 'GET' ? m + ' ' : '') + what;
    add('n' + site(fr), { t: 'net', lvl: !s || s >= 400 ? 'error' : 'log', fr, v, u, full: m + ' ' + u + '\n' + what + (err ? '\n' + err : ''), at: Date.now() - T0 });
  };
  const of = window.fetch;
  if (typeof of === 'function') window.fetch = function (input, init) {
    const p = of.apply(this, arguments);
    if (!live()) return p;
    try {
      const fr = here();
      if (fr.length) {
        const t0 = performance.now();
        let u = typeof input === 'string' ? input : (input && input.url) || String(input);
        try { u = new URL(u, location.href).href; } catch (_) {}
        const m = String((init && init.method) || (input && input.method) || 'GET').toUpperCase();
        p.then((r) => {
          const done = (sz) => addNet(fr, m, r.url || u, r.status, performance.now() - t0, sz);
          const len = r.headers.get('content-length');
          if (len != null && len !== '') done(+len);
          else if (/event-stream/.test(r.headers.get('content-type') || '')) done(null);
          else { try { r.clone().arrayBuffer().then((b) => done(b.byteLength), () => done(null)); } catch (_) { done(null); } }
        }, (err) => addNet(fr, m, u, 0, performance.now() - t0, null, String((err && err.message) || err)));
      }
    } catch (_) {}
    return p;
  };
  const xo = XMLHttpRequest.prototype.open, xs = XMLHttpRequest.prototype.send;
  XMLHttpRequest.prototype.open = function (m, u) { try { this.__lv = [String(m || 'GET').toUpperCase(), String(u)]; } catch (_) {} return xo.apply(this, arguments); };
  XMLHttpRequest.prototype.send = function () {
    if (live() && this.__lv) {
      try {
        const fr = here();
        if (fr.length) {
          const t0 = performance.now(), m = this.__lv[0], u0 = this.__lv[1];
          this.addEventListener('loadend', () => {
            let sz = null;
            try {
              const l = this.getResponseHeader('content-length');
              if (l) sz = +l;
              else if (this.responseType === '' || this.responseType === 'text') sz = (this.responseText || '').length;
              else if (this.response && this.response.byteLength != null) sz = this.response.byteLength;
            } catch (_) {}
            let u = this.responseURL || u0;
            try { u = new URL(u, location.href).href; } catch (_) {}
            addNet(fr, m, u, this.status, performance.now() - t0, sz, this.status === 0 ? 'network error' : '');
          });
        }
      } catch (_) {}
    }
    return xs.apply(this, arguments);
  };
  // React: renders per component, counted on every commit (the way React
  // DevTools tells whether a fiber rendered: its PerformedWork flag).
  const comps = new Map(), dirty = new Set();
  let cid = 0;
  const COMP = { 0: 1, 1: 1, 11: 1, 15: 1 };
  const keyOf = (f) => f.tag === 11 ? f.type && f.type.render : f.type;
  const nameOf = (f) => {
    const t = f.type;
    if (!t) return '';
    if (f.tag === 11) return t.displayName || (t.render && (t.render.displayName || t.render.name)) || '';
    return t.displayName || t.name || '';
  };
  // Frames inside the component's own body: where it created elements it
  // returned (React 19.1+ keeps that stack on each element). The element a
  // component returns directly was made by a tail call, which WebKit drops
  // from the stack, so a few owned elements further down are offered too.
  const hintOf = (f) => {
    const out = [], st = [];
    let found = 0, seen = 0;
    for (let c = f.child; c; c = c.sibling) st.push(c);
    while (st.length && found < 3 && seen < 60) {
      const c = st.shift();
      seen++;
      const o = c._debugOwner;
      if (o !== f && !(f.alternate && o === f.alternate)) continue;
      if (c._debugStack) {
        const fr = frames(c._debugStack.stack);
        if (fr.length) { for (const x of fr) out.push(x); found++; }
      }
      for (let g = c.child; g; g = g.sibling) st.push(g);
    }
    return out.length ? out : null;
  };
  const bump = (f) => {
    const k = keyOf(f);
    if (typeof k !== 'function') return;
    let c = comps.get(k);
    if (!c) { c = { id: ++cid, name: nameOf(f), n: 0, hint: null, tries: 0, sent: false }; comps.set(k, c); }
    c.n++;
    if (!c.hint && c.tries < 5) { c.tries++; c.hint = hintOf(f); }
    dirty.add(c);
  };
  const mount = (root) => {
    const st = [root];
    while (st.length) { const n = st.pop(); if (COMP[n.tag]) bump(n); for (let c = n.child; c; c = c.sibling) st.push(c); }
  };
  const update = (next, prev) => {
    const st = [next, prev];
    while (st.length) {
      const p = st.pop(), n = st.pop();
      if (COMP[n.tag] && (n.flags & 1)) bump(n);
      if (n.child !== p.child) for (let c = n.child; c; c = c.sibling) { if (c.alternate) st.push(c, c.alternate); else mount(c); }
    }
  };
  const commit = (root) => {
    const cur = root && root.current;
    if (!cur) return;
    const alt = cur.alternate;
    const was = !!(alt && alt.memoizedState && alt.memoizedState.element != null && alt.memoizedState.isDehydrated !== true);
    const is = !!(cur.memoizedState && cur.memoizedState.element != null);
    if (is && !was) mount(cur); else if (is && was) update(cur, alt);
    if (dirty.size) soon();
  };
  const rc = () => {
    const out = [];
    for (const c of dirty) { out.push([c.id, c.name, c.n, !c.sent && c.hint ? c.hint : null]); if (c.hint) c.sent = true; }
    dirty.clear();
    return out;
  };
  // For Inspect to Source (`inspect.rs`): what React knows about a DOM
  // node — the stack of its element's creation (`own`; empty of the
  // user's code when the component returned it directly, a tail call),
  // the stacks of elements its owner created inside it (`anchors`, to find
  // it by), and the components above it (nearest first) with frames inside
  // each one's body (`def`) and where each was created (`use`).
  S.fiberOf = (el) => {
    if (!el) return null;
    for (const k of Object.keys(el)) if (k.startsWith('__reactFiber$')) return el[k];
    return null;
  };
  S.compName = (f) => nameOf(f);
  S.react = (el) => {
    const f = S.fiberOf(el);
    if (!f) return null;
    const st0 = (x) => x && x._debugStack ? frames(x._debugStack.stack) : [];
    const owner = f._debugOwner || null;
    const owns = (c) => owner && (c._debugOwner === owner || (owner.alternate && c._debugOwner === owner.alternate));
    const anchors = [];
    const st = [];
    for (let c = f.child; c; c = c.sibling) st.push(c);
    let seen = 0;
    while (st.length && anchors.length < 4 && seen < 300) {
      const c = st.shift();
      seen++;
      if (owns(c)) {
        const fr = st0(c);
        if (fr.length) { anchors.push(fr); continue; }
      }
      for (let g = c.child; g; g = g.sibling) st.push(g);
    }
    const comps = [];
    for (let p = f.return; p && comps.length < 30; p = p.return) {
      if (!COMP[p.tag]) continue;
      comps.push({ name: nameOf(p), owner: !!owner && (p === owner || p === owner.alternate), def: hintOf(p) || [], use: st0(p) });
    }
    return { own: st0(f), anchors, comps, owner: owner ? nameOf(owner) : '' };
  };
  if (!window.__REACT_DEVTOOLS_GLOBAL_HOOK__) {
    let rid = 0;
    const renderers = new Map();
    window.__REACT_DEVTOOLS_GLOBAL_HOOK__ = {
      renderers, supportsFiber: true, isDisabled: false,
      inject(r) { const id = ++rid; renderers.set(id, r); return id; },
      onCommitFiberRoot(id, root) { if (S.on) { try { commit(root); } catch (_) {} } },
      onCommitFiberUnmount() {}, onPostCommitFiberRoot() {}, onScheduleFiberRoot() {}, setStrictMode() {},
      checkDCE() {}, sub() { return () => {}; }, on() {}, off() {}, emit() {},
    };
  }
})();
"#;

/// A stack frame from the page (1-based line and column).
#[derive(Clone, Debug)]
pub struct Frame {
    pub url: String,
    pub line: u32,
    pub col: u32,
}

/// A workspace file a script was built from, as the page runs it.
pub struct SourceFile {
    pub path: PathBuf,
    pub origin: Arc<Origin>,
    pub text: Arc<str>,
    /// Order in which scripts were resolved: of two texts of one file, the
    /// later one is the code the page runs now (a hot update).
    pub seq: u64,
    /// Console calls that are an arrow function's whole body (worked out on
    /// the resolving worker; see `text_match`).
    arrow_logs: Vec<text_match::ArrowLog>,
}

impl SourceFile {
    fn new(path: PathBuf, text: String) -> Arc<SourceFile> {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let arrow_logs = text_match::arrow_logs(&path, &text);
        Arc::new(SourceFile { origin: Origin::from_text(&text), path, text: text.into(), seq, arrow_logs })
    }
}

/// How a script URL maps to workspace files.
pub enum ScriptMap {
    /// Served as it is on disk: lines map one-to-one.
    Direct(Arc<SourceFile>),
    /// Built: through its source map; `files[i]` is source `i` when that is
    /// a workspace file.
    Mapped { map: SourceMap, files: Vec<Option<Arc<SourceFile>>> },
}

impl ScriptMap {
    /// The workspace file and 0-based line of 1-based (`line`, `col`) in the script.
    pub fn locate(&self, line: u32, col: u32) -> Option<(Arc<SourceFile>, u32)> {
        match self {
            ScriptMap::Direct(f) => Some((f.clone(), line.saturating_sub(1))),
            ScriptMap::Mapped { map, files } => {
                let (src, l, _) = map.lookup(line.saturating_sub(1), col.saturating_sub(1))?;
                Some((files.get(src as usize)?.clone()?, l))
            }
        }
    }

    /// `locate` with the 0-based column too (Inspect to Source places the
    /// JSX an element was created by).
    pub fn locate_at(&self, line: u32, col: u32) -> Option<(Arc<SourceFile>, u32, u32)> {
        match self {
            ScriptMap::Direct(f) => Some((f.clone(), line.saturating_sub(1), col.saturating_sub(1))),
            ScriptMap::Mapped { map, files } => {
                let (src, l, c) = map.lookup(line.saturating_sub(1), col.saturating_sub(1))?;
                Some((files.get(src as usize)?.clone()?, l, c))
            }
        }
    }

    fn files(&self) -> Vec<Arc<SourceFile>> {
        match self {
            ScriptMap::Direct(f) => vec![f.clone()],
            ScriptMap::Mapped { files, .. } => files.iter().flatten().cloned().collect(),
        }
    }

    fn describe(&self, root: &Path) -> String {
        let rel = |p: &Path| p.strip_prefix(root).unwrap_or(p).display().to_string();
        match self {
            ScriptMap::Direct(f) => format!("direct {}", rel(&f.path)),
            ScriptMap::Mapped { map, files } => {
                let names: Vec<String> = files.iter().flatten().map(|f| rel(&f.path)).collect();
                format!("sourcemap {} sources, {} segments, workspace files {:?}", map.sources.len(), map.segment_count(), names)
            }
        }
    }
}

/// A script URL resolved on the worker.
#[derive(Clone)]
pub struct Resolved {
    pub page_gen: u64,
    pub url: String,
    pub result: Result<Arc<ScriptMap>, String>,
}

impl std::fmt::Debug for Resolved {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Resolved({}, {})", self.url, if self.result.is_ok() { "ok" } else { "failed" })
    }
}

enum Script {
    Pending,
    Ready(Arc<ScriptMap>),
    Failed(String),
}

/// One recent value at a call site: (ms since page load, text, level).
type Hist = (f64, String, String);

enum Payload {
    Log { level: String, err: bool, text: String, full: String, n: u32, hist: Vec<Hist> },
    Net { text: String, full: String, bad: bool, url: String, n: u32, hist: Vec<Hist> },
    /// Where component `comp` created an element (inside its body).
    Hint { comp: u32 },
}

struct Event {
    frames: Vec<Frame>,
    idx: usize,
    payload: Payload,
    /// Console calls: argument count, the first argument when a string,
    /// and whether a DOM event was being dispatched (text matching).
    args: u32,
    first: Option<String>,
    in_event: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Slot {
    Log = 0,
    Net = 1,
}

struct Site {
    id: u64,
    slot: Slot,
    level: String,
    err: bool,
    count: u64,
    text: String,
    full: String,
    hist: VecDeque<Hist>,
    /// Console: the entry's `file.js:12` source; Network: the request URL.
    key: String,
    /// The page frame it was placed by (`name.js:line:col`, state dump).
    frame: String,
    /// Placed by its text: the stack had no frame of the user's code.
    by_text: bool,
}

struct FileSites {
    file: Arc<SourceFile>,
    sites: BTreeMap<(u32, u8), Site>,
}

enum Def {
    /// Not looked for yet.
    Unknown,
    /// Waiting for the hint's script to resolve.
    Hint,
    /// Waiting for the page's scripts, to look the name up.
    Name,
    At { file: Arc<SourceFile>, line: u32, how: &'static str },
    Missing,
}

struct Comp {
    name: String,
    count: u64,
    /// Most renders within one second so far.
    peak: u64,
    samples: VecDeque<(Instant, u64)>,
    def: Def,
    /// The page's hint frames, for the state dump.
    hint: String,
}

/// Renders within a second that make a component "hot" (tinted).
const HOT_RENDERS: u64 = 10;
/// Links of component notes have this bit set (sites use plain ids).
const COMP_LINK: u64 = 1 << 62;

#[derive(Default)]
pub struct LiveValues {
    /// Bumped per page load; worker results for an older page are dropped.
    page_gen: u64,
    pub page: String,
    scripts: HashMap<String, Script>,
    waiting: HashMap<String, Vec<Event>>,
    files: HashMap<PathBuf, FileSites>,
    comps: BTreeMap<u32, Comp>,
    next_id: u64,
    dirty: HashSet<PathBuf>,
    /// Events placed on a line / that matched no workspace file.
    pub mapped: u64,
    pub unmapped: u64,
    /// Script URLs of the page already asked for (React name lookup).
    asked_net: usize,
    /// A few URLs whose frames were passed over (state dump).
    skipped: Vec<String>,
    /// Scripts dropped from the cache because a file they are built from
    /// changed, and when: fetched again a little later, once the dev
    /// server has rebuilt them (stack frames don't tell versions apart).
    stale: HashMap<String, Instant>,
    /// Console calls to be placed by text once the page's scripts resolve.
    by_text: Vec<Event>,
}

fn is_html(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("html") || e.eq_ignore_ascii_case("htm"))
}

/// Whether 0-based `line` of an HTML page can run script: it is inside an
/// inline `<script>` element, or has one, or an `on…=` handler attribute.
fn html_line_runs_script(text: &str, line: u32) -> bool {
    let mut start = 0;
    for _ in 0..line {
        match text[start..].find('\n') {
            Some(i) => start += i + 1,
            None => return false,
        }
    }
    let end = text[start..].find('\n').map_or(text.len(), |i| start + i);
    let cur = text[start..end].to_ascii_lowercase();
    if cur.contains("<script") || cur.contains("javascript:") {
        return true;
    }
    let b = cur.as_bytes();
    let handler = (0..b.len().saturating_sub(3)).any(|i| {
        b[i].is_ascii_whitespace() && b[i + 1] == b'o' && b[i + 2] == b'n' && {
            let rest = &b[i + 3..];
            let n = rest.iter().take_while(|c| c.is_ascii_alphabetic()).count();
            n > 0 && rest[n..].iter().find(|c| !c.is_ascii_whitespace()) == Some(&b'=')
        }
    });
    if handler {
        return true;
    }
    let before = text[..start].to_ascii_lowercase();
    match (before.rfind("<script"), before.rfind("</script")) {
        (Some(open), close) => close.is_none_or(|c| c < open),
        (None, _) => false,
    }
}

/// URLs whose frames never point at the user's code.
fn skip_url(url: &str) -> bool {
    url.contains("/node_modules/") || url.contains("/@vite/") || url.contains("/@react-refresh") || url.contains("/@id/")
}

fn http() -> Option<&'static reqwest::blocking::Client> {
    static CLIENT: std::sync::OnceLock<Option<reqwest::blocking::Client>> = std::sync::OnceLock::new();
    CLIENT.get_or_init(|| reqwest::blocking::Client::builder().timeout(Duration::from_secs(15)).build().ok()).as_ref()
}

fn fetch_text(url: &str) -> Result<String, String> {
    if let Some(rest) = url.strip_prefix("file://") {
        let p = source_map::percent_decode(rest.split(['?', '#']).next().unwrap_or(""));
        return std::fs::read_to_string(&p).map_err(|e| format!("{p}: {e}"));
    }
    let client = http().ok_or("no HTTP client")?;
    let r = client.get(url).send().map_err(|e| e.to_string())?;
    if !r.status().is_success() {
        return Err(format!("HTTP {}", r.status()));
    }
    r.text().map_err(|e| e.to_string())
}

/// Work out where `url`'s code comes from (runs on a worker thread).
pub fn resolve(url: &str, roots: &[PathBuf]) -> Result<ScriptMap, String> {
    let text = fetch_text(url)?;
    if let Some(r) = source_map::find_map_url(&text) {
        return resolve_map(url, &r, roots);
    }
    let path = source_map::url_to_path(url, roots).ok_or("no source map, and not a file of the workspace")?;
    Ok(ScriptMap::Direct(SourceFile::new(path, text)))
}

/// A script's source map (`map_ref`: its `sourceMappingURL`, relative to
/// `url`) and the workspace files it names.
pub fn resolve_map(url: &str, map_ref: &str, roots: &[PathBuf]) -> Result<ScriptMap, String> {
    {
        let r = map_ref;
        let (json, map_url) = if r.starts_with("data:") {
            (source_map::decode_data_url(r).ok_or("unreadable inline source map")?, url.to_string())
        } else {
            let mu = source_map::join_url(url.strip_prefix("blob:").unwrap_or(url), r).ok_or("bad sourceMappingURL")?;
            (fetch_text(&mu)?, mu)
        };
        let map = SourceMap::parse(&json)?;
        let files = map
            .sources
            .iter()
            .enumerate()
            .map(|(i, s)| {
                if s.contains("/node_modules/") {
                    return None;
                }
                let path = source_map::source_to_path(s, &map_url, roots)?;
                if path.components().any(|c| c.as_os_str() == "node_modules") {
                    return None;
                }
                let text = match map.sources_content.get(i).cloned().flatten() {
                    Some(t) => t,
                    None => std::fs::read_to_string(&path).ok()?,
                };
                Some(SourceFile::new(path, text))
            })
            .collect();
        Ok(ScriptMap::Mapped { map, files })
    }
}

fn parse_frames(v: &Value) -> Vec<Frame> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|f| Some(Frame { url: f.get(0)?.as_str()?.to_string(), line: f.get(1)?.as_u64()? as u32, col: f.get(2).and_then(|c| c.as_u64()).unwrap_or(1) as u32 }))
        .collect()
}

fn parse_event(e: &Value) -> Option<Event> {
    let frames = parse_frames(&e["fr"]);
    // A console call without a single frame is still placed by its text.
    if frames.is_empty() && e["t"] != "log" {
        return None;
    }
    let s = |k: &str| e[k].as_str().unwrap_or("").to_string();
    let n = e["n"].as_u64().unwrap_or(1).max(1) as u32;
    let hist: Vec<Hist> = e["h"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|h| Some((h.get(0)?.as_f64()?, h.get(1)?.as_str()?.to_string(), h.get(2).and_then(|l| l.as_str()).unwrap_or("log").to_string())))
        .collect();
    let payload = match e["t"].as_str()? {
        "log" => Payload::Log { level: s("lvl"), err: e["err"].as_u64() == Some(1), text: s("v"), full: s("full"), n, hist },
        "net" => Payload::Net { text: s("v"), full: s("full"), bad: s("lvl") == "error", url: s("u"), n, hist },
        _ => return None,
    };
    Some(Event { frames, idx: 0, payload, args: e["ac"].as_u64().unwrap_or(1) as u32, first: e["a0"].as_str().map(str::to_string), in_event: e["ev"].as_u64() == Some(1) })
}

/// `file.js:12` for a frame, as the Console list shows where an entry
/// was logged (the capture script's `short(url) + line`).
fn console_key(f: &Frame) -> String {
    let name = reqwest::Url::parse(&f.url)
        .ok()
        .map(|u| {
            let last = u.path().rsplit('/').next().unwrap_or("").to_string();
            if last.is_empty() { u.host_str().unwrap_or("").to_string() } else { last }
        })
        .unwrap_or_default();
    format!("{name}:{}", f.line)
}

/// The line declaring `name` (`function Name`, `const Name =`, `class Name`),
/// searching up from `from` (inclusive) when given, else the first one.
fn find_decl(text: &str, name: &str, from: Option<u32>) -> Option<u32> {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let re = RE.get_or_init(|| {
        regex::Regex::new(r"^\s*(?:export\s+(?:default\s+)?)?(?:(?:async\s+)?function\s*\*?\s*([A-Za-z_$][\w$]*)|(?:const|let|var)\s+([A-Za-z_$][\w$]*)\s*(?::[^=]*)?=|class\s+([A-Za-z_$][\w$]*))").expect("valid regex")
    });
    let declared = |l: &str| re.captures(l).and_then(|c| c.get(1).or(c.get(2)).or(c.get(3)).map(|m| m.as_str().to_string()));
    // Bundlers rename clashing identifiers (`App` → `App2`).
    let base = name.trim_end_matches(|c: char| c.is_ascii_digit());
    let matches = |d: &str| d == name || (!base.is_empty() && base != name && d == base);
    let lines: Vec<&str> = text.lines().collect();
    match from {
        Some(f) => (0..=(f as usize).min(lines.len().saturating_sub(1))).rev().find(|&i| declared(lines[i]).is_some_and(|d| matches(&d))).map(|i| i as u32),
        None => lines.iter().position(|l| declared(l).is_some_and(|d| matches(&d))).map(|i| i as u32),
    }
}

fn fmt_at(ms: f64) -> String {
    if ms < 60_000.0 {
        format!("{:.1} s", ms / 1000.0)
    } else {
        format!("{}:{:02}", (ms / 60_000.0) as u64, ((ms / 1000.0) as u64) % 60)
    }
}

impl Site {
    fn note(&self, line: u32) -> LineNote {
        let kind = if self.err || self.level == "error" {
            NoteKind::Error
        } else if self.level == "warn" {
            NoteKind::Warn
        } else if self.level == "debug" {
            NoteKind::Muted
        } else {
            NoteKind::Info
        };
        let text = match self.slot {
            Slot::Net => format!("→ {}", self.text),
            Slot::Log if self.err => format!("✕ {}", self.text),
            Slot::Log => format!("▸ {}", self.text),
        };
        let mut md = String::new();
        let times = if self.count == 1 { "once".to_string() } else { format!("{} times", self.count) };
        match self.slot {
            Slot::Log if self.err => md.push_str(&format!("**Uncaught error** · thrown {times}\n")),
            Slot::Log => md.push_str(&format!("**console.{}** · called {times}\n", self.level)),
            Slot::Net => md.push_str(&format!("**Request** · made {times}\n")),
        }
        md.push_str("```\n");
        md.push_str(self.full.trim_end());
        md.push_str("\n```\n");
        if self.hist.len() > 1 {
            md.push_str("Recent (time since the page loaded):\n```\n");
            for (at, text, _) in self.hist.iter().rev() {
                let t: String = text.chars().take(90).collect();
                md.push_str(&format!("{:>7}  {t}\n", fmt_at(*at)));
            }
            md.push_str("```\n");
        }
        if self.by_text {
            md.push_str("_Matched by text (the browser dropped this call's stack frame)._\n\n");
        }
        md.push_str(match self.slot {
            Slot::Net => "Click to open it in the Network tab.",
            Slot::Log => "Click to show it in the Console.",
        });
        LineNote { line, text, badge: if self.count > 1 { format!("×{}", self.count) } else { String::new() }, kind, detail: md, link: self.id }
    }
}

impl Comp {
    fn note(&self, id: u32, line: u32, how: &str) -> LineNote {
        let hot = self.peak >= HOT_RENDERS;
        let mut md = format!("**{}** rendered {} since the page loaded\n\n", if self.name.is_empty() { "Component" } else { &self.name }, if self.count == 1 { "once".to_string() } else { format!("{} times", self.count) });
        md.push_str(&format!("Most in one second: {}{}\n\n", self.peak, if hot { " — it re-renders a lot" } else { "" }));
        md.push_str(&format!("Counted on each React commit; shown at its definition {how}."));
        LineNote {
            line,
            text: format!("rendered {}×", self.count),
            badge: if hot { format!("{}/s", self.peak) } else { String::new() },
            kind: if hot { NoteKind::Warn } else { NoteKind::Accent },
            detail: md,
            link: COMP_LINK | id as u64,
        }
    }
}

impl App {
    /// The roots page files are looked for under.
    pub(crate) fn live_roots(&self) -> Vec<PathBuf> {
        let mut roots = vec![self.workspace_root.clone()];
        if let Some(p) = self.preview.as_ref() {
            if !roots.contains(&p.root) {
                roots.push(p.root.clone());
            }
        }
        for d in &self.webproj.package_dirs {
            if !roots.contains(d) {
                roots.push(d.clone());
            }
        }
        roots
    }

    /// An event batch from the page (`{k:"lv"}` over ipc).
    pub(crate) fn live_values_ipc(&mut self, body: &str) {
        let Ok(v) = serde_json::from_str::<Value>(body) else { return };
        // A blob script's map is wanted with Live Values off too (Inspect
        // to Source resolves scripts through `live_values_locate_at`).
        if !self.user_settings.live_values && v["blob"].as_str().is_none() {
            return;
        }
        if let Some(url) = v["blob"].as_str() {
            match v["map"].as_str() {
                Some(m) if matches!(self.live.scripts.get(url), Some(Script::Pending)) => self.live_spawn(url, Some(m.to_string())),
                _ => {
                    self.live.scripts.insert(url.to_string(), Script::Failed("blob without a source map".into()));
                    for ev in self.live.waiting.remove(url).unwrap_or_default() {
                        self.live_process(ev);
                    }
                    self.live_refresh_notes();
                }
            }
            return;
        }
        for e in v["ev"].as_array().into_iter().flatten() {
            if let Some(ev) = parse_event(e) {
                self.live_process(ev);
            }
        }
        for c in v["rc"].as_array().into_iter().flatten() {
            self.live_render_count(c);
        }
        self.live_refresh_notes();
    }

    /// Place an event at the first of its frames that maps into the
    /// workspace, resolving scripts as needed (the event waits for them).
    fn live_process(&mut self, mut ev: Event) {
        while ev.idx < ev.frames.len() {
            let url = ev.frames[ev.idx].url.clone();
            if skip_url(&url) {
                if self.live.skipped.len() < 6 && !self.live.skipped.contains(&url) {
                    self.live.skipped.push(url);
                }
                ev.idx += 1;
                continue;
            }
            let ready = match self.live.scripts.get(&url) {
                None => {
                    self.live_request(&url);
                    self.live.waiting.entry(url).or_default().push(ev);
                    return;
                }
                Some(Script::Pending) => {
                    self.live.waiting.entry(url).or_default().push(ev);
                    return;
                }
                Some(Script::Failed(_)) => None,
                Some(Script::Ready(m)) => Some(m.clone()),
            };
            if let Some(m) = ready {
                let f = &ev.frames[ev.idx];
                if let Some((file, line)) = m.locate(f.line, f.col) {
                    // Code the editor runs in the page (Claude's browser_click /
                    // browser_eval) reports the page's URL at line 1: a page
                    // line that runs no script isn't a call site.
                    if !is_html(&file.path) || html_line_runs_script(&file.text, line) {
                        self.live_deliver(ev, file, line);
                        return;
                    }
                }
            }
            ev.idx += 1;
        }
        let ev = match self.live_place_by_text(ev) {
            Some(ev) => ev,
            None => return,
        };
        self.live.unmapped += 1;
        if let Payload::Hint { comp } = ev.payload {
            self.live_def_by_name(comp);
        }
    }

    /// Start resolving a script URL on a worker.
    fn live_request(&mut self, url: &str) {
        self.live.scripts.insert(url.to_string(), Script::Pending);
        if url.starts_with("blob:") {
            // Only the page can read it; its answer comes back over ipc.
            let quoted = serde_json::to_string(url).unwrap_or_default();
            self.web.run_js(&format!("window.__ide2lv && window.__ide2lv.blob && window.__ide2lv.blob({quoted})"));
            return;
        }
        self.live_spawn(url, None);
    }

    /// Resolve `url` on a worker: fetch it, or (`map`) go straight to its map.
    fn live_spawn(&mut self, url: &str, map: Option<String>) {
        let roots = self.live_roots();
        let (page_gen, owned, proxy) = (self.live.page_gen, url.to_string(), self.proxy.clone());
        let wait = self.live.stale.remove(url).map(|at| Duration::from_millis(300).saturating_sub(at.elapsed()));
        let spawned = std::thread::Builder::new().name("ide2-livevalues".into()).spawn(move || {
            if let Some(w) = wait {
                std::thread::sleep(w);
            }
            let result = match &map {
                Some(m) => resolve_map(&owned, m, &roots),
                None => resolve(&owned, &roots),
            }
            .map(Arc::new);
            if let Err(e) = &result {
                tracing::debug!("live values: {owned}: {e}");
            }
            let _ = proxy.send_event(UserEvent::LiveValuesResolved(Box::new(Resolved { page_gen, url: owned, result })));
        });
        if spawned.is_err() {
            self.live.scripts.insert(url.to_string(), Script::Failed("could not start a thread".into()));
        }
    }

    /// A script URL was resolved (or not): place what waited on it.
    pub(crate) fn live_values_resolved(&mut self, r: Box<Resolved>) {
        if r.page_gen != self.live.page_gen {
            return;
        }
        let Resolved { url, result, .. } = *r;
        let script = match result {
            Ok(m) => Script::Ready(m),
            Err(e) => Script::Failed(e),
        };
        self.live.scripts.insert(url.clone(), script);
        for ev in self.live.waiting.remove(&url).unwrap_or_default() {
            self.live_process(ev);
        }
        for ev in std::mem::take(&mut self.live.by_text) {
            if let Some(ev) = self.live_place_by_text(ev) {
                self.live.unmapped += 1;
                drop(ev);
            }
        }
        self.live_retry_defs();
        self.live_refresh_notes();
    }

    /// A console call none of whose frames is the user's code: WebKit drops
    /// the frame of an arrow function whose whole body is the call (a tail
    /// call), so `() => console.log(x)` leaves only React's or the promise
    /// machinery's frames, or none. Place it at the one arrow-bodied console
    /// call of the page's workspace files that could have made it
    /// (`text_match`); several or none: not placed (returned). Waits while
    /// the page's scripts are still resolving. Library frames without a DOM
    /// event being dispatched may be the library's own logging (Vite's and
    /// Bun's clients log `[vite] connected.`…): then only a candidate whose
    /// first argument is a literal that matched is taken.
    fn live_place_by_text(&mut self, ev: Event) -> Option<Event> {
        let level = match &ev.payload {
            Payload::Log { level, err: false, .. } => level.clone(),
            _ => return Some(ev),
        };
        // The dev server's own client logging (`[vite] connected.`).
        if ev.frames.iter().any(|f| ["/@vite/", "/@react-refresh", "/_bun/"].iter().any(|d| f.url.contains(d))) {
            return Some(ev);
        }
        let strict = !ev.frames.is_empty() && !ev.in_event;
        let pending = self.live.scripts.values().any(|s| matches!(s, Script::Pending));
        let known = self.live.scripts.values().any(|s| matches!(s, Script::Ready(m) if !m.files().is_empty()));
        if pending || (!known && self.live_request_page_scripts()) {
            if self.live.by_text.len() < 200 {
                self.live.by_text.push(ev);
            }
            return None;
        }
        // The newest text of each workspace file the page runs.
        let mut files: Vec<Arc<SourceFile>> = Vec::new();
        for s in self.live.scripts.values() {
            if let Script::Ready(m) = s {
                for f in m.files() {
                    match files.iter().position(|g| g.path == f.path) {
                        Some(i) if files[i].seq < f.seq => files[i] = f,
                        Some(_) => {}
                        None => files.push(f),
                    }
                }
            }
        }
        let logged = text_match::Logged { method: &level, first: ev.first.as_deref(), args: ev.args };
        let mut found: Option<(Arc<SourceFile>, u32, bool)> = None;
        for f in &files {
            for c in f.arrow_logs.iter().filter(|c| text_match::matches(c, &logged)) {
                if found.is_some() {
                    return Some(ev);
                }
                // A literal that matched (an empty template prefix says nothing).
                let literal = !matches!(&c.first, text_match::FirstArg::Other) && c.first != text_match::FirstArg::Prefix(String::new());
                found = Some((f.clone(), c.line, literal));
            }
        }
        let Some((file, line, literal)) = found else { return Some(ev) };
        if strict && !literal {
            return Some(ev);
        }
        let mut ev = ev;
        ev.idx = ev.frames.len();
        self.live_deliver(ev, file, line);
        None
    }

    /// Where a page location is in the workspace, from what is resolved so
    /// far: `Some(None)` = resolved, not a workspace file; `None` = not known
    /// yet (resolution started; `live_values_resolved` runs when it is).
    #[allow(dead_code)]
    pub(crate) fn live_values_locate(&mut self, url: &str, line: u32, col: u32) -> Option<Option<(PathBuf, u32, Arc<Origin>)>> {
        match self.live.scripts.get(url) {
            Some(Script::Ready(m)) => Some(m.locate(line, col).map(|(f, l)| (f.path.clone(), l, f.origin.clone()))),
            Some(Script::Failed(_)) => Some(None),
            Some(Script::Pending) => None,
            None => {
                self.live_request(url);
                None
            }
        }
    }

    /// `live_values_locate` with the column, and the text the page runs:
    /// `(file, 0-based line, 0-based column, its text)`.
    pub(crate) fn live_values_locate_at(&mut self, url: &str, line: u32, col: u32) -> Option<Option<(PathBuf, u32, u32, Arc<str>)>> {
        match self.live.scripts.get(url) {
            Some(Script::Ready(m)) => Some(m.locate_at(line, col).map(|(f, l, c)| (f.path.clone(), l, c, f.text.clone()))),
            Some(Script::Failed(_)) => Some(None),
            Some(Script::Pending) => None,
            None => {
                self.live_request(url);
                None
            }
        }
    }

    /// Whether a frame's URL never points at the user's code.
    pub(crate) fn live_values_skips(url: &str) -> bool {
        skip_url(url)
    }

    /// Where component `name` is declared, looked up in the workspace files
    /// the page's resolved scripts were built from (newest text of each):
    /// `(file, 0-based line, its text)`.
    pub(crate) fn live_values_find_component(&self, name: &str) -> Option<(PathBuf, u32, Arc<str>)> {
        let mut files: Vec<Arc<SourceFile>> = Vec::new();
        for s in self.live.scripts.values() {
            if let Script::Ready(m) = s {
                for f in m.files() {
                    match files.iter().position(|g| g.path == f.path) {
                        Some(i) if files[i].seq < f.seq => files[i] = f,
                        Some(_) => {}
                        None => files.push(f),
                    }
                }
            }
        }
        files.sort_by(|a, b| a.path.cmp(&b.path));
        files.iter().find_map(|f| find_decl(&f.text, name, None).map(|l| (f.path.clone(), l, f.text.clone())))
    }

    /// Whether a script of the page was found to be built from workspace files.
    pub(crate) fn live_values_page_is_ours(&self) -> bool {
        self.live.scripts.values().any(|s| matches!(s, Script::Ready(m) if !m.files().is_empty()))
    }

    /// Whether any script of the page is still being resolved.
    pub(crate) fn live_values_resolving(&self) -> bool {
        self.live.scripts.values().any(|s| matches!(s, Script::Pending))
    }

    /// A workspace file changed on disk (saved here or elsewhere): scripts
    /// built from it are resolved again when next needed, since a dev
    /// server's hot update runs the new code under the same URL.
    pub(crate) fn live_values_file_changed(&mut self, path: &Path) {
        if self.live.scripts.is_empty() {
            return;
        }
        let stale: Vec<String> = self
            .live
            .scripts
            .iter()
            .filter(|(_, s)| matches!(s, Script::Ready(m) if m.files().iter().any(|f| f.path == path)))
            .map(|(u, _)| u.clone())
            .collect();
        for u in stale {
            self.live.scripts.remove(&u);
            self.live.stale.insert(u, Instant::now());
        }
    }

    /// The sites of `file`'s path, started afresh when the page now runs a
    /// newer text of it (the old sites belong to code that is gone). `None`
    /// for an older text: an event from code that was hot-replaced.
    fn live_file(&mut self, file: &Arc<SourceFile>) -> Option<&mut FileSites> {
        let path = file.path.clone();
        let (newer, older) = match self.live.files.get(&path) {
            Some(fs) if *fs.file.origin != *file.origin => (file.seq > fs.file.seq, file.seq < fs.file.seq),
            _ => (false, false),
        };
        if older {
            return None;
        }
        if newer {
            // Values from lines the new text still has stay, moved to where
            // those lines are now; the rest belonged to code that changed.
            if let Some(old) = self.live.files.remove(&path) {
                let map = old.file.origin.map_to(&file.origin);
                let mut fs = FileSites { file: file.clone(), sites: BTreeMap::new() };
                for ((line, slot), site) in old.sites {
                    if let Some(Some(l)) = map.get(line as usize) {
                        fs.sites.insert((*l, slot), site);
                    }
                }
                self.live.files.insert(path.clone(), fs);
            }
            // Its components are looked up again in the new text (their
            // counts carry on at the definition found there).
            for c in self.live.comps.values_mut() {
                if matches!(&c.def, Def::At { file: f, .. } if f.path == path) {
                    c.def = Def::Name;
                }
            }
        }
        self.live.dirty.insert(path.clone());
        Some(self.live.files.entry(path).or_insert_with(|| FileSites { file: file.clone(), sites: BTreeMap::new() }))
    }

    fn live_deliver(&mut self, ev: Event, file: Arc<SourceFile>, line: u32) {
        self.live.mapped += 1;
        let frame = ev.frames.get(ev.idx).map(|f| format!("{}:{}:{}", f.url.splitn(4, '/').nth(3).unwrap_or(&f.url), f.line, f.col)).unwrap_or_default();
        let key0 = ev.frames.first().map(console_key).unwrap_or_default();
        match ev.payload {
            Payload::Hint { comp } => self.live_def_from_hint(comp, file, line),
            Payload::Log { level, err, text, full, n, hist } => {
                self.live.next_id += 1;
                let id = self.live.next_id;
                let Some(fs) = self.live_file(&file) else { return };
                let site = fs.sites.entry((line, Slot::Log as u8)).or_insert_with(|| Site { id, slot: Slot::Log, level: String::new(), err: false, count: 0, text: String::new(), full: String::new(), hist: VecDeque::new(), key: String::new(), frame: String::new(), by_text: false });
                site.count += n as u64;
                // An error stays an error until the line logs something else.
                site.err = err;
                site.level = level;
                site.text = text;
                site.full = full;
                site.key = key0;
                site.by_text = ev.frames.get(ev.idx).is_none();
                site.frame = if site.by_text { "(matched by text)".into() } else { frame };
                site.hist.extend(hist);
                // One batch can hold several stacks for this line (StrictMode
                // renders twice): keep the history in time order.
                site.hist.make_contiguous().sort_by(|a, b| a.0.total_cmp(&b.0));
                while site.hist.len() > 8 {
                    site.hist.pop_front();
                }
            }
            Payload::Net { text, full, bad, url, n, hist } => {
                self.live.next_id += 1;
                let id = self.live.next_id;
                let Some(fs) = self.live_file(&file) else { return };
                let site = fs.sites.entry((line, Slot::Net as u8)).or_insert_with(|| Site { id, slot: Slot::Net, level: String::new(), err: false, count: 0, text: String::new(), full: String::new(), hist: VecDeque::new(), key: String::new(), frame: String::new(), by_text: false });
                site.count += n as u64;
                site.level = if bad { "error".into() } else { "log".into() };
                site.text = text;
                site.full = full;
                site.key = url;
                site.frame = frame;
                site.hist.extend(hist);
                // One batch can hold several stacks for this line (StrictMode
                // renders twice): keep the history in time order.
                site.hist.make_contiguous().sort_by(|a, b| a.0.total_cmp(&b.0));
                while site.hist.len() > 8 {
                    site.hist.pop_front();
                }
            }
        }
    }

    /// `[id, name, total renders, hint frames | null]` from the page.
    fn live_render_count(&mut self, c: &Value) {
        let (Some(id), Some(total)) = (c[0].as_u64(), c[2].as_u64()) else { return };
        let id = id as u32;
        let name = c[1].as_str().unwrap_or("").to_string();
        let now = Instant::now();
        let comp = self.live.comps.entry(id).or_insert_with(|| Comp { name, count: 0, peak: 0, samples: VecDeque::new(), def: Def::Unknown, hint: String::new() });
        comp.count = total;
        comp.samples.push_back((now, total));
        while comp.samples.len() > 1 && comp.samples.front().is_some_and(|(t, _)| now.duration_since(*t) > Duration::from_secs(1)) {
            comp.samples.pop_front();
        }
        // Renders within the last second (the oldest sample in it is the baseline,
        // or none when the component only just appeared).
        let base = comp.samples.front().map(|(_, n)| *n).unwrap_or(0);
        let recent = if comp.samples.len() > 1 { total - base } else { total.min(1) };
        comp.peak = comp.peak.max(recent);
        let hint = parse_frames(&c[3]);
        if !hint.is_empty() {
            comp.hint = hint.iter().take(3).map(|f| format!("{}:{}:{}", f.url.rsplit('/').next().unwrap_or(""), f.line, f.col)).collect::<Vec<_>>().join(" ");
        }
        if matches!(comp.def, Def::Unknown) {
            if hint.is_empty() {
                self.live_def_by_name(id);
            } else {
                comp.def = Def::Hint;
                self.live_process(Event { frames: hint, idx: 0, payload: Payload::Hint { comp: id }, args: 0, first: None, in_event: false });
            }
        }
        if let Some(Def::At { file, .. }) = self.live.comps.get(&id).map(|c| &c.def) {
            self.live.dirty.insert(file.path.clone());
        }
    }

    /// The component created an element at `line` of `file`: its
    /// definition is the nearest declaration of its name above that.
    fn live_def_from_hint(&mut self, comp: u32, file: Arc<SourceFile>, line: u32) {
        let Some(name) = self.live.comps.get(&comp).map(|c| c.name.clone()) else { return };
        match find_decl(&file.text, &name, Some(line)) {
            Some(l) => {
                if self.live_file(&file).is_none() {
                    return;
                }
                if let Some(c) = self.live.comps.get_mut(&comp) {
                    c.def = Def::At { file, line: l, how: "(found from the JSX it returns)" };
                }
            }
            None => self.live_def_by_name(comp),
        }
    }

    /// Look a component's name up in the workspace files the page's scripts
    /// come from; ask for the page's scripts first if none are known.
    fn live_def_by_name(&mut self, comp: u32) {
        let Some(name) = self.live.comps.get(&comp).map(|c| c.name.clone()) else { return };
        if name.is_empty() {
            if let Some(c) = self.live.comps.get_mut(&comp) {
                c.def = Def::Missing;
            }
            return;
        }
        // The newest text of each file the page's scripts were built from.
        let mut files: Vec<Arc<SourceFile>> = Vec::new();
        for s in self.live.scripts.values() {
            if let Script::Ready(m) = s {
                for f in m.files() {
                    match files.iter().position(|g| g.path == f.path) {
                        Some(i) if files[i].seq < f.seq => files[i] = f,
                        Some(_) => {}
                        None => files.push(f),
                    }
                }
            }
        }
        files.sort_by(|a, b| a.path.cmp(&b.path));
        let found = files.iter().find_map(|f| find_decl(&f.text, &name, None).map(|l| (f.clone(), l)));
        if let Some((file, line)) = found {
            if self.live_file(&file).is_none() {
                return;
            }
            if let Some(c) = self.live.comps.get_mut(&comp) {
                c.def = Def::At { file, line, how: "(matched by name)" };
            }
            return;
        }
        // The page's own scripts (from the Network list) may define it.
        let mut asked = false;
        let origin = reqwest::Url::parse(&self.live.page).ok().map(|u| u.origin().ascii_serialization());
        let urls: Vec<String> = self.browser.network[self.live.asked_net.min(self.browser.network.len())..]
            .iter()
            .filter(|e| e.group() == NetFilter::Js || e.initiator == "script")
            .filter_map(|e| e.url.clone())
            .filter(|u| !skip_url(u) && origin.as_ref().is_some_and(|o| u.starts_with(o.as_str())))
            .collect();
        self.live.asked_net = self.browser.network.len();
        for u in urls {
            if !self.live.scripts.contains_key(&u) {
                self.live_request(&u);
                asked = true;
            }
        }
        let pending = asked || self.live.scripts.values().any(|s| matches!(s, Script::Pending));
        if let Some(c) = self.live.comps.get_mut(&comp) {
            c.def = if pending { Def::Name } else { Def::Missing };
        }
    }

    /// Ask for the page's own scripts (from the Network list) not asked for
    /// yet; whether any was.
    fn live_request_page_scripts(&mut self) -> bool {
        let origin = reqwest::Url::parse(&self.live.page).ok().map(|u| u.origin().ascii_serialization());
        let urls: Vec<String> = self.browser.network[self.live.asked_net.min(self.browser.network.len())..]
            .iter()
            .filter(|e| e.group() == NetFilter::Js || e.initiator == "script")
            .filter_map(|e| e.url.clone())
            .filter(|u| !skip_url(u) && origin.as_ref().is_some_and(|o| u.starts_with(o.as_str())))
            .collect();
        self.live.asked_net = self.browser.network.len();
        let mut asked = false;
        for u in urls {
            if !self.live.scripts.contains_key(&u) {
                self.live_request(&u);
                asked = true;
            }
        }
        asked
    }

    fn live_retry_defs(&mut self) {
        let waiting: Vec<u32> = self.live.comps.iter().filter(|(_, c)| matches!(c.def, Def::Name)).map(|(id, _)| *id).collect();
        for id in waiting {
            self.live_def_by_name(id);
        }
    }

    /// Rebuild the notes of every file that changed.
    fn live_refresh_notes(&mut self) {
        if self.live.comps.values().any(|c| matches!(c.def, Def::Name)) {
            self.live_retry_defs();
        }
        if self.live.dirty.is_empty() {
            return;
        }
        let dirty: Vec<PathBuf> = self.live.dirty.drain().collect();
        for path in dirty {
            let Some(fs) = self.live.files.get(&path) else {
                self.line_notes.clear_file(NoteSource::LiveValues, &path);
                continue;
            };
            let mut notes: Vec<LineNote> = fs.sites.iter().map(|((line, _), s)| s.note(*line)).collect();
            // One note per definition: several functions can share one
            // (a component hot-reloaded while its file kept its text).
            let mut at_def: BTreeMap<(u32, &str), (u32, Comp, &str)> = BTreeMap::new();
            for (id, c) in &self.live.comps {
                if let Def::At { file, line, how } = &c.def {
                    if file.path == path {
                        // Bundlers rename clashing functions (`App` → `App2`) in
                        // one build and not in the next.
                        let base = c.name.trim_end_matches(|ch: char| ch.is_ascii_digit());
                        let e = at_def.entry((*line, if base.is_empty() { c.name.as_str() } else { base })).or_insert_with(|| (*id, Comp { name: c.name.clone(), count: 0, peak: 0, samples: VecDeque::new(), def: Def::Missing, hint: String::new() }, how));
                        e.0 = e.0.max(*id);
                        e.1.count += c.count;
                        e.1.peak = e.1.peak.max(c.peak);
                    }
                }
            }
            for ((line, _), (id, c, how)) in &at_def {
                notes.push(c.note(*id, *line, how));
            }
            let origin = fs.file.origin.clone();
            self.line_notes.set_notes(NoteSource::LiveValues, &path, notes, Some(origin));
        }
        self.request_redraw();
    }

    /// A page started loading: its values start afresh.
    pub(crate) fn live_values_page_started(&mut self, url: &str) {
        self.live.page_gen += 1;
        self.live.page = url.to_string();
        self.live.scripts.clear();
        self.live.waiting.clear();
        self.live.by_text.clear();
        self.live.files.clear();
        self.live.comps.clear();
        self.live.dirty.clear();
        self.live.asked_net = 0;
        self.live.skipped.clear();
        self.live.stale.clear();
        self.live.mapped = 0;
        self.live.unmapped = 0;
        self.line_notes.clear_notes(NoteSource::LiveValues);
        self.request_redraw();
    }

    /// The page finished loading: tell its script whether to report.
    pub(crate) fn live_values_page_loaded(&mut self) {
        if !self.user_settings.live_values {
            self.web.run_js("window.__ide2lv && (window.__ide2lv.on = false)");
        }
    }

    /// Forget the current page's values (Clear Live Values).
    pub(crate) fn clear_live_values(&mut self) {
        let page = self.live.page.clone();
        self.live_values_page_started(&page);
        self.toast(ToastKind::Info, "Live values cleared — new output from the page appears again");
    }

    pub(crate) fn toggle_live_values(&mut self) {
        self.user_settings.live_values = !self.user_settings.live_values;
        self.live_values_setting_changed();
        self.persist_settings();
        self.toast(
            ToastKind::Info,
            if self.user_settings.live_values {
                "Live Values on — console output, requests and React renders of the browser panel's page appear in the code"
            } else {
                "Live Values off"
            },
        );
    }

    /// The setting was switched (command, settings page, chip).
    pub(crate) fn live_values_setting_changed(&mut self) {
        let on = self.user_settings.live_values;
        self.web.run_js(&format!("window.__ide2lv && (window.__ide2lv.on = {on})"));
        if !on {
            let page = self.live.page.clone();
            self.live_values_page_started(&page);
        }
        self.request_redraw();
    }

    /// A Live Values note was clicked: show its entry in the browser panel.
    pub(crate) fn live_values_note_clicked(&mut self, link: u64) {
        if link & COMP_LINK != 0 {
            return;
        }
        let Some(site) = self.live.files.values().flat_map(|f| f.sites.values()).find(|s| s.id == link) else { return };
        let (slot, key, text) = (site.slot, site.key.clone(), site.text.clone());
        // Rejections are listed without a source: find those by message.
        let message = site.text.trim_start_matches("Uncaught ").trim_start_matches("Unhandled rejection: ").to_string();
        let err = site.err;
        if !self.browser.visible {
            self.set_browser_visible(true);
        }
        let b = &mut self.browser;
        b.strip_collapsed = false;
        b.filter.clear();
        match slot {
            Slot::Log => {
                b.tab = BrowserTab::Console;
                b.level_filter = LogFilter::All;
                // Same source; prefer one that starts like this site's value
                // (a wrapper can give every call the same source).
                let first = |t: &str| t.split_whitespace().next().unwrap_or("").to_string();
                let lead = first(&text);
                let pos = b
                    .console
                    .iter()
                    .rposition(|m| m.source.as_deref() == Some(key.as_str()) && first(&m.text) == lead)
                    .or_else(|| b.console.iter().rposition(|m| m.source.as_deref() == Some(key.as_str())))
                    // Placed by text, without a frame: by its first word.
                    .or_else(|| if key.is_empty() { b.console.iter().rposition(|m| first(&m.text) == lead) } else { None })
                    .or_else(|| {
                    if err { b.console.iter().rposition(|m| m.level == "error" && m.text.contains(&message)) } else { None }
                });
                if let Some(pos) = pos {
                    let id = b.console[pos].id;
                    b.selected = Some(id);
                    // Rows count up from the newest; leave a few below it.
                    b.console_scroll = (b.console.len() - 1 - pos).saturating_sub(3);
                }
            }
            Slot::Net => {
                b.tab = BrowserTab::Network;
                b.net_filter = NetFilter::All;
                if let Some(e) = b.network.iter().rev().find(|e| e.url.as_deref() == Some(key.as_str())) {
                    b.net_selected = Some(e.id);
                    b.detail_scroll = 0;
                }
            }
        }
        self.request_redraw();
    }

    /// For the browser strip's chip: `(on, notes shown)`.
    pub(crate) fn live_values_chip(&self) -> (bool, usize) {
        (self.user_settings.live_values, self.line_notes.count(NoteSource::LiveValues))
    }

    /// `STATE livevalues…` lines for the test harness.
    pub(crate) fn live_values_state_lines(&self) -> Vec<String> {
        let root = &self.workspace_root;
        let rel = |p: &Path| p.strip_prefix(root).unwrap_or(p).display().to_string();
        let pending = self.live.scripts.values().filter(|s| matches!(s, Script::Pending)).count();
        let sel = |id: Option<u64>| -> String {
            let b = &self.browser;
            match id {
                Some(id) => b.console.iter().find(|m| m.id == id).map(|m| format!("{:?}", m.text.lines().next().unwrap_or(""))).or_else(|| b.network.iter().find(|e| e.id == id).map(|e| format!("{:?}", e.url.as_deref().unwrap_or("")))).unwrap_or_default(),
                None => "-".into(),
            }
        };
        let mut out = vec![format!(
            "STATE livevalues: on={} page={:?} notes={} sites={} comps={} scripts={} pending={} waiting={} mapped={} unmapped={} hover={:?} browser_tab={:?} console_selected={} net_selected={}",
            self.user_settings.live_values,
            self.live.page,
            self.line_notes.count(NoteSource::LiveValues),
            self.live.files.values().map(|f| f.sites.len()).sum::<usize>(),
            self.live.comps.len(),
            self.live.scripts.len(),
            pending,
            self.live.waiting.values().map(Vec::len).sum::<usize>(),
            self.live.mapped,
            self.live.unmapped,
            self.line_notes.hover,
            self.browser.tab,
            sel(self.browser.selected),
            sel(self.browser.net_selected),
        )];
        let mut scripts: Vec<(&String, &Script)> = self.live.scripts.iter().collect();
        scripts.sort_by(|a, b| a.0.cmp(b.0));
        for (url, s) in scripts {
            let what = match s {
                Script::Pending => "pending".to_string(),
                Script::Failed(e) => format!("failed: {e}"),
                Script::Ready(m) => m.describe(root),
            };
            out.push(format!("STATE livescript: {url} → {what}"));
        }
        for fs in self.live.files.values() {
            for ((line, _), site) in &fs.sites {
                out.push(format!("STATE livesite: {}:{} ×{} from {} ({:?})", rel(&fs.file.path), line + 1, site.count, site.frame, site.text.chars().take(40).collect::<String>()));
            }
        }
        for url in &self.live.skipped {
            out.push(format!("STATE livescript: {url} → skipped"));
        }
        for (id, c) in &self.live.comps {
            let def = match &c.def {
                Def::Unknown => "unknown".to_string(),
                Def::Hint => "resolving hint".to_string(),
                Def::Name => "looking up name".to_string(),
                Def::Missing => "not found".to_string(),
                Def::At { file, line, how } => format!("{}:{} {how}", rel(&file.path), line + 1),
            };
            out.push(format!("STATE livecomp: #{id} {} renders={} peak={}/s def={def} hint=[{}]", c.name, c.count, c.peak, c.hint));
        }
        for (path, src, n) in self.line_notes.all_shown() {
            out.push(format!(
                "STATE linenote: {}:{} [{:?}/{}] {}{}",
                rel(path),
                n.line + 1,
                src,
                n.kind.label(),
                n.text,
                if n.badge.is_empty() { String::new() } else { format!("  {}", n.badge) }
            ));
        }
        out
    }

    /// Test hooks: `livevalues:set:on|off` sets the setting;
    /// `livevalues:js:CODE` runs CODE in the page;
    /// `livevalues:hover:LINE` points at the first note on LINE (1-based)
    /// of the active file; `livevalues:detail:LINE` prints its popup text.
    pub(crate) fn live_values_test_hook(&mut self, rest: &str) {
        let (verb, arg) = rest.split_once(':').unwrap_or((rest, ""));
        match verb {
            "js" => self.web.run_js(arg),
            "set" => {
                let on = arg == "on";
                if self.user_settings.live_values != on {
                    self.user_settings.live_values = on;
                    self.live_values_setting_changed();
                    self.persist_settings();
                }
            }
            "hover" | "click" => {
                let line = arg.parse::<u32>().unwrap_or(1).saturating_sub(1);
                let zone = self.renderer.as_ref().and_then(|r| r.debug_zones().into_iter().find(|z| z.4.starts_with(&format!("LineNote({line}, "))));
                match zone {
                    Some((x, y, w, h, name)) => {
                        eprintln!("SCRIPT   -> {name} at {:.0},{:.0}", x + w * 0.5, y + h * 0.5);
                        self.on_cursor_moved(x + w * 0.5, y + h * 0.5);
                        if verb == "click" {
                            self.on_mouse_input(winit::event::ElementState::Pressed, winit::event::MouseButton::Left);
                            self.on_mouse_input(winit::event::ElementState::Released, winit::event::MouseButton::Left);
                        }
                    }
                    None => eprintln!("SCRIPT ! no line note zone on line {}", line + 1),
                }
            }
            "detail" => {
                let line = arg.parse::<u32>().unwrap_or(1).saturating_sub(1);
                let path = self.active_file().path.clone();
                for (src, n) in self.line_notes.notes_for(&path).into_iter().filter(|(_, n)| n.line == line) {
                    eprintln!("STATE linenote-detail: {:?} line {} {:?}", src, line + 1, n.detail);
                }
            }
            _ => eprintln!("SCRIPT ! unknown livevalues hook {rest:?}"),
        }
        self.request_redraw();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn declarations_are_found_by_name() {
        let src = "import x from 'y';\n\nexport function Counter({ n }) {\n  const [c, set] = useState(0);\n  return <b>{c}</b>;\n}\n\nconst Card: React.FC<P> = (p) => <div/>;\nexport default class Big extends Component {}\n";
        assert_eq!(find_decl(src, "Counter", None), Some(2));
        assert_eq!(find_decl(src, "Card", None), Some(7));
        assert_eq!(find_decl(src, "Big", None), Some(8));
        assert_eq!(find_decl(src, "Missing", None), None);
        // From a line inside the body, upward.
        assert_eq!(find_decl(src, "Counter", Some(4)), Some(2));
        assert_eq!(find_decl(src, "Card", Some(4)), None);
        // A bundler's renamed identifier still finds the original.
        assert_eq!(find_decl(src, "Counter2", None), Some(2));
    }

    #[test]
    fn html_lines_that_run_script() {
        let page = "<!doctype html>\n<html>\n<body onload=\"go()\">\n<script>\n  console.log(1);\n</script>\n<p>hi</p>\n<script src=\"a.js\"></script>\n<button onclick = \"x()\">b</button>\n";
        let runs: Vec<bool> = (0..9).map(|l| html_line_runs_script(page, l)).collect();
        assert_eq!(runs, vec![false, false, true, true, true, true, false, true, true]);
        assert!(!html_line_runs_script(page, 40));
    }

    #[test]
    fn console_keys_match_the_capture_script() {
        let f = Frame { url: "http://localhost:5173/src/App.tsx?t=123".into(), line: 12, col: 3 };
        assert_eq!(console_key(&f), "App.tsx:12");
        let f = Frame { url: "http://127.0.0.1:5500/".into(), line: 4, col: 1 };
        assert_eq!(console_key(&f), "127.0.0.1:4");
    }

    #[test]
    fn events_parse_from_the_page_json() {
        let v: Value = serde_json::from_str(r#"{"t":"log","lvl":"warn","fr":[["http://h/a.js",3,9],["http://h/b.js",1,1]],"v":"{id: 7}","full":"{\n  id: 7\n}","n":4,"h":[[12.5,"{id: 6}","warn"]]}"#).unwrap();
        let ev = parse_event(&v).unwrap();
        assert_eq!(ev.frames.len(), 2);
        assert_eq!((ev.frames[0].line, ev.frames[0].col), (3, 9));
        match ev.payload {
            Payload::Log { level, n, hist, .. } => {
                assert_eq!(level, "warn");
                assert_eq!(n, 4);
                assert_eq!(hist.len(), 1);
            }
            _ => panic!("not a log"),
        }
        // A console call without frames is kept (placed by its text); a
        // request without one isn't.
        let frameless = parse_event(&serde_json::json!({"t":"log","lvl":"log","fr":[],"v":"x","ac":2,"a0":"x"})).unwrap();
        assert_eq!((frameless.frames.len(), frameless.args, frameless.first.as_deref()), (0, 2, Some("x")));
        assert!(parse_event(&serde_json::json!({"t":"net","fr":[]})).is_none());
    }

    #[test]
    fn static_scripts_resolve_directly_and_bundles_through_their_maps() {
        let root = std::env::temp_dir().join(format!("ide2-live-test-{}", std::process::id()));
        std::fs::create_dir_all(root.join("src")).unwrap();
        let root = std::fs::canonicalize(&root).unwrap();
        std::fs::write(root.join("app.js"), "let a = 1;\nconsole.log(a);\n").unwrap();
        std::fs::write(root.join("src/App.tsx"), "export function App() {\n  return <div/>;\n}\n").unwrap();
        // A "bundle" with an inline map: generated line 2 → src/App.tsx line 1.
        use base64::Engine;
        let map = serde_json::json!({"version":3,"sources":["src/App.tsx"],"sourcesContent":["export function App() {\n  return <div/>;\n}\n"],"mappings":"AAAA;AACA"});
        let b64 = base64::engine::general_purpose::STANDARD.encode(map.to_string());
        std::fs::write(root.join("bundle.js"), format!("function App(){{\nreturn jsx('div')}}\n//# sourceMappingURL=data:application/json;base64,{b64}\n")).unwrap();
        let roots = vec![root.clone()];
        let direct = resolve(&format!("file://{}", root.join("app.js").display()), &roots).unwrap();
        let (f, l) = direct.locate(2, 1).unwrap();
        assert_eq!((f.path.clone(), l), (root.join("app.js"), 1));
        let mapped = resolve(&format!("file://{}", root.join("bundle.js").display()), &roots).unwrap();
        let (f, l) = mapped.locate(2, 1).unwrap();
        assert_eq!((f.path.clone(), l), (root.join("src/App.tsx"), 1));
        assert_eq!(find_decl(&f.text, "App", Some(l)), Some(0));
        let _ = std::fs::remove_dir_all(&root);
    }
}
