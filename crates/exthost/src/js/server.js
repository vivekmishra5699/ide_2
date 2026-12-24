// The extension host proper: the protocol with the editor, the state behind
// the `vscode` API (documents, editors, configuration, diagnostics,
// providers), the API namespaces handed to each extension, and activation.
//
// Towards the editor this is a language server (see lib.rs): documents
// arrive as `textDocument/did*`, providers registered by extensions are
// announced with `client/registerCapability` and answered as LSP requests.
// Everything else uses `ide2/*` messages.
(function () {
  'use strict';
  const host = globalThis.__host;
  const T = host.types;
  const { Position, Range, Selection, Uri, Disposable, EventEmitter, CancellationTokenSource, MarkdownString, SnippetString, ThemeColor, ThemeIcon, TextEdit, WorkspaceEdit, Diagnostic, DiagnosticRelatedInformation, Location, CompletionItem, CompletionList, CodeAction, CodeActionKind, RelativePattern, FileSystemError } = T;
  const fs = host.builtin('fs');
  const path = host.builtin('path');
  const tokenNone = host.tokenNone;

  // ============================================================ JSON-RPC
  let nextRequestId = 1;
  const pending = new Map(); // our requests → { resolve, reject }
  const running = new Map(); // the editor's requests → CancellationTokenSource
  const requests = Object.create(null); // method → async (params, token) => result
  const notifications = Object.create(null); // method → (params) => void

  function sendMessage(msg) {
    host.send(JSON.stringify(msg));
  }
  function notify(method, params) {
    sendMessage({ jsonrpc: '2.0', method, params });
  }
  function request(method, params) {
    return new Promise((resolve, reject) => {
      const id = nextRequestId++;
      pending.set(id, { resolve, reject });
      sendMessage({ jsonrpc: '2.0', id, method, params });
    });
  }
  // `IDE2_EXTHOST_WIRE=1`: every message from the editor is logged (short).
  const wire = !!(globalThis.process && globalThis.process.env && globalThis.process.env.IDE2_EXTHOST_WIRE);
  host.dispatch = function (text) {
    if (wire) host.log('<- ' + text.slice(0, 400));
    let msg;
    try {
      msg = JSON.parse(text);
    } catch (e) {
      host.log('extension host: unreadable message: ' + e.message);
      return;
    }
    if (typeof msg.method === 'string') {
      if (msg.id !== undefined && msg.id !== null) handleRequest(msg);
      else handleNotification(msg);
      return;
    }
    const p = pending.get(msg.id);
    if (!p) return;
    pending.delete(msg.id);
    if (msg.error) p.reject(Object.assign(new Error(msg.error.message || 'request failed'), { code: msg.error.code }));
    else p.resolve(msg.result);
  };
  function handleRequest(msg) {
    const handler = requests[msg.method];
    if (!handler) {
      sendMessage({ jsonrpc: '2.0', id: msg.id, error: { code: -32601, message: 'Method not found: ' + msg.method } });
      return;
    }
    const cts = new CancellationTokenSource();
    running.set(msg.id, cts);
    let result;
    try {
      result = Promise.resolve(handler(msg.params || {}, cts.token));
    } catch (e) {
      result = Promise.reject(e);
    }
    result.then(
      (value) => {
        running.delete(msg.id);
        cts.dispose();
        sendMessage({ jsonrpc: '2.0', id: msg.id, result: value === undefined ? null : value });
      },
      (e) => {
        running.delete(msg.id);
        cts.dispose();
        host.log('extension host: ' + msg.method + ' failed: ' + describeError(e));
        sendMessage({ jsonrpc: '2.0', id: msg.id, error: { code: -32603, message: String((e && e.message) || e) } });
      }
    );
  }
  function handleNotification(msg) {
    if (msg.method === '$/cancelRequest') {
      const cts = running.get(msg.params && msg.params.id);
      if (cts) cts.cancel();
      return;
    }
    const handler = notifications[msg.method];
    if (!handler) return;
    try {
      handler(msg.params || {});
    } catch (e) {
      host.log('extension host: ' + msg.method + ' failed: ' + describeError(e));
    }
  }
  function describeError(e) {
    if (!e) return String(e);
    const stack = e.stack ? String(e.stack) : '';
    const head = (e.name && e.name !== 'Error' ? e.name + ': ' : '') + (e.message || String(e));
    return stack ? head + '\n' + stack : head;
  }

  // ============================================================== state
  const state = {
    options: {},
    folders: [], // [{ uri: Uri, name, index }]
    extensions: new Map(), // id (lower case) → Ext
    documents: new Map(), // uri string → TextDocument
    editors: new Map(), // id → TextEditor
    activeEditorId: null,
    started: false,
    windowFocused: true,
    themeKind: 2,
    contexts: Object.create(null),
  };
  host.state = state;

  const events = {};
  for (const name of ['openDoc', 'closeDoc', 'changeDoc', 'saveDoc', 'willSaveDoc', 'activeEditor', 'visibleEditors', 'selection', 'visibleRanges', 'editorOptions', 'config', 'folders', 'diagnostics', 'windowState', 'theme', 'extensions', 'createFiles', 'deleteFiles', 'renameFiles']) {
    events[name] = new EventEmitter();
  }
  const never = () => new Disposable(() => {});

  // ---------------------------------------------------------- converters
  const lspPos = (p) => ({ line: p.line, character: p.character });
  const lspRange = (r) => ({ start: lspPos(r.start), end: lspPos(r.end) });
  const toPos = (p) => new Position(Math.max(0, p.line), Math.max(0, p.character));
  const toRange = (r) => new Range(toPos(r.start), toPos(r.end));
  const uriText = (u) => (typeof u === 'string' ? u : u.toString());
  function parseUri(text) {
    const u = Uri.parse(text);
    u._external = text;
    return u;
  }
  function markdownText(v) {
    if (v === undefined || v === null) return '';
    if (typeof v === 'string') return v;
    if (MarkdownString.isMarkdownString(v)) return v.value;
    if (typeof v.value === 'string' && typeof v.language === 'string') return '```' + v.language + '\n' + v.value + '\n```';
    if (typeof v.value === 'string') return v.value;
    return String(v);
  }
  function lspMarkup(v) {
    if (v === undefined || v === null) return undefined;
    if (typeof v === 'string') return v;
    return { kind: 'markdown', value: markdownText(v) };
  }
  function lspLocation(l) {
    if (!l) return null;
    // LocationLink
    if (l.targetUri) return { uri: uriText(l.targetUri), range: lspRange(l.targetSelectionRange || l.targetRange) };
    return { uri: uriText(l.uri), range: lspRange(l.range || new Range(0, 0, 0, 0)) };
  }
  function lspLocations(v) {
    if (!v) return [];
    return [].concat(v).map(lspLocation).filter(Boolean);
  }
  function lspTextEdit(e) {
    return { range: lspRange(e.range), newText: e.newText };
  }
  function lspDiagnostic(d) {
    const out = { range: lspRange(d.range), message: String(d.message), severity: (d.severity === undefined ? 0 : d.severity) + 1 };
    if (d.source) out.source = String(d.source);
    if (d.code !== undefined && d.code !== null) {
      if (typeof d.code === 'object') {
        out.code = d.code.value;
        if (d.code.target) out.codeDescription = { href: uriText(d.code.target) };
      } else out.code = d.code;
    }
    if (Array.isArray(d.tags) && d.tags.length) out.tags = d.tags;
    if (Array.isArray(d.relatedInformation) && d.relatedInformation.length) {
      out.relatedInformation = d.relatedInformation.map((r) => ({ location: lspLocation(r.location), message: r.message }));
    }
    return out;
  }
  function toDiagnostic(d) {
    const out = new Diagnostic(toRange(d.range), d.message || '', (d.severity || 1) - 1);
    out.source = d.source;
    out.code = d.code;
    if (d.tags) out.tags = d.tags;
    if (Array.isArray(d.relatedInformation)) out.relatedInformation = d.relatedInformation.map((r) => new DiagnosticRelatedInformation(new Location(parseUri(r.location.uri), toRange(r.location.range)), r.message));
    return out;
  }
  /** A value the editor can receive as JSON (arguments of a command). */
  function jsonSafe(value, depth = 0) {
    if (value === null || value === undefined) return null;
    const t = typeof value;
    if (t === 'string' || t === 'number' || t === 'boolean') return value;
    if (t === 'function' || t === 'symbol') return null;
    if (t === 'bigint') return Number(value);
    if (depth > 6) return null;
    if (Uri.isUri(value)) return value.toString();
    if (value instanceof Range) return lspRange(value);
    if (value instanceof Position) return lspPos(value);
    if (Array.isArray(value)) return value.map((v) => jsonSafe(v, depth + 1));
    if (value instanceof Map) return Array.from(value.entries()).map((e) => jsonSafe(e, depth + 1));
    if (value instanceof Set) return Array.from(value).map((e) => jsonSafe(e, depth + 1));
    if (value instanceof TextDocument) return value.uri.toString();
    const out = {};
    for (const k of Object.keys(value)) out[k] = jsonSafe(value[k], depth + 1);
    return out;
  }
  /** Colours, icons and URIs inside decoration options as plain JSON. */
  function plainOptions(value, depth = 0) {
    if (value === null || value === undefined || depth > 5) return undefined;
    if (value instanceof ThemeColor) return { id: value.id };
    if (value instanceof ThemeIcon) return { icon: value.id };
    if (Uri.isUri(value)) return value.scheme === 'file' ? value.fsPath : value.toString();
    if (MarkdownString.isMarkdownString(value)) return value.value;
    if (Array.isArray(value)) return value.map((v) => plainOptions(v, depth + 1));
    if (typeof value === 'object') {
      const out = {};
      for (const k of Object.keys(value)) {
        const v = plainOptions(value[k], depth + 1);
        if (v !== undefined) out[k] = v;
      }
      return out;
    }
    return typeof value === 'function' ? undefined : value;
  }

  // Commands that travel to the editor (a completion's `command`, a code
  // action's, a status bar item's) may carry arguments JSON can't hold —
  // documents, ranges, closures. They stay here; the editor gets a ticket.
  const commandTickets = new Map();
  let nextTicket = 1;
  function ticketFor(command) {
    if (!command || !command.command) return undefined;
    const id = nextTicket++;
    commandTickets.set(id, command);
    if (commandTickets.size > 4000) commandTickets.delete(commandTickets.keys().next().value);
    return { title: String(command.title || ''), command: '_ide2.ticket', arguments: [id] };
  }

  // ========================================================== documents
  const NO_LINES = [0];
  class TextDocument {
    constructor(uri, languageId, version, text) {
      this._uri = typeof uri === 'string' ? parseUri(uri) : uri;
      this._languageId = languageId || 'plaintext';
      this._version = version || 1;
      this._text = text || '';
      this._starts = null;
      this._dirty = false;
      this._closed = false;
      this._managed = false; // open in the editor (kept in sync by it)
    }
    get uri() {
      return this._uri;
    }
    get fileName() {
      return this._uri.fsPath;
    }
    get isUntitled() {
      return this._uri.scheme === 'untitled';
    }
    get languageId() {
      return this._languageId;
    }
    get version() {
      return this._version;
    }
    get isDirty() {
      return this._dirty;
    }
    get isClosed() {
      return this._closed;
    }
    get eol() {
      return this._text.includes('\r\n') ? 2 : 1;
    }
    get encoding() {
      return 'utf8';
    }
    get lineCount() {
      return this._lineStarts().length;
    }
    save() {
      if (!this._managed) return Promise.resolve(false);
      return request('ide2/save', { uri: this._uri.toString() }).then((r) => !!r, () => false);
    }
    _lineStarts() {
      if (this._starts) return this._starts;
      const text = this._text;
      const starts = [0];
      for (let i = 0; i < text.length; i++) {
        const c = text.charCodeAt(i);
        if (c === 10) starts.push(i + 1);
        else if (c === 13) {
          if (text.charCodeAt(i + 1) === 10) i++;
          starts.push(i + 1);
        }
      }
      this._starts = starts.length ? starts : NO_LINES;
      return this._starts;
    }
    /** [start, end) of a line's text, without its line break. */
    _lineSpan(line) {
      const starts = this._lineStarts();
      const start = starts[line];
      let end = line + 1 < starts.length ? starts[line + 1] : this._text.length;
      if (line + 1 < starts.length) {
        if (this._text.charCodeAt(end - 1) === 10) end--;
        if (this._text.charCodeAt(end - 1) === 13) end--;
        if (end < start) end = start;
      }
      return [start, end];
    }
    lineAt(lineOrPosition) {
      const line = typeof lineOrPosition === 'number' ? lineOrPosition : lineOrPosition.line;
      const starts = this._lineStarts();
      if (!(line >= 0) || line >= starts.length || Math.floor(line) !== line) throw new Error('Illegal value for `line`');
      const [start, end] = this._lineSpan(line);
      const text = this._text.slice(start, end);
      const first = /^\s*/.exec(text)[0].length;
      const range = new Range(line, 0, line, text.length);
      return {
        lineNumber: line,
        text,
        range,
        rangeIncludingLineBreak: line + 1 < starts.length ? new Range(line, 0, line + 1, 0) : range,
        firstNonWhitespaceCharacterIndex: first,
        isEmptyOrWhitespace: first === text.length,
      };
    }
    offsetAt(position) {
      const p = this.validatePosition(position);
      return this._lineStarts()[p.line] + p.character;
    }
    positionAt(offset) {
      offset = Math.max(0, Math.min(Math.floor(offset), this._text.length));
      const starts = this._lineStarts();
      let lo = 0;
      let hi = starts.length - 1;
      while (lo < hi) {
        const mid = (lo + hi + 1) >> 1;
        if (starts[mid] <= offset) lo = mid;
        else hi = mid - 1;
      }
      const [start, end] = this._lineSpan(lo);
      return new Position(lo, Math.min(offset, end) - start);
    }
    getText(range) {
      if (!range) return this._text;
      const r = this.validateRange(range);
      return this._text.slice(this.offsetAt(r.start), this.offsetAt(r.end));
    }
    validatePosition(position) {
      const starts = this._lineStarts();
      let line = position.line;
      let character = position.character;
      if (!(line >= 0)) {
        line = 0;
        character = 0;
      } else if (line >= starts.length) {
        line = starts.length - 1;
        character = Infinity;
      }
      const [start, end] = this._lineSpan(line);
      character = !(character >= 0) ? 0 : Math.min(character, end - start);
      if (position instanceof Position && line === position.line && character === position.character) return position;
      return new Position(line, character);
    }
    validateRange(range) {
      const start = this.validatePosition(range.start);
      const end = this.validatePosition(range.end);
      if (range instanceof Range && start === range.start && end === range.end) return range;
      return new Range(start, end);
    }
    getWordRangeAtPosition(position, regex) {
      const p = this.validatePosition(position);
      const [start, end] = this._lineSpan(p.line);
      const text = this._text.slice(start, end);
      let re = regex || host.DEFAULT_WORD;
      if (!re.global) re = new RegExp(re.source, re.flags + 'g');
      re.lastIndex = 0;
      let m;
      while ((m = re.exec(text)) !== null) {
        if (m[0].length === 0) {
          re.lastIndex++;
          continue;
        }
        if (m.index > p.character) break;
        if (m.index + m[0].length >= p.character) return new Range(p.line, m.index, p.line, m.index + m[0].length);
      }
      return undefined;
    }
    /** Apply one LSP content change; returns it as a VS Code change event. */
    _change(change) {
      if (!change.range) {
        const old = this._text;
        const full = new Range(new Position(0, 0), this.positionAt(old.length));
        this._text = change.text;
        this._starts = null;
        return { range: full, rangeOffset: 0, rangeLength: old.length, text: change.text };
      }
      const range = this.validateRange(toRange(change.range));
      const from = this.offsetAt(range.start);
      const to = this.offsetAt(range.end);
      this._text = this._text.slice(0, from) + change.text + this._text.slice(to);
      this._starts = null;
      return { range, rangeOffset: from, rangeLength: to - from, text: change.text };
    }
  }
  host.TextDocument = TextDocument;

  const background = new Map(); // documents opened by extensions, not shown
  function documentFor(uri) {
    const key = uriText(uri);
    return state.documents.get(key) || background.get(key);
  }

  // ============================================================ editors
  let decorationKeys = 0;
  class TextEditor {
    constructor(id, document) {
      this._id = id;
      this._document = document;
      this._selections = [new Selection(0, 0, 0, 0)];
      this._visibleRanges = [new Range(0, 0, 0, 0)];
      this._options = { tabSize: 4, indentSize: 4, insertSpaces: true, cursorStyle: 1, lineNumbers: 1 };
      this._viewColumn = 1;
    }
    get document() {
      return this._document;
    }
    get selection() {
      return this._selections[0];
    }
    set selection(sel) {
      this.selections = [sel];
    }
    get selections() {
      return this._selections;
    }
    set selections(list) {
      if (!Array.isArray(list) || !list.length) throw new Error('Illegal argument: selections');
      this._selections = list.map((s) => (s instanceof Selection ? s : new Selection(s.anchor || s.start, s.active || s.end)));
      notify('ide2/setSelections', { uri: this._document.uri.toString(), selections: this._selections.map((s) => ({ anchor: lspPos(s.anchor), active: lspPos(s.active) })) });
    }
    get visibleRanges() {
      return this._visibleRanges;
    }
    get options() {
      return this._options;
    }
    set options(o) {
      Object.assign(this._options, o);
    }
    get viewColumn() {
      return this._viewColumn;
    }
    edit(callback, _options) {
      const doc = this._document;
      const edits = [];
      const builder = {
        replace(location, value) {
          const range = location instanceof Position ? new Range(location, location) : Range.of(location);
          edits.push({ range: lspRange(range), newText: String(value) });
        },
        insert(position, value) {
          edits.push({ range: lspRange(new Range(position, position)), newText: String(value) });
        },
        delete(range) {
          edits.push({ range: lspRange(Range.of(range)), newText: '' });
        },
        setEndOfLine() {},
      };
      try {
        callback(builder);
      } catch (e) {
        return Promise.reject(e);
      }
      if (!edits.length) return Promise.resolve(true);
      return applyTextEdits(doc.uri.toString(), edits);
    }
    insertSnippet(snippet, location, _options) {
      const targets = location === undefined ? this._selections : [].concat(location);
      const ranges = targets.map((t) => lspRange(t instanceof Position ? new Range(t, t) : Range.of(t)));
      const uri = this._document.uri.toString();
      return request('ide2/insertSnippet', { uri, snippet: snippet.value, ranges }).then(
        (r) => !!r,
        // An editor without snippet insertion: put the text in, without
        // tab stops.
        () => applyTextEdits(uri, ranges.map((range) => ({ range, newText: snippet.value.replace(/\$\{\d+:([^}]*)\}/g, '$1').replace(/\$\d+|\$\{\d+\}/g, '') })))
      );
    }
    setDecorations(type, rangesOrOptions) {
      if (!type || !type.key) return;
      const ranges = (rangesOrOptions || []).map((r) => {
        if (Range.isRange(r)) return { range: lspRange(r) };
        const out = { range: lspRange(r.range) };
        if (r.hoverMessage) out.hover = [].concat(r.hoverMessage).map(markdownText).join('\n\n');
        if (r.renderOptions) out.options = plainOptions(r.renderOptions);
        return out;
      });
      notify('ide2/decorations', { uri: this._document.uri.toString(), key: type.key, ranges });
    }
    revealRange(range, revealType) {
      notify('ide2/reveal', { uri: this._document.uri.toString(), range: lspRange(Range.of(range)), type: revealType || 0 });
    }
    show() {}
    hide() {}
  }
  function applyTextEdits(uri, edits) {
    return request('workspace/applyEdit', { edit: { changes: { [uri]: edits } } }).then(
      (r) => !!(r && r.applied !== false),
      () => false
    );
  }
  function activeEditor() {
    return state.activeEditorId === null ? undefined : state.editors.get(state.activeEditorId);
  }

  notifications['ide2/editors'] = function (params) {
    const activeBefore = activeEditor();
    const seen = new Set();
    let visibleChanged = false;
    for (const e of params.editors || []) {
      const doc = state.documents.get(e.uri);
      if (!doc) continue;
      const id = String(e.id);
      seen.add(id);
      let ed = state.editors.get(id);
      if (!ed || ed._document !== doc) {
        ed = new TextEditor(id, doc);
        state.editors.set(id, ed);
        visibleChanged = true;
      }
      ed._viewColumn = e.viewColumn || 1;
      if (e.options) {
        const before = JSON.stringify(ed._options);
        Object.assign(ed._options, e.options);
        if (ed._options.indentSize === undefined || e.options.tabSize !== undefined) ed._options.indentSize = ed._options.tabSize;
        if (JSON.stringify(ed._options) !== before) events.editorOptions.fire({ textEditor: ed, options: ed._options });
      }
      if (Array.isArray(e.selections) && e.selections.length) {
        const next = e.selections.map((s) => new Selection(toPos(s.anchor), toPos(s.active)));
        const same = next.length === ed._selections.length && next.every((s, i) => s.anchor.isEqual(ed._selections[i].anchor) && s.active.isEqual(ed._selections[i].active));
        if (!same) {
          ed._selections = next;
          events.selection.fire({ textEditor: ed, selections: next, kind: e.kind || undefined });
        }
      }
      if (Array.isArray(e.visibleRanges) && e.visibleRanges.length) {
        const next = e.visibleRanges.map(toRange);
        const same = next.length === ed._visibleRanges.length && next.every((r, i) => r.isEqual(ed._visibleRanges[i]));
        if (!same) {
          ed._visibleRanges = next;
          events.visibleRanges.fire({ textEditor: ed, visibleRanges: next });
        }
      }
    }
    for (const id of Array.from(state.editors.keys())) {
      if (!seen.has(id)) {
        state.editors.delete(id);
        visibleChanged = true;
      }
    }
    if (visibleChanged) events.visibleEditors.fire(Array.from(state.editors.values()));
    const active = params.active === null || params.active === undefined ? null : String(params.active);
    const next = active !== null && state.editors.has(active) ? active : null;
    // The editor id stays "0" while the file in it changes: a different
    // editor object (another document) is a change of active editor too.
    if (next !== state.activeEditorId || activeEditor() !== activeBefore) {
      state.activeEditorId = next;
      events.activeEditor.fire(activeEditor());
    }
  };

  // ====================================================== configuration
  function parseJsonc(text) {
    let out = '';
    let i = 0;
    const n = text.length;
    while (i < n) {
      const c = text[i];
      if (c === '"') {
        let j = i + 1;
        while (j < n && text[j] !== '"') j += text[j] === '\\' ? 2 : 1;
        out += text.slice(i, j + 1);
        i = j + 1;
      } else if (c === '/' && text[i + 1] === '/') {
        while (i < n && text[i] !== '\n') i++;
      } else if (c === '/' && text[i + 1] === '*') {
        const end = text.indexOf('*/', i + 2);
        i = end === -1 ? n : end + 2;
      } else {
        out += c;
        i++;
      }
    }
    return JSON.parse(out.replace(/,(\s*[}\]])/g, '$1'));
  }
  function readSettingsFile(file) {
    if (!file) return {};
    const text = host.readTextOrNull(file);
    if (text === null || !text.trim()) return {};
    try {
      const v = parseJsonc(text);
      return v && typeof v === 'object' && !Array.isArray(v) ? v : {};
    } catch (e) {
      host.log('extension host: ' + file + ': ' + e.message);
      return {};
    }
  }
  const isPlain = (v) => v !== null && typeof v === 'object' && !Array.isArray(v);
  function deepClone(v) {
    if (Array.isArray(v)) return v.map(deepClone);
    if (isPlain(v)) {
      const o = {};
      for (const k of Object.keys(v)) o[k] = deepClone(v[k]);
      return o;
    }
    return v;
  }
  /** Put `value` at the dotted `key` inside `tree`. */
  function addToTree(tree, key, value) {
    const parts = key.split('.');
    let node = tree;
    for (let i = 0; i < parts.length - 1; i++) {
      const p = parts[i];
      if (!isPlain(node[p])) node[p] = {};
      node = node[p];
    }
    const last = parts[parts.length - 1];
    if (isPlain(value) && isPlain(node[last])) mergeInto(node[last], value);
    else node[last] = deepClone(value);
  }
  function mergeInto(target, source) {
    for (const k of Object.keys(source)) {
      if (isPlain(source[k]) && isPlain(target[k])) mergeInto(target[k], source[k]);
      else target[k] = deepClone(source[k]);
    }
  }
  /** A settings file's flat keys as a tree; `[lang]` blocks kept apart. */
  function layerOf(flat) {
    const tree = {};
    const languages = {};
    for (const key of Object.keys(flat)) {
      const m = /^\[(.+)\]$/.exec(key);
      if (m && isPlain(flat[key])) {
        for (const lang of m[1].split('][')) {
          languages[lang] = languages[lang] || {};
          for (const k of Object.keys(flat[key])) addToTree(languages[lang], k, flat[key][k]);
        }
      } else addToTree(tree, key, flat[key]);
    }
    return { tree, languages };
  }
  function lookup(tree, key) {
    if (!key) return tree;
    let node = tree;
    for (const p of key.split('.')) {
      if (!isPlain(node) || !(p in node)) return undefined;
      node = node[p];
    }
    return node;
  }
  const config = {
    // `ide2User` / `ide2Project`: extension keys from the editor's own
    // settings.json and the project's .ide2/settings.json (the editor sends
    // them, project keys already filtered); `user` is the older
    // extensions/settings.json, `workspace` the project's .vscode/settings.json.
    layers: { defaults: layerOf({}), editor: layerOf({}), ide2User: layerOf({}), user: layerOf({}), ide2Project: layerOf({}), workspace: layerOf({}), overrides: layerOf({}) },
    // Parts of keys a project may not set (a program, a path, arguments…).
    denyParts: [],
    ignored: [],
    flat: { user: {}, overrides: {} },
    merged: new Map(), // language id ('' = none) → tree
    files: { user: null, workspace: null, overrides: null },
    stamps: {},
  };
  const LAYER_ORDER = ['defaults', 'editor', 'ide2User', 'user', 'ide2Project', 'workspace', 'overrides'];
  /** Whether a project's settings file may set `key`: no part after the
   *  extension's name may contain a denied word (`eslint.nodePath`), the
   *  editor's rule (`ext_key_allowed_in_project`). */
  function projectKeyAllowed(key) {
    const parts = String(key).toLowerCase().split('.').slice(1);
    return !parts.some((seg) => config.denyParts.some((p) => seg.includes(p)));
  }
  /** A project's own settings without what it may not set. */
  function filterProject(flat) {
    const out = {};
    for (const k of Object.keys(flat)) {
      if (/^\[.+\]$/.test(k) && isPlain(flat[k])) {
        const inner = filterProject(flat[k]);
        if (Object.keys(inner).length) out[k] = inner;
      } else if (projectKeyAllowed(k)) out[k] = flat[k];
      else if (!config.ignored.includes(k)) {
        config.ignored.push(k);
        host.log('extension host: .vscode/settings.json: ignored "' + k + '" (a project may not set it)');
      }
    }
    return out;
  }
  function setEditorLayers(l) {
    if (!isPlain(l)) return;
    if (Array.isArray(l.denyParts)) config.denyParts = l.denyParts.map((p) => String(p).toLowerCase());
    config.layers.ide2User = layerOf(isPlain(l.user) ? l.user : {});
    config.layers.ide2Project = layerOf(isPlain(l.project) ? l.project : {});
  }
  function mergedTree(languageId) {
    const key = languageId || '';
    let tree = config.merged.get(key);
    if (tree) return tree;
    tree = {};
    for (const name of LAYER_ORDER) mergeInto(tree, config.layers[name].tree);
    if (languageId) for (const name of LAYER_ORDER) if (config.layers[name].languages[languageId]) mergeInto(tree, config.layers[name].languages[languageId]);
    config.merged.set(key, tree);
    return tree;
  }
  function flatten(tree, prefix, out) {
    for (const k of Object.keys(tree)) {
      const key = prefix ? prefix + '.' + k : k;
      if (isPlain(tree[k])) flatten(tree[k], key, out);
      else out[key] = JSON.stringify(tree[k]);
    }
    return out;
  }
  function loadDefaults() {
    const flat = {};
    for (const ext of state.extensions.values()) {
      const c = ext.pkg.contributes && ext.pkg.contributes.configuration;
      for (const section of [].concat(c || [])) {
        const props = section && section.properties;
        if (!isPlain(props)) continue;
        for (const key of Object.keys(props)) {
          const p = props[key];
          if (!isPlain(p)) continue;
          if ('default' in p) flat[key] = p.default;
          else if (p.type === 'object') flat[key] = {};
          else if (p.type === 'array') flat[key] = [];
          else if (p.type === 'boolean') flat[key] = false;
          else if (p.type === 'string') flat[key] = '';
          else if (p.type === 'number' || p.type === 'integer') flat[key] = 0;
          else flat[key] = null;
        }
      }
      const d = ext.pkg.contributes && ext.pkg.contributes.configurationDefaults;
      if (isPlain(d)) for (const key of Object.keys(d)) flat[key] = isPlain(flat[key]) && isPlain(d[key]) ? Object.assign({}, flat[key], d[key]) : d[key];
    }
    config.layers.defaults = layerOf(flat);
  }
  function stampOf(file) {
    if (!file) return '';
    const st = host.statOrNull(file, true);
    return st ? st.mtimeMs + ':' + st.size : '';
  }
  /** Re-read the settings files; fires the change event when values differ. */
  function reloadConfiguration(force) {
    const stamps = { user: stampOf(config.files.user), workspace: stampOf(config.files.workspace), overrides: stampOf(config.files.overrides) };
    if (!force && stamps.user === config.stamps.user && stamps.workspace === config.stamps.workspace && stamps.overrides === config.stamps.overrides) return;
    config.stamps = stamps;
    const before = configSnapshot();
    config.flat.user = readSettingsFile(config.files.user);
    config.flat.overrides = readSettingsFile(config.files.overrides);
    config.layers.user = layerOf(config.flat.user);
    config.layers.workspace = layerOf(filterProject(readSettingsFile(config.files.workspace)));
    config.layers.overrides = layerOf(config.flat.overrides);
    config.merged.clear();
    fireConfigChange(before);
  }
  function configSnapshot() {
    const snap = { '': flatten(mergedTree(''), '', {}) };
    for (const name of LAYER_ORDER) for (const lang of Object.keys(config.layers[name].languages)) if (!snap[lang]) snap[lang] = flatten(mergedTree(lang), '', {});
    return snap;
  }
  function fireConfigChange(before) {
    if (!state.started) return;
    const after = configSnapshot();
    const changed = new Set();
    for (const lang of new Set([...Object.keys(before), ...Object.keys(after)])) {
      const a = before[lang] || {};
      const b = after[lang] || {};
      for (const k of new Set([...Object.keys(a), ...Object.keys(b)])) if (a[k] !== b[k]) changed.add(k);
    }
    if (!changed.size) return;
    const keys = Array.from(changed);
    events.config.fire({
      affectsConfiguration(section) {
        return keys.some((k) => k === section || k.startsWith(section + '.') || section.startsWith(k + '.'));
      },
    });
  }
  function scopeLanguage(scope) {
    if (!scope) return undefined;
    if (scope instanceof TextDocument) return scope.languageId;
    if (typeof scope.languageId === 'string') return scope.languageId;
    const uri = Uri.isUri(scope) ? scope : scope.uri;
    if (uri) {
      const doc = documentFor(uri);
      if (doc) return doc.languageId;
    }
    return undefined;
  }
  function getConfiguration(section, scope) {
    const languageId = scopeLanguage(scope);
    const tree = mergedTree(languageId);
    const base = section ? lookup(tree, section) : tree;
    const full = (key) => (section ? (key ? section + '.' + key : section) : key);
    const result = {};
    if (isPlain(base)) for (const k of Object.keys(base)) result[k] = deepClone(base[k]);
    const methods = {
      get(key, defaultValue) {
        const v = lookup(mergedTree(languageId), full(key));
        return v === undefined ? defaultValue : deepClone(v);
      },
      has(key) {
        return lookup(mergedTree(languageId), full(key)) !== undefined;
      },
      inspect(key) {
        const k = full(key);
        const of = (name) => {
          const v = lookup(config.layers[name].tree, k);
          return v === undefined ? undefined : deepClone(v);
        };
        const lang = (name) => {
          const l = languageId && config.layers[name].languages[languageId];
          const v = l ? lookup(l, k) : undefined;
          return v === undefined ? undefined : deepClone(v);
        };
        const editorValue = of('editor');
        const overrides = of('overrides');
        const ws = of('workspace');
        return {
          key: k,
          defaultValue: of('defaults'),
          globalValue: of('user') !== undefined ? of('user') : of('ide2User') !== undefined ? of('ide2User') : editorValue,
          workspaceValue: overrides !== undefined ? overrides : ws !== undefined ? ws : of('ide2Project'),
          workspaceFolderValue: undefined,
          defaultLanguageValue: lang('defaults'),
          globalLanguageValue: lang('user') !== undefined ? lang('user') : lang('ide2User'),
          workspaceLanguageValue: lang('overrides') !== undefined ? lang('overrides') : lang('workspace') !== undefined ? lang('workspace') : lang('ide2Project'),
          workspaceFolderLanguageValue: undefined,
          languageIds: languageId ? [languageId] : undefined,
        };
      },
      update(key, value, target, overrideInLanguage) {
        const k = full(key);
        const global = target === true || target === 1 || !config.files.overrides;
        const language = overrideInLanguage && languageId ? languageId : undefined;
        // The editor writes it into its own settings files: global → the
        // user's settings.json, workspace → the project's
        // .ide2/settings.json (refused for keys a project may not set). The
        // editor then sends the new layers back.
        return request('ide2/updateSetting', { key: k, value: value === undefined ? null : jsonSafe(value), target: global ? 'user' : 'project', language }).then(
          (r) => {
            if (r && r.ok) {
              const layer = global ? 'ide2User' : 'ide2Project';
              // The layer as a flat object again (values as they are).
              const flatOf = (tree, prefix, out) => {
                for (const t of Object.keys(tree)) {
                  const name = prefix ? prefix + '.' + t : t;
                  if (isPlain(tree[t])) flatOf(tree[t], name, out);
                  else out[name] = tree[t];
                }
                return out;
              };
              const flat = flatOf(config.layers[layer].tree, '', {});
              for (const lang of Object.keys(config.layers[layer].languages)) flat['[' + lang + ']'] = flatOf(config.layers[layer].languages[lang], '', {});
              const bag = language ? (flat['[' + language + ']'] = flat['[' + language + ']'] || {}) : flat;
              if (value === undefined) delete bag[k];
              else bag[k] = deepClone(value);
              const before = configSnapshot();
              config.layers[layer] = layerOf(flat);
              config.merged.clear();
              fireConfigChange(before);
              return undefined;
            }
            return writeHostFile();
          },
          () => writeHostFile()
        );
        function writeHostFile() {
        // No editor to write it (tests): global → extensions/settings.json;
        // anything narrower → a per-workspace file the editor owns (the
        // project's own .vscode/settings.json is never rewritten).
        const which = global ? 'user' : 'overrides';
        const file = config.files[which];
        if (!file) return Promise.reject(new Error('Settings cannot be written: no settings file'));
        const flat = config.flat[which];
        let bag = flat;
        if (overrideInLanguage && languageId) {
          const block = '[' + languageId + ']';
          if (!isPlain(flat[block])) flat[block] = {};
          bag = flat[block];
        }
        if (value === undefined) delete bag[k];
        else bag[k] = deepClone(value);
        try {
          fs.mkdirSync(path.dirname(file), { recursive: true });
          fs.writeFileSync(file, JSON.stringify(flat, null, 2) + '\n');
        } catch (e) {
          return Promise.reject(e);
        }
        reloadConfiguration(true);
        notify('ide2/configurationChanged', { key: k, target: which });
        return Promise.resolve();
        }
      },
    };
    for (const name of Object.keys(methods)) Object.defineProperty(result, name, { value: methods[name], enumerable: false, writable: true, configurable: true });
    return result;
  }

  // ===================================================== cost accounting
  // What the editor's Resource Meter can honestly say per extension when
  // all of them share one runtime: CPU time of the JavaScript thread spent
  // in its code (its activation, and each command, provider, event listener
  // and timer the host calls into), how many such calls, and how much the
  // process grew while its code loaded (an estimate). Work an extension
  // does after an `await` runs as a promise job: it is not attributed and
  // stays in the host's own total (`ide2/costs` reports both).
  let currentExt = null;
  let reportedExt = null; // what the watchdog was last told (watchdog.rs)
  function runAs(ext, kind, fn, self, args) {
    if (!ext || currentExt === ext) return fn.apply(self, args);
    const prev = currentExt;
    currentExt = ext;
    if (reportedExt !== ext) {
      reportedExt = ext;
      host.running(ext.id);
    }
    const t0 = host.cpuNow();
    try {
      return fn.apply(self, args);
    } finally {
      const dt = host.cpuNow() - t0;
      currentExt = prev;
      ext.cost.cpuMs += dt;
      ext.cost[kind] += 1;
      // Another extension's code called into this one: not its own time.
      if (prev) prev.cost.cpuMs -= dt;
    }
  }
  // The provider object as the host sees it: its methods run as `ext`'s
  // code (with the original object as `this`).
  function meteredProvider(ext, provider) {
    if (!provider || (typeof provider !== 'object' && typeof provider !== 'function')) return provider;
    const wrapped = new Map();
    return new Proxy(provider, {
      get(t, prop) {
        const v = Reflect.get(t, prop, t);
        if (typeof v !== 'function' || prop === 'constructor') return v;
        // A frozen method must come back as itself (proxy invariant).
        const own = Object.getOwnPropertyDescriptor(t, prop);
        if (own && !own.configurable && !own.writable) return v;
        let w = wrapped.get(v);
        if (!w) {
          w = function (...args) {
            return runAs(ext, 'requests', v, t, args);
          };
          wrapped.set(v, w);
        }
        return w;
      },
    });
  }
  // Timers set while an extension's code runs belong to that extension.
  for (const name of ['setTimeout', 'setInterval', 'setImmediate']) {
    const original = globalThis[name];
    if (typeof original !== 'function') continue;
    globalThis[name] = function (fn, ...rest) {
      const ext = currentExt;
      if (!ext || typeof fn !== 'function') return original.call(this, fn, ...rest);
      return original.call(
        this,
        function (...a) {
          return runAs(ext, 'timers', fn, this, a);
        },
        ...rest
      );
    };
  }
  function costOf(ext) {
    const c = ext.cost;
    return { cpuMs: Math.max(0, Math.round(c.cpuMs * 100) / 100), activationCpuMs: Math.round(c.activationCpuMs * 100) / 100, loadBytes: c.loadBytes, commands: c.commands, requests: c.requests, events: c.events, timers: c.timers };
  }

  // ========================================================= extensions
  class Ext {
    constructor(info) {
      this.dir = info.dir;
      this.pkg = info.pkg;
      this.name = String(info.pkg.name || path.basename(info.dir));
      this.publisher = String(info.pkg.publisher || 'undefined_publisher');
      this.identifier = this.publisher + '.' + this.name; // as written in package.json
      this.id = this.identifier.toLowerCase();
      this.displayName = info.displayName || this.name;
      this.main = typeof info.pkg.main === 'string' && info.pkg.main ? info.pkg.main : null;
      this.state = 'idle'; // idle | activating | active | failed | disabled
      this.error = null;
      this.exports = undefined;
      this.module = null;
      this.context = null;
      this.api = null;
      this.promise = null;
      this.activationMs = 0;
      this.activatedBy = '';
      this.missing = new Set(); // features it asked for that don't exist here
      this.owned = []; // disposables for everything it registered
      this.events = activationEventsOf(info.pkg);
      // Measured costs (see `runAs`); `loadBytes` is an estimate.
      this.cost = { cpuMs: 0, activationCpuMs: 0, loadBytes: null, activations: 0, commands: 0, requests: 0, events: 0, timers: 0 };
    }
  }
  function activationEventsOf(pkg) {
    const out = new Set(Array.isArray(pkg.activationEvents) ? pkg.activationEvents.filter((e) => typeof e === 'string') : []);
    const c = isPlain(pkg.contributes) ? pkg.contributes : {};
    // What VS Code derives from the manifest since 1.74.
    for (const cmd of [].concat(c.commands || [])) if (cmd && cmd.command) out.add('onCommand:' + cmd.command);
    for (const lang of [].concat(c.languages || [])) if (lang && lang.id) out.add('onLanguage:' + lang.id);
    for (const ce of [].concat(c.customEditors || [])) if (ce && ce.viewType) out.add('onCustomEditor:' + ce.viewType);
    if (isPlain(c.views)) for (const k of Object.keys(c.views)) for (const v of [].concat(c.views[k] || [])) if (v && v.id) out.add('onView:' + v.id);
    for (const a of [].concat(c.authentication || [])) if (a && a.id) out.add('onAuthenticationRequest:' + a.id);
    for (const t of [].concat(c.taskDefinitions || [])) if (t && t.type) out.add('onTaskType:' + t.type);
    return Array.from(out);
  }
  function readExtension(info) {
    const text = host.readTextOrNull(path.join(info.dir, 'package.json'));
    if (text === null) return null;
    let pkg;
    try {
      pkg = JSON.parse(text.charCodeAt(0) === 0xfeff ? text.slice(1) : text);
    } catch (e) {
      host.log('extension host: ' + info.dir + '/package.json: ' + e.message);
      return null;
    }
    if (!isPlain(pkg)) return null;
    // `%key%` strings come from package.nls.json.
    const nlsText = host.readTextOrNull(path.join(info.dir, 'package.nls.json'));
    if (nlsText !== null) {
      try {
        const nls = JSON.parse(nlsText.charCodeAt(0) === 0xfeff ? nlsText.slice(1) : nlsText);
        const tr = (v) => {
          if (typeof v === 'string') {
            const m = /^%([^%]+)%$/.exec(v);
            if (m && m[1] in nls) return typeof nls[m[1]] === 'string' ? nls[m[1]] : (nls[m[1]] && nls[m[1]].message) || v;
            return v;
          }
          if (Array.isArray(v)) return v.map(tr);
          if (isPlain(v)) {
            for (const k of Object.keys(v)) v[k] = tr(v[k]);
            return v;
          }
          return v;
        };
        tr(pkg);
      } catch (e) {
        /* strings stay as placeholders */
      }
    }
    return new Ext({ dir: info.dir, pkg, displayName: typeof pkg.displayName === 'string' ? pkg.displayName : undefined });
  }

  let statusTimer = null;
  function pushStatus() {
    if (statusTimer !== null) return;
    statusTimer = setTimeout(() => {
      statusTimer = null;
      notify('ide2/extensions', { extensions: Array.from(state.extensions.values()).map(statusOf), memory: host.memory() });
    }, 30);
  }
  function statusOf(ext) {
    return {
      id: ext.id,
      state: ext.main ? ext.state : 'data',
      error: ext.error,
      activationMs: ext.activationMs,
      activatedBy: ext.activatedBy,
      missing: Array.from(ext.missing),
    };
  }
  function miss(ext, feature) {
    if (ext && !ext.missing.has(feature)) {
      ext.missing.add(feature);
      pushStatus();
    }
  }

  function activate(ext, reason) {
    if (ext.promise) return ext.promise;
    if (!ext.main) {
      ext.state = 'active';
      return (ext.promise = Promise.resolve(undefined));
    }
    ext.state = 'activating';
    ext.activatedBy = reason;
    pushStatus();
    const started = host.now();
    ext.promise = (async () => {
      // Extensions it depends on come first.
      for (const dep of [].concat(ext.pkg.extensionDependencies || [])) {
        const d = state.extensions.get(String(dep).toLowerCase());
        if (d && d !== ext) await activate(d, 'dependency of ' + ext.id).catch(() => {});
      }
      // Each extension loads in a turn of its own: messages from the
      // editor are answered in between, and the runaway-code clock counts
      // one extension's load, not all of them added up.
      await new Promise((resolve) => setTimeout(resolve, 0));
      host.turn();
      // Loading and the synchronous part of `activate` run as the
      // extension's code; the process's growth over them is its estimate.
      const bytes0 = host.footprint();
      const cpu0 = host.cpuNow();
      let result;
      try {
        result = runAs(ext, 'activations', () => {
          ext.api = createApi(ext);
          ext.context = createContext(ext);
          const loaded = host.loadExtensionMain(ext.main, { vscode: ext.api, root: ext.dir });
          const go = (mod) => {
            ext.module = mod;
            host.turn();
            return mod && typeof mod.activate === 'function' ? mod.activate.call(mod, ext.context) : mod;
          };
          // An ES module main arrives as a promise of its namespace.
          if (loaded && typeof loaded.then === 'function' && !(loaded && typeof loaded.activate === 'function')) return loaded.then((mod) => runAs(ext, 'activations', () => go(mod)));
          return go(loaded);
        });
      } finally {
        ext.cost.activationCpuMs += host.cpuNow() - cpu0;
        const grew = host.footprint() - bytes0;
        ext.cost.loadBytes = (ext.cost.loadBytes || 0) + Math.max(0, grew);
      }
      ext.exports = await result;
      ext.state = 'active';
      ext.activationMs = Math.round(host.now() - started);
      pushStatus();
      scheduleContributions();
      events.extensions.fire();
      return ext.exports;
    })().catch((e) => {
      ext.state = 'failed';
      ext.error = describeError(e).split('\n').slice(0, 6).join('\n');
      ext.activationMs = Math.round(host.now() - started);
      host.log('extension host: activating ' + ext.id + ' failed: ' + describeError(e));
      pushStatus();
      throw e;
    });
    // A failed activation is reported through the status; it must not
    // become an unhandled rejection for callers that don't wait.
    ext.promise.catch(() => {});
    return ext.promise;
  }
  function activateByEvent(event) {
    const jobs = [];
    for (const ext of state.extensions.values()) {
      if (ext.promise || !ext.main || ext.state === 'disabled') continue;
      if (ext.events.includes(event) || (event.startsWith('onLanguage:') && ext.events.includes('onLanguage'))) jobs.push(activate(ext, event).catch(() => {}));
    }
    return jobs.length ? Promise.all(jobs) : Promise.resolve();
  }
  async function deactivate(ext) {
    try {
      if (ext.module && typeof ext.module.deactivate === 'function') await ext.module.deactivate();
    } catch (e) {
      host.log('extension host: deactivating ' + ext.id + ': ' + describeError(e));
    }
    const list = ext.owned.splice(0).concat(ext.context ? ext.context.subscriptions.splice(0) : []);
    for (const d of list) {
      try {
        if (d && typeof d.dispose === 'function') d.dispose();
      } catch (e) {
        /* an extension's dispose threw: keep going */
      }
    }
    flushMementos(ext);
    ext.state = 'idle';
    ext.promise = null;
    ext.module = null;
    ext.exports = undefined;
    host.unloadModulesUnder(ext.dir);
  }

  function startExtensions() {
    state.started = true;
    const eager = [activateByEvent('*')];
    // `workspaceContains:` patterns, checked once against the tree.
    const wanted = [];
    for (const ext of state.extensions.values()) {
      if (ext.promise || !ext.main) continue;
      for (const ev of ext.events) if (ev.startsWith('workspaceContains:')) wanted.push([ext, ev]);
    }
    if (wanted.length && state.folders.length) {
      const files = host.listFiles(state.folders[0].uri.fsPath, 20000, true);
      for (const [ext, ev] of wanted) {
        if (ext.promise) continue;
        const pattern = ev.slice('workspaceContains:'.length);
        const hit = /[*?{[]/.test(pattern) ? files.some((f) => host.globToRegExp(pattern).test(f)) : host.statOrNull(path.join(state.folders[0].uri.fsPath, pattern), true) !== null;
        if (hit) eager.push(activate(ext, ev).catch(() => {}));
      }
    }
    for (const doc of state.documents.values()) activateByEvent('onLanguage:' + doc.languageId);
    // Extensions that start "when startup has finished" wait for the eager
    // ones, but (as in VS Code) for 10 s at most: one whose activation
    // never completes must not keep all the others from starting.
    Promise.race([Promise.all(eager), new Promise((resolve) => setTimeout(resolve, 10000))]).then(() => activateByEvent('onStartupFinished'));
    pushStatus();
    // The manifests are enough for containers, views and keybindings.
    scheduleContributions();
  }

  // ----------------------------------------------------------- storage
  const mementos = new Set();
  function memento(file) {
    let data = null;
    let timer = null;
    const load = () => {
      if (data === null) {
        const text = host.readTextOrNull(file);
        try {
          data = text ? JSON.parse(text) : {};
        } catch (e) {
          data = {};
        }
        if (!isPlain(data)) data = {};
      }
      return data;
    };
    const m = {
      _file: file,
      _flush() {
        if (timer === null) return;
        clearTimeout(timer);
        timer = null;
        try {
          fs.mkdirSync(path.dirname(file), { recursive: true });
          fs.writeFileSync(file, JSON.stringify(data));
        } catch (e) {
          host.log('extension host: could not save ' + file + ': ' + e.message);
        }
      },
      get(key, defaultValue) {
        const v = load()[key];
        return v === undefined ? defaultValue : deepClone(v);
      },
      update(key, value) {
        load();
        if (value === undefined) delete data[key];
        else data[key] = jsonSafe(value);
        if (timer === null) timer = setTimeout(() => m._flush(), 150);
        return Promise.resolve();
      },
      keys() {
        return Object.keys(load());
      },
      setKeysForSync() {},
    };
    mementos.add(m);
    return m;
  }
  function flushMementos(ext) {
    for (const m of mementos) if (!ext || m._file.includes('/' + ext.id + '/')) m._flush();
  }
  function createContext(ext) {
    const globalDir = path.join(state.options.globalStorage || path.join(ext.dir, '.storage'), ext.id);
    const workspaceDir = state.options.workspaceStorage ? path.join(state.options.workspaceStorage, ext.id) : undefined;
    // Secrets live in the editor's store (the Keychain; a file in test
    // runs) through `ide2/secret`. A host without an editor that answers
    // (tests) keeps the old per-extension file, which is also where values
    // stored before this are found once and moved.
    const legacy = memento(path.join(globalDir, 'secrets.json'));
    const secretChange = new EventEmitter();
    const askSecret = (op, key, value) => request('ide2/secret', { op, extension: ext.id, key: String(key), value }).then((r) => (r && r.ok ? r : null), () => null);
    const secrets = {
      get: async (key) => {
        const r = await askSecret('get', key);
        if (!r) return legacy.get(key);
        if (r.value !== undefined && r.value !== null) return r.value;
        const old = legacy.get(key);
        if (old !== undefined && (await askSecret('store', key, String(old)))) await legacy.update(key, undefined);
        return old;
      },
      store: async (key, value) => {
        if (!(await askSecret('store', key, String(value)))) await legacy.update(key, value);
        secretChange.fire({ key });
      },
      delete: async (key) => {
        await askSecret('delete', key);
        await legacy.update(key, undefined);
        secretChange.fire({ key });
      },
      keys: async () => {
        const r = await askSecret('keys');
        const own = r && Array.isArray(r.keys) ? r.keys : [];
        return Array.from(new Set(own.concat(legacy.keys())));
      },
    };
    const envCollection = () => ({
      persistent: true,
      description: undefined,
      replace() {},
      append() {},
      prepend() {},
      get() {
        return undefined;
      },
      forEach() {},
      delete() {},
      clear() {},
      getScoped() {
        return envCollection();
      },
      [Symbol.iterator]: function* () {},
    });
    return {
      subscriptions: [],
      workspaceState: memento(path.join(workspaceDir || globalDir, 'workspace-state.json')),
      globalState: memento(path.join(globalDir, 'state.json')),
      secrets: {
        get: secrets.get,
        store: secrets.store,
        delete: secrets.delete,
        keys: secrets.keys,
        onDidChange: secretChange.event,
      },
      extensionUri: Uri.file(ext.dir),
      extensionPath: ext.dir,
      environmentVariableCollection: envCollection(),
      asAbsolutePath: (rel) => path.join(ext.dir, rel),
      storageUri: workspaceDir ? Uri.file(workspaceDir) : undefined,
      storagePath: workspaceDir,
      globalStorageUri: Uri.file(globalDir),
      globalStoragePath: globalDir,
      logUri: Uri.file(path.join(globalDir, 'logs')),
      logPath: path.join(globalDir, 'logs'),
      extensionMode: 1,
      extension: extensionObject(ext),
      languageModelAccessInformation: { onDidChange: never, canSendRequest: () => undefined },
    };
  }
  function extensionObject(ext) {
    return {
      id: ext.identifier,
      extensionUri: Uri.file(ext.dir),
      extensionPath: ext.dir,
      get isActive() {
        return ext.state === 'active';
      },
      packageJSON: ext.pkg,
      extensionKind: 1,
      get exports() {
        return ext.exports;
      },
      activate: () => activate(ext, 'api'),
    };
  }

  // ============================================================ commands
  const commands = new Map(); // id → { run, ext }
  let commandsTimer = null;
  function pushCommands() {
    if (commandsTimer !== null) return;
    commandsTimer = setTimeout(() => {
      commandsTimer = null;
      notify('ide2/commands', { commands: Array.from(commands.keys()).filter((id) => !id.startsWith('_')) });
    }, 20);
  }
  async function runCommand(id, args) {
    if (id === '_ide2.ticket') {
      const c = commandTickets.get(args[0]);
      if (!c) return undefined;
      return runCommand(c.command, c.arguments || []);
    }
    if (!commands.has(id)) await activateByEvent('onCommand:' + id);
    const entry = commands.get(id);
    if (entry) return entry.run(...args);
    if (id in builtinCommands) return builtinCommands[id](...args);
    // Showing a contributed container or view, or the side bar.
    if (viewCommand(id)) return undefined;
    // The editor's own commands (save, format, toggle a panel…).
    let reply;
    try {
      reply = await request('ide2/executeCommand', { command: id, arguments: jsonSafe(args) });
    } catch (e) {
      reply = null;
    }
    if (!reply || !reply.ok) throw new Error("command '" + id + "' not found");
    return reply.value === null ? undefined : reply.value;
  }
  const providerCommand = (kind, call, merge) => async (uri, ...rest) => {
    const doc = await openDocument(uri);
    const results = [];
    for (const p of providersFor(kind, doc)) {
      try {
        const r = await call(p.provider, doc, ...rest);
        if (r !== undefined && r !== null) results.push(r);
      } catch (e) {
        host.log('extension host: ' + kind + ' provider: ' + describeError(e));
      }
    }
    return merge ? merge(results) : results.flat();
  };
  const builtinCommands = {
    setContext(key, value) {
      state.contexts[key] = value;
      notify('ide2/setContext', { key: String(key), value: jsonSafe(value) });
      scheduleContributions();
    },
    'vscode.open': (uri, options) => {
      const u = typeof uri === 'string' ? Uri.parse(uri) : uri;
      if (u.scheme === 'http' || u.scheme === 'https' || u.scheme === 'mailto') return request('ide2/openExternal', { uri: u.toString() }).then(() => undefined);
      return showDocument(u, options).then(() => undefined);
    },
    'vscode.executeFormatDocumentProvider': providerCommand('formatting', (p, doc, options) => p.provideDocumentFormattingEdits(doc, options || { tabSize: 4, insertSpaces: true }, tokenNone), (r) => r[0] || []),
    'vscode.executeDocumentSymbolProvider': providerCommand('documentSymbol', (p, doc) => p.provideDocumentSymbols(doc, tokenNone), (r) => r[0] || []),
    'vscode.executeHoverProvider': providerCommand('hover', (p, doc, pos) => p.provideHover(doc, pos, tokenNone)),
    'vscode.executeDefinitionProvider': providerCommand('definition', (p, doc, pos) => p.provideDefinition(doc, pos, tokenNone)),
    'vscode.executeReferenceProvider': providerCommand('references', (p, doc, pos) => p.provideReferences(doc, pos, { includeDeclaration: true }, tokenNone)),
    'vscode.executeCompletionItemProvider': providerCommand(
      'completion',
      (p, doc, pos, ch) => p.provideCompletionItems(doc, pos, tokenNone, { triggerKind: ch ? 1 : 0, triggerCharacter: ch }),
      (r) => new CompletionList(r.flatMap((x) => (Array.isArray(x) ? x : x.items || [])), false)
    ),
    'vscode.executeCodeActionProvider': providerCommand('codeAction', (p, doc, range) => p.provideCodeActions(doc, range, { diagnostics: [], only: undefined, triggerKind: 1 }, tokenNone)),
    'vscode.executeDocumentColorProvider': providerCommand('color', (p, doc) => p.provideDocumentColors(doc, tokenNone)),
  };

  // =========================================================== providers
  // kind → LSP method the editor asks with (null = registered, not asked).
  const PROVIDER_METHODS = {
    completion: 'textDocument/completion',
    hover: 'textDocument/hover',
    definition: 'textDocument/definition',
    typeDefinition: 'textDocument/typeDefinition',
    implementation: 'textDocument/implementation',
    declaration: 'textDocument/declaration',
    references: 'textDocument/references',
    documentHighlight: 'textDocument/documentHighlight',
    documentSymbol: 'textDocument/documentSymbol',
    codeAction: 'textDocument/codeAction',
    formatting: 'textDocument/formatting',
    rangeFormatting: 'textDocument/rangeFormatting',
    rename: 'textDocument/rename',
    signatureHelp: 'textDocument/signatureHelp',
    inlayHints: 'textDocument/inlayHint',
    color: 'textDocument/documentColor',
    linkedEditingRange: 'textDocument/linkedEditingRange',
    codeLens: 'textDocument/codeLens',
    documentLink: 'textDocument/documentLink',
    foldingRange: 'textDocument/foldingRange',
    selectionRange: 'textDocument/selectionRange',
    // Announced too, so the editor asks (it puts every server's symbols
    // together; a real server answers the call hierarchy first).
    workspaceSymbol: 'workspace/symbol',
    callHierarchy: 'textDocument/prepareCallHierarchy',
  };
  const providers = Object.create(null); // kind → [{ selector, provider, ext, meta, seq }]
  let providerSeq = 0;
  let registrationTimer = null;
  const announced = new Map(); // method → JSON of the options last sent

  function addProvider(ext, kind, selector, provider, meta) {
    const entry = { selector, provider: meteredProvider(ext, provider), ext, meta: meta || {}, seq: providerSeq++ };
    (providers[kind] = providers[kind] || []).push(entry);
    scheduleRegistrations();
    const d = new Disposable(() => {
      const list = providers[kind] || [];
      const i = list.indexOf(entry);
      if (i !== -1) list.splice(i, 1);
      scheduleRegistrations();
    });
    ext.owned.push(d);
    return d;
  }
  function scheduleRegistrations() {
    if (registrationTimer !== null) return;
    registrationTimer = setTimeout(() => {
      registrationTimer = null;
      const add = [];
      const remove = [];
      for (const kind of Object.keys(PROVIDER_METHODS)) {
        const method = PROVIDER_METHODS[kind];
        const list = providers[kind] || [];
        let options = null;
        if (list.length) {
          options = { documentSelector: null };
          if (kind === 'completion') {
            const chars = new Set();
            for (const p of list) for (const c of p.meta.triggerCharacters || []) chars.add(c);
            options.triggerCharacters = Array.from(chars);
            options.resolveProvider = list.some((p) => typeof p.provider.resolveCompletionItem === 'function');
          } else if (kind === 'signatureHelp') {
            const chars = new Set();
            const retrigger = new Set();
            for (const p of list) {
              for (const c of p.meta.triggerCharacters || []) chars.add(c);
              for (const c of p.meta.retriggerCharacters || []) retrigger.add(c);
            }
            options.triggerCharacters = Array.from(chars);
            options.retriggerCharacters = Array.from(retrigger);
          } else if (kind === 'codeAction') {
            options.resolveProvider = list.some((p) => typeof p.provider.resolveCodeAction === 'function');
            const kinds = new Set();
            for (const p of list) for (const k of p.meta.providedCodeActionKinds || []) kinds.add(k.value);
            if (kinds.size) options.codeActionKinds = Array.from(kinds);
          } else if (kind === 'rename') {
            options.prepareProvider = list.some((p) => typeof p.provider.prepareRename === 'function');
          }
          // The languages served, so the editor can ask only for those.
          options.languages = selectorLanguages(list.map((p) => p.selector));
        }
        const text = options === null ? null : JSON.stringify(options);
        const before = announced.has(method) ? announced.get(method) : null;
        if (text === before) continue;
        if (text === null) {
          announced.delete(method);
          remove.push({ id: 'ide2-' + kind, method });
        } else {
          announced.set(method, text);
          add.push({ id: 'ide2-' + kind, method, registerOptions: options });
        }
      }
      if (remove.length) request('client/unregisterCapability', { unregisterations: remove }).catch(() => {});
      if (add.length) request('client/registerCapability', { registrations: add }).catch(() => {});
    }, 0);
  }
  function selectorLanguages(selectors) {
    const out = new Set();
    const visit = (s) => {
      if (Array.isArray(s)) s.forEach(visit);
      else if (typeof s === 'string') out.add(s);
      else if (s && typeof s === 'object') out.add(s.language || '*');
    };
    selectors.forEach(visit);
    return out.has('*') ? ['*'] : Array.from(out);
  }
  function matchSelector(selector, doc) {
    if (Array.isArray(selector)) {
      let best = 0;
      for (const s of selector) best = Math.max(best, matchSelector(s, doc));
      return best;
    }
    if (typeof selector === 'string') return selector === '*' ? 5 : selector === doc.languageId ? 10 : 0;
    if (!selector || typeof selector !== 'object') return 0;
    let score = 0;
    if (selector.notebookType) return 0;
    if (selector.scheme) {
      if (selector.scheme === doc.uri.scheme) score = 10;
      else if (selector.scheme === '*') score = 5;
      else return 0;
    }
    if (selector.language) {
      if (selector.language === doc.languageId) score = 10;
      else if (selector.language === '*') score = Math.max(score, 5);
      else return 0;
    }
    if (selector.pattern) {
      const pattern = selector.pattern;
      let ok;
      if (typeof pattern === 'string') {
        const re = host.globToRegExp(pattern);
        ok = re.test(doc.uri.fsPath) || re.test(doc.uri.fsPath.replace(/^\//, '')) || (!pattern.includes('/') && re.test(path.basename(doc.uri.fsPath))) || (pattern.startsWith('**/') && host.globToRegExp(pattern.slice(3)).test(path.basename(doc.uri.fsPath)));
      } else {
        const base = pattern.base || (pattern.baseUri && pattern.baseUri.fsPath) || '';
        const rel = path.relative(base, doc.uri.fsPath);
        ok = !rel.startsWith('..') && host.globToRegExp(pattern.pattern).test(rel);
      }
      if (ok) score = 10;
      else return 0;
    }
    return score;
  }
  function providersFor(kind, doc) {
    const list = providers[kind] || [];
    const scored = [];
    for (const p of list) {
      const s = matchSelector(p.selector, doc);
      if (s > 0) scored.push([s, p]);
    }
    scored.sort((a, b) => b[0] - a[0] || b[1].seq - a[1].seq);
    return scored.map((x) => x[1]);
  }
  /** Call a provider; an exception or rejection becomes "no result". */
  async function ask(entry, fn) {
    try {
      return await fn(entry.provider);
    } catch (e) {
      if (!(e && e.name === 'Canceled')) host.log('extension host: provider of ' + entry.ext.id + ' failed: ' + describeError(e));
      return undefined;
    }
  }
  function docOf(params) {
    return state.documents.get(params.textDocument.uri);
  }

  // ---- completion
  let lastCompletion = [];
  function lspCompletionItem(item, index) {
    const out = { data: index };
    if (typeof item.label === 'string') out.label = item.label;
    else if (item.label) {
      out.label = item.label.label;
      out.labelDetails = { detail: item.label.detail, description: item.label.description };
    } else out.label = '';
    if (item.kind !== undefined && item.kind !== null) out.kind = item.kind <= 24 ? item.kind + 1 : 1;
    if (item.detail) out.detail = String(item.detail);
    if (item.documentation) out.documentation = lspMarkup(item.documentation);
    if (item.sortText) out.sortText = item.sortText;
    if (item.filterText) out.filterText = item.filterText;
    if (item.preselect) out.preselect = true;
    if (Array.isArray(item.tags) && item.tags.length) out.tags = item.tags;
    if (Array.isArray(item.commitCharacters)) out.commitCharacters = item.commitCharacters;
    let text = item.insertText;
    let snippet = false;
    if (SnippetString.isSnippetString(text)) {
      snippet = true;
      text = text.value;
    }
    let range = item.range;
    if (item.textEdit) {
      range = item.textEdit.range;
      text = item.textEdit.newText;
    }
    if (range && !Range.isRange(range)) range = range.replacing || range.inserting;
    if (range) out.textEdit = { range: lspRange(range), newText: text === undefined || text === null ? out.label : String(text) };
    else if (text !== undefined && text !== null) out.insertText = String(text);
    if (snippet) out.insertTextFormat = 2;
    if (Array.isArray(item.additionalTextEdits) && item.additionalTextEdits.length) out.additionalTextEdits = item.additionalTextEdits.map(lspTextEdit);
    if (item.command) out.command = ticketFor(item.command);
    return out;
  }
  requests['textDocument/completion'] = async function (params, token) {
    const doc = docOf(params);
    if (!doc) return null;
    const pos = toPos(params.position);
    const ctx = params.context || {};
    const context = { triggerKind: ctx.triggerKind === 2 ? 1 : ctx.triggerKind === 3 ? 2 : 0, triggerCharacter: ctx.triggerCharacter };
    let list = providersFor('completion', doc);
    if (context.triggerKind === 1) list = list.filter((p) => (p.meta.triggerCharacters || []).includes(context.triggerCharacter));
    const results = await Promise.all(list.map((p) => ask(p, (provider) => provider.provideCompletionItems(doc, pos, token, context)).then((r) => [p, r])));
    const kept = [];
    let incomplete = false;
    for (const [p, r] of results) {
      if (!r) continue;
      const items = Array.isArray(r) ? r : r.items || [];
      if (!Array.isArray(r) && r.isIncomplete) incomplete = true;
      for (const item of items) if (item) kept.push({ item, entry: p });
    }
    lastCompletion = kept;
    return { isIncomplete: incomplete, items: kept.map((k, i) => lspCompletionItem(k.item, i)) };
  };
  requests['completionItem/resolve'] = async function (params, token) {
    const kept = typeof params.data === 'number' ? lastCompletion[params.data] : undefined;
    if (!kept || typeof kept.entry.provider.resolveCompletionItem !== 'function') return params;
    const resolved = await ask(kept.entry, (p) => p.resolveCompletionItem(kept.item, token));
    if (resolved) kept.item = resolved;
    return Object.assign({}, params, lspCompletionItem(kept.item, params.data));
  };

  // ---- hover and navigation
  requests['textDocument/hover'] = async function (params, token) {
    const doc = docOf(params);
    if (!doc) return null;
    const pos = toPos(params.position);
    const results = await Promise.all(providersFor('hover', doc).map((p) => ask(p, (provider) => provider.provideHover(doc, pos, token))));
    const parts = [];
    let range;
    for (const h of results) {
      if (!h) continue;
      for (const c of [].concat(h.contents || [])) {
        const text = markdownText(c);
        if (text) parts.push(text);
      }
      if (!range && h.range) range = h.range;
    }
    if (!parts.length) return null;
    return { contents: { kind: 'markdown', value: parts.join('\n\n---\n\n') }, range: range ? lspRange(range) : undefined };
  };
  const locationRequest = (kind, call) => async (params, token) => {
    const doc = docOf(params);
    if (!doc) return null;
    const pos = toPos(params.position);
    const results = await Promise.all(providersFor(kind, doc).map((p) => ask(p, (provider) => call(provider, doc, pos, token, params))));
    const out = results.flatMap(lspLocations);
    return out.length ? out : null;
  };
  requests['textDocument/definition'] = locationRequest('definition', (p, doc, pos, token) => p.provideDefinition(doc, pos, token));
  requests['textDocument/typeDefinition'] = locationRequest('typeDefinition', (p, doc, pos, token) => p.provideTypeDefinition(doc, pos, token));
  requests['textDocument/implementation'] = locationRequest('implementation', (p, doc, pos, token) => p.provideImplementation(doc, pos, token));
  requests['textDocument/declaration'] = locationRequest('declaration', (p, doc, pos, token) => p.provideDeclaration(doc, pos, token));
  requests['textDocument/references'] = locationRequest('references', (p, doc, pos, token, params) => p.provideReferences(doc, pos, { includeDeclaration: !!(params.context && params.context.includeDeclaration) }, token));
  requests['textDocument/documentHighlight'] = async function (params, token) {
    const doc = docOf(params);
    if (!doc) return null;
    const pos = toPos(params.position);
    for (const p of providersFor('documentHighlight', doc)) {
      const r = await ask(p, (provider) => provider.provideDocumentHighlights(doc, pos, token));
      if (Array.isArray(r) && r.length) return r.map((h) => ({ range: lspRange(h.range), kind: (h.kind || 0) + 1 }));
    }
    return null;
  };
  function lspSymbol(s) {
    if (s.location) {
      return { name: s.name || '?', kind: (s.kind || 0) + 1, location: lspLocation(s.location), containerName: s.containerName || undefined };
    }
    return {
      name: s.name || '?',
      detail: s.detail || undefined,
      kind: (s.kind || 0) + 1,
      range: lspRange(s.range),
      selectionRange: lspRange(s.selectionRange || s.range),
      children: Array.isArray(s.children) && s.children.length ? s.children.map(lspSymbol) : undefined,
    };
  }
  // Every provider's symbols for the query, together (⌘T).
  requests['workspace/symbol'] = async function (params, token) {
    const list = providers.workspaceSymbol || [];
    const results = await Promise.all(list.map((p) => ask(p, (provider) => provider.provideWorkspaceSymbols(String(params.query || ''), token))));
    const out = [];
    for (const r of results) if (Array.isArray(r)) for (const s of r) if (s && s.location) out.push(lspSymbol(s));
    return out;
  };

  // ---- call hierarchy: the items handed out are kept here (their provider
  // and the extension's own object), the editor's copy carries an id.
  const callItems = new Map();
  let callSeq = 0;
  function lspCallItem(item, entry) {
    const id = ++callSeq;
    callItems.set(id, { item, entry });
    if (callItems.size > 4000) callItems.delete(callItems.keys().next().value);
    return { name: item.name || '?', kind: (item.kind || 0) + 1, detail: item.detail || undefined, uri: uriText(item.uri), range: lspRange(item.range), selectionRange: lspRange(item.selectionRange || item.range), data: { ide2CallItem: id } };
  }
  requests['textDocument/prepareCallHierarchy'] = async function (params, token) {
    const doc = docOf(params);
    if (!doc) return null;
    const pos = toPos(params.position);
    for (const p of providersFor('callHierarchy', doc)) {
      const r = await ask(p, (provider) => provider.prepareCallHierarchy(doc, pos, token));
      const items = [].concat(r || []).filter(Boolean);
      if (items.length) return items.map((it) => lspCallItem(it, p));
    }
    return null;
  };
  const callsRequest = (outgoing) => async (params, token) => {
    const kept = params.item && params.item.data && callItems.get(params.item.data.ide2CallItem);
    if (!kept) return null;
    const r = await ask(kept.entry, (provider) => (outgoing ? provider.provideCallHierarchyOutgoingCalls(kept.item, token) : provider.provideCallHierarchyIncomingCalls(kept.item, token)));
    if (!Array.isArray(r)) return null;
    return r
      .filter((c) => c && (outgoing ? c.to : c.from))
      .map((c) => {
        const item = lspCallItem(outgoing ? c.to : c.from, kept.entry);
        const fromRanges = (c.fromRanges || []).map(lspRange);
        return outgoing ? { to: item, fromRanges } : { from: item, fromRanges };
      });
  };
  requests['callHierarchy/incomingCalls'] = callsRequest(false);
  requests['callHierarchy/outgoingCalls'] = callsRequest(true);

  requests['textDocument/documentSymbol'] = async function (params, token) {
    const doc = docOf(params);
    if (!doc) return null;
    for (const p of providersFor('documentSymbol', doc)) {
      const r = await ask(p, (provider) => provider.provideDocumentSymbols(doc, token));
      if (Array.isArray(r) && r.length) return r.map(lspSymbol);
    }
    return null;
  };

  // ---- edits
  /** A WorkspaceEdit as LSP `changes`; its file operations run here. */
  function lspWorkspaceEdit(edit) {
    if (!edit) return null;
    const changes = {};
    for (const e of edit._edits || []) {
      if (e.kind === 'text') {
        const key = e.uri.toString();
        (changes[key] = changes[key] || []).push(lspTextEdit(e.edit));
      }
    }
    return { changes };
  }
  function runFileOperations(edit) {
    for (const e of edit._edits || []) {
      if (e.kind !== 'file') continue;
      const opts = e.options || {};
      if (e.from && e.to) {
        if (fs.existsSync(e.to.fsPath) && !opts.overwrite) {
          if (opts.ignoreIfExists) continue;
          throw FileSystemError.FileExists(e.to);
        }
        fs.mkdirSync(path.dirname(e.to.fsPath), { recursive: true });
        fs.renameSync(e.from.fsPath, e.to.fsPath);
      } else if (e.to) {
        if (fs.existsSync(e.to.fsPath) && !opts.overwrite) {
          if (opts.ignoreIfExists) continue;
          throw FileSystemError.FileExists(e.to);
        }
        fs.mkdirSync(path.dirname(e.to.fsPath), { recursive: true });
        fs.writeFileSync(e.to.fsPath, opts.contents ? Buffer.from(opts.contents) : '');
      } else if (e.from) {
        if (!fs.existsSync(e.from.fsPath)) {
          if (opts.ignoreIfNotExists) continue;
          throw FileSystemError.FileNotFound(e.from);
        }
        fs.rmSync(e.from.fsPath, { recursive: !!opts.recursive, force: true });
      }
    }
  }
  async function applyWorkspaceEdit(edit) {
    try {
      runFileOperations(edit);
    } catch (e) {
      host.log('extension host: applyEdit: ' + describeError(e));
      return false;
    }
    const open = {};
    let any = false;
    for (const [uri, edits] of edit.entries()) {
      const key = uri.toString();
      if (state.documents.has(key)) {
        open[key] = edits.map(lspTextEdit);
        any = true;
        continue;
      }
      // A file that isn't open in the editor is changed on disk.
      if (uri.scheme !== 'file') continue;
      try {
        const doc = new TextDocument(uri, 'plaintext', 1, fs.existsSync(uri.fsPath) ? fs.readFileSync(uri.fsPath, 'utf8') : '');
        const sorted = edits.slice().sort((a, b) => b.range.start.compareTo(a.range.start));
        let text = doc.getText();
        for (const e of sorted) text = text.slice(0, doc.offsetAt(e.range.start)) + e.newText + text.slice(doc.offsetAt(e.range.end));
        fs.mkdirSync(path.dirname(uri.fsPath), { recursive: true });
        fs.writeFileSync(uri.fsPath, text);
      } catch (e) {
        host.log('extension host: applyEdit ' + uri.fsPath + ': ' + e.message);
        return false;
      }
    }
    if (!any) return true;
    return request('workspace/applyEdit', { edit: { changes: open } }).then(
      (r) => !!(r && r.applied !== false),
      () => false
    );
  }
  const formatOptions = (o) => Object.assign({ tabSize: 4, insertSpaces: true }, o || {});
  requests['textDocument/formatting'] = async function (params, token) {
    const doc = docOf(params);
    if (!doc) return null;
    for (const p of providersFor('formatting', doc)) {
      const r = await ask(p, (provider) => provider.provideDocumentFormattingEdits(doc, formatOptions(params.options), token));
      if (Array.isArray(r)) return r.map(lspTextEdit);
    }
    // A range formatter formats the whole document as one range.
    const whole = new Range(new Position(0, 0), doc.positionAt(doc.getText().length));
    for (const p of providersFor('rangeFormatting', doc)) {
      const r = await ask(p, (provider) => provider.provideDocumentRangeFormattingEdits(doc, whole, formatOptions(params.options), token));
      if (Array.isArray(r)) return r.map(lspTextEdit);
    }
    return null;
  };
  requests['textDocument/rangeFormatting'] = async function (params, token) {
    const doc = docOf(params);
    if (!doc) return null;
    for (const p of providersFor('rangeFormatting', doc)) {
      const r = await ask(p, (provider) => provider.provideDocumentRangeFormattingEdits(doc, toRange(params.range), formatOptions(params.options), token));
      if (Array.isArray(r)) return r.map(lspTextEdit);
    }
    return null;
  };
  requests['textDocument/rename'] = async function (params, token) {
    const doc = docOf(params);
    if (!doc) return null;
    for (const p of providersFor('rename', doc)) {
      const edit = await ask(p, (provider) => provider.provideRenameEdits(doc, toPos(params.position), params.newName, token));
      if (edit) {
        runFileOperations(edit);
        return lspWorkspaceEdit(edit);
      }
    }
    return null;
  };
  requests['textDocument/prepareRename'] = async function (params, token) {
    const doc = docOf(params);
    if (!doc) return null;
    for (const p of providersFor('rename', doc)) {
      if (typeof p.provider.prepareRename !== 'function') continue;
      const r = await ask(p, (provider) => provider.prepareRename(doc, toPos(params.position), token));
      if (!r) continue;
      return Range.isRange(r) ? lspRange(r) : { range: lspRange(r.range), placeholder: r.placeholder };
    }
    return null;
  };

  // ---- code actions
  let lastActions = [];
  function lspCodeAction(action, index) {
    // A bare Command.
    if (typeof action.command === 'string') return ticketFor(action);
    const out = { title: String(action.title || ''), data: index };
    if (action.kind) out.kind = action.kind.value;
    if (Array.isArray(action.diagnostics)) out.diagnostics = action.diagnostics.map(lspDiagnostic);
    if (action.isPreferred) out.isPreferred = true;
    if (action.disabled) out.disabled = { reason: String(action.disabled.reason || '') };
    if (action.edit) out.edit = lspWorkspaceEdit(action.edit);
    if (action.command) out.command = ticketFor(action.command);
    return out;
  }
  requests['textDocument/codeAction'] = async function (params, token) {
    const doc = docOf(params);
    if (!doc) return null;
    const ctx = params.context || {};
    const only = Array.isArray(ctx.only) && ctx.only.length ? new CodeActionKind(ctx.only[0]) : undefined;
    const range = toRange(params.range);
    const selection = new Selection(range.start, range.end);
    // The provider's own Diagnostic objects where they can be recognized.
    const mine = ownDiagnostics(doc.uri.toString());
    const diagnostics = (ctx.diagnostics || []).map((d) => {
      const r = toRange(d.range);
      return mine.find((m) => m.message === d.message && m.range.isEqual(r)) || toDiagnostic(d);
    });
    const context = { diagnostics, only, triggerKind: ctx.triggerKind === 2 ? 2 : 1 };
    const results = await Promise.all(providersFor('codeAction', doc).map((p) => ask(p, (provider) => provider.provideCodeActions(doc, selection, context, token)).then((r) => [p, r])));
    const kept = [];
    for (const [p, r] of results) {
      for (const action of r || []) {
        if (!action) continue;
        if (only && action.kind && !only.contains(action.kind)) continue;
        kept.push({ action, entry: p });
      }
    }
    lastActions = kept;
    return kept.map((k, i) => lspCodeAction(k.action, i));
  };
  requests['codeAction/resolve'] = async function (params, token) {
    const kept = typeof params.data === 'number' ? lastActions[params.data] : undefined;
    if (!kept || typeof kept.entry.provider.resolveCodeAction !== 'function') return params;
    const resolved = await ask(kept.entry, (p) => p.resolveCodeAction(kept.action, token));
    if (resolved) kept.action = resolved;
    return lspCodeAction(kept.action, params.data);
  };

  // ---- the rest
  requests['textDocument/signatureHelp'] = async function (params, token) {
    const doc = docOf(params);
    if (!doc) return null;
    const ctx = params.context || {};
    const context = { triggerKind: ctx.triggerKind || 1, triggerCharacter: ctx.triggerCharacter, isRetrigger: !!ctx.isRetrigger, activeSignatureHelp: undefined };
    for (const p of providersFor('signatureHelp', doc)) {
      const h = await ask(p, (provider) => provider.provideSignatureHelp(doc, toPos(params.position), token, context));
      if (!h || !Array.isArray(h.signatures) || !h.signatures.length) continue;
      return {
        activeSignature: h.activeSignature || 0,
        activeParameter: h.activeParameter || 0,
        signatures: h.signatures.map((s) => ({
          label: s.label,
          documentation: lspMarkup(s.documentation),
          activeParameter: s.activeParameter,
          parameters: (s.parameters || []).map((q) => ({ label: q.label, documentation: lspMarkup(q.documentation) })),
        })),
      };
    }
    return null;
  };
  requests['textDocument/inlayHint'] = async function (params, token) {
    const doc = docOf(params);
    if (!doc) return null;
    const results = await Promise.all(providersFor('inlayHints', doc).map((p) => ask(p, (provider) => provider.provideInlayHints(doc, toRange(params.range), token))));
    const out = [];
    for (const list of results) {
      for (const h of list || []) {
        out.push({
          position: lspPos(h.position),
          label: typeof h.label === 'string' ? h.label : (h.label || []).map((part) => part.value).join(''),
          kind: h.kind,
          paddingLeft: !!h.paddingLeft,
          paddingRight: !!h.paddingRight,
          tooltip: lspMarkup(h.tooltip),
        });
      }
    }
    return out;
  };
  requests['textDocument/documentColor'] = async function (params, token) {
    const doc = docOf(params);
    if (!doc) return [];
    const results = await Promise.all(providersFor('color', doc).map((p) => ask(p, (provider) => provider.provideDocumentColors(doc, token))));
    return results.flatMap((list) => (list || []).map((c) => ({ range: lspRange(c.range), color: { red: c.color.red, green: c.color.green, blue: c.color.blue, alpha: c.color.alpha } })));
  };
  requests['textDocument/linkedEditingRange'] = async function (params, token) {
    const doc = docOf(params);
    if (!doc) return null;
    for (const p of providersFor('linkedEditingRange', doc)) {
      const r = await ask(p, (provider) => provider.provideLinkedEditingRanges(doc, toPos(params.position), token));
      if (r && Array.isArray(r.ranges)) return { ranges: r.ranges.map(lspRange), wordPattern: r.wordPattern ? r.wordPattern.source : undefined };
    }
    return null;
  };
  requests['textDocument/codeLens'] = async function (params, token) {
    const doc = docOf(params);
    if (!doc) return null;
    const out = [];
    for (const p of providersFor('codeLens', doc)) {
      const list = await ask(p, (provider) => provider.provideCodeLenses(doc, token));
      for (let lens of list || []) {
        if (!lens.command && typeof p.provider.resolveCodeLens === 'function') lens = (await ask(p, (provider) => provider.resolveCodeLens(lens, token))) || lens;
        if (lens.command) out.push({ range: lspRange(lens.range), command: Object.assign(ticketFor(lens.command), { title: String(lens.command.title || '') }) });
      }
    }
    return out;
  };
  requests['textDocument/documentLink'] = async function (params, token) {
    const doc = docOf(params);
    if (!doc) return null;
    const results = await Promise.all(providersFor('documentLink', doc).map((p) => ask(p, (provider) => provider.provideDocumentLinks(doc, token))));
    return results.flatMap((list) => (list || []).filter((l) => l.target).map((l) => ({ range: lspRange(l.range), target: uriText(l.target), tooltip: l.tooltip })));
  };
  requests['textDocument/foldingRange'] = async function (params, token) {
    const doc = docOf(params);
    if (!doc) return null;
    for (const p of providersFor('foldingRange', doc)) {
      const r = await ask(p, (provider) => provider.provideFoldingRanges(doc, {}, token));
      if (Array.isArray(r)) return r.map((f) => ({ startLine: f.start, endLine: f.end, kind: f.kind === 1 ? 'comment' : f.kind === 2 ? 'imports' : f.kind === 3 ? 'region' : undefined }));
    }
    return null;
  };
  requests['workspace/executeCommand'] = function (params) {
    return Promise.resolve(runCommand(params.command, params.arguments || [])).then((r) => jsonSafe(r));
  };

  // ========================================================= diagnostics
  const collections = new Set();
  const foreign = new Map(); // uri → Diagnostic[] from the editor's own servers
  const dirtyUris = new Set();
  let publishTimer = null;
  function ownDiagnostics(key) {
    const out = [];
    for (const c of collections) {
      const list = c._map.get(key);
      if (list) for (const d of list.items) out.push(d);
    }
    return out;
  }
  function schedulePublish(key) {
    dirtyUris.add(key);
    if (publishTimer !== null) return;
    publishTimer = setTimeout(() => {
      publishTimer = null;
      const uris = Array.from(dirtyUris);
      dirtyUris.clear();
      for (const uri of uris) {
        const out = [];
        for (const c of collections) {
          const list = c._map.get(uri);
          if (!list) continue;
          for (const d of list.items) {
            const l = lspDiagnostic(d);
            if (!l.source && c.name) l.source = c.name;
            out.push(l);
          }
        }
        notify('textDocument/publishDiagnostics', { uri, diagnostics: out });
      }
      events.diagnostics.fire({ uris: uris.map(parseUri) });
    }, 0);
  }
  function createDiagnosticCollection(ext, name) {
    const c = {
      name: name || '',
      _map: new Map(), // uri string → { uri, items }
      set(uri, diagnostics) {
        if (Array.isArray(uri)) {
          // entries: [[uri, diagnostics | undefined], …]; repeated URIs merge.
          const merged = new Map();
          for (const [u, list] of uri) {
            const key = u.toString();
            if (!list) merged.set(key, { uri: u, items: [] });
            else {
              const cur = merged.get(key) || { uri: u, items: [] };
              cur.items = cur.items.concat(list);
              merged.set(key, cur);
            }
          }
          for (const [key, v] of merged) {
            if (v.items.length) c._map.set(key, v);
            else c._map.delete(key);
            schedulePublish(key);
          }
          return;
        }
        const key = uri.toString();
        if (!diagnostics || !diagnostics.length) c._map.delete(key);
        else c._map.set(key, { uri, items: diagnostics.slice() });
        schedulePublish(key);
      },
      delete(uri) {
        const key = uri.toString();
        if (c._map.delete(key)) schedulePublish(key);
      },
      clear() {
        const keys = Array.from(c._map.keys());
        c._map.clear();
        keys.forEach(schedulePublish);
      },
      forEach(callback, thisArg) {
        for (const v of c._map.values()) callback.call(thisArg, v.uri, v.items, c);
      },
      get(uri) {
        const v = c._map.get(uri.toString());
        return v ? Object.freeze(v.items.slice()) : undefined;
      },
      has(uri) {
        return c._map.has(uri.toString());
      },
      dispose() {
        c.clear();
        collections.delete(c);
      },
      *[Symbol.iterator]() {
        for (const v of c._map.values()) yield [v.uri, v.items];
      },
    };
    collections.add(c);
    ext.owned.push(c);
    return c;
  }
  notifications['ide2/diagnostics'] = function (params) {
    const list = (params.diagnostics || []).map(toDiagnostic);
    if (list.length) foreign.set(params.uri, list);
    else foreign.delete(params.uri);
    events.diagnostics.fire({ uris: [parseUri(params.uri)] });
  };
  function allDiagnostics(uri) {
    if (uri) {
      const key = uri.toString();
      return ownDiagnostics(key).concat(foreign.get(key) || []);
    }
    const keys = new Set(foreign.keys());
    for (const c of collections) for (const k of c._map.keys()) keys.add(k);
    return Array.from(keys).map((k) => [parseUri(k), ownDiagnostics(k).concat(foreign.get(k) || [])]);
  }

  // =========================================================== documents
  async function openDocument(target) {
    if (target instanceof TextDocument) return target;
    if (target === undefined || (isPlain(target) && !Uri.isUri(target))) {
      const options = target || {};
      const uri = Uri.from({ scheme: 'untitled', path: 'Untitled-' + (background.size + 1) });
      const doc = new TextDocument(uri, options.language || 'plaintext', 1, options.content || '');
      background.set(uri.toString(), doc);
      events.openDoc.fire(doc);
      return doc;
    }
    const uri = typeof target === 'string' ? Uri.file(target) : target;
    const known = documentFor(uri) || Array.from(state.documents.values()).find((d) => d.uri.scheme === uri.scheme && d.uri.fsPath === uri.fsPath);
    if (known) return known;
    let text;
    if (uri.scheme === 'file') {
      try {
        text = fs.readFileSync(uri.fsPath, 'utf8');
      } catch (e) {
        throw new Error('cannot open ' + uri.toString() + '. Detail: Unable to read file (' + (e.code || e.message) + ')');
      }
    } else {
      const provider = contentProviders.get(uri.scheme);
      if (!provider) throw new Error('cannot open ' + uri.toString() + '. Detail: Unable to resolve resource');
      text = await provider.provideTextDocumentContent(uri, tokenNone);
      if (typeof text !== 'string') throw new Error('cannot open ' + uri.toString());
    }
    const doc = new TextDocument(uri, languageForPath(uri.fsPath), 1, text.charCodeAt(0) === 0xfeff ? text.slice(1) : text);
    background.set(uri.toString(), doc);
    // Keep the set small: these are scratch reads by extensions.
    if (background.size > 64) {
      const [oldest, old] = background.entries().next().value;
      background.delete(oldest);
      old._closed = true;
    }
    events.openDoc.fire(doc);
    return doc;
  }
  const contentProviders = new Map();
  let languageTable = null;
  /** Language id of a file, from the languages extensions contribute. */
  function languageForPath(file) {
    if (!languageTable) {
      languageTable = { names: new Map(), exts: new Map() };
      const builtin = { '.js': 'javascript', '.mjs': 'javascript', '.cjs': 'javascript', '.jsx': 'javascriptreact', '.ts': 'typescript', '.tsx': 'typescriptreact', '.json': 'json', '.jsonc': 'jsonc', '.md': 'markdown', '.py': 'python', '.rs': 'rust', '.go': 'go', '.c': 'c', '.h': 'c', '.cpp': 'cpp', '.hpp': 'cpp', '.cc': 'cpp', '.css': 'css', '.scss': 'scss', '.less': 'less', '.html': 'html', '.htm': 'html', '.vue': 'vue', '.svelte': 'svelte', '.yaml': 'yaml', '.yml': 'yaml', '.toml': 'toml', '.sh': 'shellscript', '.dart': 'dart', '.xml': 'xml', '.sql': 'sql', '.java': 'java', '.rb': 'ruby', '.php': 'php', '.txt': 'plaintext' };
      for (const k of Object.keys(builtin)) languageTable.exts.set(k, builtin[k]);
      for (const ext of state.extensions.values()) {
        for (const lang of [].concat((ext.pkg.contributes && ext.pkg.contributes.languages) || [])) {
          if (!lang || !lang.id) continue;
          for (const e of lang.extensions || []) if (!languageTable.exts.has(String(e).toLowerCase())) languageTable.exts.set(String(e).toLowerCase(), lang.id);
          for (const n of lang.filenames || []) languageTable.names.set(n, lang.id);
        }
      }
    }
    const base = path.basename(file);
    if (languageTable.names.has(base)) return languageTable.names.get(base);
    const lower = base.toLowerCase();
    let best = '';
    for (const e of languageTable.exts.keys()) if (lower.endsWith(e) && e.length > best.length) best = e;
    return best ? languageTable.exts.get(best) : 'plaintext';
  }
  async function showDocument(target, options) {
    const doc = target instanceof TextDocument ? target : await openDocument(target);
    const o = typeof options === 'number' ? { viewColumn: options } : options || {};
    const params = { uri: doc.uri.toString(), preview: o.preview !== false, preserveFocus: !!o.preserveFocus, viewColumn: o.viewColumn };
    if (o.selection) params.selection = lspRange(Range.of(o.selection));
    await request('ide2/showDocument', params).catch(() => undefined);
    const key = doc.uri.toString();
    for (const ed of state.editors.values()) if (ed.document.uri.toString() === key) return ed;
    // The editor has not told us about the new tab yet (or cannot show
    // it): an editor object over the document all the same.
    return new TextEditor('detached:' + key, state.documents.get(key) || doc);
  }

  notifications['textDocument/didOpen'] = function (params) {
    const td = params.textDocument;
    const old = state.documents.get(td.uri);
    if (old) old._closed = true;
    background.delete(td.uri);
    // A language the editor has no name for may be one an extension
    // contributes (by file name or extension).
    let languageId = td.languageId;
    if (!languageId || languageId === 'plaintext') {
      const byPath = languageForPath(parseUri(td.uri).fsPath);
      if (byPath !== 'plaintext') languageId = byPath;
    }
    const doc = new TextDocument(td.uri, languageId, td.version, td.text);
    doc._managed = true;
    state.documents.set(td.uri, doc);
    if (state.started) {
      events.openDoc.fire(doc);
      activateByEvent('onLanguage:' + doc.languageId);
    }
  };
  notifications['textDocument/didChange'] = function (params) {
    const doc = state.documents.get(params.textDocument.uri);
    if (!doc) return;
    const changes = [];
    for (const c of params.contentChanges || []) changes.push(doc._change(c));
    if (typeof params.textDocument.version === 'number') doc._version = params.textDocument.version;
    else doc._version++;
    doc._dirty = true;
    if (changes.length) events.changeDoc.fire({ document: doc, contentChanges: changes, reason: undefined });
  };
  notifications['textDocument/didClose'] = function (params) {
    const doc = state.documents.get(params.textDocument.uri);
    if (!doc) return;
    state.documents.delete(params.textDocument.uri);
    doc._closed = true;
    events.closeDoc.fire(doc);
  };
  notifications['textDocument/didSave'] = function (params) {
    const doc = state.documents.get(params.textDocument.uri);
    if (!doc) return;
    doc._dirty = false;
    events.saveDoc.fire(doc);
  };
  notifications['textDocument/willSave'] = function (params) {
    const doc = state.documents.get(params.textDocument.uri);
    if (doc) events.willSaveDoc.fire({ document: doc, reason: params.reason || 1, waitUntil() {} });
  };

  // ---- files changed on disk (the editor's watcher)
  const watchers = new Set();
  notifications['workspace/didChangeWatchedFiles'] = function (params) {
    for (const change of params.changes || []) {
      const uri = parseUri(change.uri);
      for (const w of watchers) w._feed(uri, change.type);
    }
  };
  function globMatcher(pattern) {
    if (typeof pattern === 'string') {
      const re = host.globToRegExp(pattern);
      return (uri) => {
        const p = uri.fsPath;
        if (re.test(p)) return true;
        for (const f of state.folders) {
          const rel = path.relative(f.uri.fsPath, p);
          if (!rel.startsWith('..') && re.test(rel)) return true;
        }
        return false;
      };
    }
    const re = host.globToRegExp(pattern.pattern);
    const base = pattern.base || (pattern.baseUri && pattern.baseUri.fsPath) || '';
    return (uri) => {
      const rel = path.relative(base, uri.fsPath);
      return !rel.startsWith('..') && re.test(rel);
    };
  }

  // ============================================================== output
  const channelBuffers = new Map();
  let outputTimer = null;
  function outputAppend(channel, text) {
    channelBuffers.set(channel, (channelBuffers.get(channel) || '') + text);
    if (outputTimer !== null) return;
    outputTimer = setTimeout(() => {
      outputTimer = null;
      for (const [name, chunk] of channelBuffers) notify('ide2/output', { channel: name, op: 'append', text: chunk });
      channelBuffers.clear();
    }, 30);
  }
  host.onConsole = function (level, text) {
    host.log(text);
    if (state.started) outputAppend('Extension Host', (level === 'error' || level === 'warn' ? '[' + level + '] ' : '') + text + '\n');
  };
  host.onUncaught = function (e, text) {
    host.log('Uncaught ' + text);
    if (state.started) outputAppend('Extension Host', '[error] Uncaught ' + text + '\n');
  };

  // ======================================================== when clauses
  // VS Code's context-key expressions ("view == foo && !config.a.b"),
  // compiled once per distinct text. A clause that can't be read is false:
  // the item stays hidden rather than showing up where it shouldn't.
  const whenCache = new Map(); // text → (get) => boolean, or null if unreadable
  function tokenizeWhen(text) {
    const out = [];
    const n = text.length;
    let i = 0;
    while (i < n) {
      const c = text[i];
      if (c === ' ' || c === '\t' || c === '\n' || c === '\r') {
        i++;
        continue;
      }
      const three = text.slice(i, i + 3);
      const two = text.slice(i, i + 2);
      if (three === '===' || three === '!==') {
        out.push({ t: three === '===' ? '==' : '!=' });
        i += 3;
      } else if (two === '=~') {
        out.push({ t: '=~' });
        i += 2;
        while (i < n && /\s/.test(text[i])) i++;
        // A regex literal ends at the first unescaped slash outside a
        // character class. (A quoted pattern is read as a string below.)
        if (text[i] === '/') {
          let j = i + 1;
          let inClass = false;
          for (; j < n; j++) {
            const d = text[j];
            if (d === '\\') j++;
            else if (d === '[') inClass = true;
            else if (d === ']') inClass = false;
            else if (d === '/' && !inClass) break;
          }
          if (j >= n) throw new Error('unterminated regular expression');
          let k = j + 1;
          while (k < n && /[a-z]/i.test(text[k])) k++;
          out.push({ t: 'regex', v: new RegExp(text.slice(i + 1, j), text.slice(j + 1, k).replace(/[^imsu]/g, '')) });
          i = k;
        }
      } else if (two === '&&' || two === '||' || two === '==' || two === '!=' || two === '<=' || two === '>=') {
        out.push({ t: two });
        i += 2;
      } else if (c === '(' || c === ')' || c === '!' || c === '<' || c === '>') {
        out.push({ t: c });
        i++;
      } else if (c === "'" || c === '"') {
        let j = i + 1;
        let s = '';
        while (j < n && text[j] !== c) {
          if (text[j] === '\\' && j + 1 < n) j++;
          s += text[j++];
        }
        if (j >= n) throw new Error('unterminated string');
        out.push({ t: 'str', v: s });
        i = j + 1;
      } else {
        // A word: a context key, or a bare value right of a comparison
        // (`resourceScheme == file`, `resourceExtname == .md`).
        let j = i;
        while (j < n && !/[\s()!=<>&|'"]/.test(text[j])) j++;
        if (j === i) throw new Error('unexpected ' + JSON.stringify(c) + ' at ' + i);
        out.push({ t: 'word', v: text.slice(i, j) });
        i = j;
      }
    }
    return out;
  }
  function compileWhen(text) {
    const toks = tokenizeWhen(text);
    let p = 0;
    const take = (t) => (toks[p] && toks[p].t === t ? toks[p++] : null);
    const isWord = (v, at) => toks[at] && toks[at].t === 'word' && toks[at].v === v;
    function or() {
      let left = and();
      while (take('||')) {
        const l = left;
        const r = and();
        left = (get) => l(get) || r(get);
      }
      return left;
    }
    function and() {
      let left = unary();
      while (take('&&')) {
        const l = left;
        const r = unary();
        left = (get) => l(get) && r(get);
      }
      return left;
    }
    // As in VS Code, `!` takes the whole comparison: `!a == b` is `!(a == b)`.
    function unary() {
      if (take('!')) {
        const e = unary();
        return (get) => !e(get);
      }
      return primary();
    }
    /** The right-hand side of a comparison, as a constant. */
    function rhs() {
      const tok = toks[p++];
      if (!tok) throw new Error('missing value');
      if (tok.t === 'str') return tok.v;
      if (tok.t === 'word') return tok.v === 'true' ? true : tok.v === 'false' ? false : tok.v;
      throw new Error('unexpected ' + tok.t);
    }
    function primary() {
      if (take('(')) {
        const e = or();
        if (!take(')')) throw new Error('missing )');
        return e;
      }
      const tok = toks[p++];
      if (!tok) throw new Error('unexpected end');
      let left;
      if (tok.t === 'str') left = () => tok.v;
      else if (tok.t === 'word') {
        const w = tok.v;
        if (w === 'true') left = () => true;
        else if (w === 'false') left = () => false;
        else if (/^-?\d+(\.\d+)?$/.test(w)) left = () => Number(w);
        else left = (get) => get(w);
      } else throw new Error('unexpected ' + tok.t);
      const op = toks[p];
      if (op && (op.t === '==' || op.t === '!=')) {
        p++;
        const value = rhs();
        const neg = op.t === '!=';
        // `x == true` means "x is set" in VS Code; otherwise loose equality,
        // so `config.n == 2` matches the number 2.
        const eq = typeof value === 'boolean' ? (get) => !!left(get) === value : (get) => left(get) == value;
        return neg ? (get) => !eq(get) : eq;
      }
      if (op && (op.t === '<' || op.t === '<=' || op.t === '>' || op.t === '>=')) {
        p++;
        const value = parseFloat(rhs());
        const cmp = op.t;
        return (get) => {
          const v = parseFloat(left(get));
          if (Number.isNaN(v) || Number.isNaN(value)) return false;
          return cmp === '<' ? v < value : cmp === '<=' ? v <= value : cmp === '>' ? v > value : v >= value;
        };
      }
      if (op && op.t === '=~') {
        p++;
        const tok2 = toks[p++];
        let re;
        if (tok2 && tok2.t === 'regex') re = tok2.v;
        else if (tok2 && tok2.t === 'str') {
          const m = /^\/(.*)\/([a-z]*)$/s.exec(tok2.v);
          re = m ? new RegExp(m[1], m[2].replace(/[^imsu]/g, '')) : new RegExp(tok2.v);
        } else throw new Error('missing regular expression');
        return (get) => {
          const v = left(get);
          return v !== undefined && v !== null && re.test(String(v));
        };
      }
      const negIn = isWord('not', p) && isWord('in', p + 1);
      if (negIn || isWord('in', p)) {
        p += negIn ? 2 : 1;
        const target = toks[p++];
        if (!target || target.t !== 'word') throw new Error("'in' needs a context key");
        const has = (get) => {
          const list = get(target.v);
          const v = left(get);
          if (Array.isArray(list)) return list.includes(v);
          if (list && typeof list === 'object') return Object.prototype.hasOwnProperty.call(list, v);
          return false;
        };
        return negIn ? (get) => !has(get) : has;
      }
      return (get) => !!left(get);
    }
    const fn = or();
    if (p < toks.length) throw new Error('unexpected ' + (toks[p].v || toks[p].t));
    return fn;
  }
  /** Whether a `when` clause holds; `binding` adds keys (`view`, `viewItem`). */
  function evalWhen(text, binding) {
    if (text === undefined || text === null) return true;
    if (typeof text === 'boolean') return text;
    text = String(text).trim();
    if (!text) return true;
    let fn = whenCache.get(text);
    if (fn === undefined) {
      try {
        fn = compileWhen(text);
      } catch (e) {
        fn = null;
        host.log('extension host: unreadable when clause ' + JSON.stringify(text) + ': ' + e.message);
      }
      whenCache.set(text, fn);
    }
    if (!fn) return false;
    const get = binding ? (k) => (Object.prototype.hasOwnProperty.call(binding, k) ? binding[k] : contextValue(k)) : contextValue;
    try {
      return !!fn(get);
    } catch (e) {
      return false;
    }
  }

  // ------------------------------------------------------------ context
  const uiContext = Object.create(null); // keys the editor reports (focus, side bar…)
  const hostContext = Object.create(null); // keys the host keeps itself (activeWebviewPanelId)
  const platform = (globalThis.process && globalThis.process.platform) || 'darwin';
  function contextValue(key) {
    if (key in state.contexts) return state.contexts[key];
    if (key in hostContext) return hostContext[key];
    if (key in uiContext) return uiContext[key];
    if (key.startsWith('config.')) return lookup(mergedTree(''), key.slice(7));
    switch (key) {
      case 'isMac':
        return platform === 'darwin';
      case 'isLinux':
        return platform === 'linux';
      case 'isWindows':
        return platform === 'win32';
      case 'isWeb':
        return false;
      case 'editorIsOpen':
        return state.editors.size > 0 || Array.from(webviews.values()).some((w) => w.kind === 'panel');
    }
    if (key.startsWith('resource') || key === 'editorLangId') {
      const ed = activeEditor();
      if (!ed) return undefined;
      const doc = ed.document;
      const uri = doc.uri;
      switch (key) {
        case 'resource':
          return uri.toString();
        case 'resourceScheme':
          return uri.scheme;
        case 'resourceLangId':
        case 'editorLangId':
          return doc.languageId;
        case 'resourceFilename':
          return path.basename(uri.fsPath);
        case 'resourceExtname':
          return path.extname(uri.fsPath);
        case 'resourcePath':
          return uri.fsPath;
        case 'resourceDirname':
          return path.dirname(uri.fsPath);
      }
    }
    return undefined;
  }
  notifications['ide2/uiContext'] = function (params) {
    const keys = isPlain(params.keys) ? params.keys : {};
    for (const k of Object.keys(keys)) {
      if (keys[k] === null) delete uiContext[k];
      else uiContext[k] = keys[k];
    }
    scheduleContributions();
  };

  // ================================================== contributed UI
  // What extensions put on screen from their manifests (activity-bar
  // containers, views, title-bar buttons, keybindings), filtered by `when`
  // and sent to the editor as one snapshot whenever its inputs change.
  const UI_PARTS = ['viewsContainers', 'views', 'menus', 'keybindings'];
  let uiIndex = null; // view id → { ext, entry }, and whether anything contributes UI
  function contributesOf(ext) {
    return isPlain(ext.pkg.contributes) ? ext.pkg.contributes : {};
  }
  function uiIndexOf() {
    if (uiIndex) return uiIndex;
    uiIndex = { views: new Map(), any: false };
    for (const ext of state.extensions.values()) {
      const c = contributesOf(ext);
      if (UI_PARTS.some((k) => c[k])) uiIndex.any = true;
      if (!isPlain(c.views)) continue;
      for (const k of Object.keys(c.views)) for (const v of [].concat(c.views[k] || [])) if (v && typeof v.id === 'string' && !uiIndex.views.has(v.id)) uiIndex.views.set(v.id, { ext, entry: v });
    }
    return uiIndex;
  }
  const textOf = (v) => (typeof v === 'string' ? v : v && typeof v.value === 'string' ? v.value : v && typeof v.original === 'string' ? v.original : '');
  /** An icon as the editor wants it: `$(codicon)`, an absolute path, or "". */
  function iconOf(ext, icon) {
    if (!icon) return '';
    if (typeof icon === 'string') {
      if (icon.startsWith('$(')) return icon;
      return path.isAbsolute(icon) ? icon : path.join(ext.dir, icon);
    }
    if (icon instanceof ThemeIcon) return '$(' + icon.id + ')';
    if (Uri.isUri(icon)) return icon.scheme === 'file' ? icon.fsPath : icon.toString();
    if (isPlain(icon)) return iconOf(ext, icon.dark || icon.light);
    return '';
  }
  function commandInfo(ext, id) {
    const find = (e) => [].concat(contributesOf(e).commands || []).find((c) => c && c.command === id);
    let owner = ext;
    let c = find(ext);
    if (!c) {
      for (const e of state.extensions.values()) {
        c = find(e);
        if (c) {
          owner = e;
          break;
        }
      }
    }
    return { title: c ? textOf(c.title) || id : id, icon: c ? iconOf(owner, c.icon) : '' };
  }
  /** `navigation@3` → 3; a group that isn't the navigation one → null. */
  function navigationOrder(group) {
    if (typeof group !== 'string' || !group.startsWith('navigation')) return null;
    const at = group.indexOf('@');
    const n = at === -1 ? 0 : parseFloat(group.slice(at + 1));
    return Number.isNaN(n) ? 0 : n;
  }
  const MODIFIERS = { ctrl: 'ctrl', control: 'ctrl', shift: 'shift', alt: 'alt', option: 'alt', opt: 'alt', cmd: 'cmd', command: 'cmd', meta: 'cmd', win: 'cmd', super: 'cmd' };
  /** "Cmd+Shift+P" → "shift+cmd+p"; chords keep one space between strokes. */
  function normalizeKey(raw) {
    return String(raw)
      .trim()
      .toLowerCase()
      .split(/\s+/)
      .map((stroke) => {
        const parts = stroke.split('+');
        let key = parts.pop();
        // "ctrl++" is ctrl and the plus key.
        if (key === '' && parts.length && parts[parts.length - 1] === '') {
          parts.pop();
          key = '+';
        }
        const mods = new Set(parts.map((m) => MODIFIERS[m] || m));
        return ['ctrl', 'shift', 'alt', 'cmd'].filter((m) => mods.has(m)).concat([key]).join('+');
      })
      .join(' ');
  }
  const PLATFORM_KEY = platform === 'darwin' ? 'mac' : platform === 'win32' ? 'win' : 'linux';
  function viewReady(id) {
    return trees.has(id) || webviewViews.has(id);
  }
  function contributionsSnapshot() {
    const exts = Array.from(state.extensions.values()).filter((e) => e.state !== 'disabled');
    const declared = new Map(); // container id → { ext, entry, location }
    for (const ext of exts) {
      const vc = contributesOf(ext).viewsContainers;
      if (!isPlain(vc)) continue;
      for (const location of Object.keys(vc)) {
        for (const entry of [].concat(vc[location] || [])) if (entry && typeof entry.id === 'string' && !declared.has(entry.id)) declared.set(entry.id, { ext, entry, location });
      }
    }
    const views = [];
    const shown = new Set(); // containers with at least one visible view
    const synthesized = []; // extensions with views in containers nobody declares
    for (const ext of exts) {
      const vs = contributesOf(ext).views;
      if (!isPlain(vs)) continue;
      for (const key of Object.keys(vs)) {
        let container = key;
        if (!declared.has(key)) {
          container = 'ext:' + ext.id;
          if (!synthesized.includes(ext)) synthesized.push(ext);
        }
        for (const v of [].concat(vs[key] || [])) {
          if (!v || typeof v.id !== 'string') continue;
          const visible = evalWhen(v.when);
          if (visible) shown.add(container);
          views.push({ id: v.id, name: textOf(v.name) || v.id, container, type: v.type === 'webview' ? 'webview' : 'tree', extension: ext.id, visible, ready: viewReady(v.id) });
        }
      }
    }
    const containers = [];
    for (const [id, d] of declared) {
      if (shown.has(id) && evalWhen(d.entry.when)) containers.push({ id, title: textOf(d.entry.title) || id, icon: iconOf(d.ext, d.entry.icon), extension: d.ext.id, location: d.location });
    }
    for (const ext of synthesized) {
      const id = 'ext:' + ext.id;
      if (shown.has(id)) containers.push({ id, title: ext.displayName, icon: iconOf(ext, typeof ext.pkg.icon === 'string' ? ext.pkg.icon : ''), extension: ext.id, location: 'activitybar' });
    }
    const titleButtons = [];
    const viewTitleButtons = [];
    const keybindings = [];
    for (const ext of exts) {
      const c = contributesOf(ext);
      const menus = isPlain(c.menus) ? c.menus : {};
      for (const item of [].concat(menus['editor/title'] || [])) {
        if (!item || typeof item.command !== 'string') continue;
        const order = navigationOrder(item.group);
        if (order === null || !evalWhen(item.when)) continue;
        const info = commandInfo(ext, item.command);
        titleButtons.push({ order, button: { command: item.command, title: info.title, icon: info.icon, extension: ext.id } });
      }
      const own = isPlain(c.views) ? Object.keys(c.views).flatMap((k) => [].concat(c.views[k] || []).filter((v) => v && typeof v.id === 'string').map((v) => v.id)) : [];
      for (const item of [].concat(menus['view/title'] || [])) {
        if (!item || typeof item.command !== 'string') continue;
        const order = navigationOrder(item.group);
        if (order === null) continue;
        const info = commandInfo(ext, item.command);
        for (const view of own) if (evalWhen(item.when, { view })) viewTitleButtons.push({ order, button: { view, command: item.command, title: info.title, icon: info.icon } });
      }
      for (const kb of [].concat(c.keybindings || [])) {
        if (!kb || typeof kb.command !== 'string' || kb.command.startsWith('-')) continue;
        const raw = kb[PLATFORM_KEY] || kb.key;
        if (!raw || !evalWhen(kb.when)) continue;
        const out = { key: normalizeKey(raw), command: kb.command };
        if (kb.args !== undefined) out.args = jsonSafe(kb.args);
        keybindings.push(out);
      }
    }
    // Array sort is stable: equal orders keep manifest order.
    const byOrder = (list) => list.sort((a, b) => a.order - b.order).map((x) => x.button);
    return { containers, views, titleButtons: byOrder(titleButtons), viewTitleButtons: byOrder(viewTitleButtons), keybindings };
  }
  let contributionsTimer = null;
  let lastContributions = null;
  const EMPTY_CONTRIBUTIONS = JSON.stringify({ containers: [], views: [], titleButtons: [], viewTitleButtons: [], keybindings: [] });
  function scheduleContributions() {
    if (contributionsTimer !== null || !state.started) return;
    // Nothing contributes UI and the editor already has the empty snapshot:
    // nothing to compute.
    if (!uiIndexOf().any && lastContributions === EMPTY_CONTRIBUTIONS) return;
    contributionsTimer = setTimeout(() => {
      contributionsTimer = null;
      let snap;
      try {
        snap = contributionsSnapshot();
      } catch (e) {
        host.log('extension host: contributions: ' + describeError(e));
        return;
      }
      const text = JSON.stringify(snap);
      if (text === lastContributions) return;
      lastContributions = text;
      notify('ide2/contributions', snap);
    }, 30);
  }
  events.config.event(() => scheduleContributions());
  events.activeEditor.event(() => scheduleContributions());

  // Commands that show the UI extensions contribute (VS Code's own ids).
  const SIDEBAR_ACTIONS = {
    'workbench.action.focusSideBar': 'focusSideBar',
    'workbench.action.focusActiveEditorGroup': 'focusEditor',
    'workbench.action.closeSidebar': 'closeSideBar',
    'workbench.action.toggleSidebarVisibility': 'toggleSideBar',
  };
  /** Handles a view command; false when `id` is not one. */
  function viewCommand(id) {
    if (id.startsWith('workbench.view.extension.')) {
      notify('ide2/showView', { container: id.slice('workbench.view.extension.'.length) });
      return true;
    }
    if (id in SIDEBAR_ACTIONS) {
      notify('ide2/showView', { action: SIDEBAR_ACTIONS[id] });
      return true;
    }
    const m = /^(.+)\.(focus|open)$/.exec(id);
    if (m && uiIndexOf().views.has(m[1])) {
      notify('ide2/showView', { view: m[1] });
      return true;
    }
    return false;
  }

  // What the editor says is on screen; a view's provider may register
  // after it was shown (the extension activates on `onView:`).
  const viewVisibility = new Map(); // view id → true
  notifications['ide2/viewVisible'] = function (params) {
    const id = String(params.view || '');
    const visible = !!params.visible;
    if (visible) viewVisibility.set(id, true);
    else viewVisibility.delete(id);
    const tree = trees.get(id);
    if (tree) setTreeVisible(tree, visible);
    const wv = webviewViews.get(id);
    if (wv) {
      if (wv.live) setWebviewState(wv.live, { visible });
      else if (visible) resolveWebviewView(wv);
    }
    if (visible && !tree && !wv) activateByEvent('onView:' + id);
  };

  // ========================================================= tree views
  // The host owns expansion and sends the visible rows, flattened.
  const trees = new Map(); // view id → tree state
  const MAX_TREE_ROWS = 5000;
  function viewName(id) {
    const v = uiIndexOf().views.get(id);
    return v ? textOf(v.entry.name) || id : id;
  }
  function treeLabel(item) {
    const l = item.label;
    if (typeof l === 'string') return l;
    if (l && typeof l.label === 'string') return l.label;
    if (item.resourceUri && Uri.isUri(item.resourceUri)) return path.basename(item.resourceUri.fsPath);
    return '';
  }
  function createTree(ext, viewId, options) {
    const provider = meteredProvider(ext, options && options.treeDataProvider);
    if (!provider) throw new Error('Cannot create a tree view without a treeDataProvider');
    const old = trees.get(viewId);
    if (old) old.view.dispose();
    const expand = new EventEmitter();
    const collapse = new EventEmitter();
    const select = new EventEmitter();
    const visibility = new EventEmitter();
    const t = {
      id: viewId,
      ext,
      provider,
      keys: new Map(), // element key → handle (kept, so handles stay stable)
      nodes: new Map(), // handle → { handle, key, element, item, parent, stale }
      byElement: new Map(), // element → handle
      children: new Map(), // handle (0 = root) → child nodes, as last fetched
      expanded: new Set(), // handles
      seen: new Set(), // handles whose initial collapsible state was applied
      nextHandle: 1,
      selection: [],
      header: { title: undefined, description: undefined, message: undefined, badge: undefined },
      visible: false,
      queue: Promise.resolve(),
      timer: null,
      pending: new Set(), // elements to refresh; 'all' inside = everything
      disposed: false,
      expand,
      collapse,
      select,
      visibility,
      subscription: null,
    };
    if (typeof provider.onDidChangeTreeData === 'function') {
      t.subscription = provider.onDidChangeTreeData((arg) => {
        for (const el of arg === undefined || arg === null ? ['all'] : [].concat(arg)) t.pending.add(el === undefined || el === null ? 'all' : el);
        scheduleTree(t, 50);
      });
    }
    const header = (k) => ({
      enumerable: true,
      get: () => t.header[k],
      set: (v) => {
        t.header[k] = v;
        scheduleTree(t, 0);
      },
    });
    t.view = {
      get visible() {
        return t.visible;
      },
      get selection() {
        return t.selection.slice();
      },
      onDidExpandElement: expand.event,
      onDidCollapseElement: collapse.event,
      onDidChangeSelection: select.event,
      onDidChangeVisibility: visibility.event,
      onDidChangeCheckboxState: never,
      reveal: (element, opts) => revealInTree(t, element, opts || {}),
      dispose() {
        if (t.disposed) return;
        t.disposed = true;
        if (t.timer !== null) clearTimeout(t.timer);
        if (t.subscription && typeof t.subscription.dispose === 'function') t.subscription.dispose();
        if (trees.get(viewId) === t) trees.delete(viewId);
        for (const e of [expand, collapse, select, visibility]) e.dispose();
        scheduleContributions();
      },
    };
    for (const k of Object.keys(t.header)) Object.defineProperty(t.view, k, header(k));
    trees.set(viewId, t);
    ext.owned.push(t.view);
    scheduleContributions();
    // Already on screen (the extension activated because it was shown):
    // made visible on the next turn, so listeners added after this call
    // still hear about it.
    if (viewVisibility.get(viewId)) setTimeout(() => !t.disposed && viewVisibility.get(viewId) && setTreeVisible(t, true), 0);
    return t.view;
  }
  /** Run tree work one job at a time: fetches and toggles must not interleave. */
  function treeJob(t, fn) {
    t.queue = t.queue.then(() => (t.disposed ? undefined : fn())).catch((e) => host.log('extension host: tree ' + t.id + ': ' + describeError(e)));
    return t.queue;
  }
  function scheduleTree(t, delay) {
    if (t.timer !== null || t.disposed) return;
    t.timer = setTimeout(() => {
      t.timer = null;
      const pending = t.pending;
      t.pending = new Set();
      treeJob(t, async () => {
        if (pending.size) invalidateTree(t, pending);
        if (t.visible) await sendTree(t);
      });
    }, delay);
  }
  function dropChildren(t, handle) {
    const kids = t.children.get(handle);
    if (!kids) return;
    t.children.delete(handle);
    for (const node of kids) {
      dropChildren(t, node.handle);
      t.nodes.delete(node.handle);
      if (t.byElement.get(node.element) === node.handle) t.byElement.delete(node.element);
    }
  }
  function invalidateTree(t, pending) {
    // An element the tree doesn't know (a fresh object for the same thing)
    // refreshes everything: better a full fetch than a stale row.
    const all = pending.has('all') || Array.from(pending).some((el) => !t.byElement.has(el));
    if (all) {
      t.children.clear();
      t.nodes.clear();
      t.byElement.clear();
      return;
    }
    for (const el of pending) {
      const h = t.byElement.get(el);
      const node = t.nodes.get(h);
      if (node) node.stale = true;
      dropChildren(t, h);
    }
  }
  async function fetchChildren(t, parent) {
    const handle = parent ? parent.handle : 0;
    let elements;
    try {
      elements = await t.provider.getChildren(parent ? parent.element : undefined);
    } catch (e) {
      host.log('extension host: ' + t.id + ' getChildren: ' + describeError(e));
      elements = [];
    }
    const kids = [];
    const used = new Set();
    const list = Array.isArray(elements) ? elements : [];
    for (let i = 0; i < list.length; i++) {
      const element = list[i];
      let item;
      try {
        item = (await t.provider.getTreeItem(element)) || {};
      } catch (e) {
        host.log('extension host: ' + t.id + ' getTreeItem: ' + describeError(e));
        continue;
      }
      // Identity: the item's id when it has one, else its place under the
      // parent (label, then position among same-labelled siblings).
      let key = item.id !== undefined && item.id !== null ? 'id:' + item.id : (parent ? parent.key : '') + '/' + treeLabel(item);
      if (used.has(key)) key += '#' + i;
      used.add(key);
      let h = t.keys.get(key);
      if (h === undefined) {
        h = t.nextHandle++;
        t.keys.set(key, h);
      }
      const node = { handle: h, key, element, item, parent: handle, stale: false };
      t.nodes.set(h, node);
      t.byElement.set(element, h);
      if (!t.seen.has(h)) {
        t.seen.add(h);
        if (item.collapsibleState === 2) t.expanded.add(h);
      }
      kids.push(node);
    }
    t.children.set(handle, kids);
    return kids;
  }
  function rowOf(t, node, depth) {
    const item = node.item;
    const expandable = item.collapsibleState === 1 || item.collapsibleState === 2;
    let description = '';
    if (typeof item.description === 'string') description = item.description;
    else if (item.description === true && item.resourceUri && Uri.isUri(item.resourceUri)) description = item.resourceUri.fsPath;
    return {
      handle: node.handle,
      depth,
      label: treeLabel(item),
      description,
      tooltip: item.tooltip ? markdownText(item.tooltip) : '',
      icon: iconOf(t.ext, item.iconPath),
      expandable,
      expanded: expandable && t.expanded.has(node.handle),
      hasCommand: !!(item.command && item.command.command),
    };
  }
  async function treeRows(t) {
    const rows = [];
    const visit = async (parent, depth) => {
      const handle = parent ? parent.handle : 0;
      const kids = t.children.get(handle) || (await fetchChildren(t, parent));
      for (const node of kids) {
        if (rows.length >= MAX_TREE_ROWS) return;
        if (node.stale) {
          try {
            node.item = (await t.provider.getTreeItem(node.element)) || node.item;
          } catch (e) {
            host.log('extension host: ' + t.id + ' getTreeItem: ' + describeError(e));
          }
          node.stale = false;
        }
        const row = rowOf(t, node, depth);
        rows.push(row);
        if (row.expanded) await visit(node, depth + 1);
      }
    };
    await visit(null, 0);
    return rows;
  }
  async function sendTree(t) {
    const rows = await treeRows(t);
    if (t.disposed) return;
    const h = t.header;
    notify('ide2/tree', {
      view: t.id,
      title: h.title !== undefined ? String(h.title) : viewName(t.id),
      description: h.description ? String(h.description) : '',
      message: h.message ? markdownText(h.message) : '',
      badge: h.badge ? { value: Number(h.badge.value) || 0, tooltip: String(h.badge.tooltip || '') } : null,
      rows,
    });
  }
  function setTreeVisible(t, visible) {
    if (t.visible === visible) return;
    t.visible = visible;
    t.visibility.fire({ visible });
    if (visible) scheduleTree(t, 0);
  }
  function toggleTreeNode(t, node) {
    const expandable = node.item.collapsibleState === 1 || node.item.collapsibleState === 2;
    if (!expandable) return Promise.resolve();
    return treeJob(t, async () => {
      if (t.expanded.has(node.handle)) {
        t.expanded.delete(node.handle);
        t.collapse.fire({ element: node.element });
      } else {
        t.expanded.add(node.handle);
        t.expand.fire({ element: node.element });
      }
      if (t.visible) await sendTree(t);
    });
  }
  function revealInTree(t, element, opts) {
    return treeJob(t, async () => {
      if (!t.children.has(0)) await treeRows(t);
      let h = t.byElement.get(element);
      if (h === undefined && typeof t.provider.getParent === 'function') {
        // Not fetched yet: open its ancestors from the top down.
        const chain = [];
        let p = await t.provider.getParent(element);
        while (p !== undefined && p !== null && chain.length < 64) {
          chain.unshift(p);
          p = await t.provider.getParent(p);
        }
        for (const a of chain) {
          const ah = t.byElement.get(a);
          const node = t.nodes.get(ah);
          if (!node) break;
          if (!t.expanded.has(ah)) {
            t.expanded.add(ah);
            t.expand.fire({ element: a });
          }
          if (!t.children.has(ah)) await fetchChildren(t, node);
        }
        h = t.byElement.get(element);
      }
      const node = t.nodes.get(h);
      if (!node) return;
      for (let up = t.nodes.get(node.parent); up; up = t.nodes.get(up.parent)) t.expanded.add(up.handle);
      if (opts.expand && !t.expanded.has(h)) {
        t.expanded.add(h);
        t.expand.fire({ element });
      }
      if (opts.select !== false) {
        t.selection = [element];
        t.select.fire({ selection: t.selection.slice() });
      }
      if (opts.focus) notify('ide2/showView', { view: t.id });
      if (t.visible) await sendTree(t);
    });
  }
  notifications['ide2/treeToggle'] = function (params) {
    const t = trees.get(String(params.view || ''));
    const node = t && t.nodes.get(params.handle);
    if (node) toggleTreeNode(t, node);
  };
  notifications['ide2/treeClick'] = function (params) {
    const t = trees.get(String(params.view || ''));
    const node = t && t.nodes.get(params.handle);
    if (!node) return;
    t.selection = [node.element];
    t.select.fire({ selection: t.selection.slice() });
    const cmd = node.item.command;
    if (cmd && cmd.command) {
      Promise.resolve()
        .then(() => runCommand(cmd.command, cmd.arguments || []))
        .catch((e) => host.log('extension host: ' + cmd.command + ': ' + describeError(e)));
    } else toggleTreeNode(t, node);
  };

  // ============================================================ webviews
  // Panels (editor tabs) and views (in a side bar) both render HTML the
  // extension supplies; the editor hosts the page, messages pass through.
  const webviews = new Map(); // id → webview record
  const webviewViews = new Map(); // view id → { ext, viewId, provider, live }
  let nextWebviewId = 1;
  let activePanel = null; // id of the focused webview panel
  function setActivePanel(id) {
    if (activePanel === id) return;
    activePanel = id;
    const rec = id === null ? undefined : webviews.get(id);
    if (rec) hostContext.activeWebviewPanelId = rec.viewType;
    else delete hostContext.activeWebviewPanelId;
    scheduleContributions();
  }
  function asWebviewUri(uri) {
    if (!Uri.isUri(uri) || uri.scheme !== 'file') return uri;
    const out = Uri.from({ scheme: 'ide2res', authority: 'file', path: uri.path });
    out._external = 'ide2res://file' + uri.path.split('/').map(encodeURIComponent).join('/');
    return out;
  }
  function resourceRoots(ext, list) {
    if (!Array.isArray(list)) return [ext.dir].concat(state.folders.map((f) => f.uri.fsPath));
    return list.map((u) => (typeof u === 'string' ? u : Uri.isUri(u) ? (u.scheme === 'file' ? u.fsPath : u.toString()) : null)).filter(Boolean);
  }
  function newWebview(ext, kind, viewType, view, title, options) {
    const rec = {
      id: nextWebviewId++,
      kind,
      ext,
      viewType,
      view,
      title: String(title === undefined ? '' : title),
      iconPath: undefined,
      options: Object.assign({}, options || {}),
      html: '',
      opened: false,
      openSoon: false,
      disposed: false,
      visible: false,
      active: false,
      queue: [], // messages posted before the editor knew the webview
      message: new EventEmitter(),
      disposeEvent: new EventEmitter(),
      stateEvent: new EventEmitter(),
      object: null, // the WebviewPanel or WebviewView
      preserveFocus: false,
    };
    rec.webview = {
      get html() {
        return rec.html;
      },
      set html(v) {
        rec.html = String(v === undefined || v === null ? '' : v);
        if (rec.disposed) return;
        if (rec.opened) notify('ide2/webview/html', { id: rec.id, html: rec.html });
        else openWebviewSoon(rec);
      },
      get options() {
        return rec.options;
      },
      set options(o) {
        rec.options = Object.assign({}, o || {});
      },
      onDidReceiveMessage: rec.message.event,
      postMessage(message) {
        if (rec.disposed) return Promise.resolve(false);
        // What the page receives is what JSON carries, as in VS Code:
        // a property that is `undefined` is absent (not null), and the
        // message is not cut at any depth.
        let m;
        try {
          const text = JSON.stringify(message);
          m = text === undefined ? null : JSON.parse(text);
        } catch (e) {
          m = jsonSafe(message);
        }
        if (rec.opened) notify('ide2/webview/post', { id: rec.id, message: m });
        else rec.queue.push(m);
        return Promise.resolve(true);
      },
      asWebviewUri,
      cspSource: 'ide2res:',
    };
    webviews.set(rec.id, rec);
    return rec;
  }
  function openWebview(rec) {
    if (rec.opened || rec.disposed) return;
    rec.opened = true;
    const o = rec.options;
    notify('ide2/webview/open', {
      id: rec.id,
      kind: rec.kind,
      view: rec.view,
      viewType: rec.viewType,
      title: rec.title,
      icon: iconOf(rec.ext, rec.iconPath),
      extension: rec.ext.id,
      extensionDir: rec.ext.dir,
      enableScripts: !!o.enableScripts,
      localResourceRoots: resourceRoots(rec.ext, o.localResourceRoots),
      preserveFocus: !!rec.preserveFocus,
    });
    if (rec.html) notify('ide2/webview/html', { id: rec.id, html: rec.html });
    for (const message of rec.queue.splice(0)) notify('ide2/webview/post', { id: rec.id, message });
  }
  // A view is announced once its page is first set (or its resolver is
  // done), so options set just before the HTML are part of the announcement.
  function openWebviewSoon(rec) {
    if (rec.openSoon) return;
    rec.openSoon = true;
    Promise.resolve().then(() => openWebview(rec));
  }
  function disposeWebview(rec, fromEditor) {
    if (rec.disposed) return;
    rec.disposed = true;
    webviews.delete(rec.id);
    if (!fromEditor && rec.opened) notify('ide2/webview/close', { id: rec.id });
    if (activePanel === rec.id) setActivePanel(null);
    if (rec.kind === 'view') {
      const entry = webviewViews.get(rec.view);
      if (entry && entry.live === rec) entry.live = null;
    }
    rec.disposeEvent.fire();
    for (const e of [rec.message, rec.disposeEvent, rec.stateEvent]) e.dispose();
    if (rec.kind === 'panel') scheduleContributions();
  }
  function setWebviewState(rec, change) {
    let changed = false;
    if (typeof change.visible === 'boolean' && change.visible !== rec.visible) {
      rec.visible = change.visible;
      changed = true;
    }
    if (rec.kind === 'panel' && typeof change.active === 'boolean' && change.active !== rec.active) {
      rec.active = change.active;
      changed = true;
    }
    if (rec.kind === 'panel') {
      if (rec.active) setActivePanel(rec.id);
      else if (activePanel === rec.id) setActivePanel(null);
    }
    if (!changed) return;
    if (rec.kind === 'panel') rec.stateEvent.fire({ webviewPanel: rec.object });
    else rec.stateEvent.fire();
  }
  function createWebviewPanel(ext, viewType, title, showOptions, options) {
    const show = typeof showOptions === 'number' ? { viewColumn: showOptions } : showOptions || {};
    const rec = newWebview(ext, 'panel', String(viewType), '', title, options);
    rec.preserveFocus = !!show.preserveFocus;
    rec.visible = true;
    rec.active = !rec.preserveFocus;
    const panelOptions = Object.assign({}, options || {});
    let viewColumn = typeof show.viewColumn === 'number' && show.viewColumn > 0 ? show.viewColumn : 1;
    const panel = {
      get webview() {
        return rec.webview;
      },
      get viewType() {
        return rec.viewType;
      },
      get title() {
        return rec.title;
      },
      set title(v) {
        rec.title = String(v === undefined || v === null ? '' : v);
        if (rec.opened && !rec.disposed) notify('ide2/webview/title', { id: rec.id, title: rec.title, icon: iconOf(ext, rec.iconPath) });
      },
      get iconPath() {
        return rec.iconPath;
      },
      set iconPath(v) {
        rec.iconPath = v;
        if (rec.opened && !rec.disposed) notify('ide2/webview/title', { id: rec.id, title: rec.title, icon: iconOf(ext, rec.iconPath) });
      },
      get options() {
        return panelOptions;
      },
      get viewColumn() {
        return viewColumn;
      },
      get active() {
        return rec.active;
      },
      get visible() {
        return rec.visible;
      },
      onDidDispose: rec.disposeEvent.event,
      onDidChangeViewState: rec.stateEvent.event,
      reveal(column, preserveFocus) {
        if (rec.disposed) return;
        if (typeof column === 'number' && column > 0) viewColumn = column;
        notify('ide2/webview/reveal', { id: rec.id, preserveFocus: !!preserveFocus });
      },
      dispose() {
        disposeWebview(rec, false);
      },
    };
    rec.object = panel;
    openWebview(rec);
    if (rec.active) setActivePanel(rec.id);
    else scheduleContributions();
    ext.owned.push(panel);
    return panel;
  }
  function registerWebviewView(ext, viewId, provider) {
    if (!provider || typeof provider.resolveWebviewView !== 'function') throw new Error('A webview view provider needs resolveWebviewView');
    const old = webviewViews.get(viewId);
    if (old && old.live) disposeWebview(old.live, false);
    const entry = { ext, viewId, provider, live: null };
    webviewViews.set(viewId, entry);
    scheduleContributions();
    // Resolved on the next turn, as in VS Code: providers often register
    // themselves before they have finished setting up.
    if (viewVisibility.get(viewId)) setTimeout(() => webviewViews.get(viewId) === entry && viewVisibility.get(viewId) && resolveWebviewView(entry), 0);
    const d = new Disposable(() => {
      if (webviewViews.get(viewId) !== entry) return;
      webviewViews.delete(viewId);
      if (entry.live) disposeWebview(entry.live, false);
      scheduleContributions();
    });
    ext.owned.push(d);
    return d;
  }
  function resolveWebviewView(entry) {
    if (entry.live) return;
    const rec = newWebview(entry.ext, 'view', entry.viewId, entry.viewId, viewName(entry.viewId), {});
    rec.visible = true;
    entry.live = rec;
    let description;
    let badge;
    const view = {
      get webview() {
        return rec.webview;
      },
      get viewType() {
        return rec.viewType;
      },
      get title() {
        return rec.title;
      },
      set title(v) {
        rec.title = String(v === undefined || v === null ? '' : v);
        if (rec.opened && !rec.disposed) notify('ide2/webview/title', { id: rec.id, title: rec.title, icon: '' });
      },
      get description() {
        return description;
      },
      set description(v) {
        description = v;
      },
      get badge() {
        return badge;
      },
      set badge(v) {
        badge = v;
      },
      get visible() {
        return rec.visible;
      },
      onDidDispose: rec.disposeEvent.event,
      onDidChangeVisibility: rec.stateEvent.event,
      show(preserveFocus) {
        if (rec.disposed) return;
        if (rec.opened) notify('ide2/webview/reveal', { id: rec.id, preserveFocus: !!preserveFocus });
        else notify('ide2/showView', { view: entry.viewId });
      },
    };
    rec.object = view;
    let result;
    try {
      result = entry.provider.resolveWebviewView(view, { state: undefined }, tokenNone);
    } catch (e) {
      host.log('extension host: resolving ' + entry.viewId + ': ' + describeError(e));
    }
    Promise.resolve(result).then(
      () => openWebview(rec),
      (e) => {
        host.log('extension host: resolving ' + entry.viewId + ': ' + describeError(e));
        openWebview(rec);
      }
    );
  }
  notifications['ide2/webview/message'] = function (params) {
    const rec = webviews.get(params.id);
    if (rec && !rec.disposed) rec.message.fire(params.message);
  };
  notifications['ide2/webview/state'] = function (params) {
    const rec = webviews.get(params.id);
    if (rec && !rec.disposed) setWebviewState(rec, params);
  };
  notifications['ide2/webview/closed'] = function (params) {
    const rec = webviews.get(params.id);
    if (rec) disposeWebview(rec, true);
  };
  host.ui = { evalWhen, contextValue, snapshot: () => contributionsSnapshot(), normalizeKey };

  // ================================================= the API, per extension
  let statusBarIds = 0;
  let terminalIds = 0;
  let progressIds = 0;

  function createApi(ext) {
    const own = (d) => {
      ext.owned.push(d);
      return d;
    };
    // The editor's events: an extension's listeners run as its code.
    const on = (emitter) => (listener, thisArgs, disposables) =>
      emitter.event(
        typeof listener === 'function'
          ? function (e) {
              return runAs(ext, 'events', listener, thisArgs, [e]);
            }
          : listener,
        undefined,
        disposables
      );
    const inert = (feature) => {
      miss(ext, feature);
      return new Disposable(() => {});
    };
    // Namespaces answer unknown members instead of throwing "x is not a
    // function": the extension keeps working without that feature, and the
    // editor shows what was asked for.
    const lenient = (name, target) =>
      new Proxy(target, {
        get(t, prop, receiver) {
          if (prop in t || typeof prop !== 'string') return Reflect.get(t, prop, receiver);
          if (prop === 'then' || prop === 'toJSON') return undefined;
          if (/^on(Did|Will)[A-Z]/.test(prop)) return never;
          if (/^(register|create)[A-Z]/.test(prop)) {
            return () => {
              miss(ext, name + '.' + prop);
              return prop.startsWith('register') ? new Disposable(() => {}) : lenient(name + '.' + prop, { dispose() {} });
            };
          }
          return undefined;
        },
      });

    // ------------------------------------------------------------ commands
    const commandsApi = {
      registerCommand(id, callback, thisArg) {
        if (commands.has(id)) throw new Error("command '" + id + "' already exists");
        const entry = { run: (...args) => runAs(ext, 'commands', callback, thisArg, args), ext };
        commands.set(id, entry);
        pushCommands();
        return own(
          new Disposable(() => {
            if (commands.get(id) === entry) {
              commands.delete(id);
              pushCommands();
            }
          })
        );
      },
      registerTextEditorCommand(id, callback, thisArg) {
        return commandsApi.registerCommand(id, (...args) => {
          const editor = activeEditor();
          if (!editor) return undefined;
          return editor.edit((edit) => callback.call(thisArg, editor, edit, ...args));
        });
      },
      executeCommand(id, ...args) {
        return Promise.resolve().then(() => runCommand(id, args));
      },
      getCommands(filterInternal) {
        const ids = Array.from(commands.keys()).concat(Object.keys(builtinCommands));
        return Promise.resolve(filterInternal ? ids.filter((c) => !c.startsWith('_')) : ids);
      },
    };

    // -------------------------------------------------------------- window
    const showMessage = (type) => (message, ...rest) => {
      let options = {};
      if (rest.length && isPlain(rest[0]) && !('title' in rest[0])) options = rest.shift();
      const items = rest.filter((i) => i !== undefined && i !== null);
      const params = { type, message: String(message), source: ext.displayName, modal: !!options.modal, detail: options.detail, items: items.map((i) => (typeof i === 'string' ? i : String(i.title))) };
      if (!items.length && !options.modal) {
        notify('ide2/message', params);
        return Promise.resolve(undefined);
      }
      return request('ide2/showMessage', params).then(
        (r) => (r && typeof r.index === 'number' ? items[r.index] : undefined),
        () => undefined
      );
    };
    const pickItems = (list) => list.map((i) => (typeof i === 'string' ? { label: i } : { label: String(i.label === undefined ? '' : i.label), description: i.description, detail: i.detail, picked: !!i.picked, separator: i.kind === -1 }));
    function showQuickPick(items, options, token) {
      options = options || {};
      return Promise.resolve(items).then((list) => {
        list = Array.from(list || []);
        if (token && token.isCancellationRequested) return undefined;
        return request('ide2/quickPick', {
          items: pickItems(list),
          title: options.title,
          placeHolder: options.placeHolder,
          canPickMany: !!options.canPickMany,
          matchOnDescription: !!options.matchOnDescription,
          matchOnDetail: !!options.matchOnDetail,
        }).then(
          (r) => {
            if (!r || !Array.isArray(r.picked)) return undefined;
            const chosen = r.picked.map((i) => list[i]).filter((x) => x !== undefined);
            if (options.canPickMany) return chosen;
            return chosen[0];
          },
          () => undefined
        );
      });
    }
    async function showInputBox(options, token) {
      options = options || {};
      let value = options.value;
      let message;
      for (;;) {
        if (token && token.isCancellationRequested) return undefined;
        let r;
        try {
          r = await request('ide2/inputBox', { title: options.title, prompt: options.prompt, placeHolder: options.placeHolder, value, password: !!options.password, validationMessage: message });
        } catch (e) {
          return undefined;
        }
        if (!r || typeof r.value !== 'string') return undefined;
        if (typeof options.validateInput !== 'function') return r.value;
        const verdict = await options.validateInput(r.value);
        const text = typeof verdict === 'string' ? verdict : verdict && verdict.message;
        if (!text || (verdict && verdict.severity !== undefined && verdict.severity < 3)) return r.value;
        // Rejected: ask again, showing why.
        value = r.value;
        message = text;
      }
    }
    function createQuickPick() {
      const accept = new EventEmitter();
      const hide = new EventEmitter();
      const changeValue = new EventEmitter();
      const changeActive = new EventEmitter();
      const changeSelection = new EventEmitter();
      const trigger = new EventEmitter();
      const triggerItem = new EventEmitter();
      let open = 0;
      const qp = {
        items: [],
        value: '',
        placeholder: undefined,
        title: undefined,
        canSelectMany: false,
        matchOnDescription: false,
        matchOnDetail: false,
        activeItems: [],
        selectedItems: [],
        buttons: [],
        busy: false,
        enabled: true,
        ignoreFocusOut: false,
        keepScrollPosition: false,
        step: undefined,
        totalSteps: undefined,
        onDidAccept: accept.event,
        onDidHide: hide.event,
        onDidChangeValue: changeValue.event,
        onDidChangeActive: changeActive.event,
        onDidChangeSelection: changeSelection.event,
        onDidTriggerButton: trigger.event,
        onDidTriggerItemButton: triggerItem.event,
        show() {
          const round = ++open;
          const list = Array.from(qp.items || []);
          request('ide2/quickPick', { items: pickItems(list), title: qp.title, placeHolder: qp.placeholder, canPickMany: !!qp.canSelectMany, matchOnDescription: !!qp.matchOnDescription, matchOnDetail: !!qp.matchOnDetail, value: qp.value }).then(
            (r) => {
              if (round !== open) return;
              if (r && typeof r.value === 'string' && r.value !== qp.value) {
                qp.value = r.value;
                changeValue.fire(qp.value);
              }
              if (!r || !Array.isArray(r.picked)) {
                hide.fire();
                return;
              }
              const chosen = r.picked.map((i) => list[i]).filter((x) => x !== undefined);
              qp.activeItems = chosen.slice(0, 1);
              qp.selectedItems = chosen;
              changeActive.fire(qp.activeItems);
              changeSelection.fire(chosen);
              accept.fire();
              if (round === open) hide.fire();
            },
            () => hide.fire()
          );
        },
        hide() {
          open++;
          notify('ide2/quickPickHide', {});
          hide.fire();
        },
        dispose() {
          open++;
        },
      };
      return qp;
    }
    function createInputBox() {
      const accept = new EventEmitter();
      const hide = new EventEmitter();
      const changeValue = new EventEmitter();
      const box = {
        value: '',
        placeholder: undefined,
        prompt: undefined,
        title: undefined,
        password: false,
        validationMessage: undefined,
        buttons: [],
        busy: false,
        enabled: true,
        ignoreFocusOut: false,
        step: undefined,
        totalSteps: undefined,
        onDidAccept: accept.event,
        onDidHide: hide.event,
        onDidChangeValue: changeValue.event,
        onDidTriggerButton: never,
        show() {
          request('ide2/inputBox', { title: box.title, prompt: box.prompt, placeHolder: box.placeholder, value: box.value, password: !!box.password }).then(
            (r) => {
              if (r && typeof r.value === 'string') {
                if (r.value !== box.value) {
                  box.value = r.value;
                  changeValue.fire(box.value);
                }
                accept.fire();
              }
              hide.fire();
            },
            () => hide.fire()
          );
        },
        hide() {
          hide.fire();
        },
        dispose() {},
      };
      return box;
    }
    function createStatusBarItem(a, b, c) {
      let id;
      let alignment;
      let priority;
      if (typeof a === 'string') {
        id = a;
        alignment = b;
        priority = c;
      } else {
        alignment = a;
        priority = b;
      }
      const key = 'sb' + ++statusBarIds;
      const data = { text: '', tooltip: undefined, color: undefined, backgroundColor: undefined, command: undefined, name: undefined, accessibilityInformation: undefined };
      let visible = false;
      let disposed = false;
      let timer = null;
      const push = () => {
        if (timer !== null || disposed) return;
        timer = setTimeout(() => {
          timer = null;
          if (disposed) return;
          const command = typeof data.command === 'string' ? { command: data.command, title: '' } : data.command;
          notify('ide2/statusBar', {
            id: key,
            extension: ext.id,
            name: data.name || id || ext.displayName,
            text: String(data.text || ''),
            tooltip: data.tooltip ? markdownText(data.tooltip) : undefined,
            color: plainOptions(data.color),
            backgroundColor: plainOptions(data.backgroundColor),
            command: command ? ticketFor(command) : undefined,
            alignment: alignment === 2 ? 'right' : 'left',
            priority: typeof priority === 'number' ? priority : 0,
            visible,
          });
        }, 0);
      };
      const item = {
        id: id || ext.id,
        alignment: alignment === undefined ? 1 : alignment,
        priority,
        show() {
          visible = true;
          push();
        },
        hide() {
          visible = false;
          push();
        },
        dispose() {
          if (disposed) return;
          disposed = true;
          notify('ide2/statusBar', { id: key, disposed: true });
        },
      };
      for (const k of Object.keys(data)) {
        Object.defineProperty(item, k, {
          enumerable: true,
          get: () => data[k],
          set: (v) => {
            data[k] = v;
            if (visible) push();
          },
        });
      }
      return own(item);
    }
    function createOutputChannel(name, options) {
      const log = isPlain(options) && options.log;
      notify('ide2/output', { channel: name, op: 'create', log: !!log });
      const levelChange = new EventEmitter();
      const stamp = () => {
        const d = new Date();
        const p = (n, w = 2) => String(n).padStart(w, '0');
        return d.getFullYear() + '-' + p(d.getMonth() + 1) + '-' + p(d.getDate()) + ' ' + p(d.getHours()) + ':' + p(d.getMinutes()) + ':' + p(d.getSeconds()) + '.' + p(d.getMilliseconds(), 3);
      };
      const fmt = host.builtin('util').format;
      const line = (level) => (message, ...args) => outputAppend(name, stamp() + ' [' + level + '] ' + (message instanceof Error ? describeError(message) : args.length ? fmt(message, ...args) : String(message)) + '\n');
      const channel = {
        name,
        append: (value) => outputAppend(name, String(value)),
        appendLine: (value) => outputAppend(name, String(value) + '\n'),
        replace(value) {
          channelBuffers.delete(name);
          notify('ide2/output', { channel: name, op: 'clear' });
          outputAppend(name, String(value));
        },
        clear() {
          channelBuffers.delete(name);
          notify('ide2/output', { channel: name, op: 'clear' });
        },
        show() {
          notify('ide2/output', { channel: name, op: 'show' });
        },
        hide() {},
        dispose() {
          notify('ide2/output', { channel: name, op: 'dispose' });
        },
        // LogOutputChannel
        logLevel: 3,
        onDidChangeLogLevel: levelChange.event,
        trace: line('trace'),
        debug: line('debug'),
        info: line('info'),
        warn: line('warning'),
        error: line('error'),
      };
      return own(channel);
    }
    function createTextEditorDecorationType(options) {
      const key = 'deco' + ++decorationKeys;
      notify('ide2/decorationType', { key, extension: ext.id, options: plainOptions(options) || {} });
      return own({
        key,
        dispose() {
          notify('ide2/decorationType', { key, disposed: true });
        },
      });
    }
    function withProgress(options, task) {
      const token = 'ide2-progress-' + ++progressIds;
      const title = options && options.title ? String(options.title) : ext.displayName;
      let percent = 0;
      request('window/workDoneProgress/create', { token }).catch(() => {});
      notify('$/progress', { token, value: { kind: 'begin', title, cancellable: false } });
      const progress = {
        report(value) {
          if (!value) return;
          if (typeof value.increment === 'number') percent = Math.min(100, percent + value.increment);
          notify('$/progress', { token, value: { kind: 'report', message: value.message ? String(value.message) : undefined, percentage: percent || undefined } });
        },
      };
      const end = () => notify('$/progress', { token, value: { kind: 'end' } });
      let result;
      try {
        result = Promise.resolve(task(progress, tokenNone));
      } catch (e) {
        end();
        return Promise.reject(e);
      }
      return result.then(
        (v) => {
          end();
          return v;
        },
        (e) => {
          end();
          throw e;
        }
      );
    }
    function createTerminal(nameOrOptions, shellPath, shellArgs) {
      const o = isPlain(nameOrOptions) ? nameOrOptions : { name: nameOrOptions, shellPath, shellArgs };
      const id = 'term' + ++terminalIds;
      if (o.pty) miss(ext, 'pseudo-terminals');
      notify('ide2/terminal', { id, op: 'create', name: o.name || ext.displayName, cwd: o.cwd ? (typeof o.cwd === 'string' ? o.cwd : o.cwd.fsPath) : undefined, shellPath: o.shellPath, shellArgs: o.shellArgs, env: jsonSafe(o.env), hidden: !!o.hideFromUser });
      return own({
        name: o.name || ext.displayName,
        processId: Promise.resolve(undefined),
        creationOptions: o,
        exitStatus: undefined,
        state: { isInteractedWith: false, shell: undefined },
        shellIntegration: undefined,
        sendText(text, addNewLine) {
          notify('ide2/terminal', { id, op: 'sendText', text: String(text) + (addNewLine === false ? '' : '\n') });
        },
        show(preserveFocus) {
          notify('ide2/terminal', { id, op: 'show', preserveFocus: !!preserveFocus });
        },
        hide() {},
        dispose() {
          notify('ide2/terminal', { id, op: 'dispose' });
        },
      });
    }
    const tabGroup = () => ({ isActive: true, viewColumn: 1, activeTab: undefined, tabs: [] });
    const windowApi = lenient('window', {
      get activeTextEditor() {
        return activeEditor();
      },
      get visibleTextEditors() {
        return Array.from(state.editors.values());
      },
      onDidChangeActiveTextEditor: on(events.activeEditor),
      onDidChangeVisibleTextEditors: on(events.visibleEditors),
      onDidChangeTextEditorSelection: on(events.selection),
      onDidChangeTextEditorVisibleRanges: on(events.visibleRanges),
      onDidChangeTextEditorOptions: on(events.editorOptions),
      onDidChangeTextEditorViewColumn: never,
      get state() {
        return { focused: state.windowFocused, active: state.windowFocused };
      },
      onDidChangeWindowState: on(events.windowState),
      get activeColorTheme() {
        return { kind: state.themeKind };
      },
      onDidChangeActiveColorTheme: on(events.theme),
      showInformationMessage: showMessage(3),
      showWarningMessage: showMessage(2),
      showErrorMessage: showMessage(1),
      showQuickPick,
      showInputBox,
      createQuickPick,
      createInputBox,
      createStatusBarItem,
      setStatusBarMessage(text, hideAfter) {
        const item = createStatusBarItem(1, -1000);
        item.text = String(text);
        item.show();
        const d = new Disposable(() => item.dispose());
        if (typeof hideAfter === 'number') setTimeout(() => d.dispose(), hideAfter);
        else if (hideAfter && typeof hideAfter.then === 'function') hideAfter.then(() => d.dispose(), () => d.dispose());
        return d;
      },
      createOutputChannel,
      createTextEditorDecorationType,
      withProgress,
      withScmProgress: (task) => task({ report() {} }),
      showTextDocument: (doc, options, preserveFocus) => showDocument(doc, typeof options === 'number' ? { viewColumn: options, preserveFocus } : options),
      createTerminal,
      terminals: [],
      activeTerminal: undefined,
      onDidOpenTerminal: never,
      onDidCloseTerminal: never,
      onDidChangeActiveTerminal: never,
      onDidChangeTerminalState: never,
      onDidChangeTerminalShellIntegration: never,
      onDidStartTerminalShellExecution: never,
      onDidEndTerminalShellExecution: never,
      showOpenDialog: (options) => request('ide2/openDialog', jsonSafe(options || {})).then((r) => (Array.isArray(r) && r.length ? r.map((p) => Uri.file(p)) : undefined), () => undefined),
      showSaveDialog: (options) => request('ide2/saveDialog', jsonSafe(options || {})).then((r) => (typeof r === 'string' ? Uri.file(r) : undefined), () => undefined),
      showWorkspaceFolderPick: () => Promise.resolve(state.folders[0]),
      registerTreeDataProvider(viewId, provider) {
        const view = createTree(ext, String(viewId), { treeDataProvider: provider });
        return new Disposable(() => view.dispose());
      },
      createTreeView: (viewId, options) => createTree(ext, String(viewId), options),
      createWebviewPanel: (viewType, title, showOptions, options) => createWebviewPanel(ext, viewType, title, showOptions, options),
      registerWebviewViewProvider: (viewId, provider) => registerWebviewView(ext, String(viewId), provider),
      // Panels are not restored across restarts: nothing to deserialize.
      registerWebviewPanelSerializer: () => new Disposable(() => {}),
      registerCustomEditorProvider: () => inert('custom editors'),
      registerUriHandler: () => inert('URI handlers'),
      registerFileDecorationProvider: () => inert('file decorations'),
      registerTerminalLinkProvider: () => new Disposable(() => {}),
      registerTerminalProfileProvider: () => new Disposable(() => {}),
      registerTerminalQuickFixProvider: () => new Disposable(() => {}),
      tabGroups: { all: [tabGroup()], activeTabGroup: tabGroup(), onDidChangeTabs: never, onDidChangeTabGroups: never, close: () => Promise.resolve(false) },
      activeNotebookEditor: undefined,
      visibleNotebookEditors: [],
      onDidChangeActiveNotebookEditor: never,
      onDidChangeVisibleNotebookEditors: never,
      onDidChangeNotebookEditorSelection: never,
      onDidChangeNotebookEditorVisibleRanges: never,
      showNotebookDocument: () => Promise.reject(new Error('Notebooks are not available')),
    });

    // ----------------------------------------------------------- workspace
    const fsError = (e, uri) => {
      switch (e && e.code) {
        case 'ENOENT':
          return FileSystemError.FileNotFound(uri);
        case 'EEXIST':
          return FileSystemError.FileExists(uri);
        case 'ENOTDIR':
          return FileSystemError.FileNotADirectory(uri);
        case 'EISDIR':
        case 'ERR_FS_EISDIR':
          return FileSystemError.FileIsADirectory(uri);
        case 'EACCES':
        case 'EPERM':
          return FileSystemError.NoPermissions(uri);
      }
      return e instanceof Error ? e : new Error(String(e));
    };
    const fileType = (st) => (st.isSymbolicLink() ? 64 : 0) | (st.isDirectory() ? 2 : st.isFile() ? 1 : 0);
    const fsCall = (uri, fn) =>
      new Promise((resolve, reject) => {
        try {
          if (uri.scheme !== 'file') throw FileSystemError.Unavailable(uri);
          resolve(fn(uri.fsPath));
        } catch (e) {
          reject(fsError(e, uri));
        }
      });
    const workspaceFs = {
      stat: (uri) =>
        fsCall(uri, (p) => {
          const link = fs.lstatSync(p);
          const st = link.isSymbolicLink() ? fs.statSync(p, { throwIfNoEntry: false }) || link : link;
          return { type: (link.isSymbolicLink() ? 64 : 0) | (st.isDirectory() ? 2 : st.isFile() ? 1 : 0), ctime: st.birthtimeMs, mtime: st.mtimeMs, size: st.size };
        }),
      readDirectory: (uri) => fsCall(uri, (p) => fs.readdirSync(p, { withFileTypes: true }).map((d) => [d.name, fileType(d)])),
      readFile: (uri) =>
        fsCall(uri, (p) => {
          // A Buffer, as VS Code's Node host hands out: extensions call
          // `.toString()` on it for the text (Tailwind finds its CSS so).
          return Buffer.from(fs.readFileSync(p));
        }),
      writeFile: (uri, content) =>
        fsCall(uri, (p) => {
          fs.mkdirSync(path.dirname(p), { recursive: true });
          fs.writeFileSync(p, Buffer.from(content.buffer, content.byteOffset, content.byteLength));
        }),
      createDirectory: (uri) => fsCall(uri, (p) => void fs.mkdirSync(p, { recursive: true })),
      delete: (uri, options) => fsCall(uri, (p) => fs.rmSync(p, { recursive: !!(options && options.recursive), force: false })),
      rename: (from, to, options) =>
        fsCall(from, (p) => {
          if (fs.existsSync(to.fsPath) && !(options && options.overwrite)) throw FileSystemError.FileExists(to);
          fs.mkdirSync(path.dirname(to.fsPath), { recursive: true });
          fs.renameSync(p, to.fsPath);
        }),
      copy: (from, to, options) =>
        fsCall(from, (p) => {
          if (fs.existsSync(to.fsPath) && !(options && options.overwrite)) throw FileSystemError.FileExists(to);
          fs.mkdirSync(path.dirname(to.fsPath), { recursive: true });
          fs.cpSync(p, to.fsPath, { recursive: true });
        }),
      isWritableFileSystem: (scheme) => (scheme === 'file' ? true : undefined),
    };
    function findFiles(include, exclude, maxResults) {
      const bases = [];
      let includeRe;
      if (typeof include === 'string') {
        includeRe = host.globToRegExp(include);
        for (const f of state.folders) bases.push(f.uri.fsPath);
      } else if (include) {
        includeRe = host.globToRegExp(include.pattern);
        bases.push(include.base || include.baseUri.fsPath);
      } else return Promise.resolve([]);
      const excludeRe = typeof exclude === 'string' ? host.globToRegExp(exclude) : exclude && exclude.pattern ? host.globToRegExp(exclude.pattern) : null;
      const out = [];
      for (const base of bases) {
        // `null` means "no excludes at all", including ignored files.
        for (const rel of host.listFiles(base, 50000, exclude !== null)) {
          if (!includeRe.test(rel)) continue;
          if (excludeRe && excludeRe.test(rel)) continue;
          out.push(Uri.file(path.join(base, rel)));
          if (maxResults && out.length >= maxResults) return Promise.resolve(out);
        }
      }
      return Promise.resolve(out);
    }
    function createFileSystemWatcher(pattern, ignoreCreate, ignoreChange, ignoreDelete) {
      const matches = globMatcher(pattern);
      const created = new EventEmitter();
      const changed = new EventEmitter();
      const deleted = new EventEmitter();
      const w = {
        ignoreCreateEvents: !!ignoreCreate,
        ignoreChangeEvents: !!ignoreChange,
        ignoreDeleteEvents: !!ignoreDelete,
        onDidCreate: created.event,
        onDidChange: changed.event,
        onDidDelete: deleted.event,
        _feed(uri, type) {
          if (!matches(uri)) return;
          if (type === 1 && !ignoreCreate) created.fire(uri);
          else if (type === 2 && !ignoreChange) changed.fire(uri);
          else if (type === 3 && !ignoreDelete) deleted.fire(uri);
        },
        dispose() {
          watchers.delete(w);
        },
      };
      watchers.add(w);
      return own(w);
    }
    const folderOf = (uri) => {
      let best;
      for (const f of state.folders) {
        const rel = path.relative(f.uri.fsPath, uri.fsPath);
        if (rel === '' || (!rel.startsWith('..') && !path.isAbsolute(rel))) if (!best || f.uri.fsPath.length > best.uri.fsPath.length) best = f;
      }
      return best;
    };
    const workspaceApi = lenient('workspace', {
      get workspaceFolders() {
        return state.folders.length ? state.folders.slice() : undefined;
      },
      get name() {
        return state.folders.length ? state.folders[0].name : undefined;
      },
      get rootPath() {
        return state.folders.length ? state.folders[0].uri.fsPath : undefined;
      },
      workspaceFile: undefined,
      isTrusted: true,
      onDidGrantWorkspaceTrust: never,
      onDidChangeWorkspaceFolders: on(events.folders),
      getWorkspaceFolder: (uri) => folderOf(uri),
      asRelativePath(pathOrUri, includeWorkspaceFolder) {
        const p = typeof pathOrUri === 'string' ? pathOrUri : pathOrUri.fsPath;
        const folder = folderOf(Uri.file(p));
        if (!folder) return p;
        const rel = path.relative(folder.uri.fsPath, p);
        return (includeWorkspaceFolder === true || (includeWorkspaceFolder === undefined && state.folders.length > 1) ? folder.name + '/' : '') + rel;
      },
      updateWorkspaceFolders: () => false,
      get textDocuments() {
        return Array.from(state.documents.values()).concat(Array.from(background.values()));
      },
      openTextDocument: openDocument,
      onDidOpenTextDocument: on(events.openDoc),
      onDidCloseTextDocument: on(events.closeDoc),
      onDidChangeTextDocument: on(events.changeDoc),
      onDidSaveTextDocument: on(events.saveDoc),
      onWillSaveTextDocument: on(events.willSaveDoc),
      onDidCreateFiles: on(events.createFiles),
      onDidDeleteFiles: on(events.deleteFiles),
      onDidRenameFiles: on(events.renameFiles),
      onWillCreateFiles: never,
      onWillDeleteFiles: never,
      onWillRenameFiles: never,
      applyEdit: (edit) => applyWorkspaceEdit(edit),
      fs: workspaceFs,
      findFiles,
      createFileSystemWatcher,
      getConfiguration,
      onDidChangeConfiguration: on(events.config),
      registerTextDocumentContentProvider(scheme, provider) {
        contentProviders.set(scheme, provider);
        return own(new Disposable(() => contentProviders.delete(scheme)));
      },
      registerFileSystemProvider: () => inert('virtual file systems'),
      registerTaskProvider: () => inert('tasks'),
      registerNotebookSerializer: () => inert('notebooks'),
      saveAll: () => request('ide2/executeCommand', { command: 'workbench.action.files.saveAll', arguments: [] }).then((r) => !!(r && r.ok), () => false),
      save: (uri) => request('ide2/save', { uri: uri.toString() }).then((r) => (r ? uri : undefined), () => undefined),
      notebookDocuments: [],
      onDidOpenNotebookDocument: never,
      onDidCloseNotebookDocument: never,
      onDidChangeNotebookDocument: never,
      onDidSaveNotebookDocument: never,
      onWillSaveNotebookDocument: never,
    });

    // ----------------------------------------------------------- languages
    const reg = (kind, metaOf) => (selector, provider, ...rest) => addProvider(ext, kind, selector, provider, metaOf ? metaOf(...rest) : {});
    const accept = (kind) => (selector, provider) => addProvider(ext, kind, selector, provider, {});
    const languagesApi = lenient('languages', {
      createDiagnosticCollection: (name) => createDiagnosticCollection(ext, name),
      getDiagnostics: (uri) => allDiagnostics(uri),
      onDidChangeDiagnostics: on(events.diagnostics),
      match: (selector, document) => matchSelector(selector, document),
      getLanguages() {
        languageForPath('x.txt');
        return Promise.resolve(Array.from(new Set(Array.from(languageTable.exts.values()).concat(Array.from(languageTable.names.values())))));
      },
      setTextDocumentLanguage(document, languageId) {
        if (document._languageId !== languageId) {
          events.closeDoc.fire(document);
          document._languageId = languageId;
          events.openDoc.fire(document);
          activateByEvent('onLanguage:' + languageId);
        }
        return Promise.resolve(document);
      },
      setLanguageConfiguration: () => new Disposable(() => {}),
      createLanguageStatusItem: (id, selector) => own({ id, selector, name: undefined, severity: 0, text: '', detail: undefined, busy: false, command: undefined, accessibilityInformation: undefined, dispose() {} }),
      registerCompletionItemProvider: reg('completion', (...chars) => ({ triggerCharacters: chars.flat().filter((c) => typeof c === 'string') })),
      registerInlineCompletionItemProvider: accept('inlineCompletion'),
      registerHoverProvider: accept('hover'),
      registerDefinitionProvider: accept('definition'),
      registerTypeDefinitionProvider: accept('typeDefinition'),
      registerImplementationProvider: accept('implementation'),
      registerDeclarationProvider: accept('declaration'),
      registerReferenceProvider: accept('references'),
      registerDocumentHighlightProvider: accept('documentHighlight'),
      registerMultiDocumentHighlightProvider: accept('multiDocumentHighlight'),
      registerDocumentSymbolProvider: accept('documentSymbol'),
      registerWorkspaceSymbolProvider: (provider) => addProvider(ext, 'workspaceSymbol', '*', provider, {}),
      registerCodeActionsProvider: reg('codeAction', (metadata) => metadata || {}),
      registerCodeLensProvider: accept('codeLens'),
      registerDocumentFormattingEditProvider: accept('formatting'),
      registerDocumentRangeFormattingEditProvider: accept('rangeFormatting'),
      registerOnTypeFormattingEditProvider: accept('onTypeFormatting'),
      registerRenameProvider: accept('rename'),
      registerSignatureHelpProvider: reg('signatureHelp', (...rest) => (isPlain(rest[0]) ? rest[0] : { triggerCharacters: rest.flat().filter((c) => typeof c === 'string') })),
      registerDocumentLinkProvider: accept('documentLink'),
      registerColorProvider: accept('color'),
      registerFoldingRangeProvider: accept('foldingRange'),
      registerSelectionRangeProvider: accept('selectionRange'),
      registerInlayHintsProvider: accept('inlayHints'),
      registerDocumentSemanticTokensProvider: accept('semanticTokens'),
      registerDocumentRangeSemanticTokensProvider: accept('rangeSemanticTokens'),
      registerCallHierarchyProvider: accept('callHierarchy'),
      registerTypeHierarchyProvider: accept('typeHierarchy'),
      registerLinkedEditingRangeProvider: accept('linkedEditingRange'),
      registerEvaluatableExpressionProvider: accept('evaluatableExpression'),
      registerInlineValuesProvider: accept('inlineValues'),
      registerDocumentDropEditProvider: accept('documentDropEdit'),
      registerDocumentPasteEditProvider: accept('documentPasteEdit'),
    });

    // ----------------------------------------------------------------- env
    const telemetryChange = new EventEmitter();
    const envApi = lenient('env', {
      appName: state.options.appName || 'ide2',
      appRoot: state.options.appRoot || '',
      appHost: 'desktop',
      uriScheme: 'ide2',
      language: 'en',
      machineId: state.options.machineId || 'ide2-machine',
      sessionId: state.options.sessionId || 'ide2-session',
      isNewAppInstall: false,
      isTelemetryEnabled: false,
      onDidChangeTelemetryEnabled: telemetryChange.event,
      remoteName: undefined,
      shell: (globalThis.process.env && globalThis.process.env.SHELL) || '/bin/zsh',
      uiKind: 1,
      logLevel: 3,
      onDidChangeLogLevel: never,
      onDidChangeShell: never,
      clipboard: {
        readText: () => request('ide2/clipboardRead', {}).then((r) => (typeof r === 'string' ? r : ''), () => ''),
        writeText: (text) => request('ide2/clipboardWrite', { text: String(text) }).then(() => undefined, () => undefined),
      },
      openExternal: (uri) => request('ide2/openExternal', { uri: uri.toString(true) }).then((r) => r !== false, () => false),
      asExternalUri: (uri) => Promise.resolve(uri),
      createTelemetryLogger: () => ({ onDidChangeEnableStates: never, isUsageEnabled: false, isErrorsEnabled: false, logUsage() {}, logError() {}, dispose() {} }),
    });

    // ---------------------------------------------------------- extensions
    const extensionsApi = {
      getExtension(id) {
        const e = state.extensions.get(String(id).toLowerCase());
        return e ? extensionObject(e) : undefined;
      },
      get all() {
        return Array.from(state.extensions.values()).map(extensionObject);
      },
      onDidChange: on(events.extensions),
    };

    // ------------------------------------------------- features not here
    const inertObject = (feature, extra) => () => {
      miss(ext, feature);
      return lenient(feature, Object.assign({ dispose() {} }, extra || {}));
    };
    const debugApi = lenient('debug', {
      activeDebugSession: undefined,
      activeDebugConsole: { append() {}, appendLine() {} },
      activeStackItem: undefined,
      breakpoints: [],
      onDidChangeActiveDebugSession: never,
      onDidStartDebugSession: never,
      onDidTerminateDebugSession: never,
      onDidReceiveDebugSessionCustomEvent: never,
      onDidChangeBreakpoints: never,
      onDidChangeActiveStackItem: never,
      registerDebugConfigurationProvider: () => inert('debugger'),
      registerDebugAdapterDescriptorFactory: () => inert('debugger'),
      registerDebugAdapterTrackerFactory: () => inert('debugger'),
      registerDebugVisualizationProvider: () => inert('debugger'),
      startDebugging: () => Promise.resolve(false),
      stopDebugging: () => Promise.resolve(),
      addBreakpoints() {},
      removeBreakpoints() {},
      asDebugSourceUri: (source) => Uri.file(String((source && source.path) || '')),
    });
    const tasksApi = lenient('tasks', {
      registerTaskProvider: () => inert('tasks'),
      fetchTasks: () => Promise.resolve([]),
      executeTask: () => Promise.reject(new Error('Tasks from extensions are not available')),
      taskExecutions: [],
      onDidStartTask: never,
      onDidEndTask: never,
      onDidStartTaskProcess: never,
      onDidEndTaskProcess: never,
    });
    const scmApi = lenient('scm', {
      inputBox: { value: '', placeholder: '', enabled: true, visible: false },
      createSourceControl: inertObject('source control providers', {
        inputBox: { value: '', placeholder: '', enabled: true, visible: false },
        createResourceGroup: (id, label) => ({ id, label, resourceStates: [], hideWhenEmpty: false, dispose() {} }),
      }),
    });
    const itemCollection = () => {
      const m = new Map();
      return { get size() { return m.size; }, replace(items) { m.clear(); for (const i of items) m.set(i.id, i); }, forEach(cb) { m.forEach((v) => cb(v)); }, add(i) { m.set(i.id, i); }, delete(id) { m.delete(id); }, get(id) { return m.get(id); }, [Symbol.iterator]: () => m[Symbol.iterator]() };
    };
    const testsApi = lenient('tests', {
      createTestController: inertObject('test explorer', {
        items: itemCollection(),
        createRunProfile: () => ({ dispose() {} }),
        createTestItem: (id, label, uri) => ({ id, label, uri, children: itemCollection(), tags: [], canResolveChildren: false, busy: false }),
        createTestRun: () => ({ enqueued() {}, started() {}, skipped() {}, failed() {}, errored() {}, passed() {}, appendOutput() {}, end() {}, token: tokenNone }),
        invalidateTestResults() {},
      }),
    });
    const notebooksApi = lenient('notebooks', {
      createNotebookController: inertObject('notebooks', { onDidChangeSelectedNotebooks: never, onDidReceiveMessage: never, createNotebookCellExecution: () => ({}), updateNotebookAffinity() {} }),
      registerNotebookCellStatusBarItemProvider: () => inert('notebooks'),
      createRendererMessaging: () => ({ onDidReceiveMessage: never, postMessage: () => Promise.resolve(false) }),
    });
    const authenticationApi = lenient('authentication', {
      getSession: (providerId, scopes, options) => (options && (options.createIfNone || options.forceNewSession) ? Promise.reject(new Error('Signing in through extensions is not available in this editor')) : Promise.resolve(undefined)),
      getAccounts: () => Promise.resolve([]),
      onDidChangeSessions: never,
      registerAuthenticationProvider: () => inert('sign-in providers'),
    });
    const commentsApi = lenient('comments', { createCommentController: inertObject('comment threads', { createCommentThread: () => ({ dispose() {} }) }) });
    const chatApi = lenient('chat', { createChatParticipant: inertObject('chat participants', { onDidReceiveFeedback: never }) });
    const lmApi = lenient('lm', {
      tools: [],
      selectChatModels: () => Promise.resolve([]),
      onDidChangeChatModels: never,
      registerTool: () => new Disposable(() => {}),
      invokeTool: () => Promise.reject(new Error('Language model tools are not available')),
      registerMcpServerDefinitionProvider: () => new Disposable(() => {}),
      registerLanguageModelChatProvider: () => new Disposable(() => {}),
    });
    const l10nApi = {
      t(message, ...args) {
        if (isPlain(message) && typeof message.message === 'string') {
          args = Array.isArray(message.args) ? message.args : [message.args || {}];
          message = message.message;
        }
        const named = args.length === 1 && isPlain(args[0]) ? args[0] : null;
        return String(message).replace(/\{([^}]+)\}/g, (m, key) => {
          const v = named ? named[key] : args[Number(key)];
          return v === undefined ? m : String(v);
        });
      },
      bundle: undefined,
      uri: undefined,
    };

    const api = Object.assign({}, T, {
      commands: commandsApi,
      window: windowApi,
      workspace: workspaceApi,
      languages: languagesApi,
      env: envApi,
      extensions: extensionsApi,
      debug: debugApi,
      tasks: tasksApi,
      scm: scmApi,
      tests: testsApi,
      notebooks: notebooksApi,
      authentication: authenticationApi,
      comments: commentsApi,
      chat: chatApi,
      lm: lmApi,
      l10n: l10nApi,
    });
    // An API class this host doesn't define: a permissive stand-in, so
    // `new vscode.Something(…)` at load time doesn't stop the extension.
    return new Proxy(api, {
      get(target, prop, receiver) {
        if (prop in target || typeof prop !== 'string') return Reflect.get(target, prop, receiver);
        if (/^[A-Z]/.test(prop)) {
          miss(ext, 'vscode.' + prop);
          const Stand = {
            [prop]: class {
              constructor(...args) {
                this.args = args;
              }
            },
          }[prop];
          target[prop] = Stand;
          return Stand;
        }
        return undefined;
      },
    });
  }

  // =========================================================== lifecycle
  function setFolders(list) {
    state.folders = (list || []).map((f, index) => ({ uri: parseUri(f.uri), name: f.name || path.basename(parseUri(f.uri).fsPath), index }));
  }
  function loadExtensions(list) {
    uiIndex = null;
    const seen = new Set();
    for (const info of list || []) {
      if (!info || !info.dir) continue;
      const ext = readExtension(info);
      if (!ext) continue;
      seen.add(ext.id);
      const old = state.extensions.get(ext.id);
      if (old && old.dir === ext.dir) continue;
      state.extensions.set(ext.id, ext);
    }
    return seen;
  }
  requests.initialize = function (params) {
    const o = params.initializationOptions || {};
    state.options = o;
    setFolders(params.workspaceFolders || (params.rootUri ? [{ uri: params.rootUri, name: '' }] : []));
    if (o.themeKind) state.themeKind = o.themeKind;
    if (o.nodePath) globalThis.process.execPath = o.nodePath;
    host.nodeCompact = !!o.nodeCompact;
    loadExtensions(o.extensions);
    config.files.user = o.settingsFile || null;
    config.files.overrides = o.workspaceStorage ? path.join(o.workspaceStorage, 'settings.json') : null;
    config.files.workspace = state.folders.length ? path.join(state.folders[0].uri.fsPath, '.vscode', 'settings.json') : null;
    config.layers.editor = layerOf(o.settings || {});
    setEditorLayers(o.ide2Layers);
    loadDefaults();
    reloadConfiguration(true);
    // Settings files edited by hand are picked up without a restart.
    const poll = setInterval(() => reloadConfiguration(false), 2000);
    if (poll && poll.unref) poll.unref();
    return {
      capabilities: {
        textDocumentSync: { openClose: true, change: 2, save: { includeText: false } },
        executeCommandProvider: { commands: [] },
        workspace: { workspaceFolders: { supported: true, changeNotifications: true } },
      },
      serverInfo: { name: 'ide2-extension-host', version: '1' },
    };
  };
  notifications.initialized = function () {
    startExtensions();
  };
  requests.shutdown = async function () {
    for (const ext of state.extensions.values()) if (ext.promise) await deactivate(ext);
    flushMementos(null);
    return null;
  };
  notifications.exit = function () {
    flushMementos(null);
    host.exit(0);
  };
  // The editor went away without a shutdown: keep what extensions stored.
  host.closing = function () {
    flushMementos(null);
  };
  notifications['workspace/didChangeConfiguration'] = function (params) {
    const before = configSnapshot();
    if (isPlain(params.settings)) config.layers.editor = layerOf(params.settings);
    if (isPlain(params.ide2Layers)) {
      const deny = JSON.stringify(config.denyParts);
      setEditorLayers(params.ide2Layers);
      if (JSON.stringify(config.denyParts) !== deny) reloadConfiguration(true);
    }
    config.merged.clear();
    fireConfigChange(before);
  };
  notifications['workspace/didChangeWorkspaceFolders'] = function (params) {
    const ev = params.event || {};
    const removed = (ev.removed || []).map((f) => f.uri);
    const current = state.folders.filter((f) => !removed.includes(f.uri.toString())).map((f) => ({ uri: f.uri.toString(), name: f.name }));
    for (const f of ev.added || []) if (!current.some((c) => c.uri === f.uri)) current.push(f);
    const before = state.folders;
    setFolders(current);
    events.folders.fire({ added: state.folders.filter((f) => !before.some((b) => b.uri.toString() === f.uri.toString())), removed: before.filter((b) => !state.folders.some((f) => f.uri.toString() === b.uri.toString())) });
  };
  notifications['ide2/windowState'] = function (params) {
    state.windowFocused = !!params.focused;
    events.windowState.fire({ focused: state.windowFocused, active: state.windowFocused });
  };
  notifications['ide2/theme'] = function (params) {
    state.themeKind = params.kind || 2;
    events.theme.fire({ kind: state.themeKind });
  };
  // Extensions installed, removed, enabled or disabled while running.
  notifications['ide2/extensionsChanged'] = function (params) {
    const seen = loadExtensions(params.extensions);
    const gone = Array.from(state.extensions.values()).filter((e) => !seen.has(e.id));
    Promise.all(gone.map((e) => (e.promise ? deactivate(e) : Promise.resolve()))).then(() => {
      for (const e of gone) state.extensions.delete(e.id);
      languageTable = null;
      uiIndex = null;
      const before = configSnapshot();
      loadDefaults();
      config.merged.clear();
      fireConfigChange(before);
      events.extensions.fire();
      if (state.started) startExtensions();
    });
  };
  // The Resource Meter's numbers (cheap: no heap walk). `threadCpuMs` is
  // everything the JavaScript thread did, attributed or not.
  requests['ide2/costs'] = function () {
    const extensions = [];
    for (const ext of state.extensions.values()) if (ext.main) extensions.push(Object.assign({ id: ext.id, state: ext.state, activationMs: ext.activationMs, activatedBy: ext.activatedBy }, costOf(ext)));
    return { threadCpuMs: host.cpuNow(), footprint: host.footprint(), extensions };
  };
  requests['ide2/stats'] = function () {
    return { memory: host.memory(), extensions: Array.from(state.extensions.values()).map(statusOf), documents: state.documents.size, commands: commands.size };
  };
  // For tests: run code inside the host.
  requests['ide2/eval'] = function (params) {
    if (!state.options.allowEval) throw new Error('eval is disabled');
    return Promise.resolve(Function('host', 'state', params.code)(host, state)).then((v) => jsonSafe(v));
  };
})();
