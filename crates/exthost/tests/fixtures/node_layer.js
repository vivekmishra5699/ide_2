// Exercises the Node layer (src/js/node.js over LLRT) the way extensions use
// it. Run by tests/node_layer.rs with `ide2-exthost --run`; prints one
// PASS/FAIL line per case and a summary.
const assert = require('assert');
const results = [];
const pending = [];
function test(name, fn) {
  try {
    const r = fn();
    if (r && typeof r.then === 'function') pending.push(r.then(() => results.push('PASS ' + name), (e) => results.push('FAIL ' + name + ': ' + ((e && e.stack) || e))));
    else results.push('PASS ' + name);
  } catch (e) {
    results.push('FAIL ' + name + ': ' + ((e && e.stack) || e));
  }
}
const fs = require('fs'), path = require('path'), os = require('os'), util = require('util'), cp = require('child_process');
const EventEmitter = require('events');
const { Readable, Writable, Transform, PassThrough, pipeline } = require('stream');
const W = path.join(fs.realpathSync(os.tmpdir()), 'ide2-node-layer-' + process.pid);

test('events: function-style inheritance', () => {
  function Old() { EventEmitter.call(this); }
  util.inherits(Old, EventEmitter);
  const o = new Old(); let n = 0;
  o.on('x', (a) => { n += a; }); o.once('x', (a) => { n += a * 10; });
  o.emit('x', 1); o.emit('x', 1);
  assert.strictEqual(n, 12); assert.strictEqual(o.listenerCount('x'), 1);
  class New extends EventEmitter {} const e = new New(); assert.ok(e instanceof EventEmitter);
  assert.throws(() => e.emit('error', new Error('boom')));
  assert.strictEqual(require('events').EventEmitter, EventEmitter);
});
test('events.once promise', async () => { const e = new EventEmitter(); setTimeout(() => e.emit('go', 5), 5); const [v] = await EventEmitter.once(e, 'go'); assert.strictEqual(v, 5); });
test('path', () => { assert.strictEqual(path.sep, '/'); assert.strictEqual(path.join('/a', '../b', 'c.txt'), '/b/c.txt'); assert.strictEqual(path.posix.basename('/x/y.js', '.js'), 'y'); assert.strictEqual(path.relative('/a/b', '/a/c/d'), '../c/d'); assert.throws(() => path.join('/a', undefined)); });
test('fs sync round trip + error codes', () => {
  fs.rmSync(W, { recursive: true, force: true }); fs.mkdirSync(W + '/a/b', { recursive: true });
  fs.writeFileSync(W + '/a/b/f.txt', 'héllo'); assert.strictEqual(fs.readFileSync(W + '/a/b/f.txt', 'utf8'), 'héllo');
  assert.ok(Buffer.isBuffer(fs.readFileSync(W + '/a/b/f.txt')));
  fs.appendFileSync(W + '/a/b/f.txt', '!'); assert.strictEqual(fs.readFileSync(W + '/a/b/f.txt', { encoding: 'utf8' }), 'héllo!');
  assert.ok(fs.existsSync(W + '/a')); assert.ok(!fs.existsSync(W + '/nope'));
  const st = fs.statSync(W + '/a/b/f.txt'); assert.ok(st.isFile() && !st.isDirectory()); assert.strictEqual(st.size, 7); assert.ok(st.mtime instanceof Date && st.mtimeMs > 0);
  let code; try { fs.readFileSync(W + '/nope.txt'); } catch (e) { code = e.code; } assert.strictEqual(code, 'ENOENT');
  try { fs.statSync(W + '/nope'); code = 'none'; } catch (e) { code = e.code; } assert.strictEqual(code, 'ENOENT');
  assert.strictEqual(fs.statSync(W + '/nope', { throwIfNoEntry: false }), undefined);
  const d = fs.readdirSync(W + '/a', { withFileTypes: true }); assert.ok(d[0].isDirectory() && d[0].name === 'b');
  assert.deepStrictEqual(fs.readdirSync(W, { recursive: true }).sort(), ['a', 'a/b', 'a/b/f.txt']);
  fs.copyFileSync(W + '/a/b/f.txt', W + '/g.txt'); fs.renameSync(W + '/g.txt', W + '/h.txt'); fs.unlinkSync(W + '/h.txt'); assert.ok(!fs.existsSync(W + '/h.txt'));
  assert.strictEqual(fs.realpathSync(W), W);
});
test('fs callbacks + promises', async () => {
  const text = await new Promise((res, rej) => fs.readFile(W + '/a/b/f.txt', 'utf8', (e, t) => (e ? rej(e) : res(t)))); assert.strictEqual(text, 'héllo!');
  await fs.promises.writeFile(W + '/p.txt', 'x'); assert.strictEqual(await fs.promises.readFile(W + '/p.txt', 'utf8'), 'x');
  const err = await fs.promises.readFile(W + '/zz').catch((e) => e); assert.strictEqual(err.code, 'ENOENT');
  const stat = await util.promisify(fs.stat)(W + '/p.txt'); assert.ok(stat.isFile());
  assert.strictEqual(await util.promisify(fs.exists)(W + '/p.txt'), true);
});
test('fs streams', async () => {
  const w = fs.createWriteStream(W + '/s.txt'); w.write('one\n'); w.write('two\n'); await new Promise((r) => w.end('three\n', r));
  let got = ''; for await (const c of fs.createReadStream(W + '/s.txt', { encoding: 'utf8', highWaterMark: 5 })) got += c; assert.strictEqual(got, 'one\ntwo\nthree\n');
});
test('stream pipeline + transform', async () => {
  const upper = new Transform({ transform(c, e, cb) { cb(null, c.toString().toUpperCase()); } });
  const chunks = []; const sink = new Writable({ write(c, e, cb) { chunks.push(c.toString()); cb(); } });
  await new Promise((res, rej) => pipeline(Readable.from(['a', 'b', 'c'], { objectMode: false }), upper, sink, (e) => (e ? rej(e) : res())));
  assert.strictEqual(chunks.join(''), 'ABC');
  const pt = new PassThrough(); const seen = []; pt.on('data', (d) => seen.push(String(d))); pt.write('x'); pt.end('y'); await new Promise((r) => pt.on('end', r)); assert.deepStrictEqual(seen, ['x', 'y']);
});
test('util', () => {
  assert.strictEqual(util.format('%s=%d %j', 'a', 1, { x: 1 }), 'a=1 {"x":1}');
  assert.ok(util.inspect({ a: [1, { b: new Map([[1, 2]]) }], s: 'x' }).includes("s: 'x'"));
  assert.ok(util.isDeepStrictEqual({ a: [1, 2] }, { a: [1, 2] })); assert.ok(util.types.isPromise(Promise.resolve()));
  assert.strictEqual(typeof util.promisify(setTimeout), 'function');
});
test('child_process spawn/exec/execFile/sync', async () => {
  const c = cp.spawn('/bin/sh', ['-c', 'cat; echo err 1>&2; exit 3']); let out = '', err = ''; c.stdout.on('data', (d) => (out += d)); c.stderr.setEncoding('utf8'); c.stderr.on('data', (d) => (err += d));
  c.stdin.write('in\n'); c.stdin.end(); const [code] = await EventEmitter.once(c, 'close'); assert.strictEqual(code, 3); assert.strictEqual(out, 'in\n'); assert.strictEqual(err, 'err\n');
  const r = await util.promisify(cp.exec)('echo hi; echo $FOO', { env: { FOO: 'bar', PATH: process.env.PATH } }); assert.strictEqual(r.stdout, 'hi\nbar\n');
  const e = await util.promisify(cp.execFile)('/bin/sh', ['-c', 'exit 2']).catch((x) => x); assert.strictEqual(e.code, 2);
  const missing = await new Promise((res) => { const m = cp.spawn('/no/such/program-xyz'); m.on('error', res); }); assert.strictEqual(missing.code, 'ENOENT');
  assert.strictEqual(cp.execSync('echo sync', { encoding: 'utf8' }), 'sync\n'); assert.strictEqual(cp.execFileSync('/bin/echo', ['a', 'b']).toString(), 'a b\n');
  const s = cp.spawnSync('/bin/sh', ['-c', 'cat; exit 4'], { input: 'fed', encoding: 'utf8' }); assert.strictEqual(s.status, 4); assert.strictEqual(s.stdout, 'fed');
  assert.throws(() => cp.execSync('exit 9'));
  assert.strictEqual(cp.spawnSync('/no/such/program-xyz').error.code, 'ENOENT');
});
test('crypto', () => {
  const crypto = require('crypto');
  assert.strictEqual(crypto.createHash('sha256').update('abc').digest('hex'), 'ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad');
  assert.strictEqual(crypto.createHash('md5').update('a').update('bc').digest('hex'), '900150983cd24fb0d6963f7d28e17f72');
  assert.strictEqual(crypto.createHash('sha1').update('abc').digest('base64'), 'qZk+NkcGgWq6PiVxeFDCbJzQ2J0=');
  assert.strictEqual(crypto.createHmac('sha256', 'key').update('The quick brown fox jumps over the lazy dog').digest('hex'), 'f7bc83f430538424b13298e6aa6fb143ef4d59a14946175997479dbc2d1a3cd8');
  assert.strictEqual(crypto.randomBytes(16).length, 16); assert.ok(/^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/.test(crypto.randomUUID()));
  assert.ok(/^[0-9a-f-]{36}$/.test(globalThis.crypto.randomUUID()));
});
test('net echo', async () => {
  const net = require('net');
  const srv = net.createServer((s) => { s.on('data', (d) => s.end('echo:' + d)); });
  await new Promise((r) => srv.listen(0, '127.0.0.1', r)); const port = srv.address().port;
  const got = await new Promise((res, rej) => { const s = net.connect(port, '127.0.0.1', () => s.write('ping')); let b = ''; s.setEncoding('utf8'); s.on('data', (d) => (b += d)); s.on('end', () => res(b)); s.on('error', rej); });
  assert.strictEqual(got, 'echo:ping'); await new Promise((r) => srv.close(r));
});
test('http over net', async () => {
  const net = require('net'), http = require('http');
  const srv = net.createServer((s) => { s.once('data', () => s.end('HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n0\r\n\r\n')); });
  await new Promise((r) => srv.listen(0, '127.0.0.1', r));
  const body = await new Promise((res, rej) => http.get('http://127.0.0.1:' + srv.address().port + '/x?y=1', (r) => { let b = ''; r.setEncoding('utf8'); r.on('data', (d) => (b += d)); r.on('end', () => res(r.statusCode + ':' + r.headers['content-type'] + ':' + b)); }).on('error', rej));
  assert.strictEqual(body, '200:text/plain:hello'); srv.close();
});
test('url + querystring', () => { const url = require('url'); assert.strictEqual(url.fileURLToPath('file:///a/b%20c.txt'), '/a/b c.txt'); assert.strictEqual(url.pathToFileURL('/a/b c').href, 'file:///a/b%20c'); const u = url.parse('https://h.com:8080/p/q?x=1&y=2#z', true); assert.strictEqual(u.hostname, 'h.com'); assert.strictEqual(u.query.y, '2'); assert.strictEqual(require('querystring').stringify({ a: [1, 2], b: 'c d' }), 'a=1&a=2&b=c%20d'); });
test('process + globals', () => { assert.strictEqual(typeof process.nextTick, 'function'); assert.ok(process.versions.node.startsWith('22.')); assert.strictEqual(process.platform, os.platform()); assert.ok(process.execPath.includes('node')); process.on('exit', () => {}); assert.strictEqual(typeof process.stdout.write, 'function'); assert.ok(process.memoryUsage().heapUsed > 0); assert.deepStrictEqual(structuredClone({ a: new Map([[1, { b: 2 }]]) }).a.get(1), { b: 2 }); assert.strictEqual(global, globalThis); assert.ok(os.hostname().length > 0 && os.cpus().length > 0 && os.totalmem() > 0); assert.strictEqual(new Intl.NumberFormat('en-US').format(1234567.891), '1,234,567.891'); assert.ok(Intl.DateTimeFormat().resolvedOptions().timeZone.length > 0); });
test('Buffer extras', () => { assert.ok(Buffer.from('a').equals(Buffer.from('a'))); assert.strictEqual(Buffer.compare(Buffer.from('a'), Buffer.from('b')), -1); assert.deepStrictEqual(Buffer.from('hi').toJSON(), { type: 'Buffer', data: [104, 105] }); assert.strictEqual(Buffer.from('a\r\n\r\nb').indexOf('\r\n\r\n'), 1); assert.strictEqual(Buffer.from('abcabc').lastIndexOf('bc'), 4); });
test('zlib + timers/promises + readline', async () => {
  const zlib = require('zlib'); assert.strictEqual(zlib.gunzipSync(zlib.gzipSync(Buffer.from('zip me'))).toString(), 'zip me');
  assert.strictEqual(await require('timers/promises').setTimeout(3, 'v'), 'v');
  const rl = require('readline').createInterface({ input: Readable.from(['a\nb', '\nc\n'], { objectMode: false }) }); const lines = []; rl.on('line', (l) => lines.push(l)); await EventEmitter.once(rl, 'close'); assert.deepStrictEqual(lines, ['a', 'b', 'c']);
});
test('fs.watch polling', async () => { fs.writeFileSync(W + '/w.txt', 'x'); const w = fs.watch(W + '/w.txt'); const ev = EventEmitter.once(w, 'change'); setTimeout(() => fs.writeFileSync(W + '/w.txt', 'changed!'), 50); const [type] = await ev; w.close(); assert.strictEqual(type, 'change'); });
test('an exception in a timer is reported, and timers keep working', async () => {
  let seen = null; process.once('uncaughtException', (e) => { seen = e.message; });
  setTimeout(() => { throw new Error('from timer'); }, 1);
  await new Promise((r) => setTimeout(r, 20)); assert.strictEqual(seen, 'from timer');
});
test('child_process.fork: IPC both ways, exit and close', async () => {
  if (!fs.existsSync(process.execPath)) return; // no Node on this machine
  fs.mkdirSync(W, { recursive: true });
  fs.writeFileSync(W + '/child.js', "process.on('message', (m) => { if (m === 'bye') process.exit(7); process.send({ echo: m, argv: process.argv.slice(2), env: process.env.FOO }); }); process.send('ready');");
  const c = cp.fork(W + '/child.js', ['--x'], { env: { FOO: 'bar', PATH: process.env.PATH }, silent: true });
  const [first] = await EventEmitter.once(c, 'message'); assert.strictEqual(first, 'ready'); assert.ok(c.connected);
  c.send({ n: 1, s: 'é' }); const [m] = await EventEmitter.once(c, 'message'); assert.deepStrictEqual(m, { echo: { n: 1, s: 'é' }, argv: ['--x'], env: 'bar' });
  const closed = EventEmitter.once(c, 'close'); const gone = EventEmitter.once(c, 'disconnect');
  c.send('bye'); const [code] = await closed; await gone; assert.strictEqual(code, 7); assert.strictEqual(c.connected, false);
  // spawn with an 'ipc' slot (vscode-languageclient's node runtime path) and kill
  const k = cp.spawn(process.execPath, ['-e', "process.send('up'); setInterval(() => {}, 1000)"], { stdio: ['pipe', 'pipe', 'pipe', 'ipc'] });
  await EventEmitter.once(k, 'message'); assert.ok(k.kill()); const [kc, ks] = await EventEmitter.once(k, 'exit'); assert.strictEqual(kc, null); assert.strictEqual(ks, 'SIGTERM');
});
test('http client, fetch: bodies, redirects, streaming, errors, abort', async () => {
  const http = require('http');
  const srv = http.createServer((req, res) => {
    if (req.url === '/redir') { res.writeHead(302, { Location: '/hello' }); return res.end(); }
    if (req.url === '/slow') { res.writeHead(200); res.write('a'); setTimeout(() => res.end('b'), 100); return; }
    let body = ''; req.on('data', (d) => (body += d)); req.on('end', () => { res.setHeader('content-type', 'text/plain'); res.end(req.method + ' ' + body); });
  });
  await new Promise((r) => srv.listen(0, '127.0.0.1', r)); const base = 'http://127.0.0.1:' + srv.address().port;
  const posted = await new Promise((done, fail) => { const r = http.request(base + '/x', { method: 'POST' }, (res) => { let t = ''; res.on('data', (d) => (t += d)); res.on('end', () => done(res.statusCode + ' ' + res.headers['content-type'] + ' ' + t)); }); r.on('error', fail); r.end('payload'); });
  assert.strictEqual(posted, '200 text/plain POST payload');
  const redirect = await new Promise((done) => http.get(base + '/redir', (res) => { res.resume(); done(res.statusCode + ' ' + res.headers.location); }));
  assert.strictEqual(redirect, '302 /hello');
  const f = await fetch(base + '/redir'); assert.strictEqual(f.status, 200); assert.ok(f.redirected); assert.strictEqual(await f.text(), 'GET ');
  const j = await fetch(base + '/j', { method: 'PUT', body: JSON.stringify({ a: 1 }), headers: { 'content-type': 'application/json' } }); assert.strictEqual(await j.text(), 'PUT {"a":1}');
  const s = await fetch(base + '/slow'); const reader = s.body.getReader(); const parts = []; for (;;) { const { value, done } = await reader.read(); if (done) break; parts.push(Buffer.from(value).toString()); }
  assert.deepStrictEqual(parts, ['a', 'b']);
  const refused = await fetch('http://127.0.0.1:1/').catch((e) => e); assert.strictEqual(refused.cause.code, 'ECONNREFUSED');
  const ac = new AbortController(); const p = fetch(base + '/slow', { signal: ac.signal }); ac.abort(); assert.strictEqual((await p.catch((e) => e)).name, 'AbortError');
  srv.close();
});
test('ES modules: import() of .mjs, a CommonJS file and a built-in', async () => {
  fs.mkdirSync(W + '/esm', { recursive: true });
  fs.writeFileSync(W + '/esm/lib.cjs', 'module.exports = { twice: (x) => x * 2 };');
  fs.writeFileSync(W + '/esm/main.mjs', "import { twice } from './lib.cjs'; import path, { basename } from 'node:path'; export const v = twice(21); export const b = basename(import.meta.url); export default path.sep;");
  const ns = await import(W + '/esm/main.mjs'); assert.strictEqual(ns.v, 42); assert.strictEqual(ns.b, 'main.mjs'); assert.strictEqual(ns.default, '/');
});
test('util.parseArgs', () => {
  const { parseArgs } = util;
  const options = { verbose: { type: 'boolean', short: 'v' }, out: { type: 'string', short: 'o', default: 'x' }, tag: { type: 'string', multiple: true }, color: { type: 'boolean' } };
  const run = (args, more) => { const r = parseArgs({ args, options, allowPositionals: true, ...more }); return JSON.stringify([r.values, r.positionals]); };
  assert.strictEqual(run(['a', '-v', '--tag', '1', '--tag=2', '--', '--b']), '[{"verbose":true,"tag":["1","2"],"out":"x"},["a","--b"]]');
  assert.strictEqual(run(['-vofile', '--out=']), '[{"verbose":true,"out":""},[]]');
  assert.strictEqual(run(['--no-color'], { allowNegative: true }), '[{"color":false,"out":"x"},[]]');
  assert.strictEqual(run(['--new=1', '--flag', 'p'], { strict: false }), '[{"new":"1","flag":true,"out":"x"},["p"]]');
  const code = (args, more) => { try { parseArgs({ args, options, ...more }); } catch (e) { return e.code; } };
  assert.strictEqual(code(['--nope']), 'ERR_PARSE_ARGS_UNKNOWN_OPTION');
  assert.strictEqual(code(['--out']), 'ERR_PARSE_ARGS_INVALID_OPTION_VALUE');
  assert.strictEqual(code(['--out', '-v']), 'ERR_PARSE_ARGS_INVALID_OPTION_VALUE');
  assert.strictEqual(code(['--verbose=1']), 'ERR_PARSE_ARGS_INVALID_OPTION_VALUE');
  assert.strictEqual(code(['p']), 'ERR_PARSE_ARGS_UNEXPECTED_POSITIONAL');
  assert.deepStrictEqual(parseArgs({ args: ['-v'], options, tokens: true }).tokens.map((t) => [t.kind, t.name, t.rawName, t.index]), [['option', 'verbose', '-v', 0]]);
});
test('readline/promises and URL with a URL base', async () => {
  const rl = require('readline/promises').createInterface({ input: Readable.from(['yes\n']) }); assert.strictEqual(await rl.question('ok? '), 'yes');
  assert.strictEqual(new URL('/a', require('url').pathToFileURL('/')).href, 'file:///a');
});
setTimeout(() => Promise.all(pending).then(() => { fs.rmSync(W, { recursive: true, force: true }); console.log(results.join('\n')); console.log(results.filter((r) => r.startsWith('FAIL')).length + ' failed of ' + results.length); }), 30);
