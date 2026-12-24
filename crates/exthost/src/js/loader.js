// CommonJS for extension files: Node's resolution algorithm (relative
// paths, `node_modules` lookups, `package.json` `main` / `exports`), a
// module cache per host, and the two modules that don't come from disk:
// Node's built-ins (`node.js`) and `vscode` (one API object per extension).
(function () {
  'use strict';
  const host = globalThis.__host;
  const path = host.builtin('path');
  const cache = Object.create(null); // absolute file → Module
  const statCache = new Map(); // path → 'file' | 'dir' | null
  const pkgCache = new Map(); // dir → package.json object | null

  function kind(p) {
    if (statCache.has(p)) return statCache.get(p);
    const st = host.statOrNull(p, true);
    const k = st === null ? null : st.isDirectory ? 'dir' : 'file';
    statCache.set(p, k);
    return k;
  }
  function readPackage(dir) {
    if (pkgCache.has(dir)) return pkgCache.get(dir);
    let pkg = null;
    const text = host.readTextOrNull(dir + '/package.json');
    if (text !== null) {
      try {
        pkg = JSON.parse(text);
      } catch (e) {
        pkg = null;
      }
    }
    pkgCache.set(dir, pkg);
    return pkg;
  }
  const EXTENSIONS = ['.js', '.json', '.cjs', '.node', '.mjs'];
  function asFile(p) {
    if (kind(p) === 'file') return p;
    for (const ext of EXTENSIONS) if (kind(p + ext) === 'file') return p + ext;
    return null;
  }
  function asDirectory(p) {
    if (kind(p) !== 'dir') return null;
    const pkg = readPackage(p);
    if (pkg && typeof pkg.main === 'string' && pkg.main) {
      const main = path.resolve(p, pkg.main);
      const hit = asFile(main) || asIndex(main);
      if (hit) return hit;
    }
    return asIndex(p);
  }
  function asIndex(p) {
    for (const ext of EXTENSIONS) if (kind(p + '/index' + ext) === 'file') return p + '/index' + ext;
    return null;
  }
  // A package's `exports` entry for `subpath` ("." or "./x"), following the
  // conditions a CommonJS `require` in Node satisfies.
  const REQUIRE_CONDITIONS = ['require', 'node', 'default', 'node-addons'];
  const IMPORT_CONDITIONS = ['import', 'node', 'module', 'default', 'node-addons'];
  function resolveExports(exportsField, subpath, conditions) {
    conditions = conditions || REQUIRE_CONDITIONS;
    const pick = (target) => {
      if (typeof target === 'string') return target;
      if (Array.isArray(target)) {
        for (const t of target) {
          const r = pick(t);
          if (r) return r;
        }
        return null;
      }
      if (target && typeof target === 'object') {
        for (const cond of Object.keys(target)) {
          if (conditions.includes(cond)) {
            const r = pick(target[cond]);
            if (r) return r;
          }
        }
      }
      return null;
    };
    if (typeof exportsField === 'string' || Array.isArray(exportsField)) return subpath === '.' ? pick(exportsField) : null;
    if (!exportsField || typeof exportsField !== 'object') return null;
    const keys = Object.keys(exportsField);
    if (keys.length && !keys[0].startsWith('.')) return subpath === '.' ? pick(exportsField) : null;
    if (subpath in exportsField) return pick(exportsField[subpath]);
    // Patterns: "./features/*": "./src/features/*.js"
    let best = null;
    for (const key of keys) {
      const star = key.indexOf('*');
      if (star === -1) {
        if (key.endsWith('/') && subpath.startsWith(key)) {
          const t = pick(exportsField[key]);
          if (t) best = best || t + subpath.slice(key.length);
        }
        continue;
      }
      const head = key.slice(0, star);
      const tail = key.slice(star + 1);
      if (subpath.startsWith(head) && subpath.endsWith(tail) && subpath.length >= key.length - 1) {
        const t = pick(exportsField[key]);
        if (t) best = best || t.replace(/\*/g, subpath.slice(head.length, subpath.length - tail.length));
      }
    }
    return best;
  }
  function resolveBare(request, fromDir, conditions) {
    const parts = request.split('/');
    const name = request[0] === '@' ? parts.slice(0, 2).join('/') : parts[0];
    const sub = request.slice(name.length); // "" or "/x/y"
    let dir = fromDir;
    for (;;) {
      if (path.basename(dir) !== 'node_modules') {
        const pkgDir = dir + (dir.endsWith('/') ? '' : '/') + 'node_modules/' + name;
        if (kind(pkgDir) === 'dir') {
          const pkg = readPackage(pkgDir);
          if (pkg && pkg.exports !== undefined) {
            const target = resolveExports(pkg.exports, sub ? '.' + sub : '.', conditions);
            if (target) {
              const hit = asFile(path.resolve(pkgDir, target)) || asDirectory(path.resolve(pkgDir, target));
              if (hit) return hit;
            }
          }
          const p = pkgDir + sub;
          const hit = (sub ? asFile(p) : null) || asDirectory(p) || asFile(p);
          if (hit) return hit;
        }
      }
      const up = path.dirname(dir);
      if (up === dir) return null;
      dir = up;
    }
  }
  function resolveFilename(request, fromDir, conditions) {
    if (request.startsWith('file://')) request = host.builtin('url').fileURLToPath(request);
    let hit;
    if (request.startsWith('./') || request.startsWith('../') || request === '.' || request === '..' || request.startsWith('/')) {
      const p = path.resolve(fromDir, request);
      hit = asFile(p) || asDirectory(p);
    } else if (request.startsWith('#')) {
      // Package-internal imports: "#x" from the nearest package.json.
      let dir = fromDir;
      for (;;) {
        const pkg = readPackage(dir);
        if (pkg && pkg.imports) {
          const target = resolveExports(pkg.imports, request, conditions);
          if (target) hit = asFile(path.resolve(dir, target));
          break;
        }
        const up = path.dirname(dir);
        if (up === dir) break;
        dir = up;
      }
    } else hit = resolveBare(request, fromDir, conditions);
    if (!hit) {
      const e = new Error("Cannot find module '" + request + "'\nRequire stack:\n- " + fromDir);
      e.code = 'MODULE_NOT_FOUND';
      throw e;
    }
    return hit;
  }

  function Module(id, parent) {
    this.id = id;
    this.filename = id;
    this.path = path.dirname(id);
    this.exports = {};
    this.loaded = false;
    this.children = [];
    this.parent = parent || null;
    this.paths = [];
  }
  Module._cache = cache;
  Module._extensions = { '.js': true, '.json': true, '.node': true };
  Module.builtinModules = host.builtinNames();
  Module.isBuiltin = (n) => host.isBuiltin(n);
  Module._resolveFilename = (request, parent) => (host.isBuiltin(request) ? request : resolveFilename(request, parent && parent.path ? parent.path : process.cwd()));
  Module._nodeModulePaths = (from) => {
    const out = [];
    let dir = from;
    for (;;) {
      if (path.basename(dir) !== 'node_modules') out.push(dir + '/node_modules');
      const up = path.dirname(dir);
      if (up === dir) return out;
      dir = up;
    }
  };
  Module.Module = Module;
  Module.createRequire = (from) => {
    const file = typeof from === 'string' ? (from.startsWith('file://') ? host.builtin('url').fileURLToPath(from) : from) : host.builtin('url').fileURLToPath(from);
    // Bundled ES modules get their `require` here, `require('vscode')` too:
    // it belongs to the extension that `from` lies in.
    return makeRequire(new Module(file, null), scopeOf(file));
  };
  Module.findSourceMap = () => undefined;
  Module.syncBuiltinESMExports = () => {};
  Module.register = () => {};
  Module.wrap = (src) => '(function (exports, require, module, __filename, __dirname) { ' + src + '\n});';
  // Loading goes through `Module._load`, as in Node: tools that patch it
  // to intercept `require` (telemetry shims, proxyquire-style bundles)
  // keep working.
  Module._load = function (request, parent, isMain, scope) {
    return load(request, parent, scope || (parent && parent._scope) || null);
  };
  Module.prototype.require = function (request) {
    return Module._load(request, this, false, this._scope || null);
  };

  function stripBom(text) {
    return text.charCodeAt(0) === 0xfeff ? text.slice(1) : text;
  }
  function stripShebang(text) {
    return text.startsWith('#!') ? '//' + text : text;
  }
  // `scope` belongs to one extension: `{ vscode, root }`.
  function load(request, parent, scope) {
    if (request === 'vscode') {
      if (scope && scope.vscode) return scope.vscode;
      throw Object.assign(new Error("Cannot find module 'vscode'"), { code: 'MODULE_NOT_FOUND' });
    }
    if (host.isBuiltin(request)) {
      // A package of the same name inside the extension wins only when
      // asked for with a trailing slash (`require('punycode/')`), as in Node.
      return host.builtin(request);
    }
    const fromDir = parent && parent.path ? parent.path : process.cwd();
    const filename = resolveFilename(request, fromDir);
    const cached = cache[filename];
    if (cached) return cached.exports;
    const module = new Module(filename, parent);
    module._scope = scope;
    module.paths = Module._nodeModulePaths(module.path);
    cache[filename] = module;
    if (parent) parent.children.push(module);
    let ok = false;
    try {
      if (filename.endsWith('.json')) {
        const text = host.readTextOrNull(filename);
        if (text === null) throw Object.assign(new Error("Cannot read '" + filename + "'"), { code: 'ENOENT' });
        try {
          module.exports = JSON.parse(stripBom(text));
        } catch (e) {
          e.message = filename + ': ' + e.message;
          throw e;
        }
      } else if (filename.endsWith('.node')) {
        const e = new Error("Native Node add-ons can't be loaded by this extension host (" + path.basename(filename) + ')');
        e.code = 'ERR_DLOPEN_FAILED';
        throw e;
      } else if (isEsmFile(filename)) {
        const e = new Error('require() of an ES module is not supported by this extension host: ' + filename);
        e.code = 'ERR_REQUIRE_ESM';
        throw e;
      } else {
        const text = host.readTextOrNull(filename);
        if (text === null) throw Object.assign(new Error("Cannot read '" + filename + "'"), { code: 'ENOENT' });
        module._compile(stripShebang(stripBom(text)), filename);
      }
      ok = true;
    } finally {
      if (!ok) delete cache[filename];
    }
    module.loaded = true;
    return module.exports;
  }
  Module.prototype._compile = function (source, filename) {
    const fn = host.compile('(function (exports, require, module, __filename, __dirname) {' + source + '\n})', filename);
    const require = makeRequire(this, this._scope || null);
    return fn.call(this.exports, this.exports, require, this, filename, path.dirname(filename));
  };
  function makeRequire(module, scope) {
    if (scope) module._scope = scope;
    const require = (request) => {
      if (typeof request !== 'string') throw new TypeError('The "id" argument must be of type string. Received ' + typeof request);
      return Module._load(request, module, false, module._scope || null);
    };
    require.resolve = (request) => (host.isBuiltin(request) || request === 'vscode' ? request : resolveFilename(request, module.path));
    require.resolve.paths = () => Module._nodeModulePaths(module.path);
    require.cache = cache;
    require.main = undefined;
    require.extensions = Module._extensions;
    return require;
  }

  // `require('module')`.
  const builtin = host.builtin;
  host.builtin = (name) => {
    const n = name.startsWith('node:') ? name.slice(5) : name;
    return n === 'module' ? Module : builtin(name);
  };
  const isBuiltin = host.isBuiltin;
  host.isBuiltin = (name) => (name.startsWith('node:') ? name.slice(5) : name) === 'module' || isBuiltin(name);


  // ------------------------------------------------------------ ES modules
  // QuickJS runs them; the host's resolver and loader (esm.rs) ask here
  // where a specifier leads and what a module's source is.
  const url = () => host.builtin('url');
  /** Whether `file` is an ES module: `.mjs`, or `.js` in a package whose
   *  nearest package.json says `"type": "module"`. */
  function isEsmFile(file) {
    if (file.endsWith('.mjs')) return true;
    if (!file.endsWith('.js')) return false;
    let dir = path.dirname(file);
    for (;;) {
      const pkg = readPackage(dir);
      if (pkg) return pkg.type === 'module';
      const up = path.dirname(dir);
      if (up === dir || path.basename(dir) === 'node_modules') return false;
      dir = up;
    }
  }
  host.isEsmFile = isEsmFile;
  const scopes = new Map(); // extension folder → { vscode, root }
  function scopeOf(file) {
    let best = null;
    for (const [root, scope] of scopes) if ((file === root || file.startsWith(root + '/')) && (!best || root.length > best[0].length)) best = [root, scope];
    return best ? best[1] : null;
  }
  const PREFIXES = ['ide2-builtin:', 'ide2-vscode:', 'ide2-cjs:', 'ide2-json:'];
  const fileOfName = (name) => {
    for (const p of PREFIXES) if (name.startsWith(p)) return name.slice(p.length);
    return name;
  };
  host.fileUrlOf = (file) => url().pathToFileURL(file).href;
  host.esmResolve = function (base, specifier) {
    const baseFile = fileOfName(base);
    const fromDir = baseFile.startsWith('/') ? path.dirname(baseFile) : process.cwd();
    if (specifier === 'vscode') {
      const scope = scopeOf(baseFile);
      if (!scope) throw Object.assign(new Error("Cannot find module 'vscode' (imported by " + baseFile + ')'), { code: 'ERR_MODULE_NOT_FOUND' });
      return 'ide2-vscode:' + scope.root;
    }
    if (host.isBuiltin(specifier)) return 'ide2-builtin:' + (specifier.startsWith('node:') ? specifier.slice(5) : specifier);
    if (specifier.startsWith('file:')) specifier = url().fileURLToPath(specifier);
    const file = resolveFilename(specifier, fromDir, IMPORT_CONDITIONS);
    if (file.endsWith('.json')) return 'ide2-json:' + file;
    return isEsmFile(file) ? file : 'ide2-cjs:' + file;
  };
  host.esmMetaResolve = (base) => (specifier) => {
    const r = host.esmResolve(base, String(specifier));
    if (r.startsWith('ide2-builtin:')) return 'node:' + r.slice('ide2-builtin:'.length);
    if (r.startsWith('ide2-vscode:')) return 'vscode';
    return url().pathToFileURL(fileOfName(r)).href;
  };
  const IDENT = /^[A-Za-z_$][\w$]*$/;
  const RESERVED = new Set('break case catch class const continue debugger default delete do else enum export extends false finally for function if import in instanceof new null return super switch this throw true try typeof var void while with yield let static implements interface package private protected public await arguments eval'.split(' '));
  /** A module re-exporting an object's properties (built-ins, `vscode`,
   *  CommonJS): `import x from` gets the object, `import { a } from` its `a`. */
  function facade(expr, obj) {
    const names = [];
    if (obj && (typeof obj === 'object' || typeof obj === 'function')) {
      for (const k of Object.keys(obj)) if (IDENT.test(k) && !RESERVED.has(k)) names.push(k);
      // Classes and namespaces of a Proxy-backed API object show up as own keys only.
    }
    let src = 'const __m = ' + expr + ';\nexport default __m;\n';
    if (names.length) src += 'export const { ' + names.join(', ') + ' } = __m;\n';
    return src;
  }
  host.esmSource = function (name) {
    if (name.startsWith('ide2-builtin:')) {
      const id = name.slice('ide2-builtin:'.length);
      return facade('__host.builtin(' + JSON.stringify(id) + ')', host.builtin(id));
    }
    if (name.startsWith('ide2-vscode:')) {
      const root = name.slice('ide2-vscode:'.length);
      const scope = scopes.get(root);
      return facade('__host.esmScope(' + JSON.stringify(root) + ').vscode', scope && scope.vscode);
    }
    if (name.startsWith('ide2-json:')) {
      const file = name.slice('ide2-json:'.length);
      return 'export default ' + (host.readTextOrNull(file) || 'null') + ';\n';
    }
    if (name.startsWith('ide2-cjs:')) {
      const file = name.slice('ide2-cjs:'.length);
      const scope = scopeOf(file);
      const exportsOf = host.esmRequire(file, scope);
      return facade('__host.esmRequire(' + JSON.stringify(file) + ')', exportsOf);
    }
    const text = host.readTextOrNull(name);
    if (text === null) throw Object.assign(new Error("Cannot find module '" + name + "'"), { code: 'ERR_MODULE_NOT_FOUND' });
    return stripShebang(stripBom(text));
  };
  host.esmScope = (root) => scopes.get(root);
  /** `module.exports` of a CommonJS file imported from an ES module. */
  host.esmRequire = function (file, scope) {
    const cached = cache[file];
    if (cached) return cached.exports;
    scope = scope || scopeOf(file);
    const parent = new Module(path.join(path.dirname(file), '<import>'), null);
    parent._scope = scope;
    return load(file, parent, scope);
  };

  /** Load an extension's entry file. `scope.vscode` is its API object. */
  host.loadExtensionMain = function (file, scope) {
    scopes.set(scope.root, scope);
    const root = new Module(path.join(scope.root, '<extension>'), null);
    root.path = scope.root;
    root._scope = scope;
    // An ES module main (`"type": "module"`): its namespace, once loaded.
    const full = resolveFilename(path.resolve(scope.root, file), scope.root);
    if (isEsmFile(full)) return import(full);
    return load(full, root, scope);
  };
  /** Forget what a folder's files loaded (an extension was updated). */
  host.unloadModulesUnder = function (dir) {
    const prefix = dir.endsWith('/') ? dir : dir + '/';
    for (const k of Object.keys(cache)) if (k.startsWith(prefix)) delete cache[k];
    statCache.clear();
    pkgCache.clear();
  };
  // The global `require` (LLRT's, built-ins only) now sees the completed modules.
  globalThis.require = (name) => {
    const m = host.isBuiltin(name) ? host.builtin(name) : undefined;
    if (m === undefined) throw Object.assign(new Error("Cannot find module '" + name + "'"), { code: 'MODULE_NOT_FOUND' });
    return m;
  };
})();
