// Warm launch to "the file is on screen", taking turns. launch.mjs PROJECT FILE ROUNDS
import { startCode, startIde2, sleep, median } from './lib.mjs';
const [proj, file, rounds] = [process.argv[2], process.argv[3], +process.argv[4] || 7];
const code = [], ide = [], tag = 'l' + process.pid;
for (let i = 0; i <= rounds; i++) {
  const c = await startCode([proj, file], tag + '-code', i > 0), p = await c.page(); let ms;
  for (let k = 0; k < 400 && !ms; k++) { await sleep(25); ms = (await p.send('Runtime.evaluate', { returnByValue: true, expression: `(() => { const m = performance.getEntriesByName('code/didRestoreEditors')[0]; return m && document.querySelector('.view-lines .view-line') ? performance.timeOrigin + m.startTime : 0 })()` })).result.value; }
  await sleep(1500); const w = await c.folder(p); if (!w.includes(proj.split('/').pop())) throw new Error('folder not open in VS Code: ' + w); await c.stop();
  const v = startIde2([proj, file], 'wait 1200\nquit\n', tag + '-ide', {}, i > 0); await v.done;
  const f = v.seen.find(([, t]) => /first frame presented/.test(t));
  if (i) { code.push(Math.round(ms - c.t0 - c.paused)); ide.push(f[0]); } // round 0 fills the caches
}
console.log(JSON.stringify({ code: median(code), ide_2: median(ide), codeAll: code, ideAll: ide })); process.exit(0);
