// ide2 profiler hook (written by the editor; safe to delete).
//
// Loaded into every Node.js / Bun process of a run started with "Run with
// Profiler" (NODE_OPTIONS=--require, bun --preload). The CPU profile itself
// comes from the runtime's own --cpu-prof; this only makes it useful:
//  * Ctrl+C ends the program through process.exit, so the profile still gets
//    written (on a bare SIGINT the runtime exits without writing it);
//  * code esbuild transpiles in memory (tsx) keeps its line breaks, so the
//    profiler's per-line ticks mean something, and the source maps of what
//    ran are saved at exit (maps-<pid>.json) to put the time back on the
//    TypeScript lines.
'use strict';
(function () {
  const dir = process.env.IDE2_PROFILE_DIR;
  if (!dir || globalThis.__ide2Profiling) return;
  try {
    Object.defineProperty(globalThis, '__ide2Profiling', { value: true });
  } catch (e) {
    return;
  }
  const fs = require('fs');
  const path = require('path');
  const Module = require('module');
  let isMain = true;
  try {
    isMain = require('worker_threads').isMainThread;
  } catch (e) {}

  if (isMain) {
    for (const [sig, code] of [['SIGINT', 130], ['SIGTERM', 143]]) {
      try {
        // Only while the program has no handler of its own.
        process.on(sig, () => {
          if (process.listenerCount(sig) === 1) process.exit(code);
        });
      } catch (e) {}
    }
    try {
      const me = { pid: process.pid, argv: process.argv, cwd: process.cwd(), runtime: process.versions.bun ? 'bun' : 'node' };
      fs.writeFileSync(path.join(dir, `proc-${process.pid}.json`), JSON.stringify(me));
    } catch (e) {}
  }
  // Bun reports TypeScript lines itself.
  if (process.versions.bun) return;

  try {
    if (process.setSourceMapsEnabled) process.setSourceMapsEnabled(true);
  } catch (e) {}
  const seenFile = path.join(dir, `seen-${process.pid}.txt`);
  const seen = new Set();
  const keep = (o) => {
    if (o && typeof o.sourcefile === 'string') {
      const f = o.sourcefile.split('?')[0];
      if (!seen.has(f)) {
        seen.add(f);
        try {
          fs.appendFileSync(seenFile, f + '\n');
        } catch (e) {}
      }
    }
    return o && o.minifyWhitespace ? Object.assign({}, o, { minifyWhitespace: false }) : o;
  };
  globalThis.__ide2WrapEsbuild = function (m) {
    if (!m || typeof m.transformSync !== 'function' || m.__ide2) return m;
    const ts = m.transformSync;
    const t = m.transform;
    const w = Object.assign({}, m);
    w.transformSync = (code, o) => ts(code, keep(o));
    if (typeof t === 'function') w.transform = (code, o) => t(code, keep(o));
    Object.defineProperty(w, '__esModule', { value: true });
    Object.defineProperty(w, '__ide2', { value: true });
    return w;
  };
  const isEsbuild = (u) => /[\\/]esbuild[\\/]lib[\\/]main\.js$/.test(String(u));
  if (typeof Module.registerHooks === 'function') {
    try {
      Module.registerHooks({
        load(url, context, next) {
          const r = next(url, context);
          if (isEsbuild(url) && r && r.source != null) {
            const source = String(r.source) + '\n;module.exports = globalThis.__ide2WrapEsbuild(module.exports);\n';
            return Object.assign({}, r, { source });
          }
          return r;
        },
      });
    } catch (e) {}
  } else {
    const load = Module._load;
    Module._load = function (request) {
      const m = load.apply(this, arguments);
      return request === 'esbuild' ? globalThis.__ide2WrapEsbuild(m) : m;
    };
  }
  process.on('exit', () => {
    if (!isMain) return;
    try {
      const files = new Set();
      try {
        for (const f of fs.readFileSync(seenFile, 'utf8').split('\n')) if (f) files.add(f);
      } catch (e) {}
      for (const k of Object.keys(Module._cache || {})) if (!k.includes('node_modules')) files.add(k);
      const url = require('url');
      const maps = {};
      for (const f of files) {
        let sm = null;
        try {
          sm = Module.findSourceMap(f) || Module.findSourceMap(url.pathToFileURL(f).href);
        } catch (e) {}
        if (sm && sm.payload) maps[f] = sm.payload;
      }
      if (Object.keys(maps).length) fs.writeFileSync(path.join(dir, `maps-${process.pid}.json`), JSON.stringify(maps));
    } catch (e) {}
  });
})();
