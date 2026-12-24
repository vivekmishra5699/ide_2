// Type the same lines at 10 keys a second in the same place of the same file.
// typing.mjs code|ide2 PROJECT FILE LINE. TRACE=1 times the main thread's work until
// each character is drawn; tracing costs CPU, so it reports that instead of CPU use.
import fs from 'node:fs';
import { startCode, startIde2, cpu, sleep, pct } from './lib.mjs';
const [which, proj, file, line] = process.argv.slice(2);
// Nothing here can be swapped for a suggestion: VS Code accepts one on `.`, `(` and `;`.
const TEXT = 'const total = [1, 2, 30].filter((item) => item > 10).map((item) => item + 1);', keys = ['\n', ...TEXT, '\n', ...TEXT];
const tag = 't' + process.pid, r1 = (x) => +x.toFixed(1), sum = (a) => a.reduce((x, y) => x + y, 0);
const stats = (a) => ({ keys: a.length, mean: r1(sum(a) / a.length), p50: r1(pct(a, .5)), p95: r1(pct(a, .95)) });
// Main-thread time from each key press to the end of the task that hands over the frame.
function untilDrawn(ev) { // each task is also there as ThreadControllerImpl::RunTask: count it once
  const downs = ev.filter((e) => e.name === 'EventDispatch' && e.args?.data?.type === 'keydown').sort((x, y) => x.ts - y.ts), out = [];
  const { pid, tid } = downs[0], on = ev.filter((e) => e.pid === pid && e.tid === tid && e.ph === 'X');
  const tasks = on.filter((e) => e.name === 'RunTask').sort((x, y) => x.ts - y.ts), commits = on.filter((e) => e.name === 'Commit').sort((x, y) => x.ts - y.ts);
  downs.forEach((d, i) => { const cm = commits.find((x) => x.ts > d.ts && (!downs[i + 1] || x.ts < downs[i + 1].ts)); if (!cm) return; const end = cm.ts + cm.dur;
    let us = 0; for (const k of tasks) { const s = Math.max(k.ts, d.ts), e = Math.min(k.ts + k.dur, end); if (e > s) us += e - s; } out.push(us / 1000); });
  return stats(out);
}
const per = (a, z) => ({ editorCpuPerKey: r1((z.editor - a.editor) / keys.length), serverCpuPerKey: r1((z.servers - a.servers) / keys.length) });
async function code() {
  const c = await startCode([proj, '-g', `${file}:${line}:1`], tag + '-code'), p = await c.page();
  await p.send('Emulation.setFocusEmulationEnabled', { enabled: true }); await sleep(14000);
  await p.send('Performance.enable'); const busy = async () => (await p.send('Performance.getMetrics')).metrics.find((m) => m.name === 'TaskDuration').value * 1000;
  await p.send('Runtime.evaluate', { returnByValue: true, expression: `(() => { const e = document.querySelector('.native-edit-context, textarea.inputarea'); e?.focus(); return !!e && document.activeElement === e; })()` }).then((r) => { if (!r.result.value) throw new Error('VS Code editor does not have the keyboard'); });
  const w = await c.folder(p); if (!w.includes(proj.split('/').pop())) throw new Error('folder not open in VS Code: ' + w);
  const trace = [], traced = new Promise((r) => p.on((d) => { if (d.method === 'Tracing.dataCollected') trace.push(...d.params.value); if (d.method === 'Tracing.tracingComplete') r(); }));
  if (process.env.TRACE) await p.send('Tracing.start', { transferMode: 'ReportEvents', traceConfig: { includedCategories: ['toplevel', 'devtools.timeline', 'disabled-by-default-devtools.timeline'] } });
  const a = cpu(c.pid), work = [], t0 = Date.now(); let last = await busy();
  for (const k of keys) {
    const e = k === '\n' ? { key: 'Enter', code: 'Enter', text: '\r', windowsVirtualKeyCode: 13 } : { key: k, text: k, unmodifiedText: k };
    const t = Date.now(); await p.send('Input.dispatchKeyEvent', { type: 'keyDown', ...e }); await p.send('Input.dispatchKeyEvent', { type: 'keyUp', key: e.key, code: e.code, windowsVirtualKeyCode: e.windowsVirtualKeyCode });
    await sleep(Math.max(0, 100 - (Date.now() - t))); const now = await busy(); work.push(now - last); last = now;
  }
  const took = Date.now() - t0, z = cpu(c.pid), got = (await p.send('Runtime.evaluate', { returnByValue: true, expression: `[...document.querySelectorAll('.view-line')].filter((l) => l.textContent.replace(/\\u00a0/g, ' ') === ${JSON.stringify(TEXT)}).length` })).result.value;
  let draw; if (process.env.TRACE) { await p.send('Tracing.end'); await traced; if (process.env.LOG) fs.writeFileSync(process.env.LOG, JSON.stringify(trace)); draw = untilDrawn(trace); }
  await c.stop(); return { ...(draw ? { draw, mainThread: stats(work) } : per(a, z)), msPerKey: r1(took / keys.length), linesTyped: got };
}
async function ide() {
  // The script runner rests 90 ms after each key, so `wait 10` makes 10 keys a second.
  const steps = keys.map((k) => (k === '\n' ? 'key enter' : k === ' ' ? 'key space' : `text ${k}`) + '\nwait 10').join('\n');
  const v = startIde2([proj, `${file}:${line}:1`], `wait 14000\ncmd perfh:mark:BEGIN\n${steps}\ncmd perfh:mark:END\nwait 1200\nbuf ${line} ${+line + 4}\nquit\n`, tag + '-ide', process.env.TRACE ? { IDE2_PERF: '1', IDE2_STALL_MS: '0' } : {});
  let a = 0, b = 0, t = 0; while (!b) { await sleep(5); if (!a && /TIMING BEGIN/.test(v.log())) { a = cpu(v.pid); t = Date.now(); } if (/TIMING END/.test(v.log())) { t = Date.now() - t; b = cpu(v.pid); } }
  await v.done; const log = v.log(); if (process.env.LOG) fs.writeFileSync(process.env.LOG, log);
  // Every piece of main-thread work the app logged after a key: up to its first redraw, and in all.
  const first = [], all = [];
  for (const part of log.slice(log.indexOf('TIMING BEGIN'), log.indexOf('SCRIPT cmd perfh:mark:END')).split(/SCRIPT (?:text|key) .*\n/).slice(1)) {
    let sum = 0, drawn; for (const m of part.matchAll(/stall\[(\w+)\] ([\d.]+) ms (.*)/g)) { sum += +m[2]; if (drawn === undefined && /RedrawRequested/.test(m[3])) drawn = sum; }
    all.push(sum); if (drawn !== undefined) first.push(drawn);
  }
  return { ...(process.env.TRACE ? { draw: stats(first), mainThread: stats(all) } : per(a, b)), msPerKey: r1(t / keys.length), linesTyped: log.split(TEXT).length - 1 };
}
const out = await (which === 'code' ? code() : ide()); if (out.linesTyped !== 2 || Math.abs(out.msPerKey - 100) > 15) throw new Error('wrong text or pace: ' + JSON.stringify(out));
console.log(which, JSON.stringify(out)); process.exit(0);
