// Shared by the VS Code comparison scripts: start each editor with a fresh
// profile in a window nobody sees, and read time, memory and CPU from outside.
import { spawn, execFileSync } from 'node:child_process';
import fs from 'node:fs'; import path from 'node:path'; import os from 'node:os';

export const CODE = process.env.CODE_APP || '/Applications/Visual Studio Code.app';
export const IDE2 = process.env.IDE2_BIN || '/Applications/ide_2.app/Contents/MacOS/ide2';
export const WORK = process.env.WORK || path.join(os.tmpdir(), 'ide2-vs-vscode');
export const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
export const median = (a) => { const s = [...a].sort((x, y) => x - y), m = s.length >> 1; return s.length % 2 ? s[m] : (s[m - 1] + s[m]) / 2; };
export const pct = (a, p) => { const s = [...a].sort((x, y) => x - y); return s[Math.min(s.length - 1, Math.floor(s.length * p))]; };
const baseEnv = () => ({ HOME: process.env.HOME, USER: process.env.USER, SHELL: '/bin/zsh', LANG: 'en_US.UTF-8', TMPDIR: os.tmpdir(), PATH: process.env.PATH });

// If the script is stopped or fails, close the editors it opened, and only those.
const opened = new Set(), open = (child) => { opened.add(child); child.on('exit', () => opened.delete(child)); return child; };
process.on('exit', () => opened.forEach((c) => c.kill('SIGKILL')));
for (const s of ['SIGINT', 'SIGTERM', 'SIGHUP']) process.on(s, () => process.exit(1));

// ---- the process tree, from outside -------------------------------------
export function tree(root) {
  const kids = new Map();
  for (const l of execFileSync('ps', ['-axo', 'pid=,ppid='], { encoding: 'utf8' }).trim().split('\n')) {
    const [p, pp] = l.trim().split(/\s+/).map(Number); (kids.get(pp) || kids.set(pp, []).get(pp)).push(p);
  }
  const out = [], q = [root]; while (q.length) { const p = q.pop(); out.push(p); q.push(...(kids.get(p) || [])); } return out;
}
// What each process was started as; language servers are counted apart from the editor.
const isServer = (c) => /tsserver|typingsInstaller|typescript-language-server|lsp-servers|language-server/.test(c || '');
function commands(pids) {
  const cmd = new Map(); for (const l of execFileSync('ps', ['-ww', '-o', 'pid=,command=', '-p', pids.join(',')], { encoding: 'utf8' }).trim().split('\n')) { const m = l.trim().match(/^(\d+)\s+(.*)$/); if (m) cmd.set(m[1], m[2]); } return cmd;
}
// "Memory" as Activity Monitor shows it (physical footprint), in MB.
export function memory(root) {
  const want = new Set(tree(root)), mb = { K: 1 / 1024, M: 1, G: 1024, B: 1 / 1048576 }, rows = [];
  for (const l of execFileSync('top', ['-l', '1', '-stats', 'pid,mem,command'], { encoding: 'utf8', maxBuffer: 1e8 }).split('\n')) {
    const m = l.match(/^\s*(\d+)\*?\s+([\d.]+)([BKMG])[+-]?\s+(.*)$/); if (m && want.has(+m[1])) rows.push({ pid: +m[1], mb: +m[2] * mb[m[3]], name: m[4].trim() });
  }
  const cmd = commands([...want]), sum = (a) => a.reduce((s, r) => s + r.mb, 0), srv = rows.filter((r) => isServer(cmd.get(String(r.pid))));
  return { total: sum(rows), servers: sum(srv), count: rows.length, rows: rows.map((r) => ({ ...r, server: srv.includes(r) })) };
}
// CPU milliseconds used so far: the whole tree, and the part that is language servers.
const PCPU = path.join(WORK, 'pcpu');
export function cpu(root) {
  const pids = tree(root), cmd = commands(pids); let all = 0, servers = 0;
  for (const l of execFileSync(PCPU, pids.map(String), { encoding: 'utf8' }).trim().split('\n')) { const [p, ms] = l.split(' '); all += +ms; if (isServer(cmd.get(p))) servers += +ms; }
  return { all, servers, editor: all - servers };
}

