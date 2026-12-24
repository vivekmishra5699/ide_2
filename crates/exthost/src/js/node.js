// Node.js as extensions expect it.
//
// The native parts come from LLRT (Buffer, files, processes, sockets, zlib,
// URL, timers). LLRT implements a fraction of each Node module — enough for
// small serverless functions — and extensions use much more: `events` with
// the whole EventEmitter API, `stream`, `util.promisify` / `inspect`,
// callback-style `fs`, `child_process.exec`, error objects with `code`.
// This file builds complete-enough modules on top of LLRT's natives and the
// `__host` functions (`native.rs`), and registers them for `require`.
(function () {
  'use strict';
  const host = globalThis.__host;
  const llrt = globalThis.require; // LLRT's require: built-in modules only
  const hasOwn = (o, k) => Object.prototype.hasOwnProperty.call(o, k);

  // LLRT's `require` waits for a module by running promise jobs *and due
  // timers* until it is loaded: called later, an extension's timer could run
  // (and throw) in the middle of a `require` (the old flaky "fs streams"
  // test: a 1 ms timer threw out of `setEncoding`). So every LLRT module this
  // file uses is loaded once, at boot, before any extension code runs.
  const nativeCache = Object.create(null);
  const NATIVE = ['async_hooks', 'buffer', 'fs', 'net', 'os', 'path', 'perf_hooks', 'stream/web', 'string_decoder', 'timers', 'url', 'zlib'];
  /** An LLRT module as one flat object (named exports over `default`). */
  function nativeModule(name) {
    if (hasOwn(nativeCache, name)) return nativeCache[name];
    let m;
    try {
      m = llrt(name);
    } catch (e) {
      return (nativeCache[name] = {});
    }
    const out = {};
    if (m && m.default && typeof m.default === 'object') Object.assign(out, m.default);
    for (const k of Object.keys(m || {})) if (k !== 'default') out[k] = m[k];
    delete out.default;
    return (nativeCache[name] = out);
  }
  for (const name of NATIVE) nativeModule(name);

  const factories = Object.create(null);
  const loaded = Object.create(null);
  function define(name, factory) {
    factories[name] = factory;
  }
  function builtin(name) {
    if (name.startsWith('node:')) name = name.slice(5);
    if (hasOwn(loaded, name)) return loaded[name];
    const f = factories[name];
    if (!f) return undefined;
    return (loaded[name] = f());
  }
  host.builtin = builtin;
  host.isBuiltin = (name) => (name.startsWith('node:') ? name.slice(5) : name) in factories;
  host.builtinNames = () => Object.keys(factories);

  // An exception thrown out of a callback that native code invoked (a
  // socket's data, a timer, a child's exit) has nobody to catch it: report
  // it the way Node does (`uncaughtException`) instead of losing it.
  function reportUncaught(e) {
    const em = host.processEmitter;
    if (em && em.listenerCount('uncaughtException') > 0) {
      try {
        em.emit('uncaughtException', e, 'uncaughtException');
        return;
      } catch (e2) {
        e = e2;
      }
    }
    const text = e && e.stack ? (String(e.stack).includes(String(e.message)) ? String(e.stack) : String(e) + '\n' + e.stack) : String(e);
    if (typeof host.onUncaught === 'function') host.onUncaught(e, text);
    else host.log('Uncaught ' + text);
  }
  host.reportUncaught = reportUncaught;
  const guard = (fn) =>
    function (...args) {
      try {
        return fn.apply(this, args);
      } catch (e) {
        reportUncaught(e);
      }
    };
  const nextTick = (fn, ...args) => queueMicrotask(guard(() => fn(...args)));

  // ---------------------------------------------------------------- events
  // A function (not a class) so `EventEmitter.call(this)` and
  // `util.inherits(X, EventEmitter)` work, as in Node.
  function EventEmitter(opts) {
    EventEmitter.init.call(this, opts);
  }
  EventEmitter.init = function () {
    if (this._events === undefined || this._events === Object.getPrototypeOf(this)._events) {
      this._events = Object.create(null);
    }
    if (this._maxListeners === undefined) this._maxListeners = undefined;
  };
  EventEmitter.defaultMaxListeners = 10;
  EventEmitter.errorMonitor = Symbol('events.errorMonitor');
  EventEmitter.captureRejections = false;
  EventEmitter.prototype._events = undefined;
  EventEmitter.prototype._maxListeners = undefined;
  function listenersOf(em, type) {
    if (em._events === undefined) em._events = Object.create(null);
    return em._events[type];
  }
  function addListener(em, type, fn, prepend) {
    if (typeof fn !== 'function') throw new TypeError('The "listener" argument must be of type function. Received ' + typeof fn);
    if (em._events === undefined) em._events = Object.create(null);
    if (em._events.newListener !== undefined && type !== 'newListener') em.emit('newListener', type, fn.listener ? fn.listener : fn);
    const list = em._events[type];
    if (list === undefined) em._events[type] = [fn];
    else if (prepend) list.unshift(fn);
    else list.push(fn);
    return em;
  }
  EventEmitter.prototype.on = EventEmitter.prototype.addListener = function (type, fn) {
    return addListener(this, type, fn, false);
  };
  EventEmitter.prototype.prependListener = function (type, fn) {
    return addListener(this, type, fn, true);
  };
  function onceWrapper(em, type, fn) {
    const w = function (...args) {
      em.removeListener(type, w);
      return fn.apply(em, args);
    };
    w.listener = fn;
    return w;
  }
  EventEmitter.prototype.once = function (type, fn) {
    if (typeof fn !== 'function') throw new TypeError('The "listener" argument must be of type function');
    // Through `on`, so subclasses that react to listeners being added
    // (a Readable starts flowing on its first 'data' listener) see it.
    return this.on(type, onceWrapper(this, type, fn));
  };
  EventEmitter.prototype.prependOnceListener = function (type, fn) {
    if (typeof fn !== 'function') throw new TypeError('The "listener" argument must be of type function');
    return this.prependListener(type, onceWrapper(this, type, fn));
  };
  EventEmitter.prototype.off = EventEmitter.prototype.removeListener = function (type, fn) {
    const list = listenersOf(this, type);
    if (list === undefined) return this;
    for (let i = list.length - 1; i >= 0; i--) {
      if (list[i] === fn || list[i].listener === fn) {
        // Copy on write: an emit in progress iterates its own snapshot.
        const next = list.slice();
        next.splice(i, 1);
        if (next.length === 0) delete this._events[type];
        else this._events[type] = next;
        if (this._events.removeListener !== undefined) this.emit('removeListener', type, fn);
        break;
      }
    }
    return this;
  };
  EventEmitter.prototype.removeAllListeners = function (type) {
    if (this._events === undefined) return this;
    if (arguments.length === 0) this._events = Object.create(null);
    else delete this._events[type];
    return this;
  };
  EventEmitter.prototype.emit = function (type, ...args) {
    const events = this._events;
    if (type === 'error') {
      if (events !== undefined && events[EventEmitter.errorMonitor] !== undefined) {
        for (const fn of events[EventEmitter.errorMonitor].slice()) fn.apply(this, args);
      }
      if (events === undefined || events.error === undefined) {
        const err = args[0];
        if (err instanceof Error) throw err;
        const e = new Error('Unhandled error.' + (err === undefined ? '' : ' (' + String(err) + ')'));
        e.context = err;
        throw e;
      }
    }
    if (events === undefined) return false;
    const list = events[type];
    if (list === undefined) return false;
    // `list` is replaced, never mutated, on removal — except by add, so
    // iterate a fixed length.
    const n = list.length;
    if (n === 1) {
      list[0].apply(this, args);
    } else {
      const snapshot = list.slice(0, n);
      for (let i = 0; i < n; i++) snapshot[i].apply(this, args);
    }
    return true;
  };
  EventEmitter.prototype.listeners = function (type) {
    const list = listenersOf(this, type);
    return list === undefined ? [] : list.map((f) => f.listener || f);
  };
  EventEmitter.prototype.rawListeners = function (type) {
    const list = listenersOf(this, type);
    return list === undefined ? [] : list.slice();
  };
  EventEmitter.prototype.listenerCount = function (type) {
    const list = listenersOf(this, type);
    return list === undefined ? 0 : list.length;
  };
  EventEmitter.prototype.eventNames = function () {
    return this._events === undefined ? [] : Reflect.ownKeys(this._events);
  };
  EventEmitter.prototype.setMaxListeners = function (n) {
    this._maxListeners = n;
    return this;
  };
  EventEmitter.prototype.getMaxListeners = function () {
    return this._maxListeners === undefined ? EventEmitter.defaultMaxListeners : this._maxListeners;
  };
  EventEmitter.listenerCount = (em, type) => em.listenerCount(type);
  EventEmitter.setMaxListeners = () => {};
  EventEmitter.getEventListeners = (em, type) => em.listeners(type);
  EventEmitter.once = function (em, type, opts) {
    return new Promise((resolve, reject) => {
      const onError = (err) => {
        em.removeListener(type, onEvent);
        reject(err);
      };
      const onEvent = (...args) => {
        if (type !== 'error') em.removeListener('error', onError);
        resolve(args);
      };
      em.once(type, onEvent);
      if (type !== 'error') em.once('error', onError);
      const signal = opts && opts.signal;
      if (signal) {
        signal.addEventListener('abort', () => {
          em.removeListener(type, onEvent);
          em.removeListener('error', onError);
          reject(abortError());
        });
      }
    });
  };
  EventEmitter.on = function (em, type) {
    const queue = [];
    const waiting = [];
    let failure = null;
    em.on(type, (...args) => {
      const w = waiting.shift();
      if (w) w.resolve({ value: args, done: false });
      else queue.push(args);
    });
    if (type !== 'error') {
      em.on('error', (err) => {
        const w = waiting.shift();
        if (w) w.reject(err);
        else failure = err;
      });
    }
    return {
      [Symbol.asyncIterator]() {
        return this;
      },
      next() {
        if (queue.length) return Promise.resolve({ value: queue.shift(), done: false });
        if (failure) {
          const e = failure;
          failure = null;
          return Promise.reject(e);
        }
        return new Promise((resolve, reject) => waiting.push({ resolve, reject }));
      },
      return() {
        em.removeAllListeners(type);
        return Promise.resolve({ value: undefined, done: true });
      },
    };
  };
  EventEmitter.EventEmitter = EventEmitter;
  EventEmitter.default = EventEmitter;
  define('events', () => EventEmitter);

  function abortError() {
    const e = new Error('The operation was aborted');
    e.name = 'AbortError';
    e.code = 'ABORT_ERR';
    return e;
  }

  // ------------------------------------------------------------------ util
  const kCustomInspect = Symbol.for('nodejs.util.inspect.custom');
  const kCustomPromisify = Symbol.for('nodejs.util.promisify.custom');
  function quote(s) {
    return "'" + s.replace(/\\/g, '\\\\').replace(/'/g, "\\'").replace(/\n/g, '\\n') + "'";
  }
  function inspect(value, opts) {
    if (typeof opts === 'boolean') opts = { showHidden: opts };
    const options = Object.assign({ depth: 2, maxArrayLength: 100, maxStringLength: 10000, breakLength: 80 }, opts);
    const seen = [];
    function fmt(v, depth, top) {
      switch (typeof v) {
        case 'string':
          if (top) return v.length > options.maxStringLength ? v.slice(0, options.maxStringLength) + '…' : v;
          return quote(v.length > options.maxStringLength ? v.slice(0, options.maxStringLength) + '…' : v);
        case 'number':
          return Object.is(v, -0) ? '-0' : String(v);
        case 'bigint':
          return String(v) + 'n';
        case 'boolean':
        case 'undefined':
          return String(v);
        case 'symbol':
          return v.toString();
        case 'function': {
          const name = v.name ? ': ' + v.name : ' (anonymous)';
          return /^class\s/.test(Function.prototype.toString.call(v)) ? '[class' + name.replace(':', '') + ']' : '[Function' + name + ']';
        }
      }
      if (v === null) return 'null';
      if (seen.includes(v)) return '[Circular *1]';
      if (typeof v[kCustomInspect] === 'function') {
        try {
          const r = v[kCustomInspect](depth, options, inspect);
          if (typeof r !== 'object') return String(r);
          v = r;
        } catch (e) {
          /* fall through to the plain rendering */
        }
      }
      if (v instanceof Error) {
        const stack = v.stack ? String(v.stack) : '';
        const head = (v.name || 'Error') + (v.message ? ': ' + v.message : '');
        return stack.includes(v.message || '\u0000') ? stack : head + (stack ? '\n' + stack : '');
      }
      if (v instanceof Date) return isNaN(v.getTime()) ? 'Invalid Date' : v.toISOString();
      if (v instanceof RegExp) return String(v);
      if (v instanceof Promise) return 'Promise { <pending> }';
      if (v instanceof WeakMap) return 'WeakMap { <items unknown> }';
      if (v instanceof WeakSet) return 'WeakSet { <items unknown> }';
      if (depth !== null && depth < 0) {
        if (Array.isArray(v)) return '[Array]';
        const cn = v.constructor && v.constructor.name;
        return '[' + (cn && cn !== 'Object' ? cn : 'Object') + ']';
      }
      const next = depth === null ? null : depth - 1;
      seen.push(v);
      let out;
      try {
        if (Array.isArray(v)) {
          const items = v.slice(0, options.maxArrayLength).map((x) => fmt(x, next, false));
          if (v.length > options.maxArrayLength) items.push('... ' + (v.length - options.maxArrayLength) + ' more items');
          out = wrap('[', items, ']');
        } else if (ArrayBuffer.isView(v) && !(v instanceof DataView)) {
          const items = Array.prototype.slice.call(v, 0, 50).map(String);
          if (v.length > 50) items.push('... ' + (v.length - 50) + ' more items');
          const name = typeof Buffer !== 'undefined' && Buffer.isBuffer(v) ? 'Buffer' : v.constructor.name;
          out = name + '(' + v.length + ') ' + wrap('[', items, ']');
        } else if (v instanceof Map) {
          const items = [];
          for (const [k, x] of v) items.push(fmt(k, next, false) + ' => ' + fmt(x, next, false));
          out = 'Map(' + v.size + ') ' + wrap('{', items, '}');
        } else if (v instanceof Set) {
          const items = [];
          for (const x of v) items.push(fmt(x, next, false));
          out = 'Set(' + v.size + ') ' + wrap('{', items, '}');
        } else {
          const keys = Object.keys(v);
          const items = keys.map((k) => {
            const d = Object.getOwnPropertyDescriptor(v, k);
            const name = /^[A-Za-z_$][\w$]*$/.test(k) ? k : quote(k);
            if (d && d.get) return name + ': [Getter' + (d.set ? '/Setter' : '') + ']';
            return name + ': ' + fmt(v[k], next, false);
          });
          for (const s of Object.getOwnPropertySymbols(v)) items.push('[' + s.toString() + ']: ' + fmt(v[s], next, false));
          const cn = v.constructor && v.constructor.name;
          const prefix = Object.getPrototypeOf(v) === null ? '[Object: null prototype] ' : cn && cn !== 'Object' ? cn + ' ' : '';
          out = prefix + wrap('{', items, '}');
        }
      } finally {
        seen.pop();
      }
      return out;
    }
    function wrap(open, items, close) {
      if (items.length === 0) return open + close;
      const flat = open + ' ' + items.join(', ') + ' ' + close;
      if (flat.length <= options.breakLength && !flat.includes('\n')) return flat;
      return open + '\n' + items.map((i) => '  ' + i.replace(/\n/g, '\n  ')).join(',\n') + '\n' + close;
    }
    return fmt(value, options.depth === undefined ? 2 : options.depth, false);
  }
  inspect.custom = kCustomInspect;
  inspect.defaultOptions = {};
  inspect.colors = {};
  inspect.styles = {};

  function format(...args) {
    return formatWithOptions({}, ...args);
  }
  function formatWithOptions(opts, ...args) {
    const first = args[0];
    let out = '';
    let i = 0;
    if (typeof first === 'string') {
      i = 1;
      out = first.replace(/%[sdifjoOc%]/g, (m) => {
        if (m === '%%') return '%';
        if (i >= args.length) return m;
        const a = args[i++];
        switch (m) {
          case '%s':
            return typeof a === 'string' ? a : typeof a === 'object' && a !== null ? inspect(a, { depth: 0 }) : String(a);
          case '%d':
            return typeof a === 'bigint' ? a + 'n' : typeof a === 'object' ? 'NaN' : String(Number(a));
          case '%i':
            return typeof a === 'bigint' ? a + 'n' : String(parseInt(a, 10));
          case '%f':
            return String(parseFloat(a));
          case '%j':
            try {
              return JSON.stringify(a);
            } catch (e) {
              return '[Circular]';
            }
          case '%o':
            return inspect(a, { depth: 4 });
          case '%O':
            return inspect(a, opts);
          case '%c':
            return '';
        }
        return m;
      });
    }
    for (; i < args.length; i++) {
      const a = args[i];
      out += (out.length || i > 0 ? ' ' : '') + (typeof a === 'string' ? a : inspect(a, opts));
    }
    return out;
  }

  function promisify(fn) {
    if (typeof fn !== 'function') throw new TypeError('The "original" argument must be of type function');
    if (fn[kCustomPromisify]) {
      const custom = fn[kCustomPromisify];
      Object.defineProperty(custom, kCustomPromisify, { value: custom, configurable: true });
      return custom;
    }
    function promisified(...args) {
      return new Promise((resolve, reject) => {
        fn.call(this, ...args, (err, ...values) => {
          if (err) reject(err);
          else resolve(values.length > 1 ? values : values[0]);
        });
      });
    }
    Object.setPrototypeOf(promisified, Object.getPrototypeOf(fn));
    Object.defineProperty(promisified, kCustomPromisify, { value: promisified, configurable: true });
    return Object.defineProperties(promisified, Object.getOwnPropertyDescriptors(fn));
  }
  promisify.custom = kCustomPromisify;
  function callbackify(fn) {
    return function (...args) {
      const cb = args.pop();
      fn.apply(this, args).then(
        (v) => nextTick(cb, null, v),
        (e) => nextTick(cb, e || new Error('Promise was rejected with a falsy value'))
      );
    };
  }
  function inherits(ctor, superCtor) {
    Object.defineProperty(ctor, 'super_', { value: superCtor, writable: true, configurable: true });
    Object.setPrototypeOf(ctor.prototype, superCtor.prototype);
  }
  function isDeepEqual(a, b, strict, seen) {
    if (strict ? Object.is(a, b) : a == b) return true; // eslint-disable-line eqeqeq
    if (typeof a !== 'object' || typeof b !== 'object' || a === null || b === null) return false;
    if (strict && Object.getPrototypeOf(a) !== Object.getPrototypeOf(b)) return false;
    seen = seen || [];
    for (const [x, y] of seen) if (x === a && y === b) return true;
    seen.push([a, b]);
    if (a instanceof Date && b instanceof Date) return a.getTime() === b.getTime();
    if (a instanceof RegExp && b instanceof RegExp) return String(a) === String(b);
    if (ArrayBuffer.isView(a) && ArrayBuffer.isView(b)) {
      if (a.byteLength !== b.byteLength) return false;
      const x = new Uint8Array(a.buffer, a.byteOffset, a.byteLength);
      const y = new Uint8Array(b.buffer, b.byteOffset, b.byteLength);
      for (let i = 0; i < x.length; i++) if (x[i] !== y[i]) return false;
      return true;
    }
    if (a instanceof Map && b instanceof Map) {
      if (a.size !== b.size) return false;
      for (const [k, v] of a) if (!b.has(k) || !isDeepEqual(v, b.get(k), strict, seen)) return false;
      return true;
    }
    if (a instanceof Set && b instanceof Set) {
      if (a.size !== b.size) return false;
      outer: for (const v of a) {
        if (b.has(v)) continue;
        for (const w of b) if (isDeepEqual(v, w, strict, seen)) continue outer;
        return false;
      }
      return true;
    }
    if (Array.isArray(a) !== Array.isArray(b)) return false;
    const ka = Object.keys(a);
    const kb = Object.keys(b);
    if (ka.length !== kb.length) return false;
    for (const k of ka) if (!hasOwn(b, k) || !isDeepEqual(a[k], b[k], strict, seen)) return false;
    return true;
  }
  const tag = (v) => Object.prototype.toString.call(v).slice(8, -1);
  const types = {
    isPromise: (v) => v instanceof Promise,
    isDate: (v) => v instanceof Date,
    isRegExp: (v) => v instanceof RegExp,
    isNativeError: (v) => v instanceof Error,
    isMap: (v) => v instanceof Map,
    isSet: (v) => v instanceof Set,
    isWeakMap: (v) => v instanceof WeakMap,
    isWeakSet: (v) => v instanceof WeakSet,
    isArrayBuffer: (v) => v instanceof ArrayBuffer,
    isAnyArrayBuffer: (v) => v instanceof ArrayBuffer || (typeof SharedArrayBuffer !== 'undefined' && v instanceof SharedArrayBuffer),
    isSharedArrayBuffer: (v) => typeof SharedArrayBuffer !== 'undefined' && v instanceof SharedArrayBuffer,
    isArrayBufferView: (v) => ArrayBuffer.isView(v),
    isTypedArray: (v) => ArrayBuffer.isView(v) && !(v instanceof DataView),
    isUint8Array: (v) => v instanceof Uint8Array,
    isDataView: (v) => v instanceof DataView,
    isAsyncFunction: (v) => tag(v) === 'AsyncFunction',
    isGeneratorFunction: (v) => tag(v) === 'GeneratorFunction' || tag(v) === 'AsyncGeneratorFunction',
    isGeneratorObject: (v) => tag(v) === 'Generator',
    isProxy: () => false,
    isBoxedPrimitive: (v) => v instanceof Number || v instanceof String || v instanceof Boolean,
    isSymbolObject: (v) => typeof v === 'object' && tag(v) === 'Symbol',
    isBigIntObject: (v) => typeof v === 'object' && tag(v) === 'BigInt',
    isMapIterator: (v) => tag(v) === 'Map Iterator',
    isSetIterator: (v) => tag(v) === 'Set Iterator',
    isExternal: () => false,
    isModuleNamespaceObject: (v) => tag(v) === 'Module',
    isKeyObject: () => false,
    isCryptoKey: () => false,
  };
  const warned = new Set();
  function deprecate(fn, msg, code) {
    return function (...args) {
      const key = code || msg;
      if (!warned.has(key)) {
        warned.add(key);
        host.log('[deprecation] ' + msg);
      }
      return fn.apply(this, args);
    };
  }
  /** `util.parseArgs`: a command line taken apart as Node does it. */
  function parseArgs(config = {}) {
    const { args = process.argv.slice(2), options = {}, strict = true, allowNegative = false } = config;
    const allowPositionals = config.allowPositionals ?? !strict;
    const fail = (code, message) => {
      const e = new TypeError(message);
      e.code = code;
      return e;
    };
    const has = (o, k) => Object.prototype.hasOwnProperty.call(o, k);
    const shortFor = (c) => Object.keys(options).find((n) => options[n].short === c) ?? c;
    const isString = (name) => has(options, name) && options[name].type === 'string';
    // ---- Tokens ----
    const tokens = [];
    const queue = args.map((a, index) => ({ a: String(a), index }));
    const option = (index, name, rawName, value, inlineValue) => tokens.push({ kind: 'option', name, rawName, index, value, inlineValue });
    const next = () => (queue.length ? queue.shift().a : undefined);
    while (queue.length) {
      const { a, index } = queue.shift();
      if (a === '--') {
        tokens.push({ kind: 'option-terminator', index });
        for (const q of queue.splice(0)) tokens.push({ kind: 'positional', index: q.index, value: q.a });
      } else if (a.startsWith('--') && a.length > 2) {
        const eq = a.indexOf('=', 3);
        if (eq > 0) {
          option(index, a.slice(2, eq), a.slice(0, eq), a.slice(eq + 1), true);
        } else {
          const name = a.slice(2);
          const value = isString(name) ? next() : undefined;
          option(index, name, a, value, value === undefined ? undefined : false);
        }
      } else if (a.startsWith('-') && a.length > 1) {
        // `-abc`: several flags, up to one that takes the rest as its value.
        for (let i = 1; i < a.length; i++) {
          const name = shortFor(a[i]);
          if (!isString(name)) {
            option(index, name, '-' + a[i], undefined, undefined);
          } else {
            const inline = i + 1 < a.length;
            const value = inline ? a.slice(i + 1) : next();
            option(index, name, '-' + a[i], value, value === undefined ? undefined : inline);
            break;
          }
        }
      } else {
        tokens.push({ kind: 'positional', index, value: a });
      }
    }
    // ---- Values ----
    const values = Object.create(null);
    const positionals = [];
    for (const t of tokens) {
      if (t.kind === 'positional') {
        if (!allowPositionals) throw fail('ERR_PARSE_ARGS_UNEXPECTED_POSITIONAL', `Unexpected argument '${t.value}'. This command does not take positional arguments`);
        positionals.push(t.value);
      }
      if (t.kind !== 'option') continue;
      let { name, value } = t;
      let flag = true;
      if (allowNegative && value === undefined && !has(options, name) && name.startsWith('no-')) {
        name = name.slice(3);
        flag = false;
      }
      if (strict) {
        if (!has(options, name)) throw fail('ERR_PARSE_ARGS_UNKNOWN_OPTION', `Unknown option '${t.rawName}'`);
        const shown = (options[name].short ? `-${options[name].short}, ` : '') + `--${name}`;
        if (isString(name) && (typeof value !== 'string' || !flag)) throw fail('ERR_PARSE_ARGS_INVALID_OPTION_VALUE', `Option '${shown} <value>' argument missing`);
        if (isString(name) && t.inlineValue === false && value.length > 1 && value.startsWith('-')) throw fail('ERR_PARSE_ARGS_INVALID_OPTION_VALUE', `Option '${t.rawName}' argument is ambiguous.\nDid you forget to specify the option argument for '${t.rawName}'?`);
        if (!isString(name) && value !== undefined) throw fail('ERR_PARSE_ARGS_INVALID_OPTION_VALUE', `Option '${shown}' does not take an argument`);
      }
      if (name === '__proto__') continue;
      const v = value ?? flag;
      if (has(options, name) && options[name].multiple) (values[name] ??= []).push(v);
      else values[name] = v;
    }
    for (const name of Object.keys(options)) {
      if (options[name].default !== undefined && !(name in values)) values[name] = options[name].default;
    }
    return config.tokens ? { values, positionals, tokens } : { values, positionals };
  }
  define('util', () => {
    const debuglog = () => {
      const f = () => {};
      f.enabled = false;
      return f;
    };
    return {
      format,
      formatWithOptions,
      inspect,
      promisify,
      callbackify,
      inherits,
      deprecate,
      types,
      isDeepStrictEqual: (a, b) => isDeepEqual(a, b, true),
      TextEncoder: globalThis.TextEncoder,
      TextDecoder: globalThis.TextDecoder,
      debuglog,
      debug: debuglog,
      parseArgs,
      isArray: Array.isArray,
      isBoolean: (v) => typeof v === 'boolean',
      isNull: (v) => v === null,
      isNullOrUndefined: (v) => v === null || v === undefined,
      isNumber: (v) => typeof v === 'number',
      isString: (v) => typeof v === 'string',
      isSymbol: (v) => typeof v === 'symbol',
      isUndefined: (v) => v === undefined,
      isRegExp: types.isRegExp,
      isObject: (v) => v !== null && typeof v === 'object',
      isDate: types.isDate,
      isError: (v) => v instanceof Error,
      isFunction: (v) => typeof v === 'function',
      isPrimitive: (v) => v === null || (typeof v !== 'object' && typeof v !== 'function'),
      isBuffer: (v) => Buffer.isBuffer(v),
      stripVTControlCharacters: (s) => String(s).replace(/\u001b\[[0-9;?]*[ -/]*[@-~]|\u001b\][^\u0007]*(\u0007|\u001b\\)/g, ''),
      styleText: (_style, text) => text,
      toUSVString: (s) => String(s),
      getSystemErrorName: (n) => ERRNO_NAMES[-n] || 'UNKNOWN',
      aborted: (signal) => new Promise((resolve) => signal.addEventListener('abort', () => resolve())),
      log: (...a) => host.log(format(...a)),
    };
  });
  define('util/types', () => types);

  // -------------------------------------------------------------- errors
  // errno → Node's code (macOS numbers first, Linux where they differ).
  const ERRNO_NAMES = { 1: 'EPERM', 2: 'ENOENT', 5: 'EIO', 9: 'EBADF', 13: 'EACCES', 17: 'EEXIST', 18: 'EXDEV', 20: 'ENOTDIR', 21: 'EISDIR', 22: 'EINVAL', 24: 'EMFILE', 26: 'ETXTBSY', 27: 'EFBIG', 28: 'ENOSPC', 30: 'EROFS', 32: 'EPIPE', 36: 'ENAMETOOLONG', 39: 'ENOTEMPTY', 40: 'ELOOP', 48: 'EADDRINUSE', 54: 'ECONNRESET', 60: 'ETIMEDOUT', 61: 'ECONNREFUSED', 62: 'ELOOP', 63: 'ENAMETOOLONG', 66: 'ENOTEMPTY', 98: 'EADDRINUSE', 104: 'ECONNRESET', 110: 'ETIMEDOUT', 111: 'ECONNREFUSED' };
  const CODE_TEXT = { ENOENT: 'no such file or directory', EACCES: 'permission denied', EEXIST: 'file already exists', ENOTDIR: 'not a directory', EISDIR: 'illegal operation on a directory', ENOTEMPTY: 'directory not empty', EPERM: 'operation not permitted', EINVAL: 'invalid argument', EXDEV: 'cross-device link not permitted', EMFILE: 'too many open files', ENOSPC: 'no space left on device', EROFS: 'read-only file system', ELOOP: 'too many symbolic links encountered', EIO: 'i/o error' };
  /** Give an error from LLRT's Rust code the shape Node's errors have. */
  function nodeError(e, syscall, path) {
    if (!e || typeof e !== 'object') e = new Error(String(e));
    if (e.code) return e;
    const msg = String(e.message || e);
    let code = null;
    const m = /os error (\d+)/.exec(msg);
    if (m) code = ERRNO_NAMES[Number(m[1])] || null;
    if (!code) {
      if (/No such file|not found|NotFound/i.test(msg)) code = 'ENOENT';
      else if (/Permission denied/i.test(msg)) code = 'EACCES';
      else if (/exists/i.test(msg)) code = 'EEXIST';
      else if (/Not a directory/i.test(msg)) code = 'ENOTDIR';
      else if (/Is a directory/i.test(msg)) code = 'EISDIR';
      else if (/not empty/i.test(msg)) code = 'ENOTEMPTY';
      else if (/Connection refused/i.test(msg)) code = 'ECONNREFUSED';
      else if (/Address already in use/i.test(msg)) code = 'EADDRINUSE';
    }
    if (!code) return e;
    const err = new Error(code + ': ' + (CODE_TEXT[code] || msg) + (syscall ? ', ' + syscall : '') + (path !== undefined ? " '" + path + "'" : ''));
    err.code = code;
    err.errno = m ? -Number(m[1]) : -2;
    if (syscall) err.syscall = syscall;
    if (path !== undefined) err.path = path;
    return err;
  }
  host.nodeError = nodeError;

  // ---------------------------------------------------------------- path
  define('path', () => {
    const n = nativeModule('path');
    const path = {
      sep: '/',
      delimiter: ':',
      basename: n.basename,
      dirname: n.dirname,
      extname: n.extname,
      format: n.format,
      parse: n.parse,
      isAbsolute: (p) => typeof p === 'string' && p.charCodeAt(0) === 47,
      join: (...parts) => {
        for (const p of parts) if (typeof p !== 'string') throw new TypeError('The "path" argument must be of type string. Received ' + (p === null ? 'null' : typeof p));
        return n.join(...parts);
      },
      normalize: n.normalize,
      relative: n.relative,
      resolve: (...parts) => {
        for (const p of parts) if (typeof p !== 'string') throw new TypeError('The "paths" argument must be of type string. Received ' + (p === null ? 'null' : typeof p));
        return n.resolve(...parts);
      },
      toNamespacedPath: (p) => p,
      matchesGlob: (p, pattern) => globToRegExp(pattern).test(p),
    };
    path.posix = path;
    path.win32 = path; // extensions only reach for it on Windows
    path.default = path;
    return path;
  });
  define('path/posix', () => builtin('path'));
  // Bundles that handle both kinds of path ask for this by name on every
  // platform; here it only ever sees "/" paths.
  define('path/win32', () => builtin('path'));

  // A glob ("**/*.ts", "{a,b}", "[abc]", "?") as a RegExp over "/" paths.
  function globToRegExp(glob) {
    let re = '';
    let depth = 0;
    for (let i = 0; i < glob.length; i++) {
      const c = glob[i];
      if (c === '*') {
        if (glob[i + 1] === '*') {
          // `**/` matches any number of folders, including none.
          if (glob[i + 2] === '/') {
            re += '(?:.*/)?';
            i += 2;
          } else {
            re += '.*';
            i += 1;
          }
        } else re += '[^/]*';
      } else if (c === '?') re += '[^/]';
      else if (c === '{') {
        re += '(?:';
        depth++;
      } else if (c === '}' && depth > 0) {
        re += ')';
        depth--;
      } else if (c === ',' && depth > 0) re += '|';
      else if (c === '[') {
        const end = glob.indexOf(']', i + 1);
        if (end === -1) re += '\\[';
        else {
          let body = glob.slice(i + 1, end);
          if (body[0] === '!') body = '^' + body.slice(1);
          re += '[' + body.replace(/\\/g, '\\\\') + ']';
          i = end;
        }
      } else if ('\\^$+.()|'.includes(c)) re += '\\' + c;
      else re += c;
    }
    return new RegExp('^' + re + '$');
  }
  host.globToRegExp = globToRegExp;

  // ------------------------------------------------------------- stream
  // Function constructors (libraries call `Stream.call(this)`), with the
  // semantics extensions rely on: flowing / paused reading, back-pressure
  // by return value, `pipe`, `end` → `finish`, `destroy`, async iteration.
  function Stream(opts) {
    EventEmitter.call(this, opts);
  }
  inherits(Stream, EventEmitter);
  Stream.prototype.pipe = function (dest, opts) {
    const src = this;
    const onData = (chunk) => {
      if (dest.write(chunk) === false && src.pause) src.pause();
    };
    src.on('data', onData);
    const onDrain = () => {
      if (src.resume) src.resume();
    };
    dest.on('drain', onDrain);
    if (!opts || opts.end !== false) {
      src.once('end', () => dest.end());
    }
    dest.emit('pipe', src);
    src._pipes = (src._pipes || []).concat([{ dest, onData, onDrain }]);
    return dest;
  };

  function toBufferChunk(chunk, encoding) {
    if (typeof chunk === 'string') return Buffer.from(chunk, encoding && encoding !== 'buffer' ? encoding : 'utf8');
    if (chunk instanceof Uint8Array && !Buffer.isBuffer(chunk)) return Buffer.from(chunk.buffer, chunk.byteOffset, chunk.byteLength);
    return chunk;
  }

  function Readable(opts) {
    if (!(this instanceof Readable)) return new Readable(opts);
    Stream.call(this, opts);
    opts = opts || {};
    this._readableState = {
      objectMode: !!(opts.objectMode || opts.readableObjectMode),
      highWaterMark: opts.highWaterMark !== undefined ? opts.highWaterMark : opts.objectMode ? 16 : 16384,
      buffer: [],
      length: 0,
      flowing: null,
      ended: false,
      endEmitted: false,
      reading: false,
      decoder: null,
      encoding: null,
      destroyed: false,
      readableListening: false,
      flushScheduled: false,
    };
    this.readable = true;
    this.destroyed = false;
    if (typeof opts.read === 'function') this._read = opts.read;
    if (typeof opts.destroy === 'function') this._destroy = opts.destroy;
    if (opts.encoding) this.setEncoding(opts.encoding);
  }
  inherits(Readable, Stream);
  Readable.prototype._read = function () {};
  Readable.prototype._destroy = function (err, cb) {
    cb(err);
  };
  Readable.prototype.setEncoding = function (enc) {
    const { StringDecoder } = builtin('string_decoder');
    enc = enc || 'utf8';
    this._readableState.decoder = new StringDecoder(enc);
    this._readableState.encoding = enc;
    return this;
  };
  Readable.prototype.push = function (chunk, encoding) {
    const st = this._readableState;
    st.reading = false;
    if (chunk === null || chunk === undefined) {
      if (st.ended) return false;
      st.ended = true;
      if (st.decoder) {
        const rest = st.decoder.end();
        if (rest) {
          st.buffer.push(rest);
          st.length += rest.length;
        }
      }
      scheduleFlush(this);
      return false;
    }
    if (st.ended || st.destroyed) return false;
    if (!st.objectMode) {
      chunk = toBufferChunk(chunk, encoding);
      if (st.decoder) chunk = st.decoder.write(chunk);
      if (chunk.length === 0) return st.length < st.highWaterMark;
    }
    st.buffer.push(chunk);
    st.length += st.objectMode ? 1 : chunk.length;
    scheduleFlush(this);
    return st.length < st.highWaterMark;
  };
  Readable.prototype.unshift = function (chunk) {
    const st = this._readableState;
    if (!st.objectMode) chunk = toBufferChunk(chunk);
    st.buffer.unshift(chunk);
    st.length += st.objectMode ? 1 : chunk.length;
    scheduleFlush(this);
  };
  function scheduleFlush(stream) {
    const st = stream._readableState;
    if (st.flushScheduled) return;
    st.flushScheduled = true;
    nextTick(() => {
      st.flushScheduled = false;
      flushReadable(stream);
    });
  }
  function flushReadable(stream) {
    const st = stream._readableState;
    if (st.destroyed) return;
    if (st.flowing) {
      while (st.flowing && st.buffer.length && !st.destroyed) {
        const chunk = st.buffer.shift();
        st.length -= st.objectMode ? 1 : chunk.length;
        stream.emit('data', chunk);
      }
    } else if (st.readableListening && (st.buffer.length || (st.ended && !st.endReadableEmitted))) {
      // Once more when the stream ends (so `read()` returns null), not
      // again and again.
      if (st.ended && !st.buffer.length) st.endReadableEmitted = true;
      stream.emit('readable');
    }
    if (st.ended && st.buffer.length === 0 && !st.endEmitted && (st.flowing || st.readableListening)) {
      st.endEmitted = true;
      stream.readable = false;
      stream.emit('end');
      // A duplex whose writable side is still open stays alive.
      if (stream._autoDestroy !== false && (!stream._writableState || stream._writableState.finished)) nextTick(() => stream.destroy());
    } else if (!st.ended && !st.reading && st.length < st.highWaterMark && (st.flowing || st.readableListening)) {
      st.reading = true;
      try {
        stream._read(st.highWaterMark);
      } catch (e) {
        stream.destroy(e);
      }
    }
  }
  Readable.prototype.read = function (n) {
    const st = this._readableState;
    if (st.buffer.length === 0) {
      if (!st.ended && !st.reading) {
        st.reading = true;
        this._read(st.highWaterMark);
      }
      if (st.ended) scheduleFlush(this);
      if (st.buffer.length === 0) return null;
    }
    let out;
    if (st.objectMode) {
      out = st.buffer.shift();
      st.length -= 1;
    } else if (n === undefined || n >= st.length) {
      out = st.decoder ? st.buffer.join('') : st.buffer.length === 1 ? st.buffer[0] : Buffer.concat(st.buffer);
      st.buffer = [];
      st.length = 0;
    } else {
      const all = st.decoder ? st.buffer.join('') : Buffer.concat(st.buffer);
      out = all.slice(0, n);
      const rest = all.slice(n);
      st.buffer = [rest];
      st.length = rest.length;
    }
    if (st.ended && st.buffer.length === 0) scheduleFlush(this);
    return out;
  };
  Readable.prototype.on = function (type, fn) {
    Stream.prototype.on.call(this, type, fn);
    const st = this._readableState;
    if (type === 'data') {
      st.readableListening = this.listenerCount('readable') > 0;
      if (st.flowing !== false) this.resume();
    } else if (type === 'readable') {
      st.readableListening = true;
      st.flowing = false;
      scheduleFlush(this);
    } else if (type === 'end' && st.endEmitted) {
      // Listening after the fact never fires; nothing to do.
    }
    return this;
  };
  Readable.prototype.addListener = Readable.prototype.on;
  Readable.prototype.resume = function () {
    const st = this._readableState;
    if (!st.flowing) {
      st.flowing = true;
      scheduleFlush(this);
    }
    return this;
  };
  Readable.prototype.pause = function () {
    if (this._readableState.flowing !== false) {
      this._readableState.flowing = false;
      this.emit('pause');
    }
    return this;
  };
  Readable.prototype.isPaused = function () {
    return this._readableState.flowing === false;
  };
  Readable.prototype.unpipe = function (dest) {
    const pipes = this._pipes || [];
    this._pipes = pipes.filter((p) => {
      if (dest && p.dest !== dest) return true;
      this.removeListener('data', p.onData);
      p.dest.removeListener('drain', p.onDrain);
      p.dest.emit('unpipe', this);
      return false;
    });
    return this;
  };
  Readable.prototype.destroy = function (err) {
    const st = this._readableState;
    if (st.destroyed) return this;
    st.destroyed = true;
    this.destroyed = true;
    this.readable = false;
    this._destroy(err || null, (e) => {
      nextTick(() => {
        if (e) this.emit('error', e);
        this.emit('close');
      });
    });
    return this;
  };
  Readable.prototype[Symbol.asyncIterator] = function () {
    const stream = this;
    const queue = [];
    const waiting = [];
    let done = false;
    let failure = null;
    const settle = () => {
      while (waiting.length) {
        const w = waiting.shift();
        if (queue.length) w.resolve({ value: queue.shift(), done: false });
        else if (failure) w.reject(failure);
        else if (done) w.resolve({ value: undefined, done: true });
        else {
          waiting.unshift(w);
          break;
        }
      }
    };
    stream.on('data', (c) => {
      queue.push(c);
      settle();
    });
    stream.on('end', () => {
      done = true;
      settle();
    });
    stream.on('close', () => {
      done = true;
      settle();
    });
    stream.on('error', (e) => {
      failure = e;
      settle();
    });
    return {
      [Symbol.asyncIterator]() {
        return this;
      },
      next() {
        return new Promise((resolve, reject) => {
          waiting.push({ resolve, reject });
          settle();
        });
      },
      return() {
        stream.destroy();
        return Promise.resolve({ value: undefined, done: true });
      },
    };
  };
  Object.defineProperties(Readable.prototype, {
    readableFlowing: { get() { return this._readableState.flowing; } },
    readableEnded: { get() { return this._readableState.endEmitted; } },
    readableLength: { get() { return this._readableState.length; } },
    readableObjectMode: { get() { return this._readableState.objectMode; } },
    readableHighWaterMark: { get() { return this._readableState.highWaterMark; } },
    readableEncoding: { get() { return this._readableState.encoding; } },
  });
  Readable.from = function (iterable, opts) {
    const r = new Readable(Object.assign({ objectMode: true }, opts));
    if (typeof iterable === 'string' || Buffer.isBuffer(iterable)) {
      r.push(iterable);
      r.push(null);
      return r;
    }
    const it = iterable[Symbol.asyncIterator] ? iterable[Symbol.asyncIterator]() : iterable[Symbol.iterator]();
    let busy = false;
    r._read = function () {
      if (busy) return;
      busy = true;
      Promise.resolve(it.next()).then(
        (step) => {
          busy = false;
          if (step.done) r.push(null);
          else if (r.push(step.value)) r._read();
        },
        (e) => r.destroy(e)
      );
    };
    return r;
  };

  function Writable(opts) {
    if (!(this instanceof Writable) && !(this instanceof Duplex)) return new Writable(opts);
    Stream.call(this, opts);
    opts = opts || {};
    this._writableState = {
      objectMode: !!(opts.objectMode || opts.writableObjectMode),
      highWaterMark: opts.highWaterMark !== undefined ? opts.highWaterMark : opts.objectMode ? 16 : 16384,
      decodeStrings: opts.decodeStrings !== false,
      queue: [],
      length: 0,
      writing: false,
      ending: false,
      ended: false,
      finished: false,
      needDrain: false,
      destroyed: false,
      corked: 0,
      defaultEncoding: opts.defaultEncoding || 'utf8',
      finalCalled: false,
    };
    this.writable = true;
    if (typeof opts.write === 'function') this._write = opts.write;
    if (typeof opts.writev === 'function') this._writev = opts.writev;
    if (typeof opts.final === 'function') this._final = opts.final;
    if (typeof opts.destroy === 'function') this._destroy = opts.destroy;
  }
  inherits(Writable, Stream);
  Writable.prototype._write = function (chunk, enc, cb) {
    cb();
  };
  Writable.prototype._final = function (cb) {
    cb();
  };
  Writable.prototype._destroy = function (err, cb) {
    cb(err);
  };
  Writable.prototype.write = function (chunk, encoding, cb) {
    const st = this._writableState;
    if (typeof encoding === 'function') {
      cb = encoding;
      encoding = null;
    }
    if (st.ending || st.destroyed) {
      const e = new Error(st.destroyed ? 'Cannot call write after a stream was destroyed' : 'write after end');
      e.code = st.destroyed ? 'ERR_STREAM_DESTROYED' : 'ERR_STREAM_WRITE_AFTER_END';
      nextTick(() => {
        if (cb) cb(e);
        if (!st.destroyed) this.emit('error', e);
      });
      return false;
    }
    encoding = encoding || st.defaultEncoding;
    if (!st.objectMode && typeof chunk === 'string' && st.decodeStrings) {
      chunk = Buffer.from(chunk, encoding);
      encoding = 'buffer';
    } else if (!st.objectMode && chunk instanceof Uint8Array && !Buffer.isBuffer(chunk)) {
      chunk = Buffer.from(chunk.buffer, chunk.byteOffset, chunk.byteLength);
      encoding = 'buffer';
    } else if (Buffer.isBuffer(chunk)) encoding = 'buffer';
    st.queue.push({ chunk, encoding, cb });
    st.length += st.objectMode ? 1 : chunk.length;
    const ok = st.length < st.highWaterMark;
    if (!ok) st.needDrain = true;
    pumpWritable(this);
    return ok;
  };
  function pumpWritable(stream) {
    const st = stream._writableState;
    if (st.writing || st.corked || st.destroyed) return;
    const item = st.queue.shift();
    if (!item) {
      if (st.needDrain) {
        st.needDrain = false;
        stream.emit('drain');
      }
      if (st.ending && !st.finalCalled) {
        st.finalCalled = true;
        stream._final((err) => {
          if (err) return stream.destroy(err);
          st.finished = true;
          st.ended = true;
          stream.writable = false;
          nextTick(() => {
            stream.emit('finish');
            if (stream._autoDestroy !== false && (!stream._readableState || stream._readableState.endEmitted)) stream.destroy();
          });
        });
      }
      return;
    }
    st.writing = true;
    let sync = true;
    let called = false;
    const done = (err) => {
      if (called) return;
      called = true;
      st.writing = false;
      st.length -= st.objectMode ? 1 : item.chunk.length;
      const next = () => {
        if (err) {
          if (item.cb) item.cb(err);
          stream.destroy(err);
          return;
        }
        if (item.cb) item.cb(null);
        pumpWritable(stream);
      };
      if (sync) nextTick(next);
      else next();
    };
    try {
      stream._write(item.chunk, item.encoding, done);
    } catch (e) {
      done(e);
    }
    sync = false;
  }
  Writable.prototype.end = function (chunk, encoding, cb) {
    const st = this._writableState;
    if (typeof chunk === 'function') {
      cb = chunk;
      chunk = null;
    } else if (typeof encoding === 'function') {
      cb = encoding;
      encoding = null;
    }
    if (chunk !== null && chunk !== undefined) this.write(chunk, encoding);
    if (cb) {
      if (st.finished) nextTick(cb);
      else this.once('finish', cb);
    }
    if (!st.ending) {
      st.ending = true;
      pumpWritable(this);
    }
    return this;
  };
  Writable.prototype.cork = function () {
    this._writableState.corked++;
  };
  Writable.prototype.uncork = function () {
    const st = this._writableState;
    if (st.corked > 0) st.corked--;
    if (!st.corked) pumpWritable(this);
  };
  Writable.prototype.setDefaultEncoding = function (enc) {
    this._writableState.defaultEncoding = enc;
    return this;
  };
  Writable.prototype.destroy = function (err) {
    const st = this._writableState;
    if (st.destroyed) return this;
    st.destroyed = true;
    this.destroyed = true;
    this.writable = false;
    if (this._readableState) {
      this._readableState.destroyed = true;
      this.readable = false;
    }
    this._destroy(err || null, (e) => {
      nextTick(() => {
        if (e) this.emit('error', e);
        this.emit('close');
      });
    });
    return this;
  };
  Object.defineProperties(Writable.prototype, {
    writableEnded: { get() { return this._writableState.ending; } },
    writableFinished: { get() { return this._writableState.finished; } },
    writableLength: { get() { return this._writableState.length; } },
    writableObjectMode: { get() { return this._writableState.objectMode; } },
    writableHighWaterMark: { get() { return this._writableState.highWaterMark; } },
    writableCorked: { get() { return this._writableState.corked; } },
    writableNeedDrain: { get() { return this._writableState.needDrain; } },
  });

  function Duplex(opts) {
    if (!(this instanceof Duplex)) return new Duplex(opts);
    Readable.call(this, opts);
    Writable.call(this, opts);
    this.allowHalfOpen = !opts || opts.allowHalfOpen !== false;
  }
  inherits(Duplex, Readable);
  for (const k of Object.getOwnPropertyNames(Writable.prototype)) {
    if (k === 'constructor' || k === 'destroy') continue;
    Object.defineProperty(Duplex.prototype, k, Object.getOwnPropertyDescriptor(Writable.prototype, k));
  }
  Duplex.prototype.destroy = function (err) {
    return Writable.prototype.destroy.call(this, err);
  };

  function Transform(opts) {
    if (!(this instanceof Transform)) return new Transform(opts);
    Duplex.call(this, opts);
    if (opts) {
      if (typeof opts.transform === 'function') this._transform = opts.transform;
      if (typeof opts.flush === 'function') this._flush = opts.flush;
    }
  }
  inherits(Transform, Duplex);
  Transform.prototype._transform = function (chunk, enc, cb) {
    cb(new Error('_transform() is not implemented'));
  };
  Transform.prototype._write = function (chunk, enc, cb) {
    this._transform(chunk, enc, (err, data) => {
      if (err) return cb(err);
      if (data !== null && data !== undefined) this.push(data);
      cb();
    });
  };
  Transform.prototype._final = function (cb) {
    const finish = (err, data) => {
      if (err) return cb(err);
      if (data !== null && data !== undefined) this.push(data);
      this.push(null);
      cb();
    };
    if (typeof this._flush === 'function') this._flush(finish);
    else finish();
  };
  function PassThrough(opts) {
    if (!(this instanceof PassThrough)) return new PassThrough(opts);
    Transform.call(this, opts);
  }
  inherits(PassThrough, Transform);
  PassThrough.prototype._transform = function (chunk, enc, cb) {
    cb(null, chunk);
  };

  function finished(stream, opts, cb) {
    if (typeof opts === 'function') {
      cb = opts;
      opts = {};
    }
    let called = false;
    const done = (err) => {
      if (called) return;
      called = true;
      cleanup();
      cb(err || undefined);
    };
    const onEnd = () => {
      if (!stream.writable || (stream._writableState && stream._writableState.finished)) done();
    };
    const onFinish = () => {
      if (!stream.readable || (stream._readableState && stream._readableState.endEmitted)) done();
    };
    const onClose = () => done();
    const onError = (e) => done(e);
    stream.on('end', onEnd);
    stream.on('finish', onFinish);
    stream.on('close', onClose);
    stream.on('error', onError);
    const cleanup = () => {
      stream.removeListener('end', onEnd);
      stream.removeListener('finish', onFinish);
      stream.removeListener('close', onClose);
      stream.removeListener('error', onError);
    };
    return cleanup;
  }
  function pipeline(...streams) {
    const cb = typeof streams[streams.length - 1] === 'function' ? streams.pop() : null;
    if (streams.length === 1 && Array.isArray(streams[0])) streams = streams[0];
    let failed = false;
    const fail = (err) => {
      if (failed) return;
      failed = true;
      for (const s of streams) if (s.destroy) s.destroy();
      if (cb) cb(err);
    };
    for (let i = 0; i < streams.length; i++) {
      streams[i].on('error', fail);
      if (i > 0) streams[i - 1].pipe(streams[i]);
    }
    const last = streams[streams.length - 1];
    finished(last, (err) => {
      if (err) fail(err);
      else if (!failed && cb) cb();
    });
    return last;
  }
  define('stream', () => {
    Stream.Stream = Stream;
    Stream.Readable = Readable;
    Stream.Writable = Writable;
    Stream.Duplex = Duplex;
    Stream.Transform = Transform;
    Stream.PassThrough = PassThrough;
    Stream.finished = finished;
    Stream.pipeline = pipeline;
    Stream.promises = {
      finished: (s, o) => new Promise((resolve, reject) => finished(s, o || {}, (e) => (e ? reject(e) : resolve()))),
      pipeline: (...s) => new Promise((resolve, reject) => pipeline(...s, (e) => (e ? reject(e) : resolve()))),
    };
    Stream.isReadable = (s) => !!(s && s.readable);
    Stream.isWritable = (s) => !!(s && s.writable);
    Stream.addAbortSignal = (signal, s) => {
      signal.addEventListener('abort', () => s.destroy(abortError()));
      return s;
    };
    return Stream;
  });
  define('stream/promises', () => builtin('stream').promises);
  define('stream/web', () => nativeModule('stream/web'));
  define('string_decoder', () => nativeModule('string_decoder'));

  // -------------------------------------------------------------- buffer
  define('buffer', () => {
    const n = nativeModule('buffer');
    const B = n.Buffer || globalThis.Buffer;
    const P = B.prototype;
    const add = (name, fn) => {
      if (typeof P[name] !== 'function') Object.defineProperty(P, name, { value: fn, writable: true, configurable: true });
    };
    const view = (b) => new Uint8Array(b.buffer, b.byteOffset, b.byteLength);
    const compare = (a, b) => {
      const x = view(a);
      const y = view(b);
      const len = Math.min(x.length, y.length);
      for (let i = 0; i < len; i++) if (x[i] !== y[i]) return x[i] < y[i] ? -1 : 1;
      return x.length === y.length ? 0 : x.length < y.length ? -1 : 1;
    };
    add('equals', function (other) {
      return compare(this, other) === 0;
    });
    add('compare', function (other) {
      return compare(this, other);
    });
    add('toJSON', function () {
      return { type: 'Buffer', data: Array.from(view(this)) };
    });
    // LLRT's indexOf misses needles longer than one byte ("\r\n\r\n"
    // in an HTTP header block): always use these.
    const needleOf = (v, enc) => (typeof v === 'number' ? [v & 0xff] : typeof v === 'string' ? view(B.from(v, typeof enc === 'string' ? enc : 'utf8')) : view(v));
    const search = (hay, needle, from, backwards) => {
      const n = needle.length;
      const last = hay.length - n;
      if (n === 0) return Math.min(Math.max(from, 0), hay.length);
      if (backwards) {
        for (let i = Math.min(from, last); i >= 0; i--) {
          let j = 0;
          while (j < n && hay[i + j] === needle[j]) j++;
          if (j === n) return i;
        }
        return -1;
      }
      const first = needle[0];
      for (let i = Math.max(from, 0); i <= last; i++) {
        if (hay[i] !== first) continue;
        let j = 1;
        while (j < n && hay[i + j] === needle[j]) j++;
        if (j === n) return i;
      }
      return -1;
    };
    const defineMethod = (name, fn) => Object.defineProperty(P, name, { value: fn, writable: true, configurable: true });
    defineMethod('indexOf', function (v, off, enc) {
      if (typeof off === 'string') {
        enc = off;
        off = 0;
      }
      off = off === undefined ? 0 : Number(off) || 0;
      if (off < 0) off = Math.max(0, this.length + off);
      return search(view(this), needleOf(v, enc), off, false);
    });
    defineMethod('lastIndexOf', function (v, off, enc) {
      if (typeof off === 'string') {
        enc = off;
        off = undefined;
      }
      off = off === undefined ? this.length : Number(off);
      if (off < 0) off = this.length + off;
      return search(view(this), needleOf(v, enc), off, true);
    });
    defineMethod('includes', function (v, off, enc) {
      return this.indexOf(v, off, enc) !== -1;
    });
    add('readUIntBE', function (offset, len) {
      let v = 0;
      for (let i = 0; i < len; i++) v = v * 256 + this[offset + i];
      return v;
    });
    add('readUIntLE', function (offset, len) {
      let v = 0;
      for (let i = len - 1; i >= 0; i--) v = v * 256 + this[offset + i];
      return v;
    });
    add('writeUIntBE', function (value, offset, len) {
      for (let i = len - 1; i >= 0; i--) {
        this[offset + i] = value & 0xff;
        value = Math.floor(value / 256);
      }
      return offset + len;
    });
    add('writeUIntLE', function (value, offset, len) {
      for (let i = 0; i < len; i++) {
        this[offset + i] = value & 0xff;
        value = Math.floor(value / 256);
      }
      return offset + len;
    });
    add('readUint8', P.readUInt8);
    add('readUint16LE', P.readUInt16LE);
    add('readUint16BE', P.readUInt16BE);
    add('readUint32LE', P.readUInt32LE);
    add('readUint32BE', P.readUInt32BE);
    add('writeUint8', P.writeUInt8);
    add('writeUint16LE', P.writeUInt16LE);
    add('writeUint16BE', P.writeUInt16BE);
    add('writeUint32LE', P.writeUInt32LE);
    add('writeUint32BE', P.writeUInt32BE);
    add('latin1Slice', function (s, e) {
      return this.toString('latin1', s, e);
    });
    add('utf8Slice', function (s, e) {
      return this.toString('utf8', s, e);
    });
    if (typeof B.compare !== 'function') B.compare = compare;
    if (typeof B.isEncoding !== 'function') B.isEncoding = (e) => ['utf8', 'utf-8', 'hex', 'base64', 'base64url', 'ascii', 'latin1', 'binary', 'ucs2', 'ucs-2', 'utf16le', 'utf-16le'].includes(String(e).toLowerCase());
    if (B.poolSize === undefined) B.poolSize = 8192;
    return {
      Buffer: B,
      SlowBuffer: B,
      kMaxLength: 0x7fffffff,
      kStringMaxLength: 0x3fffffff,
      constants: n.constants || { MAX_LENGTH: 0x7fffffff, MAX_STRING_LENGTH: 0x3fffffff },
      INSPECT_MAX_BYTES: 50,
      atob: n.atob || globalThis.atob,
      btoa: n.btoa || globalThis.btoa,
      Blob: globalThis.Blob,
      isUtf8: () => true,
      isAscii: (b) => view(b).every((c) => c < 128),
      transcode: (b) => b,
    };
  });

  // ------------------------------------------------------------------ fs
  define('fs', () => {
    const n = nativeModule('fs');
    const pathMod = builtin('path');
    const toPath = (p) => {
      if (typeof p === 'string') return p;
      if (p && typeof p === 'object') {
        if (typeof p.href === 'string' && p.protocol === 'file:') return builtin('url').fileURLToPath(p);
        if (Buffer.isBuffer(p)) return p.toString();
        if (typeof p.fsPath === 'string') return p.fsPath;
      }
      throw new TypeError('The "path" argument must be of type string or an instance of Buffer or URL. Received ' + (p === null ? 'null' : typeof p));
    };
    const encodingOf = (opts) => (typeof opts === 'string' ? opts : opts && opts.encoding ? opts.encoding : null);
    const call = (syscall, p, f) => {
      try {
        return f();
      } catch (e) {
        throw nodeError(e, syscall, p);
      }
    };

    function Stats(raw) {
      Object.assign(this, raw);
    }
    const statMethods = { isFile: 'isFile', isDirectory: 'isDirectory', isSymbolicLink: 'isSymbolicLink' };
    function makeStats(p, follow, opts) {
      const raw = host.statOrNull(p, follow);
      if (raw === null) {
        if (opts && opts.throwIfNoEntry === false) return undefined;
        const e = new Error("ENOENT: no such file or directory, " + (follow ? 'stat' : 'lstat') + " '" + p + "'");
        e.code = 'ENOENT';
        e.errno = -2;
        e.syscall = follow ? 'stat' : 'lstat';
        e.path = p;
        throw e;
      }
      const s = new Stats({
        dev: 0,
        mode: raw.mode || (raw.isDirectory ? 0o40755 : 0o100644),
        nlink: 1,
        uid: raw.uid || 0,
        gid: raw.gid || 0,
        rdev: 0,
        blksize: 4096,
        ino: raw.ino || 0,
        size: raw.size,
        blocks: Math.ceil(raw.size / 512),
        atimeMs: raw.atimeMs,
        mtimeMs: raw.mtimeMs,
        ctimeMs: raw.mtimeMs,
        birthtimeMs: raw.ctimeMs || raw.mtimeMs,
      });
      Object.defineProperty(s, '_kind', { value: raw.isSymbolicLink ? 'link' : raw.isDirectory ? 'dir' : raw.isFile ? 'file' : 'other', enumerable: false });
      return s;
    }
    Stats.prototype.isFile = function () {
      return this._kind === 'file';
    };
    Stats.prototype.isDirectory = function () {
      return this._kind === 'dir';
    };
    Stats.prototype.isSymbolicLink = function () {
      return this._kind === 'link';
    };
    Stats.prototype.isFIFO = Stats.prototype.isSocket = Stats.prototype.isBlockDevice = Stats.prototype.isCharacterDevice = function () {
      return false;
    };
    for (const k of ['atime', 'mtime', 'ctime', 'birthtime']) {
      Object.defineProperty(Stats.prototype, k, {
        get() {
          return new Date(this[k + 'Ms']);
        },
        enumerable: false,
        configurable: true,
      });
    }
    void statMethods;

    function Dirent(name, parent, kind) {
      this.name = name;
      this.parentPath = parent;
      this.path = parent;
      Object.defineProperty(this, '_kind', { value: kind, enumerable: false });
    }
    Dirent.prototype.isFile = Stats.prototype.isFile;
    Dirent.prototype.isDirectory = Stats.prototype.isDirectory;
    Dirent.prototype.isSymbolicLink = Stats.prototype.isSymbolicLink;
    Dirent.prototype.isFIFO = Dirent.prototype.isSocket = Dirent.prototype.isBlockDevice = Dirent.prototype.isCharacterDevice = Stats.prototype.isFIFO;

    const constants = Object.assign({ F_OK: 0, R_OK: 4, W_OK: 2, X_OK: 1, O_RDONLY: 0, O_WRONLY: 1, O_RDWR: 2, O_CREAT: 0x200, O_EXCL: 0x800, O_TRUNC: 0x400, O_APPEND: 8, COPYFILE_EXCL: 1, COPYFILE_FICLONE: 2, S_IFMT: 0o170000, S_IFREG: 0o100000, S_IFDIR: 0o040000, S_IFLNK: 0o120000 }, n.constants || {});

    const fs = {
      constants,
      Stats,
      Dirent,
      F_OK: 0,
      R_OK: 4,
      W_OK: 2,
      X_OK: 1,
      existsSync(p) {
        try {
          return host.statOrNull(toPath(p), true) !== null;
        } catch (e) {
          return false;
        }
      },
      accessSync(p, mode) {
        p = toPath(p);
        // (LLRT wants a number: F_OK when none is given)
        return call('access', p, () => n.accessSync(p, typeof mode === 'number' ? mode : 0));
      },
      statSync(p, opts) {
        return makeStats(toPath(p), true, opts);
      },
      lstatSync(p, opts) {
        return makeStats(toPath(p), false, opts);
      },
      readFileSync(p, opts) {
        if (typeof p === 'number') p = fdPath(p);
        p = toPath(p);
        const enc = encodingOf(opts);
        const data = call('open', p, () => n.readFileSync(p));
        return enc && enc !== 'buffer' ? data.toString(enc) : data;
      },
      writeFileSync(p, data, opts) {
        if (typeof p === 'number') p = fdPath(p);
        p = toPath(p);
        const flag = opts && typeof opts === 'object' && opts.flag;
        if (flag && String(flag).startsWith('a')) return host.appendFile(p, typeof data === 'string' ? data : Buffer.from(data.buffer || data, data.byteOffset || 0, data.byteLength));
        if (typeof data === 'string') data = Buffer.from(data, encodingOf(opts) || 'utf8');
        return call('open', p, () => n.writeFileSync(p, data));
      },
      appendFileSync(p, data, opts) {
        if (typeof p === 'number') p = fdPath(p);
        p = toPath(p);
        if (typeof data === 'string') data = Buffer.from(data, encodingOf(opts) || 'utf8');
        host.appendFile(p, data);
      },
      mkdirSync(p, opts) {
        p = toPath(p);
        const recursive = opts && typeof opts === 'object' && opts.recursive;
        if (recursive) {
          // Node returns the first folder it created, and never fails
          // because the folder is already there.
          let first;
          const missing = [];
          let cur = pathMod.resolve(p);
          while (host.statOrNull(cur, true) === null) {
            missing.unshift(cur);
            const up = pathMod.dirname(cur);
            if (up === cur) break;
            cur = up;
          }
          for (const dir of missing) {
            try {
              n.mkdirSync(dir);
            } catch (e) {
              if (host.statOrNull(dir, true) === null) throw nodeError(e, 'mkdir', dir);
            }
            if (first === undefined) first = dir;
          }
          return first;
        }
        return call('mkdir', p, () => n.mkdirSync(p));
      },
      mkdtempSync(prefix) {
        return call('mkdtemp', prefix, () => n.mkdtempSync(prefix));
      },
      readdirSync(p, opts) {
        p = toPath(p);
        const rows = host.readDir(p);
        const typed = opts && typeof opts === 'object' && opts.withFileTypes;
        const recursive = opts && typeof opts === 'object' && opts.recursive;
        const out = [];
        const walk = (dir, rel, list) => {
          for (const [name, isFile, isDir, isLink] of list) {
            const kind = isLink ? 'link' : isDir ? 'dir' : isFile ? 'file' : 'other';
            out.push(typed ? new Dirent(name, dir, kind) : rel ? rel + '/' + name : name);
            if (recursive && isDir) walk(dir + '/' + name, rel ? rel + '/' + name : name, host.readDir(dir + '/' + name));
          }
        };
        walk(p.replace(/\/+$/, '') || '/', '', rows);
        return out;
      },
      renameSync(a, b) {
        a = toPath(a);
        b = toPath(b);
        return call('rename', a, () => n.renameSync(a, b));
      },
      rmSync(p, opts) {
        p = toPath(p);
        const st = host.statOrNull(p, false);
        if (st === null) {
          if (opts && opts.force) return;
          return makeStats(p, false);
        }
        if (st.isDirectory && !st.isSymbolicLink) {
          if (!(opts && opts.recursive)) {
            const e = new Error("EISDIR: illegal operation on a directory, rm '" + p + "'");
            e.code = 'ERR_FS_EISDIR';
            throw e;
          }
          return call('rm', p, () => n.rmSync(p, { recursive: true, force: !!opts.force }));
        }
        host.unlink(p);
      },
      rmdirSync(p, opts) {
        p = toPath(p);
        if (opts && opts.recursive) return fs.rmSync(p, { recursive: true, force: true });
        return call('rmdir', p, () => n.rmdirSync(p));
      },
      unlinkSync(p) {
        host.unlink(toPath(p));
      },
      copyFileSync(a, b, mode) {
        a = toPath(a);
        b = toPath(b);
        if (mode & 1 && host.statOrNull(b, true) !== null) {
          const e = new Error("EEXIST: file already exists, copyfile '" + a + "' -> '" + b + "'");
          e.code = 'EEXIST';
          throw e;
        }
        host.copyFile(a, b);
      },
      cpSync(a, b, opts) {
        a = toPath(a);
        b = toPath(b);
        const st = makeStats(a, true);
        if (st.isDirectory()) {
          if (!(opts && opts.recursive)) throw new Error('cpSync: ' + a + ' is a directory (pass { recursive: true })');
          fs.mkdirSync(b, { recursive: true });
          for (const [name] of host.readDir(a)) fs.cpSync(a + '/' + name, b + '/' + name, opts);
        } else host.copyFile(a, b);
      },
      realpathSync: Object.assign((p) => host.realpath(toPath(p)), { native: (p) => host.realpath(toPath(p)) }),
      readlinkSync(p) {
        return host.readlink(toPath(p));
      },
      symlinkSync(target, p) {
        return call('symlink', p, () => n.symlinkSync(toPath(target), toPath(p)));
      },
      chmodSync(p, mode) {
        p = toPath(p);
        return call('chmod', p, () => n.chmodSync(p, mode));
      },
      chownSync() {},
      utimesSync() {},
      truncateSync(p, len) {
        host.truncate(toPath(p), len || 0);
      },
    };

    // File descriptors, emulated: enough for "open, read or append, close".
    const fds = new Map();
    let nextFd = 20;
    const fdPath = (fd) => {
      const f = fds.get(fd);
      if (!f) {
        const e = new Error('EBADF: bad file descriptor');
        e.code = 'EBADF';
        throw e;
      }
      return f.path;
    };
    fs.openSync = function (p, flags) {
      p = toPath(p);
      flags = flags === undefined ? 'r' : String(flags);
      const exists = host.statOrNull(p, true) !== null;
      if (flags.startsWith('r') && !exists) makeStats(p, true);
      if (flags.includes('x') && exists) {
        const e = new Error("EEXIST: file already exists, open '" + p + "'");
        e.code = 'EEXIST';
        throw e;
      }
      if (flags.startsWith('w')) fs.writeFileSync(p, '');
      else if (flags.startsWith('a') && !exists) fs.writeFileSync(p, '');
      const fd = nextFd++;
      fds.set(fd, { path: p, flags, pos: 0 });
      return fd;
    };
    fs.closeSync = function (fd) {
      fds.delete(fd);
    };
    fs.fstatSync = function (fd) {
      return makeStats(fdPath(fd), true);
    };
    fs.fsyncSync = fs.fdatasyncSync = function () {};
    fs.readSync = function (fd, buffer, offset, length, position) {
      const f = fds.get(fd);
      const p = fdPath(fd);
      if (offset && typeof offset === 'object') ({ offset = 0, length, position } = offset);
      offset = offset || 0;
      if (length === undefined) length = buffer.byteLength - offset;
      const at = typeof position === 'number' && position >= 0 ? position : f.pos;
      const bytes = host.readRange(p, at, length);
      new Uint8Array(buffer.buffer, buffer.byteOffset, buffer.byteLength).set(bytes, offset);
      if (!(typeof position === 'number' && position >= 0)) f.pos += bytes.length;
      return bytes.length;
    };
    fs.writeSync = function (fd, data, ...rest) {
      const p = fdPath(fd);
      if (typeof data === 'string') data = Buffer.from(data, typeof rest[1] === 'string' ? rest[1] : 'utf8');
      else if (typeof rest[0] === 'number' || typeof rest[1] === 'number') {
        const off = rest[0] || 0;
        const len = rest[1] === undefined ? data.byteLength - off : rest[1];
        data = Buffer.from(data.buffer, data.byteOffset + off, len);
      }
      host.appendFile(p, data);
      return data.length;
    };

    // Streams.
    fs.createReadStream = function (p, opts) {
      p = toPath(p);
      opts = typeof opts === 'string' ? { encoding: opts } : opts || {};
      let pos = opts.start || 0;
      const end = opts.end === undefined ? Infinity : opts.end + 1;
      const chunkSize = opts.highWaterMark || 65536;
      const r = new Readable({ highWaterMark: chunkSize, encoding: opts.encoding });
      r.path = p;
      r.bytesRead = 0;
      r._read = function () {
        nextTick(() => {
          let bytes;
          try {
            bytes = host.readRange(p, pos, Math.min(chunkSize, end - pos));
          } catch (e) {
            return r.destroy(e);
          }
          if (bytes.length === 0) return r.push(null);
          pos += bytes.length;
          r.bytesRead += bytes.length;
          r.push(Buffer.from(bytes.buffer, bytes.byteOffset, bytes.byteLength));
          if (pos >= end) r.push(null);
        });
      };
      nextTick(() => r.emit('open', 0));
      return r;
    };
    fs.createWriteStream = function (p, opts) {
      p = toPath(p);
      opts = typeof opts === 'string' ? { encoding: opts } : opts || {};
      const flags = opts.flags || 'w';
      let failed = null;
      try {
        if (!flags.startsWith('a')) fs.writeFileSync(p, '');
      } catch (e) {
        failed = e;
      }
      const w = new Writable({
        write(chunk, enc, cb) {
          try {
            host.appendFile(p, chunk);
            w.bytesWritten += chunk.length;
            cb();
          } catch (e) {
            cb(e);
          }
        },
      });
      w.path = p;
      w.bytesWritten = 0;
      w.close = (cb) => w.end(cb);
      nextTick(() => (failed ? w.destroy(failed) : w.emit('open', 0)));
      return w;
    };

    // Watching, by polling (cheap for the single files and small folders
    // extensions watch: their config files).
    function snapshot(p, recursive) {
      const st = host.statOrNull(p, true);
      if (st === null) return null;
      if (!st.isDirectory) return { '': st.mtimeMs + ':' + st.size };
      const out = {};
      const walk = (dir, rel, depth) => {
        let rows;
        try {
          rows = host.readDir(dir);
        } catch (e) {
          return;
        }
        for (const [name, , isDir] of rows) {
          if (name === '.git' || name === 'node_modules') continue;
          const full = dir + '/' + name;
          const s = host.statOrNull(full, true);
          const r = rel ? rel + '/' + name : name;
          out[r] = s ? s.mtimeMs + ':' + s.size : '';
          if (recursive && isDir && depth < 6) walk(full, r, depth + 1);
        }
      };
      walk(p, '', 0);
      return out;
    }
    fs.watch = function (p, opts, listener) {
      p = toPath(p);
      if (typeof opts === 'function') {
        listener = opts;
        opts = {};
      }
      opts = typeof opts === 'string' ? { encoding: opts } : opts || {};
      const w = new EventEmitter();
      let prev = snapshot(p, !!opts.recursive);
      const timer = setInterval(() => {
        const cur = snapshot(p, !!opts.recursive);
        const a = prev || {};
        const b = cur || {};
        for (const k of new Set([...Object.keys(a), ...Object.keys(b)])) {
          if (a[k] !== b[k]) w.emit('change', k in a && k in b ? 'change' : 'rename', k || pathMod.basename(p));
        }
        prev = cur;
      }, 1500);
      if (timer && timer.unref) timer.unref();
      w.close = () => {
        clearInterval(timer);
        w.emit('close');
      };
      w.ref = () => w;
      w.unref = () => w;
      if (listener) w.on('change', listener);
      return w;
    };
    const fileWatchers = new Map();
    fs.watchFile = function (p, opts, listener) {
      p = toPath(p);
      if (typeof opts === 'function') {
        listener = opts;
        opts = {};
      }
      let prev = fs.statSync(p, { throwIfNoEntry: false }) || new Stats({ size: 0, mtimeMs: 0 });
      const timer = setInterval(() => {
        const cur = fs.statSync(p, { throwIfNoEntry: false }) || new Stats({ size: 0, mtimeMs: 0 });
        if (cur.mtimeMs !== prev.mtimeMs || cur.size !== prev.size) listener(cur, prev);
        prev = cur;
      }, (opts && opts.interval) || 5007);
      if (timer && timer.unref) timer.unref();
      fileWatchers.set(p, (fileWatchers.get(p) || []).concat([{ listener, timer }]));
    };
    fs.unwatchFile = function (p, listener) {
      p = toPath(p);
      const list = fileWatchers.get(p) || [];
      fileWatchers.set(
        p,
        list.filter((w) => {
          if (listener && w.listener !== listener) return true;
          clearInterval(w.timer);
          return false;
        })
      );
    };

    // Callback and promise forms of the synchronous calls above. Local
    // files answer in microseconds; running them on the next tick keeps
    // Node's ordering (the callback never runs before the caller returns).
    const asyncNames = ['access', 'stat', 'lstat', 'readFile', 'writeFile', 'appendFile', 'mkdir', 'mkdtemp', 'readdir', 'rename', 'rm', 'rmdir', 'unlink', 'copyFile', 'cp', 'realpath', 'readlink', 'symlink', 'chmod', 'chown', 'utimes', 'truncate', 'open', 'close', 'fstat', 'fsync', 'fdatasync'];
    const promises = { constants };
    for (const name of asyncNames) {
      const sync = fs[name + 'Sync'];
      fs[name] = function (...args) {
        const cb = typeof args[args.length - 1] === 'function' ? args.pop() : () => {};
        nextTick(() => {
          let result;
          try {
            result = sync.apply(fs, args);
          } catch (e) {
            return cb(e);
          }
          cb(null, result);
        });
      };
      promises[name] = function (...args) {
        return new Promise((resolve, reject) => {
          nextTick(() => {
            try {
              resolve(sync.apply(fs, args));
            } catch (e) {
              reject(e);
            }
          });
        });
      };
    }
    fs.realpath.native = fs.realpath;
    fs.exists = function (p, cb) {
      const r = fs.existsSync(p);
      nextTick(() => cb(r));
    };
    fs.exists[kCustomPromisify] = (p) => Promise.resolve(fs.existsSync(p));
    fs.read = function (fd, buffer, offset, length, position, cb) {
      if (typeof offset === 'function') {
        cb = offset;
        offset = 0;
        length = buffer.byteLength;
        position = null;
      }
      nextTick(() => {
        let nread;
        try {
          nread = fs.readSync(fd, buffer, offset, length, position);
        } catch (e) {
          return cb(e);
        }
        cb(null, nread, buffer);
      });
    };
    fs.write = function (fd, data, ...rest) {
      const cb = typeof rest[rest.length - 1] === 'function' ? rest.pop() : () => {};
      nextTick(() => {
        let written;
        try {
          written = fs.writeSync(fd, data, ...rest);
        } catch (e) {
          return cb(e);
        }
        cb(null, written, data);
      });
    };
    promises.open = async function (p, flags) {
      const fd = fs.openSync(p, flags);
      return {
        fd,
        readFile: (o) => promises.readFile(fd, o),
        writeFile: (d, o) => promises.writeFile(fd, d, o),
        appendFile: (d, o) => promises.appendFile(fd, d, o),
        stat: () => promises.fstat(fd),
        read: async (buffer, offset, length, position) => ({ bytesRead: fs.readSync(fd, buffer, offset, length, position), buffer }),
        write: async (data, ...rest) => ({ bytesWritten: fs.writeSync(fd, data, ...rest), buffer: data }),
        close: async () => fs.closeSync(fd),
        sync: async () => {},
        datasync: async () => {},
      };
    };
    promises.opendir = async function (p) {
      const entries = fs.readdirSync(p, { withFileTypes: true });
      return {
        path: toPath(p),
        async *[Symbol.asyncIterator]() {
          yield* entries;
        },
        read: async () => entries.shift() || null,
        close: async () => {},
      };
    };
    promises.watch = function () {
      throw new Error('fs.promises.watch is not available in this extension host');
    };
    fs.promises = promises;
    fs.default = fs;
    return fs;
  });
  define('fs/promises', () => builtin('fs').promises);

  // ------------------------------------------------------------------ os
  define('os', () => {
    const n = nativeModule('os');
    const cpu = { model: 'cpu', speed: 0, times: { user: 0, nice: 0, sys: 0, idle: 0, irq: 0 } };
    return Object.assign({}, n, {
      hostname: () => host.hostname(),
      cpus: () => Array.from({ length: host.cpuCount }, () => cpu),
      totalmem: () => host.totalMemory(),
      freemem: () => Math.floor(host.totalMemory() / 4),
      networkInterfaces: () => ({}),
      uptime: () => Math.floor(globalThis.performance.now() / 1000),
      loadavg: () => [0, 0, 0],
      machine: () => (n.arch && n.arch() === 'arm64' ? 'arm64' : 'x86_64'),
      constants: { signals: { SIGHUP: 1, SIGINT: 2, SIGQUIT: 3, SIGKILL: 9, SIGTERM: 15, SIGUSR1: 30, SIGUSR2: 31 }, errno: {}, priority: {} },
    });
  });

  // ----------------------------------------------------------------- url
  define('url', () => {
    const n = nativeModule('url');
    function fileURLToPath(u) {
      const url = typeof u === 'string' ? new URL(u) : u;
      if (url.protocol !== 'file:') {
        const e = new TypeError('The URL must be of scheme file');
        e.code = 'ERR_INVALID_URL_SCHEME';
        throw e;
      }
      return decodeURIComponent(url.pathname);
    }
    function pathToFileURL(p) {
      const abs = builtin('path').resolve(p);
      return new URL('file://' + abs.split('/').map(encodeURIComponent).join('/'));
    }
    // Node's legacy `url.parse`.
    function parse(str, parseQuery) {
      const out = { protocol: null, slashes: null, auth: null, host: null, port: null, hostname: null, hash: null, search: null, query: null, pathname: null, path: null, href: str };
      const m = /^([a-zA-Z][a-zA-Z0-9+.-]*:)?(\/\/)?(?:([^@/?#]*)@)?([^/?#:]*)?(?::(\d+))?([^?#]*)?(\?[^#]*)?(#.*)?$/.exec(str) || [];
      out.protocol = m[1] ? m[1].toLowerCase() : null;
      out.slashes = m[2] ? true : null;
      if (m[2]) {
        out.auth = m[3] || null;
        out.hostname = m[4] || '';
        out.port = m[5] || null;
        out.host = out.hostname + (out.port ? ':' + out.port : '');
        out.pathname = m[6] || (out.protocol && /^https?:|^wss?:|^ftp:/.test(out.protocol) ? '/' : null);
      } else {
        out.pathname = (m[3] ? m[3] + '@' : '') + (m[4] || '') + (m[5] ? ':' + m[5] : '') + (m[6] || '') || null;
      }
      out.search = m[7] || null;
      out.hash = m[8] || null;
      out.query = out.search ? out.search.slice(1) : null;
      if (parseQuery) out.query = builtin('querystring').parse(out.query || '');
      out.path = (out.pathname || '') + (out.search || '') || null;
      return out;
    }
    function legacyFormat(o) {
      if (typeof o === 'string') return o;
      if (o instanceof URL) return o.href;
      let s = o.protocol ? (o.protocol.endsWith(':') ? o.protocol : o.protocol + ':') : '';
      const hostPart = o.host || (o.hostname ? o.hostname + (o.port ? ':' + o.port : '') : '');
      if (o.slashes || hostPart) s += '//' + (o.auth ? o.auth + '@' : '') + hostPart;
      s += o.pathname || '';
      const q = o.search || (o.query ? '?' + (typeof o.query === 'string' ? o.query : builtin('querystring').stringify(o.query)) : '');
      s += q ? (q[0] === '?' ? q : '?' + q) : '';
      s += o.hash ? (o.hash[0] === '#' ? o.hash : '#' + o.hash) : '';
      return s;
    }
    return Object.assign({}, n, {
      URL: globalThis.URL,
      URLSearchParams: globalThis.URLSearchParams,
      fileURLToPath,
      pathToFileURL,
      parse,
      format: legacyFormat,
      resolve: (from, to) => {
        try {
          return new URL(to, from).href;
        } catch (e) {
          return to;
        }
      },
    });
  });
  define('querystring', () => {
    const escape = (s) => encodeURIComponent(String(s));
    const unescape = (s) => {
      try {
        return decodeURIComponent(String(s).replace(/\+/g, ' '));
      } catch (e) {
        return String(s);
      }
    };
    return {
      escape,
      unescape,
      parse(str, sep, eq) {
        const out = Object.create(null);
        if (typeof str !== 'string' || !str) return out;
        for (const part of str.split(sep || '&')) {
          if (!part) continue;
          const i = part.indexOf(eq || '=');
          const k = unescape(i === -1 ? part : part.slice(0, i));
          const v = i === -1 ? '' : unescape(part.slice(i + 1));
          if (k in out) out[k] = [].concat(out[k], v);
          else out[k] = v;
        }
        return out;
      },
      stringify(obj, sep, eq) {
        const parts = [];
        for (const k of Object.keys(obj || {})) {
          for (const v of [].concat(obj[k])) parts.push(escape(k) + (eq || '=') + escape(v === undefined || v === null ? '' : v));
        }
        return parts.join(sep || '&');
      },
    };
  });

  // -------------------------------------------------------------- crypto
  define('crypto', () => {
    const toBytes = (data, enc) => (typeof data === 'string' ? Buffer.from(data, enc || 'utf8') : data);
    const BLOCK = { md5: 64, sha1: 64, sha256: 64, sha384: 128, sha512: 128 };
    const norm = (alg) => String(alg).toLowerCase().replace('-', '');
    class Hash {
      constructor(alg) {
        this._alg = norm(alg);
        if (!BLOCK[this._alg]) throw new Error('Digest method not supported: ' + alg);
        this._chunks = [];
      }
      update(data, enc) {
        this._chunks.push(Buffer.from(toBytes(data, enc)));
        return this;
      }
      digest(enc) {
        const out = Buffer.from(host.hash(this._alg, Buffer.concat(this._chunks)));
        return enc && enc !== 'buffer' ? out.toString(enc) : out;
      }
      copy() {
        const h = new Hash(this._alg);
        h._chunks = this._chunks.slice();
        return h;
      }
    }
    class Hmac {
      constructor(alg, key) {
        this._alg = norm(alg);
        const block = BLOCK[this._alg];
        if (!block) throw new Error('Digest method not supported: ' + alg);
        let k = Buffer.from(toBytes(key));
        if (k.length > block) k = Buffer.from(host.hash(this._alg, k));
        const padded = Buffer.alloc(block);
        padded.set(k);
        this._outer = Buffer.from(padded.map((b) => b ^ 0x5c));
        this._chunks = [Buffer.from(padded.map((b) => b ^ 0x36))];
      }
      update(data, enc) {
        this._chunks.push(Buffer.from(toBytes(data, enc)));
        return this;
      }
      digest(enc) {
        const inner = Buffer.from(host.hash(this._alg, Buffer.concat(this._chunks)));
        const out = Buffer.from(host.hash(this._alg, Buffer.concat([this._outer, inner])));
        return enc && enc !== 'buffer' ? out.toString(enc) : out;
      }
    }
    const randomBytes = (n, cb) => {
      const b = Buffer.from(host.randomBytes(n));
      if (cb) nextTick(cb, null, b);
      return b;
    };
    const randomUUID = () => {
      const b = host.randomBytes(16);
      b[6] = (b[6] & 0x0f) | 0x40;
      b[8] = (b[8] & 0x3f) | 0x80;
      const h = Array.from(b, (x) => x.toString(16).padStart(2, '0')).join('');
      return h.slice(0, 8) + '-' + h.slice(8, 12) + '-' + h.slice(12, 16) + '-' + h.slice(16, 20) + '-' + h.slice(20);
    };
    const getRandomValues = (arr) => {
      const bytes = host.randomBytes(arr.byteLength);
      new Uint8Array(arr.buffer, arr.byteOffset, arr.byteLength).set(bytes);
      return arr;
    };
    const unsupported = (what) => () => {
      throw new Error('crypto.' + what + ' is not available in this extension host');
    };
    const webcrypto = { getRandomValues, randomUUID, subtle: { digest: async (alg, data) => host.hash(typeof alg === 'string' ? alg : alg.name, new Uint8Array(data.buffer || data, data.byteOffset || 0, data.byteLength)).buffer } };
    return {
      createHash: (alg) => new Hash(alg),
      createHmac: (alg, key) => new Hmac(alg, key),
      hash: (alg, data, enc) => new Hash(alg).update(data).digest(enc || 'hex'),
      getHashes: () => Object.keys(BLOCK),
      randomBytes,
      pseudoRandomBytes: randomBytes,
      randomUUID,
      randomInt(min, max, cb) {
        if (max === undefined || typeof max === 'function') {
          cb = max;
          max = min;
          min = 0;
        }
        const b = host.randomBytes(6);
        let v = 0;
        for (const x of b) v = v * 256 + x;
        const out = min + (v % (max - min));
        if (cb) nextTick(cb, null, out);
        return out;
      },
      randomFillSync: getRandomValues,
      getRandomValues,
      timingSafeEqual(a, b) {
        if (a.byteLength !== b.byteLength) throw new RangeError('Input buffers must have the same byte length');
        let diff = 0;
        for (let i = 0; i < a.byteLength; i++) diff |= a[i] ^ b[i];
        return diff === 0;
      },
      webcrypto,
      subtle: webcrypto.subtle,
      createCipheriv: unsupported('createCipheriv'),
      createDecipheriv: unsupported('createDecipheriv'),
      createSign: unsupported('createSign'),
      createVerify: unsupported('createVerify'),
      pbkdf2: unsupported('pbkdf2'),
      pbkdf2Sync: unsupported('pbkdf2Sync'),
      scryptSync: unsupported('scryptSync'),
      generateKeyPairSync: unsupported('generateKeyPairSync'),
      constants: {},
    };
  });

  // ------------------------------------------------------- child_process
  define('child_process', () => {
    const SIGNALS = { SIGHUP: 1, SIGINT: 2, SIGQUIT: 3, SIGKILL: 9, SIGTERM: 15 };

    function normalizeSpawn(file, args, options) {
      if (!Array.isArray(args)) {
        options = args;
        args = [];
      }
      options = Object.assign({}, options);
      if (options.cwd && typeof options.cwd === 'object') options.cwd = builtin('url').fileURLToPath(options.cwd);
      return { file: String(file), args: args.map(String), options };
    }

    function ChildProcess() {
      EventEmitter.call(this);
      this.pid = undefined;
      this.exitCode = null;
      this.signalCode = null;
      this.killed = false;
      this.connected = false;
      this.stdin = null;
      this.stdout = null;
      this.stderr = null;
    }
    inherits(ChildProcess, EventEmitter);
    ChildProcess.prototype.kill = function (signal) {
      if (!this._raw || this.exitCode !== null || this.signalCode !== null) return false;
      try {
        const ok = this._raw.kill(signal === undefined || signal === null ? 'SIGTERM' : String(signal));
        if (ok) this.killed = true;
        return ok;
      } catch (e) {
        return false;
      }
    };
    ChildProcess.prototype.ref = ChildProcess.prototype.unref = function () {};
    // Node's IPC channel (`fork`, or `'ipc'` in `stdio`): JSON messages,
    // one per line, over a socket pair (see proc.rs).
    ChildProcess.prototype.send = function (message, ...rest) {
      const cb = rest.find((a) => typeof a === 'function');
      if (!this.connected || !this._raw || typeof this._raw.send !== 'function') {
        const e = new Error(this._ipc ? 'Channel closed' : 'The child process has no IPC channel');
        e.code = 'ERR_IPC_CHANNEL_CLOSED';
        if (cb) nextTick(cb, e);
        else nextTick(() => this.emit('error', e));
        return false;
      }
      let text;
      try {
        text = JSON.stringify(message === undefined ? null : message);
      } catch (e) {
        if (cb) nextTick(cb, e);
        else throw e;
        return false;
      }
      const ok = this._raw.send(text);
      if (cb) nextTick(cb, ok ? null : Object.assign(new Error('Channel closed'), { code: 'ERR_IPC_CHANNEL_CLOSED' }));
      return ok;
    };
    ChildProcess.prototype.disconnect = function () {
      if (!this.connected) return;
      this.connected = false;
      if (this._raw && this._raw.disconnect) this._raw.disconnect();
      nextTick(() => this.emit('disconnect'));
    };

    /** stdio as Node accepts it → three kinds for the native spawn, and
     *  whether an IPC channel is wanted. */
    function stdioKinds(stdio) {
      const list = typeof stdio === 'string' ? [stdio, stdio, stdio] : Array.isArray(stdio) ? stdio : ['pipe', 'pipe', 'pipe'];
      const kind = (v, i) => {
        if (v === 'ignore' || v === 'inherit') return v;
        if (typeof v === 'number') return v === i ? 'inherit' : 'pipe';
        if (v && typeof v === 'object' && typeof v.fd === 'number' && v.fd === i) return 'inherit';
        return 'pipe';
      };
      return { kinds: [0, 1, 2].map((i) => kind(list[i], i)), ipc: list.slice(3).includes('ipc') || list.slice(0, 3).includes('ipc'), streams: list };
    }

    // Every spawn goes through the native one (proc.rs): pipes, `inherit`,
    // the IPC channel, and `exit` / `close` in Node's order.
    function spawn(file0, args0, options0) {
      let { file, args, options } = normalizeSpawn(file0, args0, options0);
      if (options.shell) {
        const line = [file].concat(args).join(' ');
        file = typeof options.shell === 'string' ? options.shell : '/bin/sh';
        args = ['-c', line];
      }
      const child = new ChildProcess();
      child.spawnfile = file;
      child.spawnargs = [file].concat(args);
      const opts = {};
      if (options.cwd) opts.cwd = String(options.cwd);
      const env = options.env || globalThis.process.env;
      if (env) {
        opts.env = {};
        for (const k of Object.keys(env)) if (env[k] !== undefined && env[k] !== null) opts.env[k] = String(env[k]);
      }
      if (options.detached) opts.detached = true;
      const { kinds, ipc, streams } = stdioKinds(options.stdio);
      opts.stdio = kinds;
      opts.ipc = ipc;
      const failed = (e) => {
        const err = nodeError(e, 'spawn ' + file, undefined);
        if (!err.code) err.code = /not found|No such file/i.test(String(err.message)) ? 'ENOENT' : 'EUNKNOWN';
        if (err.code === 'ENOENT') {
          err.message = 'spawn ' + file + ' ENOENT';
          err.errno = -2;
        }
        err.syscall = 'spawn ' + file;
        err.path = file;
        err.spawnargs = args;
        return err;
      };
      const out = { stdout: null, stderr: null };
      let timer = null;
      // Open ends: output streams still to finish, and the process itself;
      // `close` comes when all of them are done (Node's order).
      let open = 1;
      const closeOne = () => {
        if (--open === 0) nextTick(() => child.emit('close', child.exitCode, child.signalCode));
      };
      const onEvent = guard((kind, a, b) => {
        switch (kind) {
          case 'stdout':
          case 'stderr':
            if (out[kind]) out[kind].push(Buffer.from(a.buffer, a.byteOffset, a.byteLength));
            break;
          case 'stdoutEnd':
          case 'stderrEnd': {
            const s = out[kind === 'stdoutEnd' ? 'stdout' : 'stderr'];
            if (s) s.push(null);
            closeOne();
            break;
          }
          case 'ipc': {
            let msg;
            try {
              msg = JSON.parse(a);
            } catch (e) {
              return;
            }
            // Node's own traffic (handle passing) is not for the program.
            if (msg && typeof msg === 'object' && typeof msg.cmd === 'string' && msg.cmd.startsWith('NODE_')) child.emit('internalMessage', msg);
            else child.emit('message', msg);
            break;
          }
          case 'ipcClose':
            if (child.connected) {
              child.connected = false;
              child.emit('disconnect');
            }
            break;
          case 'exit':
            child.exitCode = a === null || a === undefined ? null : a;
            child.signalCode = b || null;
            if (timer) clearTimeout(timer);
            child.emit('exit', child.exitCode, child.signalCode);
            closeOne();
            break;
        }
      });
      const raw = host.spawn(file, args, opts, onEvent);
      if (raw.error) {
        const e = new Error(raw.error);
        e.code = raw.code;
        nextTick(() => {
          child.emit('error', failed(e));
          child.emit('close', -2, null);
        });
        return child;
      }
      child._raw = raw;
      child.pid = raw.pid;
      if (kinds[1] === 'pipe') {
        open++;
        child.stdout = out.stdout = new Readable({ read() {} });
      }
      if (kinds[2] === 'pipe') {
        open++;
        child.stderr = out.stderr = new Readable({ read() {} });
      }
      // A stream given in `stdio` gets what the pipe carries.
      for (const i of [1, 2]) {
        const s = streams[i];
        if (s && typeof s === 'object' && typeof s.write === 'function' && out[i === 1 ? 'stdout' : 'stderr']) out[i === 1 ? 'stdout' : 'stderr'].pipe(s);
      }
      if (kinds[0] === 'pipe') {
        child.stdin = new Writable({
          write(chunk, enc, cb) {
            const ok = raw.write(typeof chunk === 'string' ? Buffer.from(chunk, enc) : chunk);
            cb(ok ? null : Object.assign(new Error('write EPIPE'), { code: 'EPIPE', syscall: 'write' }));
          },
          final(cb) {
            raw.end();
            cb();
          },
        });
        // A child that exits early closes the pipe; that is not a crash.
        child.stdin.on('error', () => {});
        const s = streams[0];
        if (s && typeof s === 'object' && typeof s.pipe === 'function') s.pipe(child.stdin);
      }
      if (ipc) {
        child._ipc = true;
        child.connected = true;
        child.channel = { ref() {}, unref() {} };
      }
      child.stdio = [child.stdin, child.stdout, child.stderr];
      if (ipc) child.stdio.push(null);
      nextTick(() => child.emit('spawn'));
      if (options.timeout > 0) timer = setTimeout(() => child.kill(options.killSignal || 'SIGTERM'), options.timeout);
      if (options.signal) {
        if (options.signal.aborted) nextTick(() => child.kill(options.killSignal));
        else options.signal.addEventListener('abort', () => child.kill(options.killSignal));
      }
      return child;
    }

    function collect(child, options, cmd, cb) {
      const encoding = options.encoding === undefined ? 'utf8' : options.encoding;
      const maxBuffer = options.maxBuffer === undefined ? 1024 * 1024 * 64 : options.maxBuffer;
      const out = [];
      const err = [];
      let size = 0;
      let failure = null;
      let timedOut = false;
      let done = false;
      const grab = (list) => (d) => {
        size += d.length;
        if (size > maxBuffer && !failure) {
          failure = new RangeError('stdout maxBuffer length exceeded');
          failure.code = 'ERR_CHILD_PROCESS_STDIO_MAXBUFFER';
          child.kill();
        } else list.push(d);
      };
      if (child.stdout) child.stdout.on('data', grab(out));
      if (child.stderr) child.stderr.on('data', grab(err));
      let timer = null;
      if (options.timeout > 0) {
        timer = setTimeout(() => {
          timedOut = true;
          child.kill(options.killSignal || 'SIGTERM');
        }, options.timeout);
      }
      const finish = (code, signal) => {
        if (done) return;
        done = true;
        if (timer) clearTimeout(timer);
        const decode = (list) => {
          const b = Buffer.concat(list);
          return encoding && encoding !== 'buffer' ? b.toString(encoding) : b;
        };
        const stdout = decode(out);
        const stderr = decode(err);
        let e = failure;
        if (!e && (code !== 0 || signal || timedOut)) {
          e = new Error('Command failed: ' + cmd + (stderr && typeof stderr === 'string' ? '\n' + stderr : ''));
          e.code = code;
          e.killed = child.killed || timedOut;
          e.signal = signal || (timedOut ? 'SIGTERM' : null);
          e.cmd = cmd;
        }
        if (e) {
          e.stdout = stdout;
          e.stderr = stderr;
        }
        cb(e || null, stdout, stderr);
      };
      child.on('error', (e) => {
        failure = failure || e;
        if (child.pid === undefined || child.pid === null) finish(e.code || -2, null);
      });
      child.on('close', finish);
    }

    function execFile(file, args, options, cb) {
      if (typeof args === 'function') {
        cb = args;
        args = [];
        options = {};
      } else if (!Array.isArray(args)) {
        cb = options;
        options = args;
        args = [];
      }
      if (typeof options === 'function') {
        cb = options;
        options = {};
      }
      options = options || {};
      const child = spawn(file, args, options);
      collect(child, options, [file].concat(args).join(' '), cb || (() => {}));
      if (options.input !== undefined && child.stdin) child.stdin.end(options.input);
      return child;
    }
    execFile[kCustomPromisify] = (file, args, options) => {
      let child;
      const p = new Promise((resolve, reject) => {
        child = execFile(file, Array.isArray(args) ? args : [], Array.isArray(args) ? options : args, (e, stdout, stderr) => (e ? reject(e) : resolve({ stdout, stderr })));
      });
      p.child = child;
      return p;
    };
    function exec(command, options, cb) {
      if (typeof options === 'function') {
        cb = options;
        options = {};
      }
      options = options || {};
      const shell = typeof options.shell === 'string' ? options.shell : '/bin/sh';
      const child = spawn(shell, ['-c', command], Object.assign({}, options, { shell: false }));
      collect(child, options, command, cb || (() => {}));
      return child;
    }
    exec[kCustomPromisify] = (command, options) => {
      let child;
      const p = new Promise((resolve, reject) => {
        child = exec(command, options, (e, stdout, stderr) => (e ? reject(e) : resolve({ stdout, stderr })));
      });
      p.child = child;
      return p;
    };

    function spawnSync(file0, args0, options0) {
      let { file, args, options } = normalizeSpawn(file0, args0, options0);
      if (options.shell) {
        const line = [file].concat(args).join(' ');
        args = ['-c', line];
        file = typeof options.shell === 'string' ? options.shell : '/bin/sh';
      }
      const o = {};
      if (options.cwd) o.cwd = options.cwd;
      if (options.env) o.env = options.env;
      if (options.input !== undefined && options.input !== null) o.input = options.input;
      if (options.timeout) o.timeout = options.timeout;
      const r = host.spawnSync(file, args, o);
      const encoding = options.encoding;
      const conv = (bytes) => {
        const b = Buffer.from(bytes.buffer, bytes.byteOffset, bytes.byteLength);
        return encoding && encoding !== 'buffer' ? b.toString(encoding) : b;
      };
      const out = { pid: r.pid || 0, status: r.status, signal: r.signal || null, stdout: conv(r.stdout), stderr: conv(r.stderr) };
      out.output = [null, out.stdout, out.stderr];
      if (r.error) {
        out.error = new Error(r.error);
        out.error.code = r.errorCode;
        out.error.syscall = 'spawnSync ' + file;
        out.error.path = file;
        out.error.spawnargs = args;
      }
      return out;
    }
    function checkSync(r, cmd) {
      if (r.error) throw r.error;
      if (r.status !== 0) {
        const stderr = r.stderr ? r.stderr.toString() : '';
        const e = new Error('Command failed: ' + cmd + (stderr ? '\n' + stderr : ''));
        e.status = r.status;
        e.signal = r.signal;
        e.stdout = r.stdout;
        e.stderr = r.stderr;
        e.output = r.output;
        e.pid = r.pid;
        throw e;
      }
      return r.stdout;
    }
    const execSync = (command, options) => {
      options = options || {};
      return checkSync(spawnSync(typeof options.shell === 'string' ? options.shell : '/bin/sh', ['-c', command], Object.assign({}, options, { shell: false })), command);
    };
    const execFileSync = (file, args, options) => {
      if (!Array.isArray(args)) {
        options = args;
        args = [];
      }
      return checkSync(spawnSync(file, args, options || {}), [file].concat(args).join(' '));
    };
    /** Node's `fork`: run a module with the real `node` (a language
     *  server, usually) with an IPC channel (`process.send` in the child). */
    function fork(modulePath, args, options) {
      if (!Array.isArray(args)) {
        options = args;
        args = [];
      }
      options = Object.assign({}, options);
      const node = options.execPath || globalThis.process.execPath;
      let stdio = options.stdio;
      if (!stdio) stdio = options.silent ? ['pipe', 'pipe', 'pipe', 'ipc'] : ['inherit', 'inherit', 'inherit', 'ipc'];
      else if (typeof stdio === 'string') stdio = [stdio, stdio, stdio, 'ipc'];
      else if (!stdio.includes('ipc')) stdio = stdio.concat(['ipc']);
      let execArgv = options.execArgv || globalThis.process.execArgv || [];
      // The editor's memory setting for Node servers (`--max-semi-space-size`,
      // as its own language servers get it), unless the extension sets one.
      if (host.nodeCompact && !execArgv.some((a) => String(a).startsWith('--max-semi-space-size'))) execArgv = ['--max-semi-space-size=8'].concat(execArgv);
      return spawn(node, execArgv.concat([String(modulePath instanceof URL ? builtin('url').fileURLToPath(modulePath) : modulePath)], (args || []).map(String)), Object.assign(options, { stdio, shell: false }));
    }
    return { ChildProcess, spawn, exec, execFile, execSync, execFileSync, spawnSync, fork, _signals: SIGNALS };
  });

  // ----------------------------------------------------------------- net
  define('net', () => {
    const n = nativeModule('net');
    const isIPv4 = (s) => /^(\d{1,3}\.){3}\d{1,3}$/.test(s) && s.split('.').every((p) => Number(p) < 256);
    const isIPv6 = (s) => /^[0-9a-fA-F:.]+$/.test(s) && s.includes(':');

    function Socket(opts) {
      if (!(this instanceof Socket)) return new Socket(opts);
      Duplex.call(this, opts);
      this.connecting = false;
      this.bytesRead = 0;
      this.bytesWritten = 0;
      this._raw = null;
      this._pendingWrites = [];
      if (opts && opts._raw) this._adopt(opts._raw, true);
    }
    inherits(Socket, Duplex);
    Socket.prototype._adopt = function (raw, connected) {
      this._raw = raw;
      raw.on('data', guard((d) => {
        this.bytesRead += d.length;
        this.push(Buffer.isBuffer(d) ? d : Buffer.from(d));
      }));
      raw.on('end', guard(() => this.push(null)));
      raw.on('error', guard((e) => this.destroy(nodeError(e, 'connect'))));
      raw.on('close', guard(() => {
        // What was received is delivered ('end') before the socket is
        // torn down, unless nobody is reading.
        this.push(null);
        const st = this._readableState;
        if (st.endEmitted || !(st.flowing || st.readableListening)) this.destroy();
        else this.once('end', () => this.destroy());
      }));
      const ready = guard(() => {
        this.connecting = false;
        for (const w of this._pendingWrites.splice(0)) w();
        this.emit('connect');
        this.emit('ready');
      });
      if (connected) this.connecting = false;
      else raw.on('connect', ready);
    };
    Socket.prototype.connect = function (...args) {
      let opts = {};
      let cb = null;
      if (typeof args[args.length - 1] === 'function') cb = args.pop();
      if (typeof args[0] === 'object' && args[0] !== null) opts = args[0];
      else if (typeof args[0] === 'string' && isNaN(Number(args[0]))) opts = { path: args[0] };
      else opts = { port: Number(args[0]), host: args[1] };
      if (cb) this.once('connect', cb);
      this.connecting = true;
      try {
        const raw = opts.path ? n.connect({ path: opts.path }) : n.connect({ port: opts.port, host: opts.host || '127.0.0.1' });
        this._adopt(raw, false);
      } catch (e) {
        nextTick(() => this.destroy(nodeError(e, 'connect')));
      }
      return this;
    };
    Socket.prototype._write = function (chunk, enc, cb) {
      const go = () => {
        try {
          this._raw.write(chunk);
          this.bytesWritten += chunk.length;
          cb();
        } catch (e) {
          cb(nodeError(e, 'write'));
        }
      };
      if (this.connecting || !this._raw) this._pendingWrites.push(go);
      else go();
    };
    Socket.prototype._final = function (cb) {
      const go = () => {
        try {
          this._raw.end();
        } catch (e) {
          /* already closed */
        }
        cb();
      };
      if (this.connecting || !this._raw) this._pendingWrites.push(go);
      else go();
    };
    Socket.prototype._destroy = function (err, cb) {
      try {
        if (this._raw) this._raw.destroy();
      } catch (e) {
        /* already closed */
      }
      cb(err);
    };
    for (const k of ['setNoDelay', 'setKeepAlive', 'setTimeout', 'ref', 'unref']) {
      Socket.prototype[k] = function () {
        return this;
      };
    }
    Socket.prototype.address = function () {
      return { address: this.localAddress, port: this.localPort, family: 'IPv4' };
    };
    for (const k of ['remoteAddress', 'remotePort', 'remoteFamily', 'localAddress', 'localPort']) {
      Object.defineProperty(Socket.prototype, k, {
        get() {
          return this._raw ? this._raw[k] : undefined;
        },
        configurable: true,
      });
    }
    Object.defineProperty(Socket.prototype, 'readyState', {
      get() {
        return this.connecting ? 'opening' : this.destroyed ? 'closed' : 'open';
      },
    });

    function Server(opts, listener) {
      if (!(this instanceof Server)) return new Server(opts, listener);
      EventEmitter.call(this);
      if (typeof opts === 'function') {
        listener = opts;
        opts = {};
      }
      this.listening = false;
      this._raw = n.createServer(opts || {}, guard((rawSock) => {
        const s = new Socket({ _raw: rawSock });
        this.emit('connection', s);
      }));
      this._raw.on('error', guard((e) => this.emit('error', nodeError(e, 'listen'))));
      this._raw.on('close', guard(() => {
        this.listening = false;
        this.emit('close');
      }));
      if (listener) this.on('connection', listener);
    }
    inherits(Server, EventEmitter);
    Server.prototype.listen = function (...args) {
      const cb = typeof args[args.length - 1] === 'function' ? args.pop() : null;
      if (cb) this.once('listening', cb);
      const done = guard(() => {
        this.listening = true;
        this.emit('listening');
      });
      try {
        if (typeof args[0] === 'object' && args[0] !== null) this._raw.listen(args[0], done);
        else if (typeof args[0] === 'string' && isNaN(Number(args[0]))) this._raw.listen({ path: args[0] }, done);
        else this._raw.listen(Number(args[0]) || 0, typeof args[1] === 'string' ? args[1] : '127.0.0.1', done);
      } catch (e) {
        nextTick(() => this.emit('error', nodeError(e, 'listen')));
      }
      return this;
    };
    Server.prototype.address = function () {
      return this._raw.address();
    };
    Server.prototype.close = function (cb) {
      if (cb) this.once('close', cb);
      try {
        this._raw.close();
      } catch (e) {
        nextTick(() => this.emit('close'));
      }
      return this;
    };
    Server.prototype.ref = Server.prototype.unref = function () {
      return this;
    };
    const connect = (...args) => new Socket().connect(...args);
    return {
      Socket,
      Stream: Socket,
      Server,
      connect,
      createConnection: connect,
      createServer: (opts, listener) => new Server(opts, listener),
      isIP: (s) => (isIPv4(s) ? 4 : isIPv6(s) ? 6 : 0),
      isIPv4,
      isIPv6,
    };
  });

  // -------------------------------------------------------- http / https
  // A client over `net` for plain http; https needs the native bridge
  // (`__host.http`, when the host provides it).
  define('http', () => makeHttp('http:'));
  define('https', () => makeHttp('https:'));
  const STATUS_CODES = { 200: 'OK', 201: 'Created', 204: 'No Content', 301: 'Moved Permanently', 302: 'Found', 304: 'Not Modified', 400: 'Bad Request', 401: 'Unauthorized', 403: 'Forbidden', 404: 'Not Found', 500: 'Internal Server Error', 502: 'Bad Gateway', 503: 'Service Unavailable' };
  function makeHttp(defaultProtocol) {
    // ---- server: HTTP/1.1 over a `net` server (requests with bodies,
    // keep-alive, chunked responses, and `upgrade` for WebSocket servers).
    function ServerResponse(req, socket, done) {
      Writable.call(this, {
        write: (chunk, encoding, cb) => {
          const data = typeof chunk === 'string' ? Buffer.from(chunk, encoding) : Buffer.from(chunk);
          // The client went away: what is still written goes nowhere (Node
          // does not fail the response for it).
          if (socket.destroyed) return cb();
          this._head(false);
          if (!this._bodyAllowed || !data.length) return cb();
          if (this._chunked) socket.write(Buffer.concat([Buffer.from(data.length.toString(16) + '\r\n'), data, Buffer.from('\r\n')]), cb);
          else socket.write(data, cb);
        },
        final: (cb) => {
          if (socket.destroyed) {
            this.finished = true;
            cb();
            return done(true);
          }
          this._head(true);
          if (this._chunked && this._bodyAllowed) socket.write('0\r\n\r\n');
          this.finished = true;
          cb();
          done(this._close);
        },
      });
      this.req = req;
      this.socket = this.connection = socket;
      this.statusCode = 200;
      this.statusMessage = '';
      this.headersSent = false;
      this.finished = false;
      this.sendDate = true;
      this._headers = new Map();
      this._chunked = false;
      this._close = false;
      this._bodyAllowed = req.method !== 'HEAD';
    }
    inherits(ServerResponse, Writable);
    ServerResponse.prototype.setHeader = function (name, value) {
      if (this.headersSent) {
        const e = new Error('Cannot set headers after they are sent to the client');
        e.code = 'ERR_HTTP_HEADERS_SENT';
        throw e;
      }
      this._headers.set(String(name).toLowerCase(), [String(name), value]);
      return this;
    };
    ServerResponse.prototype.appendHeader = function (name, value) {
      const cur = this.getHeader(name);
      return this.setHeader(name, cur === undefined ? value : [].concat(cur, value));
    };
    ServerResponse.prototype.getHeader = function (name) {
      const h = this._headers.get(String(name).toLowerCase());
      return h ? h[1] : undefined;
    };
    ServerResponse.prototype.getHeaders = function () {
      const out = {};
      for (const [k, v] of this._headers) out[k] = v[1];
      return out;
    };
    ServerResponse.prototype.getHeaderNames = function () {
      return Array.from(this._headers.keys());
    };
    ServerResponse.prototype.hasHeader = function (name) {
      return this._headers.has(String(name).toLowerCase());
    };
    ServerResponse.prototype.removeHeader = function (name) {
      this._headers.delete(String(name).toLowerCase());
    };
    ServerResponse.prototype.writeHead = function (status, message, headers) {
      if (typeof message !== 'string') {
        headers = message;
        message = undefined;
      }
      this.statusCode = status;
      if (message) this.statusMessage = message;
      if (Array.isArray(headers)) {
        if (headers.length && !Array.isArray(headers[0])) for (let i = 0; i + 1 < headers.length; i += 2) this.setHeader(headers[i], headers[i + 1]);
        else for (const [k, v] of headers) this.setHeader(k, v);
      } else if (headers) for (const k of Object.keys(headers)) this.setHeader(k, headers[k]);
      return this;
    };
    ServerResponse.prototype.flushHeaders = function () {
      this._head(false);
    };
    ServerResponse.prototype.writeContinue = function () {
      this.socket.write('HTTP/1.1 100 Continue\r\n\r\n');
    };
    ServerResponse.prototype.setTimeout = function () {
      return this;
    };
    // Send the status line and headers once. `ending`: the whole body is
    // known (nothing was written before `end`), so it needs no chunking.
    ServerResponse.prototype._head = function (ending) {
      if (this.headersSent) return;
      this.headersSent = true;
      const status = this.statusCode;
      if (status === 204 || status === 304 || (status >= 100 && status < 200)) this._bodyAllowed = false;
      if (this.sendDate && !this.hasHeader('date')) this._headers.set('date', ['Date', new Date().toUTCString()]);
      const wantsClose = String(this.getHeader('connection') || this.req.headers.connection || '').toLowerCase() === 'close' || this.req.httpVersion === '1.0';
      if (!this.hasHeader('content-length') && this._bodyAllowed) {
        if (ending && !this.hasHeader('transfer-encoding')) this._headers.set('content-length', ['Content-Length', 0]);
        else if (this.req.httpVersion === '1.0') this._close = true;
        else {
          this._chunked = true;
          if (!this.hasHeader('transfer-encoding')) this._headers.set('transfer-encoding', ['Transfer-Encoding', 'chunked']);
        }
      }
      if (wantsClose) this._close = true;
      if (!this.hasHeader('connection')) this._headers.set('connection', ['Connection', this._close ? 'close' : 'keep-alive']);
      let head = 'HTTP/1.1 ' + status + ' ' + (this.statusMessage || STATUS_CODES[status] || '') + '\r\n';
      for (const [, [name, value]] of this._headers) for (const v of [].concat(value)) head += name + ': ' + v + '\r\n';
      this.socket.write(head + '\r\n');
    };
    // `end(body)` with nothing written before: one write with its length.
    ServerResponse.prototype.end = function (chunk, encoding, cb) {
      if (typeof chunk === 'function') {
        cb = chunk;
        chunk = undefined;
      } else if (typeof encoding === 'function') {
        cb = encoding;
        encoding = undefined;
      }
      if (!this.headersSent && chunk !== undefined && chunk !== null && !this.hasHeader('content-length') && !this.hasHeader('transfer-encoding')) {
        const data = typeof chunk === 'string' ? Buffer.from(chunk, encoding) : Buffer.from(chunk);
        this._headers.set('content-length', ['Content-Length', data.length]);
        chunk = data;
      }
      return Writable.prototype.end.call(this, chunk, encoding, cb);
    };

    function HttpServer(options, listener) {
      if (!(this instanceof HttpServer)) return new HttpServer(options, listener);
      EventEmitter.call(this);
      if (typeof options === 'function') {
        listener = options;
        options = {};
      }
      const net = builtin('net');
      this.timeout = 0;
      this.keepAliveTimeout = 5000;
      this.headersTimeout = 60000;
      this.requestTimeout = 300000;
      this.maxHeadersCount = null;
      this.listening = false;
      this._sockets = new Set();
      this._net = net.createServer((socket) => this._serve(socket));
      this._net.on('listening', () => {
        this.listening = true;
        this.emit('listening');
      });
      this._net.on('close', () => {
        this.listening = false;
        this.emit('close');
      });
      this._net.on('error', (e) => this.emit('error', e));
      if (listener) this.on('request', listener);
    }
    inherits(HttpServer, EventEmitter);
    HttpServer.prototype.listen = function (...args) {
      const cb = typeof args[args.length - 1] === 'function' ? args.pop() : null;
      if (cb) this.once('listening', cb);
      this._net.listen(...args);
      return this;
    };
    HttpServer.prototype.address = function () {
      return this._net.address();
    };
    HttpServer.prototype.close = function (cb) {
      this._net.close(cb);
      this.closeIdleConnections();
      return this;
    };
    HttpServer.prototype.closeAllConnections = function () {
      for (const s of Array.from(this._sockets)) s.destroy();
    };
    HttpServer.prototype.closeIdleConnections = function () {
      for (const s of Array.from(this._sockets)) if (!s._httpBusy) s.destroy();
    };
    HttpServer.prototype.setTimeout = HttpServer.prototype.ref = HttpServer.prototype.unref = function () {
      return this;
    };
    HttpServer.prototype._serve = function (socket) {
      this._sockets.add(socket);
      socket.on('close', () => this._sockets.delete(socket));
      socket.on('error', () => {});
      this.emit('connection', socket);
      let pending = Buffer.alloc(0);
      let body = null; // { req, left } | { req, chunked: true }
      let detached = false;
      const bad = (status) => {
        socket.end('HTTP/1.1 ' + status + ' ' + (STATUS_CODES[status] || 'Error') + '\r\nConnection: close\r\nContent-Length: 0\r\n\r\n');
      };
      const feedBody = () => {
        if (!body) return true;
        if (body.chunked) {
          for (;;) {
            if (body.left > 0) {
              if (!pending.length) return false;
              const take = Math.min(body.left, pending.length);
              body.req.push(pending.subarray(0, take));
              pending = pending.subarray(take);
              body.left -= take;
              if (body.left > 0) return false;
              body.skip = 2;
            }
            if (body.skip) {
              if (pending.length < body.skip) return false;
              pending = pending.subarray(body.skip);
              body.skip = 0;
            }
            const eol = pending.indexOf('\r\n');
            if (eol === -1) return false;
            const size = parseInt(pending.subarray(0, eol).toString('latin1').split(';')[0].trim(), 16);
            if (isNaN(size)) {
              bad(400);
              return false;
            }
            pending = pending.subarray(eol + 2);
            if (size === 0) {
              // Trailers (if any) end with an empty line.
              const end = pending.indexOf('\r\n');
              if (end === 0) pending = pending.subarray(2);
              else {
                const t = pending.indexOf('\r\n\r\n');
                if (t === -1) {
                  body.done = true;
                  pending = Buffer.alloc(0);
                } else pending = pending.subarray(t + 4);
              }
              break;
            }
            body.left = size;
          }
        } else {
          const take = Math.min(body.left, pending.length);
          if (take) {
            body.req.push(pending.subarray(0, take));
            pending = pending.subarray(take);
            body.left -= take;
          }
          if (body.left > 0) return false;
        }
        const req = body.req;
        body = null;
        req.complete = true;
        req.push(null);
        return true;
      };
      const pump = () => {
        while (!detached) {
          if (body) {
            if (!feedBody()) return;
            continue;
          }
          if (socket._httpBusy) return; // one request at a time per connection
          const end = pending.indexOf('\r\n\r\n');
          if (end === -1) {
            if (pending.length > 1 << 20) bad(431);
            return;
          }
          const lines = pending.subarray(0, end).toString('latin1').split('\r\n');
          pending = pending.subarray(end + 4);
          const m = /^([A-Z]+) (\S+) HTTP\/(\d\.\d)$/.exec(lines[0] || '');
          if (!m) return bad(400);
          const req = new IncomingMessage();
          req.method = m[1];
          req.url = m[2];
          req.httpVersion = m[3];
          req.httpVersionMajor = Number(m[3][0]);
          req.httpVersionMinor = Number(m[3][2]);
          req.socket = req.connection = socket;
          req.complete = false;
          for (const line of lines.slice(1)) {
            const i = line.indexOf(':');
            if (i <= 0) continue;
            const name = line.slice(0, i).trim();
            const value = line.slice(i + 1).trim();
            req.rawHeaders.push(name, value);
            const key = name.toLowerCase();
            if (key === 'set-cookie') (req.headers[key] = req.headers[key] || []).push(value);
            else req.headers[key] = req.headers[key] === undefined ? value : req.headers[key] + ', ' + value;
          }
          const upgrade = req.headers.upgrade && /upgrade/i.test(req.headers.connection || '');
          if (upgrade || req.method === 'CONNECT') {
            const event = req.method === 'CONNECT' ? 'connect' : 'upgrade';
            if (this.listenerCount(event) > 0) {
              // The listener (a WebSocket server) owns the socket from here.
              detached = true;
              socket.removeListener('data', onData);
              const head = pending;
              pending = Buffer.alloc(0);
              req.complete = true;
              req.push(null);
              this.emit(event, req, socket, head);
              return;
            }
            if (req.method === 'CONNECT') return bad(405);
          }
          socket._httpBusy = true;
          const length = Number(req.headers['content-length']);
          if (/chunked/i.test(req.headers['transfer-encoding'] || '')) body = { req, chunked: true, left: 0, skip: 0 };
          else if (length > 0) body = { req, left: length };
          else {
            req.complete = true;
            req.push(null);
          }
          const res = new ServerResponse(req, socket, (close) => {
            socket._httpBusy = false;
            res.emit('close');
            if (close) socket.end();
            else nextTick(pump);
          });
          socket.once('close', () => {
            if (!res.finished) {
              req.emit('aborted');
              req.emit('close');
              res.emit('close');
            }
          });
          if (req.headers.expect && /100-continue/i.test(req.headers.expect)) res.writeContinue();
          try {
            this.emit('request', req, res);
          } catch (e) {
            reportUncaught(e);
          }
        }
      };
      const onData = (d) => {
        pending = pending.length ? Buffer.concat([pending, d]) : Buffer.from(d);
        pump();
      };
      socket.on('data', onData);
    };

    function IncomingMessage() {
      Readable.call(this, { read() {} });
      this.headers = {};
      this.rawHeaders = [];
      this.statusCode = 0;
      this.statusMessage = '';
      this.httpVersion = '1.1';
    }
    inherits(IncomingMessage, Readable);
    function ClientRequest(options, cb) {
      Writable.call(this);
      // Finishing the request body is not the end of the request.
      this._autoDestroy = false;
      this._options = options;
      this._body = [];
      this._headers = {};
      for (const k of Object.keys(options.headers || {})) this._headers[k.toLowerCase()] = [k, options.headers[k]];
      this.method = (options.method || 'GET').toUpperCase();
      this.path = options.path || '/';
      this.host = options.hostname || options.host || 'localhost';
      if (options.timeout) this._timeout = options.timeout;
      if (options.signal) {
        if (options.signal.aborted) nextTick(() => this.destroy(Object.assign(new Error('The operation was aborted'), { name: 'AbortError', code: 'ABORT_ERR' })));
        else options.signal.addEventListener('abort', () => this.destroy(Object.assign(new Error('The operation was aborted'), { name: 'AbortError', code: 'ABORT_ERR' })));
      }
      if (cb) this.once('response', cb);
    }
    inherits(ClientRequest, Writable);
    ClientRequest.prototype.setHeader = function (k, v) {
      this._headers[k.toLowerCase()] = [k, v];
      return this;
    };
    ClientRequest.prototype.getHeader = function (k) {
      const h = this._headers[k.toLowerCase()];
      return h ? h[1] : undefined;
    };
    ClientRequest.prototype.removeHeader = function (k) {
      delete this._headers[k.toLowerCase()];
    };
    ClientRequest.prototype.setTimeout = function (ms, cb) {
      if (cb) this.once('timeout', cb);
      this._timeout = ms;
      return this;
    };
    ClientRequest.prototype.destroy = function (err) {
      if (this._aborted) return this;
      this._aborted = true;
      if (this._native) this._native.abort();
      if (this.socket && typeof this.socket.destroy === 'function' && !this._native) this.socket.destroy();
      Writable.prototype.destroy.call(this, err);
      return this;
    };
    ClientRequest.prototype.abort = function () {
      this.destroy();
      nextTick(() => this.emit('abort'));
    };
    ClientRequest.prototype.setNoDelay = ClientRequest.prototype.setSocketKeepAlive = function () {};
    ClientRequest.prototype._write = function (chunk, enc, cb) {
      this._body.push(chunk);
      cb();
    };
    ClientRequest.prototype._final = function (cb) {
      cb();
      const o = this._options;
      const protocol = o.protocol || defaultProtocol;
      const body = Buffer.concat(this._body);
      const res = new IncomingMessage();
      const fail = (e) => {
        if (this.destroyed && this._aborted) return;
        this.emit('error', e);
      };
      // http and https go through the host's client (http.rs): streamed
      // bodies, TLS with the system's roots, no redirects followed (as in
      // Node). A Unix socket (`socketPath`) keeps the plain path below.
      if (!o.socketPath && typeof host.httpRequest === 'function') {
        const headers = [];
        for (const k of Object.keys(this._headers)) for (const v of [].concat(this._headers[k][1])) headers.push([this._headers[k][0], String(v)]);
        if (o.auth && !('authorization' in this._headers)) headers.push(['Authorization', 'Basic ' + Buffer.from(String(o.auth)).toString('base64')]);
        const port = o.port && !((protocol === 'http:' && Number(o.port) === 80) || (protocol === 'https:' && Number(o.port) === 443)) ? ':' + o.port : '';
        const hostName = String(this.host).includes(':') && !String(this.host).startsWith('[') ? '[' + this.host + ']' : this.host;
        const url = protocol + '//' + hostName + port + this.path;
        let idle = null;
        const touch = () => {
          if (!this._timeout) return;
          if (idle) clearTimeout(idle);
          idle = setTimeout(() => this.emit('timeout'), this._timeout);
        };
        touch();
        res.socket = res.connection = this.socket = { setTimeout() {}, setNoDelay() {}, setKeepAlive() {}, destroy: () => this.destroy(), on() {}, once() {}, removeListener() {}, remoteAddress: undefined, encrypted: protocol === 'https:' };
        this._native = host.httpRequest({ method: this.method, url, headers, body: body.length ? body : null, follow: false }, guard((kind, a, b, c) => {
          if (this._aborted) return;
          touch();
          if (kind === 'response') {
            res.statusCode = a;
            res.statusMessage = b || STATUS_CODES[a] || '';
            res.httpVersion = '1.1';
            res.httpVersionMajor = 1;
            res.httpVersionMinor = 1;
            for (const [k, v] of c) {
              res.rawHeaders.push(k, v);
              const key = k.toLowerCase();
              if (key === 'set-cookie') (res.headers[key] = res.headers[key] || []).push(v);
              else res.headers[key] = key in res.headers ? res.headers[key] + ', ' + v : v;
            }
            this.res = res;
            this.emit('response', res);
          } else if (kind === 'data') res.push(Buffer.from(a.buffer, a.byteOffset, a.byteLength));
          else if (kind === 'end') {
            if (idle) clearTimeout(idle);
            res.complete = true;
            res.push(null);
            this.emit('close');
          } else if (kind === 'error') {
            if (idle) clearTimeout(idle);
            const e = Object.assign(new Error(a), { code: b });
            if (this.res) res.destroy(e);
            else fail(e);
            this.emit('close');
          }
        }));
        return;
      }
      // Plain HTTP/1.1 over a socket.
      const net = builtin('net');
      const sock = net.connect(Number(o.port) || 80, this.host);
      if (!('host' in this._headers)) this._headers.host = ['Host', this.host + (o.port && Number(o.port) !== 80 ? ':' + o.port : '')];
      if (body.length && !('content-length' in this._headers)) this._headers['content-length'] = ['Content-Length', body.length];
      this._headers.connection = ['Connection', 'close'];
      let head = this.method + ' ' + this.path + ' HTTP/1.1\r\n';
      for (const k of Object.keys(this._headers)) head += this._headers[k][0] + ': ' + this._headers[k][1] + '\r\n';
      sock.on('error', fail);
      sock.on('connect', () => {
        sock.write(head + '\r\n');
        if (body.length) sock.write(body);
      });
      let buf = Buffer.alloc(0);
      let headersDone = false;
      let chunked = false;
      let remaining = Infinity;
      const feed = (data) => {
        if (!chunked) {
          res.push(data);
          remaining -= data.length;
          return;
        }
        buf = Buffer.concat([buf, data]);
        for (;;) {
          const nl = buf.indexOf('\r\n');
          if (nl === -1) return;
          const size = parseInt(buf.slice(0, nl).toString(), 16);
          if (isNaN(size)) return;
          if (size === 0) {
            remaining = 0;
            return;
          }
          if (buf.length < nl + 2 + size + 2) return;
          res.push(buf.slice(nl + 2, nl + 2 + size));
          buf = buf.slice(nl + 2 + size + 2);
        }
      };
      sock.on('data', (d) => {
        if (headersDone) return feed(d);
        buf = Buffer.concat([buf, d]);
        const end = buf.indexOf('\r\n\r\n');
        if (end === -1) return;
        const lines = buf.slice(0, end).toString('latin1').split('\r\n');
        const rest = buf.slice(end + 4);
        buf = Buffer.alloc(0);
        const m = /^HTTP\/(\d\.\d) (\d+) ?(.*)$/.exec(lines[0]) || [];
        res.httpVersion = m[1] || '1.1';
        res.statusCode = Number(m[2]) || 0;
        res.statusMessage = m[3] || '';
        for (const line of lines.slice(1)) {
          const i = line.indexOf(':');
          if (i === -1) continue;
          const k = line.slice(0, i).trim();
          const v = line.slice(i + 1).trim();
          res.rawHeaders.push(k, v);
          const key = k.toLowerCase();
          res.headers[key] = key in res.headers ? res.headers[key] + ', ' + v : v;
        }
        chunked = /chunked/i.test(res.headers['transfer-encoding'] || '');
        if (res.headers['content-length'] !== undefined) remaining = Number(res.headers['content-length']);
        headersDone = true;
        this.emit('response', res);
        if (rest.length) feed(rest);
      });
      sock.on('close', () => res.push(null));
      this.socket = sock;
    };
    function parseArgs(args) {
      let options = {};
      let cb = null;
      for (const a of args) {
        if (typeof a === 'function') cb = a;
        else if (typeof a === 'string' || a instanceof URL) {
          const u = new URL(String(a));
          Object.assign(options, { protocol: u.protocol, hostname: u.hostname, port: u.port, path: u.pathname + u.search });
          if (u.username) options.auth = decodeURIComponent(u.username) + ':' + decodeURIComponent(u.password);
        } else if (a && typeof a === 'object') options = Object.assign(options, a);
      }
      return { options, cb };
    }
    const request = (...args) => {
      const { options, cb } = parseArgs(args);
      return new ClientRequest(options, cb);
    };
    function Agent(opts) {
      this.options = opts || {};
    }
    Agent.prototype.destroy = function () {};
    return {
      request,
      get: (...args) => {
        const r = request(...args);
        r.end();
        return r;
      },
      Agent,
      globalAgent: new Agent(),
      IncomingMessage,
      ClientRequest,
      STATUS_CODES,
      METHODS: ['DELETE', 'GET', 'HEAD', 'OPTIONS', 'PATCH', 'POST', 'PUT'],
      Server: HttpServer,
      ServerResponse,
      createServer: (options, listener) => new HttpServer(options, listener),
    };
  }

  // --------------------------------------------------------- small ones
  define('assert', () => {
    class AssertionError extends Error {
      constructor(o) {
        super(o.message || format('%o %s %o', o.actual, o.operator, o.expected));
        this.name = 'AssertionError';
        this.code = 'ERR_ASSERTION';
        this.actual = o.actual;
        this.expected = o.expected;
        this.operator = o.operator;
      }
    }
    const fail = (actual, expected, message, operator) => {
      if (message instanceof Error) throw message;
      throw new AssertionError({ actual, expected, message, operator });
    };
    const assert = (v, m) => {
      if (!v) fail(v, true, m, '==');
    };
    Object.assign(assert, {
      AssertionError,
      ok: assert,
      fail: (m) => fail(undefined, undefined, m || 'Failed', 'fail'),
      equal: (a, b, m) => (a == b ? undefined : fail(a, b, m, '==')), // eslint-disable-line eqeqeq
      notEqual: (a, b, m) => (a != b ? undefined : fail(a, b, m, '!=')), // eslint-disable-line eqeqeq
      strictEqual: (a, b, m) => (Object.is(a, b) ? undefined : fail(a, b, m, 'strictEqual')),
      notStrictEqual: (a, b, m) => (!Object.is(a, b) ? undefined : fail(a, b, m, 'notStrictEqual')),
      deepEqual: (a, b, m) => (isDeepEqual(a, b, false) ? undefined : fail(a, b, m, 'deepEqual')),
      deepStrictEqual: (a, b, m) => (isDeepEqual(a, b, true) ? undefined : fail(a, b, m, 'deepStrictEqual')),
      notDeepEqual: (a, b, m) => (!isDeepEqual(a, b, false) ? undefined : fail(a, b, m, 'notDeepEqual')),
      notDeepStrictEqual: (a, b, m) => (!isDeepEqual(a, b, true) ? undefined : fail(a, b, m, 'notDeepStrictEqual')),
      throws: (fn, _expected, m) => {
        try {
          fn();
        } catch (e) {
          return;
        }
        fail(undefined, undefined, m || 'Missing expected exception.', 'throws');
      },
      doesNotThrow: (fn) => fn(),
      rejects: async (p, _expected, m) => {
        try {
          await (typeof p === 'function' ? p() : p);
        } catch (e) {
          return;
        }
        fail(undefined, undefined, m || 'Missing expected rejection.', 'rejects');
      },
      ifError: (v) => {
        if (v !== null && v !== undefined) throw v;
      },
      match: (s, re, m) => (re.test(s) ? undefined : fail(s, re, m, 'match')),
    });
    assert.strict = assert;
    return assert;
  });
  define('assert/strict', () => builtin('assert'));
  define('timers', () => {
    const n = nativeModule('timers');
    return Object.assign({}, n, { setTimeout: globalThis.setTimeout, setInterval: globalThis.setInterval, setImmediate: globalThis.setImmediate, clearTimeout: globalThis.clearTimeout, clearInterval: globalThis.clearInterval, clearImmediate: globalThis.clearImmediate, promises: builtin('timers/promises') });
  });
  define('timers/promises', () => ({
    setTimeout: (ms, value) => new Promise((resolve) => setTimeout(() => resolve(value), ms)),
    setImmediate: (value) => new Promise((resolve) => setImmediate(() => resolve(value))),
    setInterval: async function* (ms, value) {
      for (;;) {
        await new Promise((resolve) => setTimeout(resolve, ms));
        yield value;
      }
    },
  }));
  define('tty', () => ({ isatty: () => false, ReadStream: Readable, WriteStream: Writable }));
  define('zlib', () => {
    const n = nativeModule('zlib');
    const stream = (syncFn) =>
      function () {
        const chunks = [];
        return new Transform({
          transform(chunk, enc, cb) {
            chunks.push(chunk);
            cb();
          },
          flush(cb) {
            try {
              cb(null, syncFn(Buffer.concat(chunks)));
            } catch (e) {
              cb(e);
            }
          },
        });
      };
    return Object.assign({}, n, {
      unzipSync: n.gunzipSync,
      unzip: n.gunzip,
      createGzip: stream(n.gzipSync),
      createGunzip: stream(n.gunzipSync),
      createUnzip: stream(n.gunzipSync),
      createDeflate: stream(n.deflateSync),
      createInflate: stream(n.inflateSync),
      createDeflateRaw: stream(n.deflateRawSync),
      createInflateRaw: stream(n.inflateRawSync),
      createBrotliCompress: stream(n.brotliCompressSync),
      createBrotliDecompress: stream(n.brotliDecompressSync),
      constants: { Z_NO_FLUSH: 0, Z_SYNC_FLUSH: 2, Z_FINISH: 4, Z_BEST_SPEED: 1, Z_BEST_COMPRESSION: 9, Z_DEFAULT_COMPRESSION: -1 },
    });
  });
  define('perf_hooks', () => Object.assign({ performance: globalThis.performance, PerformanceObserver: class { observe() {} disconnect() {} } }, nativeModule('perf_hooks')));
  define('async_hooks', () => {
    class AsyncLocalStorage {
      run(store, fn, ...args) {
        const prev = this._store;
        this._store = store;
        try {
          return fn(...args);
        } finally {
          this._store = prev;
        }
      }
      getStore() {
        return this._store;
      }
      enterWith(store) {
        this._store = store;
      }
      exit(fn, ...args) {
        return this.run(undefined, fn, ...args);
      }
      disable() {
        this._store = undefined;
      }
    }
    class AsyncResource {
      constructor(type) {
        this.type = type;
      }
      runInAsyncScope(fn, thisArg, ...args) {
        return fn.apply(thisArg, args);
      }
      emitDestroy() {
        return this;
      }
      asyncId() {
        return 1;
      }
      triggerAsyncId() {
        return 0;
      }
      bind(fn) {
        return fn;
      }
      static bind(fn) {
        return fn;
      }
    }
    return Object.assign({}, nativeModule('async_hooks'), { AsyncLocalStorage, AsyncResource });
  });
  define('readline', () => {
    function Interface(opts) {
      EventEmitter.call(this);
      this.input = opts.input;
      this.output = opts.output;
      this.closed = false;
      const { StringDecoder } = builtin('string_decoder');
      const decoder = new StringDecoder('utf8');
      let pending = '';
      if (this.input) {
        this.input.on('data', (d) => {
          pending += typeof d === 'string' ? d : decoder.write(d);
          let i;
          while ((i = pending.indexOf('\n')) !== -1) {
            const line = pending.slice(0, i).replace(/\r$/, '');
            pending = pending.slice(i + 1);
            this.emit('line', line);
          }
        });
        this.input.on('end', () => {
          if (pending) this.emit('line', pending);
          pending = '';
          this.close();
        });
      }
    }
    inherits(Interface, EventEmitter);
    Interface.prototype.close = function () {
      if (this.closed) return;
      this.closed = true;
      this.emit('close');
    };
    Interface.prototype.write = function (s) {
      if (this.output) this.output.write(s);
    };
    Interface.prototype.question = function (q, cb) {
      this.write(q);
      this.once('line', cb);
    };
    Interface.prototype.setPrompt = Interface.prototype.prompt = Interface.prototype.pause = Interface.prototype.resume = function () {
      return this;
    };
    // `for await (const line of rl)`: each line as a string, ending when
    // the input does (or the interface is closed).
    Interface.prototype[Symbol.asyncIterator] = function () {
      const queue = [];
      const waiting = [];
      let done = this.closed;
      const onLine = (line) => {
        const w = waiting.shift();
        if (w) w({ value: line, done: false });
        else queue.push(line);
      };
      const onClose = () => {
        done = true;
        for (const w of waiting.splice(0)) w({ value: undefined, done: true });
      };
      this.on('line', onLine);
      this.once('close', onClose);
      const stop = () => {
        this.off('line', onLine);
        this.off('close', onClose);
      };
      return {
        next: () => {
          if (queue.length) return Promise.resolve({ value: queue.shift(), done: false });
          if (done) {
            stop();
            return Promise.resolve({ value: undefined, done: true });
          }
          return new Promise((resolve) => waiting.push(resolve));
        },
        return: () => {
          stop();
          done = true;
          this.close();
          return Promise.resolve({ value: undefined, done: true });
        },
        [Symbol.asyncIterator]() {
          return this;
        },
      };
    };
    return {
      Interface,
      createInterface: (input, output) => new Interface(input && input.input !== undefined ? input : { input, output }),
      clearLine: () => true,
      cursorTo: () => true,
      moveCursor: () => true,
      emitKeypressEvents: () => {},
      promises: builtin('readline/promises'),
    };
  });
  // The same interface with `question` returning a promise.
  define('readline/promises', () => {
    const rl = () => builtin('readline');
    function Interface(opts) {
      rl().Interface.call(this, opts);
    }
    const make = () => {
      Object.setPrototypeOf(Interface.prototype, rl().Interface.prototype);
      Interface.prototype.question = function (q, opts) {
        return new Promise((resolve, reject) => {
          const signal = opts && opts.signal;
          if (signal && signal.aborted) return reject(Object.assign(new Error('The operation was aborted'), { name: 'AbortError', code: 'ABORT_ERR' }));
          rl().Interface.prototype.question.call(this, q, resolve);
        });
      };
    };
    let ready = false;
    const create = (input, output) => {
      if (!ready) {
        make();
        ready = true;
      }
      return new Interface(input && input.input !== undefined ? input : { input, output });
    };
    class Readline {
      constructor(stream) {
        this.stream = stream;
      }
      clearLine() {
        return this;
      }
      clearScreenDown() {
        return this;
      }
      cursorTo() {
        return this;
      }
      moveCursor() {
        return this;
      }
      commit() {
        return Promise.resolve();
      }
      rollback() {
        return this;
      }
    }
    return { Interface, Readline, createInterface: create };
  });
  define('vm', () => {
    const run = (code, filename) => host.compile(String(code), typeof filename === 'string' ? filename : (filename && filename.filename) || 'evalmachine.<anonymous>');
    class Script {
      constructor(code, opts) {
        this._code = code;
        this._file = opts;
      }
      runInThisContext() {
        return run(this._code, this._file);
      }
      runInNewContext(ctx) {
        return runWith(this._code, ctx);
      }
      runInContext(ctx) {
        return runWith(this._code, ctx);
      }
    }
    const runWith = (code, sandbox) => {
      const names = Object.keys(sandbox || {});
      return Function(...names, 'return eval(' + JSON.stringify(String(code)) + ')')(...names.map((k) => sandbox[k]));
    };
    return { Script, runInThisContext: run, runInNewContext: runWith, runInContext: runWith, createContext: (o) => o || {}, isContext: () => true };
  });
  define('worker_threads', () => ({
    isMainThread: true,
    parentPort: null,
    workerData: null,
    threadId: 0,
    Worker: class {
      constructor() {
        throw new Error('worker_threads.Worker is not available in this extension host');
      }
    },
    MessageChannel: globalThis.MessageChannel,
  }));
  define('constants', () => Object.assign({}, builtin('fs').constants, builtin('os').constants.signals));
  define('dns', () => {
    const lookup = (hostname, opts, cb) => {
      if (typeof opts === 'function') cb = opts;
      nextTick(cb, null, hostname === 'localhost' ? '127.0.0.1' : hostname, 4);
    };
    return { lookup, promises: { lookup: async (h) => ({ address: h === 'localhost' ? '127.0.0.1' : h, family: 4 }) } };
  });
  define('tls', () => ({
    connect: () => {
      throw new Error('tls.connect is not available in this extension host');
    },
    createSecureContext: () => ({}),
    rootCertificates: [],
  }));
  define('diagnostics_channel', () => {
    const ch = { hasSubscribers: false, publish() {}, subscribe() {}, unsubscribe() {}, bindStore() {}, runStores: (d, fn, t, ...a) => fn.apply(t, a) };
    return { channel: () => ch, hasSubscribers: () => false, subscribe() {}, unsubscribe() {}, tracingChannel: () => ({ start: ch, end: ch, asyncStart: ch, asyncEnd: ch, error: ch, traceSync: (fn, c, t, ...a) => fn.apply(t, a), tracePromise: (fn, c, t, ...a) => fn.apply(t, a) }) };
  });
  define('v8', () => ({
    getHeapStatistics: () => {
      const m = host.memory();
      return { total_heap_size: m.allocated, used_heap_size: m.used, heap_size_limit: m.limit, total_available_size: Math.max(0, m.limit - m.allocated) };
    },
    serialize: (v) => Buffer.from(JSON.stringify(v)),
    deserialize: (b) => JSON.parse(b.toString()),
    setFlagsFromString() {},
  }));
  define('inspector', () => ({ url: () => undefined, open() {}, close() {}, Session: class {} }));
  define('punycode', () => ({ toASCII: (s) => s, toUnicode: (s) => s, encode: (s) => s, decode: (s) => s }));
  define('console', () => globalThis.console);
  define('process', () => globalThis.process);
  define('sys', () => builtin('util'));

  // ------------------------------------------------------------- globals
  globalThis.global = globalThis;
  // LLRT's URL refuses a URL object as the base (`new URL('/', pathToFileURL('/'))`);
  // Node takes anything it can turn into a string.
  {
    const NativeURL = globalThis.URL;
    try {
      new NativeURL('/', new NativeURL('file:///'));
    } catch (e) {
      const URL = class URL extends NativeURL {
        constructor(input, base) {
          const i = input instanceof NativeURL ? input.href : input;
          if (base === undefined) super(i);
          else super(i, base instanceof NativeURL ? base.href : String(base));
        }
        // URLs made by LLRT itself (`pathToFileURL`) are URLs too.
        static [Symbol.hasInstance](v) {
          return v instanceof NativeURL;
        }
      };
      globalThis.URL = URL;
    }
  }
  builtin('buffer'); // completes Buffer.prototype (see above)

  // fetch / Headers / Request / Response over the host's HTTP client
  // (http.rs): redirects followed, the body readable as it arrives.
  if (typeof globalThis.fetch !== 'function' && typeof host.httpRequest === 'function') {
    const toBytes = (b) => {
      if (b === undefined || b === null) return null;
      if (typeof b === 'string') return Buffer.from(b);
      if (b instanceof ArrayBuffer) return Buffer.from(new Uint8Array(b));
      if (ArrayBuffer.isView(b)) return Buffer.from(b.buffer, b.byteOffset, b.byteLength);
      if (typeof URLSearchParams === 'function' && b instanceof URLSearchParams) return Buffer.from(b.toString());
      if (b && typeof b._bytes === 'function') return b._bytes();
      return Buffer.from(String(b));
    };
    class Headers {
      constructor(init) {
        this._m = new Map();
        if (!init) return;
        if (init instanceof Headers) init.forEach((v, k) => this.append(k, v));
        else if (Array.isArray(init) || typeof init[Symbol.iterator] === 'function') for (const [k, v] of init) this.append(k, v);
        else for (const k of Object.keys(init)) if (init[k] !== undefined) this.append(k, init[k]);
      }
      append(k, v) {
        k = String(k).toLowerCase();
        const cur = this._m.get(k);
        this._m.set(k, cur === undefined ? String(v) : cur + ', ' + v);
      }
      set(k, v) {
        this._m.set(String(k).toLowerCase(), String(v));
      }
      get(k) {
        const v = this._m.get(String(k).toLowerCase());
        return v === undefined ? null : v;
      }
      has(k) {
        return this._m.has(String(k).toLowerCase());
      }
      delete(k) {
        this._m.delete(String(k).toLowerCase());
      }
      getSetCookie() {
        const v = this._m.get('set-cookie');
        return v === undefined ? [] : v.split(/,\s*(?=[^;,]+=)/);
      }
      forEach(cb, thisArg) {
        for (const [k, v] of this) cb.call(thisArg, v, k, this);
      }
      *entries() {
        yield* Array.from(this._m.entries()).sort((a, b) => (a[0] < b[0] ? -1 : a[0] > b[0] ? 1 : 0));
      }
      *keys() {
        for (const [k] of this.entries()) yield k;
      }
      *values() {
        for (const [, v] of this.entries()) yield v;
      }
      [Symbol.iterator]() {
        return this.entries();
      }
    }
    /** A body that arrives in chunks: read whole, or as a stream. */
    class Body {
      constructor(source) {
        this._chunks = [];
        this._done = false;
        this._error = null;
        this._wait = [];
        this._used = false;
        this._stream = null;
        if (source !== undefined && source !== null) {
          const b = toBytes(source);
          if (b && b.length) this._chunks.push(b);
          this._done = true;
        }
      }
      _push(chunk) {
        this._chunks.push(chunk);
        this._kick();
      }
      _end(err) {
        this._done = true;
        this._error = err || null;
        this._kick();
      }
      _kick() {
        for (const w of this._wait.splice(0)) w();
      }
      _next() {
        return new Promise((resolve, reject) => {
          const step = () => {
            if (this._chunks.length) return resolve(this._chunks.shift());
            if (this._error) return reject(this._error);
            if (this._done) return resolve(null);
            this._wait.push(step);
          };
          step();
        });
      }
      get bodyUsed() {
        return this._used;
      }
      get body() {
        if (this._stream) return this._stream;
        if (typeof ReadableStream !== 'function') return null;
        this._used = true;
        this._stream = new ReadableStream({
          pull: (ctrl) =>
            this._next().then(
              (c) => (c === null ? ctrl.close() : ctrl.enqueue(new Uint8Array(c.buffer, c.byteOffset, c.byteLength))),
              (e) => ctrl.error(e)
            ),
        });
        return this._stream;
      }
      async arrayBuffer() {
        const b = await this._all();
        return b.buffer.slice(b.byteOffset, b.byteOffset + b.byteLength);
      }
      async bytes() {
        return new Uint8Array(await this.arrayBuffer());
      }
      async text() {
        return (await this._all()).toString('utf8');
      }
      async json() {
        return JSON.parse(await this.text());
      }
      async blob() {
        const b = await this._all();
        return typeof Blob === 'function' ? new Blob([b], { type: (this.headers && this.headers.get('content-type')) || '' }) : b;
      }
      async _all() {
        if (this._used && !this._stream) throw new TypeError('Body is unusable: Body has already been read');
        this._used = true;
        const parts = [];
        for (;;) {
          const c = await this._next();
          if (c === null) break;
          parts.push(c);
        }
        return Buffer.concat(parts);
      }
      _bytes() {
        return Buffer.concat(this._chunks);
      }
    }
    class Request extends Body {
      constructor(input, init) {
        init = init || {};
        const from = input instanceof Request ? input : null;
        super(init.body !== undefined ? init.body : from ? from._bytes() : undefined);
        this.url = from ? from.url : String(input instanceof URL ? input.href : input);
        this.method = String(init.method || (from && from.method) || 'GET').toUpperCase();
        this.headers = new Headers(init.headers || (from && from.headers));
        this.signal = init.signal || (from && from.signal) || null;
        this.redirect = init.redirect || (from && from.redirect) || 'follow';
      }
      clone() {
        return new Request(this);
      }
    }
    class Response extends Body {
      constructor(body, init) {
        super(body);
        init = init || {};
        this.status = init.status === undefined ? 200 : init.status;
        this.statusText = init.statusText || '';
        this.headers = init.headers instanceof Headers ? init.headers : new Headers(init.headers);
        this.url = init.url || '';
        this.redirected = !!init.redirected;
        this.type = 'basic';
      }
      get ok() {
        return this.status >= 200 && this.status < 300;
      }
      clone() {
        const r = new Response(null, { status: this.status, statusText: this.statusText, headers: new Headers(this.headers), url: this.url, redirected: this.redirected });
        r._chunks = this._chunks.slice();
        r._done = this._done;
        return r;
      }
      static json(data, init) {
        const h = new Headers((init && init.headers) || {});
        if (!h.has('content-type')) h.set('content-type', 'application/json');
        return new Response(JSON.stringify(data), Object.assign({}, init, { headers: h }));
      }
      static error() {
        const r = new Response(null, { status: 0 });
        r.type = 'error';
        return r;
      }
      static redirect(url, status) {
        return new Response(null, { status: status || 302, headers: { location: String(url) } });
      }
    }
    const abortError = () => (typeof DOMException === 'function' ? new DOMException('This operation was aborted', 'AbortError') : Object.assign(new Error('This operation was aborted'), { name: 'AbortError' }));
    globalThis.fetch = function fetch(input, init) {
      return new Promise((resolve, reject) => {
        let req;
        try {
          req = new Request(input, init);
        } catch (e) {
          return reject(e);
        }
        if (!/^https?:/i.test(req.url)) return reject(new TypeError('fetch failed: unsupported URL ' + req.url));
        if (req.signal && req.signal.aborted) return reject(abortError());
        let res = null;
        const headers = [];
        for (const [k, v] of req.headers) headers.push([k, v]);
        const body = req._chunks.length ? req._bytes() : null;
        const handle = host.httpRequest({ method: req.method, url: req.url, headers, body, follow: req.redirect !== 'manual' }, guard((kind, a, b, c, d) => {
          if (kind === 'response') {
            res = new Response(null, { status: a, statusText: b || '', headers: new Headers(c), url: d || req.url, redirected: !!d && d !== req.url });
            res._done = false;
            resolve(res);
          } else if (kind === 'data') res && res._push(Buffer.from(a.buffer, a.byteOffset, a.byteLength));
          else if (kind === 'end') res && res._end();
          else if (kind === 'error') {
            const e = new TypeError('fetch failed');
            e.cause = Object.assign(new Error(a), { code: b });
            if (res) res._end(e);
            else reject(e);
          }
        }));
        if (req.signal)
          req.signal.addEventListener('abort', () => {
            handle.abort();
            const e = abortError();
            if (res) res._end(e);
            else reject(e);
          });
      });
    };
    globalThis.Headers = Headers;
    globalThis.Request = Request;
    globalThis.Response = Response;
  }

  // Timers as Node has them: the handle is an object (`unref()`, `ref()`,
  // `hasRef()`, `refresh()`, `close()`; code calls these without checking),
  // the delay is optional, and clearing nothing is not an error.
  {
    const nativeSet = { setTimeout: globalThis.setTimeout, setInterval: globalThis.setInterval };
    const nativeClear = { setTimeout: globalThis.clearTimeout, setInterval: globalThis.clearInterval };
    const nativeImmediate = globalThis.setImmediate;
    class Timeout {
      constructor(kind, call, delay) {
        this._kind = kind;
        this._call = call;
        this._delay = delay;
        this._id = nativeSet[kind](call, delay);
        this._cleared = false;
      }
      ref() {
        return this;
      }
      unref() {
        return this;
      }
      hasRef() {
        return true;
      }
      refresh() {
        if (!this._cleared) {
          nativeClear[this._kind](this._id);
          this._id = nativeSet[this._kind](this._call, this._delay);
        }
        return this;
      }
      close() {
        clear(this);
        return this;
      }
      [Symbol.toPrimitive]() {
        return this._id;
      }
    }
    class Immediate {
      constructor() {
        this._cleared = false;
      }
      ref() {
        return this;
      }
      unref() {
        return this;
      }
      hasRef() {
        return true;
      }
    }
    const clear = (handle) => {
      if (handle === undefined || handle === null) return;
      if (handle instanceof Timeout) {
        if (!handle._cleared) {
          handle._cleared = true;
          nativeClear[handle._kind](handle._id);
        }
      } else if (handle instanceof Immediate) handle._cleared = true;
      else if (typeof handle === 'number') nativeClear.setTimeout(handle);
    };
    const delayOf = (ms) => {
      const n = Number(ms);
      return n >= 1 ? Math.min(n, 2147483647) : 0;
    };
    globalThis.setTimeout = function (fn, ms, ...args) {
      if (typeof fn !== 'function') throw new TypeError('The "callback" argument must be of type function. Received ' + typeof fn);
      const t = new Timeout('setTimeout', guard(() => {
        t._cleared = true;
        fn(...args);
      }), delayOf(ms));
      return t;
    };
    globalThis.setInterval = function (fn, ms, ...args) {
      if (typeof fn !== 'function') throw new TypeError('The "callback" argument must be of type function. Received ' + typeof fn);
      return new Timeout('setInterval', guard(() => fn(...args)), Math.max(1, delayOf(ms)));
    };
    globalThis.setImmediate = function (fn, ...args) {
      if (typeof fn !== 'function') throw new TypeError('The "callback" argument must be of type function. Received ' + typeof fn);
      const im = new Immediate();
      const call = guard(() => {
        if (!im._cleared) fn(...args);
      });
      if (typeof nativeImmediate === 'function') nativeImmediate(call);
      else nativeSet.setTimeout(call, 0);
      return im;
    };
    globalThis.clearTimeout = clear;
    globalThis.clearInterval = clear;
    globalThis.clearImmediate = clear;
  }
  // TextDecoder as the web has it: `decode()` with nothing flushes, and
  // `{ stream: true }` keeps a character cut by the end of a chunk for the
  // next call (the engine's own takes exactly one whole buffer).
  if (typeof globalThis.TextDecoder === 'function') {
    const Native = globalThis.TextDecoder;
    const held = new WeakMap();
    class TextDecoder {
      constructor(label, options) {
        this._native = new Native(label === undefined ? 'utf-8' : label, options || {});
      }
      get encoding() {
        return this._native.encoding;
      }
      get fatal() {
        return !!this._native.fatal;
      }
      get ignoreBOM() {
        return !!this._native.ignoreBOM;
      }
      decode(input, options) {
        let bytes;
        if (input === undefined || input === null) bytes = new Uint8Array(0);
        else if (ArrayBuffer.isView(input)) bytes = new Uint8Array(input.buffer, input.byteOffset, input.byteLength);
        else bytes = new Uint8Array(input);
        const before = held.get(this);
        if (before && before.length) {
          const joined = new Uint8Array(before.length + bytes.length);
          joined.set(before, 0);
          joined.set(bytes, before.length);
          bytes = joined;
        }
        held.delete(this);
        if (options && options.stream && /^utf-?8$/i.test(this.encoding)) {
          // An unfinished character at the end waits for its other bytes.
          let i = bytes.length - 1;
          let back = 0;
          while (i >= 0 && back < 3 && (bytes[i] & 0xc0) === 0x80) {
            i--;
            back++;
          }
          if (i >= 0 && bytes[i] >= 0xc0) {
            const need = bytes[i] >= 0xf0 ? 4 : bytes[i] >= 0xe0 ? 3 : 2;
            if (bytes.length - i < need) {
              held.set(this, bytes.slice(i));
              bytes = bytes.subarray(0, i);
            }
          }
        }
        return bytes.length ? this._native.decode(bytes) : '';
      }
    }
    globalThis.TextDecoder = TextDecoder;
  }
  // Explicit resource management symbols (newer bundles test for them).
  for (const name of ['dispose', 'asyncDispose']) {
    if (typeof Symbol[name] !== 'symbol') Object.defineProperty(Symbol, name, { value: Symbol('Symbol.' + name) });
  }
  // IDE2_EXTHOST_TRACE=1: log where the errors that mean "this host lacks
  // something" are created, even when the extension catches them.
  if (globalThis.process && process.env && process.env.IDE2_EXTHOST_TRACE) {
    Error.prepareStackTrace = (err, sites) => {
      const lines = sites.map((s) => '    at ' + (s.getFunctionName() || '<anonymous>') + ' (' + s.getFileName() + ':' + s.getLineNumber() + ':' + s.getColumnNumber() + ')');
      const text = lines.join('\n');
      const head = String(err && err.message);
      if (/not a function|Error calling function|Error converting|is not defined|is not available|annot read property|not supported|Cannot find module/.test(head)) host.log('[trace] ' + (err && err.name) + ': ' + head + '\n' + lines.slice(0, 8).join('\n'));
      return text;
    };
  }

  // console → the host's log (stdout carries the protocol).
  {
    const write = (level) => (...args) => {
      const text = format(...args);
      if (typeof host.onConsole === 'function') host.onConsole(level, text);
      else host.log(text);
    };
    const counts = new Map();
    const timers = new Map();
    globalThis.console = {
      log: write('log'),
      info: write('info'),
      debug: write('debug'),
      warn: write('warn'),
      error: write('error'),
      trace: (...a) => write('debug')(format(...a) + '\n' + String(new Error().stack || '')),
      dir: (o, opts) => write('log')(inspect(o, opts)),
      table: (o) => write('log')(inspect(o)),
      assert: (c, ...a) => {
        if (!c) write('error')('Assertion failed' + (a.length ? ': ' + format(...a) : ''));
      },
      group() {},
      groupCollapsed() {},
      groupEnd() {},
      count(label = 'default') {
        counts.set(label, (counts.get(label) || 0) + 1);
        write('log')(label + ': ' + counts.get(label));
      },
      countReset(label = 'default') {
        counts.delete(label);
      },
      time(label = 'default') {
        timers.set(label, performance.now());
      },
      timeEnd(label = 'default') {
        if (timers.has(label)) write('log')(label + ': ' + (performance.now() - timers.get(label)).toFixed(3) + 'ms');
        timers.delete(label);
      },
      timeLog(label = 'default') {
        if (timers.has(label)) write('log')(label + ': ' + (performance.now() - timers.get(label)).toFixed(3) + 'ms');
      },
    };
  }

  // process: LLRT's, grown to what Node programs touch at load time.
  {
    const p = globalThis.process;
    const set = (k, v) => {
      try {
        Object.defineProperty(p, k, { value: v, writable: true, configurable: true, enumerable: true });
      } catch (e) {
        /* frozen by LLRT: leave it */
      }
    };
    const emitter = new EventEmitter();
    for (const k of ['on', 'once', 'off', 'addListener', 'removeListener', 'removeAllListeners', 'emit', 'listeners', 'listenerCount', 'prependListener', 'eventNames', 'setMaxListeners', 'getMaxListeners']) {
      set(k, (...a) => {
        const r = emitter[k](...a);
        return r === emitter ? p : r;
      });
    }
    set('nextTick', nextTick);
    set('version', 'v22.12.0');
    set('versions', Object.assign({}, p.versions, { node: '22.12.0', v8: '12.4.254.21', modules: '127', quickjs: 'ng' }));
    set('release', { name: 'node' });
    set('title', 'ide2-extension-host');
    set('pid', host.pid);
    set('ppid', host.ppid || 0);
    set('execArgv', []);
    set('exitCode', undefined);
    set('browser', false);
    set('features', {});
    set('config', { variables: {} });
    set('emitWarning', (w) => host.log('[warning] ' + (w && w.message ? w.message : String(w))));
    set('memoryUsage', Object.assign(() => {
      const m = host.memory();
      return { rss: m.allocated, heapTotal: m.allocated, heapUsed: m.used, external: 0, arrayBuffers: 0 };
    }, { rss: () => host.memory().allocated }));
    set('uptime', () => performance.now() / 1000);
    set('cpuUsage', () => ({ user: 0, system: 0 }));
    set('resourceUsage', () => ({ userCPUTime: 0, systemCPUTime: 0, maxRSS: Math.floor(host.memory().allocated / 1024) }));
    set('umask', () => 0o022);
    set('chdir', () => {});
    set('binding', () => {
      throw new Error('process.binding is not available in this extension host');
    });
    set('abort', () => {});
    // An extension calling `process.exit` must not take the others down.
    set('exit', (code) => host.log('[extension host] process.exit(' + (code === undefined ? '' : code) + ') ignored'));
    set('reallyExit', p.exit);
    set('kill', typeof p.kill === 'function' ? p.kill : () => true);
    if (typeof p.hrtime === 'function' && typeof p.hrtime.bigint !== 'function') p.hrtime.bigint = () => BigInt(Math.floor(performance.now() * 1e6));
    const sink = (level) => {
      const w = new Writable({
        write(chunk, enc, cb) {
          const text = chunk.toString().replace(/\n$/, '');
          if (typeof host.onConsole === 'function') host.onConsole(level, text);
          else host.log(text);
          cb();
        },
      });
      w.isTTY = false;
      w.columns = 120;
      w.fd = level === 'log' ? 1 : 2;
      return w;
    };
    set('stdout', sink('log'));
    set('stderr', sink('error'));
    const stdin = new Readable({ read() {} });
    stdin.isTTY = false;
    stdin.fd = 0;
    stdin.setRawMode = () => stdin;
    set('stdin', stdin);
    // `process.execPath` is the real node (extensions spawn it to run
    // language servers); found on first use.
    let nodePath = null;
    Object.defineProperty(p, 'execPath', {
      configurable: true,
      enumerable: true,
      get() {
        if (nodePath !== null) return nodePath;
        const fs = builtin('fs');
        const env = p.env || {};
        const candidates = [];
        if (env.IDE2_NODE) candidates.push(env.IDE2_NODE);
        for (const dir of String(env.PATH || '').split(':')) if (dir) candidates.push(dir + '/node');
        candidates.push('/opt/homebrew/bin/node', '/usr/local/bin/node', '/usr/bin/node');
        nodePath = candidates.find((c) => fs.existsSync(c)) || 'node';
        return nodePath;
      },
      set(v) {
        nodePath = v;
      },
    });
    if (!Array.isArray(p.argv) || p.argv.length < 2) set('argv', ['node', 'extensionHost']);
    host.processEmitter = emitter;
  }

  if (typeof globalThis.structuredClone !== 'function') {
    globalThis.structuredClone = function structuredClone(value) {
      const seen = new Map();
      const clone = (v) => {
        if (v === null || typeof v !== 'object') {
          if (typeof v === 'function' || typeof v === 'symbol') throw new DOMException(String(v) + ' could not be cloned.', 'DataCloneError');
          return v;
        }
        if (seen.has(v)) return seen.get(v);
        let out;
        if (v instanceof Date) return new Date(v.getTime());
        if (v instanceof RegExp) return new RegExp(v.source, v.flags);
        if (v instanceof ArrayBuffer) return v.slice(0);
        if (ArrayBuffer.isView(v)) return new v.constructor(v.buffer.slice(v.byteOffset, v.byteOffset + v.byteLength));
        if (v instanceof Map) {
          out = new Map();
          seen.set(v, out);
          for (const [k, x] of v) out.set(clone(k), clone(x));
          return out;
        }
        if (v instanceof Set) {
          out = new Set();
          seen.set(v, out);
          for (const x of v) out.add(clone(x));
          return out;
        }
        if (v instanceof Error) {
          out = new v.constructor(v.message);
          out.stack = v.stack;
          return out;
        }
        out = Array.isArray(v) ? [] : {};
        seen.set(v, out);
        for (const k of Object.keys(v)) out[k] = clone(v[k]);
        return out;
      };
      return clone(value);
    };
  }
  if (typeof globalThis.crypto === 'undefined') {
    Object.defineProperty(globalThis, 'crypto', { configurable: true, get: () => builtin('crypto').webcrypto });
  }
  if (typeof Error.captureStackTrace !== 'function') {
    Error.captureStackTrace = (obj) => {
      obj.stack = new Error().stack;
    };
  }
  if (typeof globalThis.MessageChannel === 'undefined') {
    // Enough for schedulers that use a MessageChannel as a macrotask.
    globalThis.MessageChannel = class MessageChannel {
      constructor() {
        const mk = () => ({ onmessage: null, postMessage: null, close() {}, start() {}, addEventListener(t, f) { if (t === 'message') this.onmessage = f; }, removeEventListener() {} });
        this.port1 = mk();
        this.port2 = mk();
        this.port1.postMessage = (data) => setTimeout(() => this.port2.onmessage && this.port2.onmessage({ data }), 0);
        this.port2.postMessage = (data) => setTimeout(() => this.port1.onmessage && this.port1.onmessage({ data }), 0);
      }
    };
  }

  // Intl: QuickJS has none. English-only formatting, which is what
  // extensions get from VS Code on most machines anyway.
  if (typeof globalThis.Intl === 'undefined') {
    const localeOf = () => 'en-US';
    let zone = null;
    const timeZone = () => {
      if (zone !== null) return zone;
      zone = (globalThis.process.env && globalThis.process.env.TZ) || '';
      if (!zone) {
        try {
          const link = host.readlink('/etc/localtime');
          const i = link.indexOf('zoneinfo/');
          if (i !== -1) zone = link.slice(i + 9);
        } catch (e) {
          /* not a link */
        }
      }
      return (zone = zone || 'UTC');
    };
    const pad = (n, w = 2) => String(n).padStart(w, '0');
    const MONTHS = ['January', 'February', 'March', 'April', 'May', 'June', 'July', 'August', 'September', 'October', 'November', 'December'];
    const DAYS = ['Sunday', 'Monday', 'Tuesday', 'Wednesday', 'Thursday', 'Friday', 'Saturday'];
    class DateTimeFormat {
      constructor(locales, options) {
        this._o = options || {};
      }
      format(date) {
        const d = date === undefined ? new Date() : new Date(date);
        const o = this._o;
        const wantsDate = o.dateStyle || o.year || o.month || o.day || o.weekday;
        const wantsTime = o.timeStyle || o.hour || o.minute || o.second;
        const parts = [];
        if (wantsDate || !wantsTime) {
          if (o.dateStyle === 'full' || o.dateStyle === 'long' || o.month === 'long' || o.month === 'short') {
            const m = o.month === 'short' || o.dateStyle === 'medium' ? MONTHS[d.getMonth()].slice(0, 3) : MONTHS[d.getMonth()];
            parts.push((o.weekday || o.dateStyle === 'full' ? DAYS[d.getDay()] + ', ' : '') + m + ' ' + d.getDate() + (o.year !== undefined || o.dateStyle ? ', ' + d.getFullYear() : ''));
          } else parts.push(d.getMonth() + 1 + '/' + d.getDate() + '/' + d.getFullYear());
        }
        if (wantsTime) {
          const h24 = o.hour12 === false || o.hourCycle === 'h23';
          const h = d.getHours();
          let t = (h24 ? pad(h) : String(h % 12 || 12)) + ':' + pad(d.getMinutes());
          if (o.second || o.timeStyle === 'medium' || o.timeStyle === 'long') t += ':' + pad(d.getSeconds());
          if (!h24) t += h < 12 ? ' AM' : ' PM';
          parts.push(t);
        }
        return parts.join(', ');
      }
      formatToParts(date) {
        return [{ type: 'literal', value: this.format(date) }];
      }
      resolvedOptions() {
        return Object.assign({ locale: localeOf(), calendar: 'gregory', numberingSystem: 'latn', timeZone: timeZone() }, this._o);
      }
      static supportedLocalesOf() {
        return ['en-US'];
      }
    }
    class NumberFormat {
      constructor(locales, options) {
        this._o = options || {};
      }
      format(n) {
        const o = this._o;
        let v = Number(n);
        if (o.style === 'percent') v *= 100;
        const min = o.minimumFractionDigits === undefined ? 0 : o.minimumFractionDigits;
        const max = o.maximumFractionDigits === undefined ? Math.max(min, o.style === 'currency' ? 2 : 3) : o.maximumFractionDigits;
        let s = v.toFixed(max);
        if (max > min) s = s.replace(/(\.\d*?)0+$/, '$1').replace(/\.$/, '');
        if (min > 0 && !s.includes('.')) s += '.' + '0'.repeat(min);
        else if (min > 0) s = s.padEnd(s.indexOf('.') + 1 + min, '0');
        if (o.useGrouping !== false) {
          const [int, frac] = s.split('.');
          s = int.replace(/\B(?=(\d{3})+(?!\d))/g, ',') + (frac !== undefined ? '.' + frac : '');
        }
        if (o.style === 'percent') s += '%';
        if (o.style === 'currency') s = (o.currency === 'EUR' ? '€' : o.currency === 'GBP' ? '£' : '$') + s;
        if (o.style === 'unit' && o.unit) s += ' ' + o.unit;
        return s;
      }
      formatToParts(n) {
        return [{ type: 'integer', value: this.format(n) }];
      }
      resolvedOptions() {
        return Object.assign({ locale: localeOf(), numberingSystem: 'latn', style: 'decimal' }, this._o);
      }
      static supportedLocalesOf() {
        return ['en-US'];
      }
    }
    class Collator {
      constructor(locales, options) {
        this._o = options || {};
        this.compare = (a, b) => {
          a = String(a);
          b = String(b);
          if (this._o.sensitivity === 'base' || this._o.sensitivity === 'accent') {
            a = a.toLowerCase();
            b = b.toLowerCase();
          }
          if (this._o.numeric) {
            const ax = a.split(/(\d+)/);
            const bx = b.split(/(\d+)/);
            for (let i = 0; i < Math.min(ax.length, bx.length); i++) {
              if (ax[i] === bx[i]) continue;
              if (i % 2 === 1) return Number(ax[i]) - Number(bx[i]) < 0 ? -1 : 1;
              return ax[i] < bx[i] ? -1 : 1;
            }
            return ax.length - bx.length;
          }
          return a < b ? -1 : a > b ? 1 : 0;
        };
      }
      resolvedOptions() {
        return Object.assign({ locale: localeOf(), usage: 'sort', sensitivity: 'variant' }, this._o);
      }
      static supportedLocalesOf() {
        return ['en-US'];
      }
    }
    class PluralRules {
      select(n) {
        return Number(n) === 1 ? 'one' : 'other';
      }
      resolvedOptions() {
        return { locale: localeOf(), type: 'cardinal' };
      }
    }
    class ListFormat {
      constructor(locales, options) {
        this._o = options || {};
      }
      format(list) {
        const items = Array.from(list);
        const word = this._o.type === 'disjunction' ? 'or' : 'and';
        if (items.length <= 1) return items.join('');
        if (items.length === 2) return items[0] + ' ' + word + ' ' + items[1];
        return items.slice(0, -1).join(', ') + ', ' + word + ' ' + items[items.length - 1];
      }
    }
    class RelativeTimeFormat {
      format(value, unit) {
        const n = Math.abs(value);
        const u = String(unit).replace(/s$/, '') + (n === 1 ? '' : 's');
        return value < 0 ? n + ' ' + u + ' ago' : 'in ' + n + ' ' + u;
      }
    }
    class Segmenter {
      constructor(locales, options) {
        this._o = options || {};
      }
      segment(text) {
        const g = this._o.granularity || 'grapheme';
        const parts = g === 'word' ? String(text).split(/(\s+|\b)/).filter((s) => s !== '') : Array.from(String(text));
        let index = 0;
        const out = parts.map((segment) => {
          const r = { segment, index, input: text, isWordLike: g === 'word' ? /\w/.test(segment) : undefined };
          index += segment.length;
          return r;
        });
        return { [Symbol.iterator]: () => out[Symbol.iterator](), containing: (i) => out.find((s) => i >= s.index && i < s.index + s.segment.length) };
      }
    }
    // Intl constructors may be called without `new`.
    const callable = (C) => new Proxy(C, { apply: (target, _this, args) => new target(...args) });
    globalThis.Intl = {
      DateTimeFormat: callable(DateTimeFormat),
      NumberFormat: callable(NumberFormat),
      Collator: callable(Collator),
      PluralRules,
      ListFormat,
      RelativeTimeFormat,
      Segmenter,
      getCanonicalLocales: (l) => [].concat(l || []),
      supportedValuesOf: () => [],
    };
  }

  // `--run file.js`: run one script with this Node layer.
  host.runScript = function (source, filename) {
    const module = { exports: {} };
    const require = (name) => {
      const m = builtin(name);
      if (m === undefined) throw Object.assign(new Error("Cannot find module '" + name + "'"), { code: 'MODULE_NOT_FOUND' });
      return m;
    };
    const fn = host.compile('(function (exports, require, module, __filename, __dirname) {' + source + '\n})', filename);
    fn.call(module.exports, module.exports, require, module, filename, builtin('path').dirname(filename));
  };
})();
