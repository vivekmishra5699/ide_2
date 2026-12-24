// The `vscode` API: its value types (Position, Range, Uri, Diagnostic…)
// and enums. These are shared by every extension, so an object made by one
// passes `instanceof` in another. The namespaces (`window`, `workspace`,
// `languages`…) are built per extension in `server.js`, which also owns the
// state behind them.
(function () {
  'use strict';
  const host = globalThis.__host;
  const path = host.builtin('path');
  const T = {}; // everything exported as `vscode.X`
  host.types = T;

  const illegal = (name) => new Error("Illegal argument '" + name + "'");

  // ------------------------------------------------------------ Position
  class Position {
    constructor(line, character) {
      if (!(line >= 0)) throw illegal('line must be non-negative');
      if (!(character >= 0)) throw illegal('character must be non-negative');
      this._line = line;
      this._character = character;
    }
    get line() {
      return this._line;
    }
    get character() {
      return this._character;
    }
    static isPosition(o) {
      return o instanceof Position || (!!o && typeof o.line === 'number' && typeof o.character === 'number');
    }
    static of(o) {
      return o instanceof Position ? o : new Position(o.line, o.character);
    }
    isBefore(o) {
      return this._line < o.line || (this._line === o.line && this._character < o.character);
    }
    isBeforeOrEqual(o) {
      return this._line < o.line || (this._line === o.line && this._character <= o.character);
    }
    isAfter(o) {
      return !this.isBeforeOrEqual(o);
    }
    isAfterOrEqual(o) {
      return !this.isBefore(o);
    }
    isEqual(o) {
      return this._line === o.line && this._character === o.character;
    }
    compareTo(o) {
      return this._line < o.line ? -1 : this._line > o.line ? 1 : this._character < o.character ? -1 : this._character > o.character ? 1 : 0;
    }
    translate(lineDelta, characterDelta) {
      if (lineDelta && typeof lineDelta === 'object') ({ lineDelta, characterDelta } = lineDelta);
      return new Position(this._line + (lineDelta || 0), this._character + (characterDelta || 0));
    }
    with(line, character) {
      if (line && typeof line === 'object') ({ line, character } = line);
      return new Position(line === undefined ? this._line : line, character === undefined ? this._character : character);
    }
    toJSON() {
      return { line: this._line, character: this._character };
    }
  }
  T.Position = Position;

  // --------------------------------------------------------------- Range
  class Range {
    constructor(a, b, c, d) {
      let start, end;
      if (typeof a === 'number') {
        start = new Position(a, b);
        end = new Position(c, d);
      } else {
        if (!a || !b) throw illegal('start or end');
        start = Position.of(a);
        end = Position.of(b);
      }
      if (start.isBefore(end)) {
        this._start = start;
        this._end = end;
      } else {
        this._start = end;
        this._end = start;
      }
    }
    get start() {
      return this._start;
    }
    get end() {
      return this._end;
    }
    static isRange(o) {
      return o instanceof Range || (!!o && Position.isPosition(o.start) && Position.isPosition(o.end));
    }
    static of(o) {
      return o instanceof Range ? o : new Range(o.start, o.end);
    }
    get isEmpty() {
      return this._start.isEqual(this._end);
    }
    get isSingleLine() {
      return this._start.line === this._end.line;
    }
    contains(o) {
      if (Range.isRange(o)) return this.contains(o.start) && this.contains(o.end);
      if (Position.isPosition(o)) return !(Position.of(o).isBefore(this._start) || this._end.isBefore(o));
      return false;
    }
    isEqual(o) {
      return this._start.isEqual(o.start) && this._end.isEqual(o.end);
    }
    intersection(o) {
      const start = this._start.isAfter(o.start) ? this._start : Position.of(o.start);
      const end = this._end.isBefore(o.end) ? this._end : Position.of(o.end);
      return start.isAfter(end) ? undefined : new Range(start, end);
    }
    union(o) {
      if (this.contains(o)) return this;
      if (Range.of(o).contains(this)) return Range.of(o);
      return new Range(this._start.isBefore(o.start) ? this._start : o.start, this._end.isAfter(o.end) ? this._end : o.end);
    }
    with(start, end) {
      if (start && !Position.isPosition(start)) ({ start, end } = start);
      return new Range(start || this._start, end || this._end);
    }
    toJSON() {
      return [this._start.toJSON(), this._end.toJSON()];
    }
  }
  T.Range = Range;

  class Selection extends Range {
    constructor(a, b, c, d) {
      let anchor, active;
      if (typeof a === 'number') {
        anchor = new Position(a, b);
        active = new Position(c, d);
      } else {
        anchor = Position.of(a);
        active = Position.of(b);
      }
      super(anchor, active);
      this._anchor = anchor;
      this._active = active;
    }
    get anchor() {
      return this._anchor;
    }
    get active() {
      return this._active;
    }
    get isReversed() {
      return this._anchor === this._end && !this._anchor.isEqual(this._start);
    }
    toJSON() {
      return { start: this.start.toJSON(), end: this.end.toJSON(), active: this.active.toJSON(), anchor: this.anchor.toJSON() };
    }
  }
  T.Selection = Selection;

  // ----------------------------------------------------------------- Uri
  const encodePath = (p) => p.replace(/[^A-Za-z0-9\-._~!$&'()*+,;=:@/]/g, (c) => encodeURIComponent(c)).replace(/[!'()*]/g, (c) => '%' + c.charCodeAt(0).toString(16).toUpperCase());
  const encodeMinimal = (p) => p.replace(/[#?]/g, (c) => encodeURIComponent(c));
  const decode = (s) => {
    try {
      return decodeURIComponent(s);
    } catch (e) {
      return s;
    }
  };
  class Uri {
    constructor(scheme, authority, pathPart, query, fragment) {
      this.scheme = scheme || '';
      this.authority = authority || '';
      this.path = pathPart || '';
      this.query = query || '';
      this.fragment = fragment || '';
      // file URIs always have an absolute path.
      if (this.scheme === 'file' && this.path[0] !== '/') this.path = '/' + this.path;
      Object.defineProperty(this, '_external', { value: null, writable: true, enumerable: false });
    }
    static isUri(o) {
      return o instanceof Uri || (!!o && typeof o.scheme === 'string' && typeof o.path === 'string' && typeof o.fsPath === 'string' && typeof o.with === 'function');
    }
    static parse(value, strict) {
      const m = /^(([^:/?#]+?):)?(\/\/([^/?#]*))?([^?#]*)(\?([^#]*))?(#(.*))?/.exec(String(value));
      if (!m) return new Uri('', '', '', '', '');
      if (strict && !m[2]) throw new Error('[UriError]: Scheme is missing: ' + value);
      const u = new Uri(m[2] || 'file', decode(m[4] || ''), decode(m[5] || ''), decode(m[7] || ''), decode(m[9] || ''));
      return u;
    }
    static file(p) {
      p = String(p).replace(/\\/g, '/');
      let authority = '';
      if (p.startsWith('//')) {
        const i = p.indexOf('/', 2);
        authority = i === -1 ? p.slice(2) : p.slice(2, i);
        p = i === -1 ? '/' : p.slice(i);
      }
      return new Uri('file', authority, p, '', '');
    }
    static from(c) {
      return new Uri(c.scheme, c.authority, c.path, c.query, c.fragment);
    }
    static joinPath(base, ...segments) {
      if (!base.path) throw new Error('[UriError]: cannot call joinPath on URI without path');
      return base.with({ path: path.posix.join(base.path, ...segments) });
    }
    static revive(o) {
      if (!o) return o;
      if (o instanceof Uri) return o;
      return new Uri(o.scheme, o.authority, o.path, o.query, o.fragment);
    }
    get fsPath() {
      if (this.authority && this.path.length > 1 && this.scheme === 'file') return '//' + this.authority + this.path;
      return this.path;
    }
    with(change) {
      if (!change) return this;
      const pick = (k) => (change[k] === undefined ? this[k] : change[k] === null ? '' : change[k]);
      return new Uri(pick('scheme'), pick('authority'), pick('path'), pick('query'), pick('fragment'));
    }
    toString(skipEncoding) {
      if (!skipEncoding && this._external) return this._external;
      const enc = skipEncoding ? encodeMinimal : encodePath;
      let out = '';
      if (this.scheme) out += this.scheme + ':';
      if (this.authority || this.scheme === 'file') out += '//';
      if (this.authority) out += skipEncoding ? this.authority : encodeURIComponent(this.authority).replace(/%3A/gi, ':').replace(/%40/g, '@');
      out += enc(this.path);
      if (this.query) out += '?' + (skipEncoding ? this.query : encodeURIComponent(this.query).replace(/%3D/gi, '=').replace(/%26/g, '&').replace(/%2F/gi, '/'));
      if (this.fragment) out += '#' + (skipEncoding ? this.fragment : encodeURIComponent(this.fragment));
      if (!skipEncoding) this._external = out;
      return out;
    }
    toJSON() {
      return { $mid: 1, fsPath: this.fsPath, external: this.toString(), path: this.path, scheme: this.scheme, authority: this.authority || undefined, query: this.query || undefined, fragment: this.fragment || undefined };
    }
  }
  T.Uri = Uri;

  // ------------------------------------------------ Disposable and events
  class Disposable {
    constructor(callOnDispose) {
      this._fn = callOnDispose;
    }
    static from(...items) {
      return new Disposable(() => {
        for (const d of items) if (d && typeof d.dispose === 'function') d.dispose();
      });
    }
    dispose() {
      if (typeof this._fn === 'function') {
        const fn = this._fn;
        this._fn = undefined;
        fn();
      }
    }
  }
  T.Disposable = Disposable;

  class EventEmitter {
    constructor() {
      this._listeners = [];
      this._disposed = false;
      const self = this;
      this.event = function (listener, thisArgs, disposables) {
        if (self._disposed) return new Disposable(() => {});
        const entry = { listener, thisArgs };
        self._listeners.push(entry);
        const d = new Disposable(() => {
          const i = self._listeners.indexOf(entry);
          if (i !== -1) self._listeners.splice(i, 1);
        });
        if (Array.isArray(disposables)) disposables.push(d);
        else if (disposables && typeof disposables.add === 'function') disposables.add(d);
        return d;
      };
    }
    fire(data) {
      if (this._disposed) return;
      for (const l of this._listeners.slice()) {
        try {
          l.listener.call(l.thisArgs, data);
        } catch (e) {
          host.reportUncaught(e);
        }
      }
    }
    get hasListeners() {
      return this._listeners.length > 0;
    }
    dispose() {
      this._disposed = true;
      this._listeners = [];
    }
  }
  T.EventEmitter = EventEmitter;

  const neverEvent = () => new Disposable(() => {});
  const tokenNone = Object.freeze({ isCancellationRequested: false, onCancellationRequested: neverEvent });
  const tokenCancelled = Object.freeze({
    isCancellationRequested: true,
    onCancellationRequested: (listener, thisArgs) => {
      const h = setTimeout(() => listener.call(thisArgs), 0);
      return new Disposable(() => clearTimeout(h));
    },
  });
  class CancellationTokenSource {
    constructor(parent) {
      this._token = undefined;
      this._emitter = undefined;
      this._cancelled = false;
      if (parent && typeof parent.onCancellationRequested === 'function') {
        this._parentListener = parent.onCancellationRequested(() => this.cancel());
        if (parent.isCancellationRequested) this._cancelled = true;
      }
    }
    get token() {
      if (!this._token) {
        if (this._cancelled) this._token = tokenCancelled;
        else {
          this._emitter = new EventEmitter();
          const self = this;
          this._token = {
            get isCancellationRequested() {
              return self._cancelled;
            },
            onCancellationRequested: this._emitter.event,
          };
        }
      }
      return this._token;
    }
    cancel() {
      if (this._cancelled) return;
      this._cancelled = true;
      if (this._emitter) {
        this._emitter.fire(undefined);
        this._emitter.dispose();
      } else if (!this._token) this._token = tokenCancelled;
    }
    dispose() {
      if (this._parentListener) this._parentListener.dispose();
      if (this._emitter) this._emitter.dispose();
    }
  }
  T.CancellationTokenSource = CancellationTokenSource;
  host.tokenNone = tokenNone;
  class CancellationError extends Error {
    constructor() {
      super('Canceled');
      this.name = 'Canceled';
    }
  }
  T.CancellationError = CancellationError;

  // ------------------------------------------------------------- strings
  class MarkdownString {
    constructor(value, supportThemeIcons) {
      this.value = value || '';
      this.isTrusted = undefined;
      this.supportThemeIcons = !!supportThemeIcons;
      this.supportHtml = false;
      this.baseUri = undefined;
    }
    static isMarkdownString(o) {
      return o instanceof MarkdownString || (!!o && typeof o.value === 'string' && typeof o.appendMarkdown === 'function');
    }
    appendText(value) {
      this.value += String(value)
        .replace(/[\\`*_{}[\]()#+\-!~]/g, '\\$&')
        .replace(/([ \t]+)/g, (_m, g) => '&nbsp;'.repeat(g.length))
        .replace(/>/gm, '\\>')
        .replace(/\n/g, '\n\n');
      return this;
    }
    appendMarkdown(value) {
      this.value += value;
      return this;
    }
    appendCodeblock(code, language) {
      this.value += '\n```' + (language || '') + '\n' + code + '\n```\n';
      return this;
    }
  }
  T.MarkdownString = MarkdownString;

  class SnippetString {
    constructor(value) {
      this.value = value || '';
      this._tabstop = 1;
    }
    static isSnippetString(o) {
      return o instanceof SnippetString || (!!o && typeof o.value === 'string' && typeof o.appendPlaceholder === 'function');
    }
    appendText(s) {
      this.value += String(s).replace(/\$|}|\\/g, '\\$&');
      return this;
    }
    appendTabstop(n) {
      this.value += '$' + (n === undefined ? this._tabstop++ : n);
      return this;
    }
    appendPlaceholder(value, n) {
      if (typeof value === 'function') {
        const nested = new SnippetString();
        nested._tabstop = this._tabstop;
        value(nested);
        this._tabstop = nested._tabstop;
        value = nested.value;
      } else value = String(value).replace(/\$|}|\\/g, '\\$&');
      this.value += '${' + (n === undefined ? this._tabstop++ : n) + ':' + value + '}';
      return this;
    }
    appendChoice(values, n) {
      this.value += '${' + (n === undefined ? this._tabstop++ : n) + '|' + values.map((v) => String(v).replace(/[|\\,]/g, '\\$&')).join(',') + '|}';
      return this;
    }
    appendVariable(name, defaultValue) {
      if (typeof defaultValue === 'function') {
        const nested = new SnippetString();
        nested._tabstop = this._tabstop;
        defaultValue(nested);
        this._tabstop = nested._tabstop;
        defaultValue = nested.value;
      } else if (typeof defaultValue === 'string') defaultValue = defaultValue.replace(/\$|}/g, '\\$&');
      this.value += '${' + name + (defaultValue ? ':' + defaultValue : '') + '}';
      return this;
    }
  }
  T.SnippetString = SnippetString;

  class ThemeColor {
    constructor(id) {
      this.id = id;
    }
  }
  T.ThemeColor = ThemeColor;
  class ThemeIcon {
    constructor(id, color) {
      this.id = id;
      this.color = color;
    }
  }
  ThemeIcon.File = new ThemeIcon('file');
  ThemeIcon.Folder = new ThemeIcon('folder');
  T.ThemeIcon = ThemeIcon;

  // --------------------------------------------------------------- edits
  const EndOfLine = { LF: 1, CRLF: 2 };
  class TextEdit {
    constructor(range, newText) {
      this.range = range;
      this.newText = newText;
    }
    static isTextEdit(o) {
      return o instanceof TextEdit || (!!o && Range.isRange(o.range) && typeof o.newText === 'string');
    }
    static replace(range, newText) {
      return new TextEdit(range, newText);
    }
    static insert(position, newText) {
      return new TextEdit(new Range(position, position), newText);
    }
    static delete(range) {
      return new TextEdit(range, '');
    }
    static setEndOfLine(eol) {
      const e = new TextEdit(new Range(0, 0, 0, 0), '');
      e.newEol = eol;
      return e;
    }
  }
  T.TextEdit = TextEdit;
  class SnippetTextEdit {
    constructor(range, snippet) {
      this.range = range;
      this.snippet = snippet;
    }
    static replace(range, snippet) {
      return new SnippetTextEdit(range, snippet);
    }
    static insert(position, snippet) {
      return new SnippetTextEdit(new Range(position, position), snippet);
    }
  }
  T.SnippetTextEdit = SnippetTextEdit;

  class WorkspaceEdit {
    constructor() {
      this._edits = []; // { kind: 'text', uri, edit } | { kind: 'file', from, to, options }
    }
    replace(uri, range, newText, metadata) {
      this._edits.push({ kind: 'text', uri, edit: new TextEdit(range, newText), metadata });
    }
    insert(uri, position, newText, metadata) {
      this.replace(uri, new Range(position, position), newText, metadata);
    }
    delete(uri, range, metadata) {
      this.replace(uri, range, '', metadata);
    }
    has(uri) {
      return this._edits.some((e) => e.kind === 'text' && e.uri.toString() === uri.toString());
    }
    set(uri, edits) {
      if (!edits) {
        this._edits = this._edits.filter((e) => !(e.kind === 'text' && e.uri.toString() === uri.toString()));
        return;
      }
      for (let edit of edits) {
        let metadata;
        if (Array.isArray(edit)) [edit, metadata] = edit;
        if (edit instanceof SnippetTextEdit) edit = new TextEdit(edit.range, edit.snippet.value.replace(/\$\{\d+:([^}]*)\}/g, '$1').replace(/\$\d+|\$\{\d+\}/g, ''));
        this._edits.push({ kind: 'text', uri, edit, metadata });
      }
    }
    get(uri) {
      return this._edits.filter((e) => e.kind === 'text' && e.uri.toString() === uri.toString()).map((e) => e.edit);
    }
    createFile(uri, options, metadata) {
      this._edits.push({ kind: 'file', from: undefined, to: uri, options, metadata });
    }
    deleteFile(uri, options, metadata) {
      this._edits.push({ kind: 'file', from: uri, to: undefined, options, metadata });
    }
    renameFile(from, to, options, metadata) {
      this._edits.push({ kind: 'file', from, to, options, metadata });
    }
    entries() {
      const map = new Map();
      for (const e of this._edits) {
        if (e.kind !== 'text') continue;
        const k = e.uri.toString();
        if (!map.has(k)) map.set(k, [e.uri, []]);
        map.get(k)[1].push(e.edit);
      }
      return Array.from(map.values());
    }
    get size() {
      return this.entries().length + this._edits.filter((e) => e.kind === 'file').length;
    }
  }
  T.WorkspaceEdit = WorkspaceEdit;

  // --------------------------------------------------------- diagnostics
  const DiagnosticSeverity = { Error: 0, Warning: 1, Information: 2, Hint: 3 };
  const DiagnosticTag = { Unnecessary: 1, Deprecated: 2 };
  class Location {
    constructor(uri, rangeOrPosition) {
      this.uri = uri;
      if (!rangeOrPosition) this.range = undefined;
      else if (Range.isRange(rangeOrPosition)) this.range = Range.of(rangeOrPosition);
      else if (Position.isPosition(rangeOrPosition)) this.range = new Range(rangeOrPosition, rangeOrPosition);
      else throw new Error('Illegal argument');
    }
  }
  T.Location = Location;
  class DiagnosticRelatedInformation {
    constructor(location, message) {
      this.location = location;
      this.message = message;
    }
  }
  T.DiagnosticRelatedInformation = DiagnosticRelatedInformation;
  class Diagnostic {
    constructor(range, message, severity) {
      if (!Range.isRange(range)) throw new TypeError('range must be set');
      if (message === undefined || message === null) throw new TypeError('message must be set');
      this.range = range;
      this.message = message;
      this.severity = severity === undefined ? DiagnosticSeverity.Error : severity;
      this.source = undefined;
      this.code = undefined;
      this.relatedInformation = undefined;
      this.tags = undefined;
    }
  }
  T.Diagnostic = Diagnostic;

  // ---------------------------------------------------------- completion
  const CompletionItemKind = { Text: 0, Method: 1, Function: 2, Constructor: 3, Field: 4, Variable: 5, Class: 6, Interface: 7, Module: 8, Property: 9, Unit: 10, Value: 11, Enum: 12, Keyword: 13, Snippet: 14, Color: 15, File: 16, Reference: 17, Folder: 18, EnumMember: 19, Constant: 20, Struct: 21, Event: 22, Operator: 23, TypeParameter: 24, User: 25, Issue: 26 };
  class CompletionItem {
    constructor(label, kind) {
      this.label = label;
      this.kind = kind;
    }
  }
  T.CompletionItem = CompletionItem;
  class CompletionList {
    constructor(items, isIncomplete) {
      this.items = items || [];
      this.isIncomplete = !!isIncomplete;
    }
  }
  T.CompletionList = CompletionList;
  class InlineCompletionItem {
    constructor(insertText, range, command) {
      this.insertText = insertText;
      this.range = range;
      this.command = command;
    }
  }
  T.InlineCompletionItem = InlineCompletionItem;
  class InlineCompletionList {
    constructor(items) {
      this.items = items;
    }
  }
  T.InlineCompletionList = InlineCompletionList;

  class Hover {
    constructor(contents, range) {
      if (!contents) throw new Error('Illegal argument, contents must be defined');
      this.contents = Array.isArray(contents) ? contents : [contents];
      this.range = range;
    }
  }
  T.Hover = Hover;

  // -------------------------------------------------------- code actions
  class CodeActionKind {
    constructor(value) {
      this.value = value;
    }
    append(parts) {
      return new CodeActionKind(this.value ? this.value + '.' + parts : parts);
    }
    intersects(other) {
      return this.contains(other) || other.contains(this);
    }
    contains(other) {
      return this.value === other.value || other.value.startsWith(this.value + '.') || this.value === '';
    }
  }
  CodeActionKind.Empty = new CodeActionKind('');
  CodeActionKind.QuickFix = new CodeActionKind('quickfix');
  CodeActionKind.Refactor = new CodeActionKind('refactor');
  CodeActionKind.RefactorExtract = new CodeActionKind('refactor.extract');
  CodeActionKind.RefactorInline = new CodeActionKind('refactor.inline');
  CodeActionKind.RefactorMove = new CodeActionKind('refactor.move');
  CodeActionKind.RefactorRewrite = new CodeActionKind('refactor.rewrite');
  CodeActionKind.Source = new CodeActionKind('source');
  CodeActionKind.SourceOrganizeImports = new CodeActionKind('source.organizeImports');
  CodeActionKind.SourceFixAll = new CodeActionKind('source.fixAll');
  CodeActionKind.Notebook = new CodeActionKind('notebook');
  T.CodeActionKind = CodeActionKind;
  class CodeAction {
    constructor(title, kind) {
      this.title = title;
      this.kind = kind;
    }
  }
  T.CodeAction = CodeAction;
  class CodeLens {
    constructor(range, command) {
      this.range = range;
      this.command = command;
    }
    get isResolved() {
      return !!this.command;
    }
  }
  T.CodeLens = CodeLens;
  class DocumentLink {
    constructor(range, target) {
      this.range = range;
      this.target = target;
    }
  }
  T.DocumentLink = DocumentLink;

  // -------------------------------------------------------------- colour
  class Color {
    constructor(red, green, blue, alpha) {
      this.red = red;
      this.green = green;
      this.blue = blue;
      this.alpha = alpha;
    }
  }
  T.Color = Color;
  class ColorInformation {
    constructor(range, color) {
      this.range = range;
      this.color = color;
    }
  }
  T.ColorInformation = ColorInformation;
  class ColorPresentation {
    constructor(label) {
      this.label = label;
    }
  }
  T.ColorPresentation = ColorPresentation;

  // ------------------------------------------------------------- symbols
  const SymbolKind = { File: 0, Module: 1, Namespace: 2, Package: 3, Class: 4, Method: 5, Property: 6, Field: 7, Constructor: 8, Enum: 9, Interface: 10, Function: 11, Variable: 12, Constant: 13, String: 14, Number: 15, Boolean: 16, Array: 17, Object: 18, Key: 19, Null: 20, EnumMember: 21, Struct: 22, Event: 23, Operator: 24, TypeParameter: 25 };
  class SymbolInformation {
    constructor(name, kind, a, b, c) {
      this.name = name;
      this.kind = kind;
      if (typeof a === 'string' || a === undefined || a === null) {
        // (name, kind, containerName, location)
        this.containerName = a || '';
        this.location = b;
      } else if (a instanceof Location) {
        this.location = a;
        this.containerName = typeof b === 'string' ? b : '';
      } else {
        // deprecated (name, kind, range, uri, containerName)
        this.location = new Location(b, a);
        this.containerName = c || '';
      }
    }
  }
  T.SymbolInformation = SymbolInformation;
  class DocumentSymbol {
    constructor(name, detail, kind, range, selectionRange) {
      this.name = name;
      this.detail = detail;
      this.kind = kind;
      this.range = range;
      this.selectionRange = selectionRange;
      this.children = [];
    }
  }
  T.DocumentSymbol = DocumentSymbol;

  class FoldingRange {
    constructor(start, end, kind) {
      this.start = start;
      this.end = end;
      this.kind = kind;
    }
  }
  T.FoldingRange = FoldingRange;
  class SelectionRange {
    constructor(range, parent) {
      this.range = range;
      this.parent = parent;
    }
  }
  T.SelectionRange = SelectionRange;

  class ParameterInformation {
    constructor(label, documentation) {
      this.label = label;
      this.documentation = documentation;
    }
  }
  T.ParameterInformation = ParameterInformation;
  class SignatureInformation {
    constructor(label, documentation) {
      this.label = label;
      this.documentation = documentation;
      this.parameters = [];
    }
  }
  T.SignatureInformation = SignatureInformation;
  class SignatureHelp {
    constructor() {
      this.signatures = [];
      this.activeSignature = 0;
      this.activeParameter = 0;
    }
  }
  T.SignatureHelp = SignatureHelp;

  class InlayHintLabelPart {
    constructor(value) {
      this.value = value;
    }
  }
  T.InlayHintLabelPart = InlayHintLabelPart;
  class InlayHint {
    constructor(position, label, kind) {
      this.position = position;
      this.label = label;
      this.kind = kind;
    }
  }
  T.InlayHint = InlayHint;
  class DocumentHighlight {
    constructor(range, kind) {
      this.range = range;
      this.kind = kind === undefined ? 0 : kind;
    }
  }
  T.DocumentHighlight = DocumentHighlight;

  class SemanticTokensLegend {
    constructor(tokenTypes, tokenModifiers) {
      this.tokenTypes = tokenTypes;
      this.tokenModifiers = tokenModifiers || [];
    }
  }
  T.SemanticTokensLegend = SemanticTokensLegend;
  class SemanticTokens {
    constructor(data, resultId) {
      this.data = data;
      this.resultId = resultId;
    }
  }
  T.SemanticTokens = SemanticTokens;
  class SemanticTokensBuilder {
    constructor(legend) {
      this._legend = legend;
      this._rows = [];
    }
    push(a, b, c, d, e) {
      if (typeof a === 'number') this._rows.push([a, b, c, d, e || 0]);
      else {
        // (range, tokenType, tokenModifiers)
        const type = this._legend ? this._legend.tokenTypes.indexOf(b) : 0;
        let mods = 0;
        for (const m of c || []) mods |= 1 << Math.max(0, this._legend ? this._legend.tokenModifiers.indexOf(m) : 0);
        this._rows.push([a.start.line, a.start.character, a.end.character - a.start.character, type, mods]);
      }
    }
    build(resultId) {
      const rows = this._rows.slice().sort((x, y) => x[0] - y[0] || x[1] - y[1]);
      const data = new Uint32Array(rows.length * 5);
      let line = 0;
      let char = 0;
      rows.forEach((r, i) => {
        data[i * 5] = r[0] - line;
        data[i * 5 + 1] = r[0] === line ? r[1] - char : r[1];
        data[i * 5 + 2] = r[2];
        data[i * 5 + 3] = r[3];
        data[i * 5 + 4] = r[4];
        line = r[0];
        char = r[1];
      });
      return new SemanticTokens(data, resultId);
    }
  }
  T.SemanticTokensBuilder = SemanticTokensBuilder;
  class SemanticTokensEdit {
    constructor(start, deleteCount, data) {
      this.start = start;
      this.deleteCount = deleteCount;
      this.data = data;
    }
  }
  T.SemanticTokensEdit = SemanticTokensEdit;
  class SemanticTokensEdits {
    constructor(edits, resultId) {
      this.edits = edits;
      this.resultId = resultId;
    }
  }
  T.SemanticTokensEdits = SemanticTokensEdits;

  class CallHierarchyItem {
    constructor(kind, name, detail, uri, range, selectionRange) {
      Object.assign(this, { kind, name, detail, uri, range, selectionRange });
    }
  }
  T.CallHierarchyItem = CallHierarchyItem;
  class CallHierarchyIncomingCall {
    constructor(from, fromRanges) {
      this.from = from;
      this.fromRanges = fromRanges;
    }
  }
  T.CallHierarchyIncomingCall = CallHierarchyIncomingCall;
  class CallHierarchyOutgoingCall {
    constructor(to, fromRanges) {
      this.to = to;
      this.fromRanges = fromRanges;
    }
  }
  T.CallHierarchyOutgoingCall = CallHierarchyOutgoingCall;
  class TypeHierarchyItem {
    constructor(kind, name, detail, uri, range, selectionRange) {
      Object.assign(this, { kind, name, detail, uri, range, selectionRange });
    }
  }
  T.TypeHierarchyItem = TypeHierarchyItem;
  class LinkedEditingRanges {
    constructor(ranges, wordPattern) {
      this.ranges = ranges;
      this.wordPattern = wordPattern;
    }
  }
  T.LinkedEditingRanges = LinkedEditingRanges;
  class EvaluatableExpression {
    constructor(range, expression) {
      this.range = range;
      this.expression = expression;
    }
  }
  T.EvaluatableExpression = EvaluatableExpression;
  class InlineValueText {
    constructor(range, text) {
      this.range = range;
      this.text = text;
    }
  }
  T.InlineValueText = InlineValueText;
  class DocumentDropEdit {
    constructor(insertText) {
      this.insertText = insertText;
    }
  }
  T.DocumentDropEdit = DocumentDropEdit;
  class DocumentPasteEdit {
    constructor(insertText, title, kind) {
      this.insertText = insertText;
      this.title = title;
      this.kind = kind;
    }
  }
  T.DocumentPasteEdit = DocumentPasteEdit;

  // ------------------------------------------------------ files and trees
  class RelativePattern {
    constructor(base, pattern) {
      if (typeof base === 'string') {
        this.baseUri = Uri.file(base);
        this.base = base;
      } else if (Uri.isUri(base)) {
        this.baseUri = base;
        this.base = base.fsPath;
      } else if (base && base.uri) {
        this.baseUri = base.uri;
        this.base = base.uri.fsPath;
      } else throw illegal('base');
      this.pattern = pattern;
    }
  }
  T.RelativePattern = RelativePattern;
  const FileType = { Unknown: 0, File: 1, Directory: 2, SymbolicLink: 64 };
  class FileSystemError extends Error {
    constructor(messageOrUri, code) {
      super(Uri.isUri(messageOrUri) ? messageOrUri.toString(true) : messageOrUri || 'Unknown Error');
      this.code = code || 'Unknown';
      this.name = this.code + ' (FileSystemError)';
    }
    static FileExists(m) {
      return new FileSystemError(m, 'FileExists');
    }
    static FileNotFound(m) {
      return new FileSystemError(m, 'FileNotFound');
    }
    static FileNotADirectory(m) {
      return new FileSystemError(m, 'FileNotADirectory');
    }
    static FileIsADirectory(m) {
      return new FileSystemError(m, 'FileIsADirectory');
    }
    static NoPermissions(m) {
      return new FileSystemError(m, 'NoPermissions');
    }
    static Unavailable(m) {
      return new FileSystemError(m, 'Unavailable');
    }
  }
  T.FileSystemError = FileSystemError;
  class TreeItem {
    constructor(labelOrUri, collapsibleState) {
      if (Uri.isUri(labelOrUri)) this.resourceUri = labelOrUri;
      else this.label = labelOrUri;
      this.collapsibleState = collapsibleState === undefined ? 0 : collapsibleState;
    }
  }
  T.TreeItem = TreeItem;
  class DataTransferItem {
    constructor(value) {
      this.value = value;
    }
    async asString() {
      return typeof this.value === 'string' ? this.value : JSON.stringify(this.value);
    }
    asFile() {
      return undefined;
    }
  }
  T.DataTransferItem = DataTransferItem;
  class DataTransfer {
    constructor() {
      this._m = new Map();
    }
    get(mime) {
      return this._m.get(mime);
    }
    set(mime, item) {
      this._m.set(mime, item);
    }
    forEach(cb, thisArg) {
      for (const [k, v] of this._m) cb.call(thisArg, v, k, this);
    }
    [Symbol.iterator]() {
      return this._m[Symbol.iterator]();
    }
  }
  T.DataTransfer = DataTransfer;

  // ----------------------------------------------- tasks, debug, terminals
  // Plain holders: extensions construct these at load time even when the
  // feature they belong to is never used here.
  const holder = (name, fields) => {
    const C = {
      [name]: class {
        constructor(...args) {
          fields.forEach((f, i) => {
            this[f] = args[i];
          });
        }
      },
    }[name];
    T[name] = C;
    return C;
  };
  holder('ShellExecution', ['commandLine', 'args', 'options']);
  holder('ProcessExecution', ['process', 'args', 'options']);
  holder('CustomExecution', ['callback']);
  class Task {
    constructor(definition, scope, name, source, execution, problemMatchers) {
      this.definition = definition;
      if (typeof scope === 'string') {
        // deprecated (definition, name, source, execution, problemMatchers)
        this.name = scope;
        this.source = name;
        this.execution = source;
        this.problemMatchers = [].concat(execution || []);
      } else {
        this.scope = scope;
        this.name = name;
        this.source = source;
        this.execution = execution;
        this.problemMatchers = [].concat(problemMatchers || []);
      }
      this.isBackground = false;
      this.presentationOptions = {};
      this.runOptions = {};
    }
  }
  T.Task = Task;
  class TaskGroup {
    constructor(id, label) {
      this.id = id;
      this.label = label;
    }
  }
  TaskGroup.Clean = new TaskGroup('clean', 'Clean');
  TaskGroup.Build = new TaskGroup('build', 'Build');
  TaskGroup.Rebuild = new TaskGroup('rebuild', 'Rebuild');
  TaskGroup.Test = new TaskGroup('test', 'Test');
  T.TaskGroup = TaskGroup;
  holder('DebugAdapterExecutable', ['command', 'args', 'options']);
  holder('DebugAdapterServer', ['port', 'host']);
  holder('DebugAdapterNamedPipeServer', ['path']);
  holder('DebugAdapterInlineImplementation', ['implementation']);
  holder('Breakpoint', ['enabled', 'condition', 'hitCondition', 'logMessage']);
  holder('SourceBreakpoint', ['location', 'enabled', 'condition', 'hitCondition', 'logMessage']);
  holder('FunctionBreakpoint', ['functionName', 'enabled', 'condition', 'hitCondition', 'logMessage']);
  holder('TerminalLink', ['startIndex', 'length', 'tooltip']);
  holder('TerminalProfile', ['options']);
  holder('TabInputText', ['uri']);
  holder('TabInputTextDiff', ['original', 'modified']);
  holder('TabInputCustom', ['uri', 'viewType']);
  holder('TabInputWebview', ['viewType']);
  holder('TabInputNotebook', ['uri', 'notebookType']);
  holder('TabInputNotebookDiff', ['original', 'modified', 'notebookType']);
  holder('TabInputTerminal', []);
  holder('NotebookRange', ['start', 'end']);
  holder('NotebookCellData', ['kind', 'value', 'languageId']);
  holder('NotebookData', ['cells']);
  holder('NotebookCellOutputItem', ['data', 'mime']);
  {
    // The static makers extensions use to build (and to name the mime
    // types of) notebook outputs.
    const Item = T.NotebookCellOutputItem;
    const bytes = (text) => new TextEncoder().encode(String(text));
    Item.text = (value, mime) => new Item(bytes(value), mime || 'text/plain');
    Item.json = (value, mime) => new Item(bytes(JSON.stringify(value, undefined, '\t')), mime || 'text/x-json');
    Item.stdout = (value) => new Item(bytes(value), 'application/vnd.code.notebook.stdout');
    Item.stderr = (value) => new Item(bytes(value), 'application/vnd.code.notebook.stderr');
    Item.error = (err) => new Item(bytes(JSON.stringify({ name: err && err.name, message: err && err.message, stack: err && err.stack })), 'application/vnd.code.notebook.error');
  }
  holder('NotebookCellOutput', ['items', 'metadata']);
  holder('TestMessage', ['message']);
  holder('TestTag', ['id']);
  holder('TestRunRequest', ['include', 'exclude', 'profile']);
  holder('CommentThreadState', []);
  holder('LanguageModelTextPart', ['value']);
  holder('LanguageModelToolResult', ['content']);
  holder('ChatResponseMarkdownPart', ['value']);
  holder('QuickInputButtonLocation', []);
  holder('DocumentDropOrPasteEditKind', ['value']);
  holder('McpStdioServerDefinition', ['label', 'command', 'args', 'env', 'version']);
  holder('McpHttpServerDefinition', ['label', 'uri', 'headers', 'version']);
  holder('TextDocumentContentChangeEvent', ['range', 'rangeOffset', 'rangeLength', 'text']);
  T.QuickInputButtons = { Back: { iconPath: new ThemeIcon('arrow-left'), tooltip: 'Back' } };

  // --------------------------------------------------------------- enums
  Object.assign(T, {
    EndOfLine,
    DiagnosticSeverity,
    DiagnosticTag,
    CompletionItemKind,
    CompletionItemTag: { Deprecated: 1 },
    CompletionTriggerKind: { Invoke: 0, TriggerCharacter: 1, TriggerForIncompleteCompletions: 2 },
    InlineCompletionTriggerKind: { Invoke: 0, Automatic: 1 },
    CodeActionTriggerKind: { Invoke: 1, Automatic: 2 },
    SymbolKind,
    SymbolTag: { Deprecated: 1 },
    FoldingRangeKind: { Comment: 1, Imports: 2, Region: 3 },
    SignatureHelpTriggerKind: { Invoke: 1, TriggerCharacter: 2, ContentChange: 3 },
    InlayHintKind: { Type: 1, Parameter: 2 },
    DocumentHighlightKind: { Text: 0, Read: 1, Write: 2 },
    FileType,
    FilePermission: { Readonly: 1 },
    FileChangeType: { Changed: 1, Created: 2, Deleted: 3 },
    TreeItemCollapsibleState: { None: 0, Collapsed: 1, Expanded: 2 },
    TreeItemCheckboxState: { Unchecked: 0, Checked: 1 },
    StatusBarAlignment: { Left: 1, Right: 2 },
    ViewColumn: { Active: -1, Beside: -2, One: 1, Two: 2, Three: 3, Four: 4, Five: 5, Six: 6, Seven: 7, Eight: 8, Nine: 9 },
    TextEditorRevealType: { Default: 0, InCenter: 1, InCenterIfOutsideViewport: 2, AtTop: 3 },
    TextEditorSelectionChangeKind: { Keyboard: 1, Mouse: 2, Command: 3 },
    TextDocumentChangeReason: { Undo: 1, Redo: 2 },
    TextDocumentSaveReason: { Manual: 1, AfterDelay: 2, FocusOut: 3 },
    TextEditorCursorStyle: { Line: 1, Block: 2, Underline: 3, LineThin: 4, BlockOutline: 5, UnderlineThin: 6 },
    TextEditorLineNumbersStyle: { Off: 0, On: 1, Relative: 2, Interval: 3 },
    OverviewRulerLane: { Left: 1, Center: 2, Right: 4, Full: 7 },
    DecorationRangeBehavior: { OpenOpen: 0, ClosedClosed: 1, OpenClosed: 2, ClosedOpen: 3 },
    ConfigurationTarget: { Global: 1, Workspace: 2, WorkspaceFolder: 3 },
    ProgressLocation: { SourceControl: 1, Window: 10, Notification: 15 },
    ExtensionMode: { Production: 1, Development: 2, Test: 3 },
    ExtensionKind: { UI: 1, Workspace: 2 },
    ColorThemeKind: { Light: 1, Dark: 2, HighContrast: 3, HighContrastLight: 4 },
    UIKind: { Desktop: 1, Web: 2 },
    LogLevel: { Off: 0, Trace: 1, Debug: 2, Info: 3, Warning: 4, Error: 5 },
    QuickPickItemKind: { Separator: -1, Default: 0 },
    InputBoxValidationSeverity: { Info: 1, Warning: 2, Error: 3 },
    IndentAction: { None: 0, Indent: 1, IndentOutdent: 2, Outdent: 3 },
    SyntaxTokenType: { Other: 0, Comment: 1, String: 2, RegEx: 3 },
    TaskScope: { Global: 1, Workspace: 2 },
    TaskRevealKind: { Always: 1, Silent: 2, Never: 3 },
    TaskPanelKind: { Shared: 1, Dedicated: 2, New: 3 },
    ShellQuoting: { Escape: 1, Strong: 2, Weak: 3 },
    DebugConsoleMode: { Separate: 0, MergeWithParent: 1 },
    DebugConfigurationProviderTriggerKind: { Initial: 1, Dynamic: 2 },
    TerminalLocation: { Panel: 1, Editor: 2 },
    TerminalExitReason: { Unknown: 0, Shutdown: 1, Process: 2, User: 3, Extension: 4 },
    TerminalShellExecutionCommandLineConfidence: { Low: 0, Medium: 1, High: 2 },
    EnvironmentVariableMutatorType: { Replace: 1, Append: 2, Prepend: 3 },
    NotebookCellKind: { Markup: 1, Code: 2 },
    NotebookCellStatusBarAlignment: { Left: 1, Right: 2 },
    NotebookEditorRevealType: { Default: 0, InCenter: 1, InCenterIfOutsideViewport: 2, AtTop: 3 },
    NotebookControllerAffinity: { Default: 1, Preferred: 2 },
    TestRunProfileKind: { Run: 1, Debug: 2, Coverage: 3 },
    CommentMode: { Editing: 0, Preview: 1 },
    CommentThreadCollapsibleState: { Collapsed: 0, Expanded: 1 },
    LanguageStatusSeverity: { Information: 0, Warning: 1, Error: 2 },
    LanguageModelChatMessageRole: { User: 1, Assistant: 2 },
    ChatResultFeedbackKind: { Unhelpful: 0, Helpful: 1 },
    SourceControlInputBoxValidationType: { Error: 0, Warning: 1, Information: 2 },
    ExtensionRuntime: { Node: 1, Webworker: 2 },
    DocumentPasteTriggerKind: { Automatic: 0, PasteAs: 1 },
    ShellExecutionKind: undefined,
    version: '1.107.0',
  });
  delete T.ShellExecutionKind;

  // A word, by VS Code's default definition.
  host.DEFAULT_WORD = /(-?\d*\.\d\w*)|([^`~!@#$%^&*()\-=+[{\]}\\|;:'",.<>/?\s]+)/g;
})();