// ---- Chrome DevTools protocol --------------------------------------------
export function cdp(url) {
  return new Promise((ok, bad) => {
    const ws = new WebSocket(url); let id = 0; const wait = new Map(), subs = [];
    ws.onmessage = (m) => { const d = JSON.parse(m.data); if (d.id) { const w = wait.get(d.id); wait.delete(d.id); d.error ? w[1](new Error(d.error.message)) : w[0](d.result); } else subs.forEach((f) => f(d)); };
    ws.onerror = bad;
    ws.onopen = () => ok({ send: (method, params = {}) => new Promise((a, b) => { wait.set(++id, [a, b]); ws.send(JSON.stringify({ id, method, params })); }), on: (f) => subs.push(f), close: () => ws.close() });
  });
}
async function targets(port, tries = 2000) {
  for (let i = 0; i < tries; i++) { try { const r = await fetch(`http://127.0.0.1:${port}/json/list`); const j = await r.json(); if (j.length) return j; } catch {} await sleep(5); }
  throw new Error('no debug target on ' + port);
}

// ---- VS Code -------------------------------------------------------------
let port = 9400 + Math.floor(Math.random() * 300);
const HIDE = `(() => { const { app, BrowserWindow } = require('electron'); app.setActivationPolicy('accessory');
  const quiet = function () { this.setOpacity(0); this.setIgnoreMouseEvents(true); this.showInactive(); };
  BrowserWindow.prototype.show = quiet; BrowserWindow.prototype.maximize = function () { this.setBounds({ x: 0, y: 30, width: 1920, height: 954 }); };
  BrowserWindow.prototype.focus = () => {}; app.focus = () => {}; return 'hidden'; })()`;
