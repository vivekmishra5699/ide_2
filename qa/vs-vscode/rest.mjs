// Memory and idle CPU once settled. rest.mjs LABEL [ARGS…]. SETTLE: seconds to wait first (90).
import { startCode, startIde2, memory, cpu, sleep } from './lib.mjs';
const [label, ...args] = process.argv.slice(2);
const c = await startCode(args, `r-${label}-code`), v = startIde2(args, 'wait 300000\nquit\n', `r-${label}-ide`);
await sleep((+process.env.SETTLE || 90) * 1000); const a = [cpu(c.pid), cpu(v.pid)], t = Date.now(); await sleep(20000);
const s = (Date.now() - t) / 1000, idle = [cpu(c.pid).all - a[0].all, cpu(v.pid).all - a[1].all].map((x) => +(x / (s * 1000) * 100).toFixed(2));
const m = [memory(c.pid), memory(v.pid)], one = (x) => ({ mb: Math.round(x.total), editor: Math.round(x.total - x.servers), servers: Math.round(x.servers), processes: x.count, rows: x.rows.map((r) => `${r.server ? 'server: ' : ''}${r.name} ${Math.round(r.mb)}`).join(', ') });
console.log(JSON.stringify({ label, code: { ...one(m[0]), idleCpuPct: idle[0] }, ide_2: { ...one(m[1]), idleCpuPct: idle[1] } })); await c.stop(); v.stop(); await sleep(300); process.exit(0);