export async function startCode(args, name = 'code', keep = false) {
  const dir = path.join(WORK, name), data = path.join(dir, 'data'), home = path.join(dir, 'home');
  if (!keep) {
    fs.rmSync(dir, { recursive: true, force: true }); fs.mkdirSync(path.join(data, 'User', 'globalStorage'), { recursive: true }); fs.mkdirSync(home, { recursive: true });
    fs.writeFileSync(path.join(data, 'User', 'settings.json'), JSON.stringify({ 'workbench.startupEditor': 'none', 'telemetry.telemetryLevel': 'off', 'update.mode': 'none', 'extensions.autoCheckUpdates': false, 'chat.disableAIFeatures': true }));
    // "Maximised" makes VS Code create its window hidden first.
    fs.writeFileSync(path.join(data, 'User', 'globalStorage', 'storage.json'), JSON.stringify({ windowsState: { lastActiveWindow: { uiState: { mode: 0, x: 0, y: 30, width: 1920, height: 954 } }, openedWindows: [] } }));
  }
  const insp = port++, rdp = port++;
  const t0 = Date.now();
  const child = open(spawn(path.join(CODE, 'Contents/MacOS/Code'), [`--inspect-brk=${insp}`, `--remote-debugging-port=${rdp}`, `--user-data-dir=${data}`, `--extensions-dir=${path.join(dir, 'ext')}`,
    '--disable-extensions', '--skip-welcome', '--skip-release-notes', '--disable-workspace-trust', '--disable-updates', '--use-inmemory-secretstorage',
    // `=1`: VS Code would take the next argument, the folder, as the value of a flag it doesn't know.
    '--disable-renderer-backgrounding=1', '--disable-backgrounding-occluded-windows=1', '--disable-telemetry', ...args], { env: { ...baseEnv(), HOME: home }, stdio: 'ignore' }));
  // Stopped on its first line: hide it, let it go, and take the stop out of the clock.
  const main = await cdp((await targets(insp))[0].webSocketDebuggerUrl); const tStop = Date.now();
  const stopped = new Promise((r) => main.on((d) => d.method === 'Debugger.paused' && r(d.params)));
  await main.send('Runtime.enable'); await main.send('Debugger.enable'); await main.send('Runtime.runIfWaitingForDebugger');
  const at = await Promise.race([stopped, sleep(5000)]);
  const how = { expression: HIDE, includeCommandLineAPI: true, returnByValue: true };
  const r = at ? await main.send('Debugger.evaluateOnCallFrame', { ...how, callFrameId: at.callFrames[0].callFrameId }) : await main.send('Runtime.evaluate', how);
  if (r.result?.value !== 'hidden') { child.kill(); throw new Error('could not hide VS Code: ' + JSON.stringify(r).slice(0, 400)); }
  const paused = Date.now() - tStop; await main.send('Debugger.disable');
  const pages = [];
  const page = async () => { for (;;) { const t = (await targets(rdp)).find((x) => x.type === 'page' && /workbench/.test(x.url)); if (t) { const x = await cdp(t.webSocketDebuggerUrl); pages.push(x); return x; } await sleep(20); } };
  const folder = async (p) => (await p.send('Runtime.evaluate', { returnByValue: true, expression: `document.title + '|' + document.querySelectorAll('.explorer-folders-view .monaco-list-row').length` })).result.value;
  // Quit as a person would, then wait for every helper: they keep the
  // profile's database locked for a few seconds, which would slow the next launch.
  const left = () => { try { return execFileSync('pgrep', ['-f', `user-data-dir=${data}`], { encoding: 'utf8' }).trim().split('\n').map(Number); } catch { return []; } };
  const stop = async () => {
    main.send('Runtime.evaluate', { expression: `require('electron').app.quit()`, includeCommandLineAPI: true }).catch(() => {});
    await sleep(300); main.close(); pages.forEach((x) => x.close()); // Node doesn't exit while a debugger is attached
    for (let i = 0; i < 100 && left().length; i++) await sleep(100);
    if (left().length) { for (const p of left()) process.kill(p, 'SIGKILL'); throw new Error('VS Code did not quit: the next launch would not be a clean one'); }
    await sleep(700);
  };
  return { pid: child.pid, t0, paused, main, page, folder, stop };
}

// ---- ide_2 ---------------------------------------------------------------
export function startIde2(args, script, name = 'ide2', env = {}, keep = false) {
  const dir = path.join(WORK, name), cfg = path.join(dir, 'cfg'), real = path.join(process.env.HOME, 'Library/Application Support/ide2');
  if (!keep) {
    fs.rmSync(dir, { recursive: true, force: true }); fs.mkdirSync(cfg, { recursive: true });
    for (const d of ['lsp-servers', 'node']) if (fs.existsSync(path.join(real, d))) fs.symlinkSync(path.join(real, d), path.join(cfg, d));
    if (fs.existsSync(path.join(real, 'shell-path.txt'))) fs.copyFileSync(path.join(real, 'shell-path.txt'), path.join(cfg, 'shell-path.txt'));
  }
  const file = path.join(dir, 'script.txt'); fs.writeFileSync(file, script);
  const t0 = Date.now(); let log = ''; const seen = [];
  const child = open(spawn(IDE2, args, { env: { ...baseEnv(), IDE2_BACKGROUND: '1', IDE2_WINDOW_SIZE: '1920x954', IDE2_CONFIG_DIR: cfg, IDE2_SCRIPT: file, IDE2_LOG: 'info', ...env }, stdio: ['ignore', 'pipe', 'pipe'] }));
  const eat = (b) => { const t = b.toString().replace(/\x1b\[[0-9;]*m/g, ''); log += t; seen.push([Date.now() - t0, t]); };
  child.stdout.on('data', eat); child.stderr.on('data', eat);
  return { pid: child.pid, t0, log: () => log, seen, done: new Promise((r) => child.on('exit', r)), stop: () => child.kill() };
}
