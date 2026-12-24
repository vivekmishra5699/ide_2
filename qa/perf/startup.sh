#!/usr/bin/env bash
# Startup on a project: first frame, workspace scan, stalls in the first
# seconds, peak footprint. Median over RUNS (default 5).
#   qa/perf/startup.sh PROJECT_DIR [BIN] [session-tabs-dir N]
# With a third/fourth argument, a session of N tabs (files of that folder)
# is saved by a first run and restored by the measured ones.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
PROJ="$(cd "$1" && pwd)"; BIN="${2:-$ROOT/target/profiling/ide2}"; TABS_DIR="${3:-}"; NTABS="${4:-30}"
OUT="${OUT:-${TMPDIR:-/tmp}/ide2-qa-startup}"; RUNS="${RUNS:-5}"
rm -rf "$OUT"; mkdir -p "$OUT/cfg"
printf '/usr/bin:/bin:/usr/sbin:/sbin\n' > "$OUT/cfg/shell-path.txt"
printf '{ "lsp_auto_install": false }\n' > "$OUT/cfg/settings.json"
run() { (cd "$PROJ" && IDE2_LOG=debug IDE2_PERF=1 IDE2_BACKGROUND=1 IDE2_WINDOW_SIZE=1920x1080 IDE2_CONFIG_DIR="$OUT/cfg" IDE2_SCRIPT="$1" timeout 60 "$BIN" . 2>&1) | sed 's/\x1b\[[0-9;]*m//g'; }
if [ -n "$TABS_DIR" ]; then
  printf 'wait 800\ncmd perfh:tabs:%s:%s\nwait 2000\nquit\n' "$TABS_DIR" "$NTABS" > "$OUT/save.txt"
  run "$OUT/save.txt" > "$OUT/save.log"
fi
printf 'wait 4000\ncmd perf:report:startup\nquit\n' > "$OUT/script.txt"
for i in $(seq 1 "$RUNS"); do
  ( sleep 3; pid=$(pgrep -n -f "^$BIN \.$" || true); [ -n "$pid" ] && footprint "$pid" 2>/dev/null | grep -E 'Footprint|peak' | head -2 ) > "$OUT/foot$i.txt" &
  run "$OUT/script.txt" > "$OUT/run$i.log"
  wait
done
python3 - "$OUT" "$RUNS" <<'PY'
import re, statistics, sys
out, runs = sys.argv[1], int(sys.argv[2])
rows = []
for i in range(1, runs + 1):
    log = open(f"{out}/run{i}.log").read()
    ff = re.search(r"first frame presented (\d+) ms", log)
    marks = {m.group(1): float(m.group(2)) for m in re.finditer(r"startup: (.+?) at ([\d.]+) ms", log)}
    scan = re.search(r"scanned (\d+) workspace files in (\d+) ms", log)
    stalls = [float(s) for s in re.findall(r"stall\[[^\]]*\] ([\d.]+) ms", log)]
    foot = open(f"{out}/foot{i}.txt").read()
    peak = re.search(r"peak[^:]*:\s*([\d.]+\s*[KMG]B)", foot)
    rows.append((int(ff.group(1)) if ff else None, marks, scan.groups() if scan else None, stalls, peak.group(1) if peak else "?"))
ffs = [r[0] for r in rows if r[0] is not None]
print(f"first frame (median of {len(ffs)}): {statistics.median(ffs):.0f} ms  runs: {ffs}")
for k in ["logging", "event loop", "App::new", "before event loop", "resumed", "window", "renderer"]:
    v = [r[1][k] for r in rows if k in r[1]]
    if v:
        print(f"  {k:18} {statistics.median(v):7.1f} ms")
sc = [r[2] for r in rows if r[2]]
if sc:
    print(f"workspace scan: {sc[0][0]} files, {statistics.median(float(s[1]) for s in sc):.0f} ms (off the UI thread)")
print("stalls >50 ms on the UI thread per run:", [r[3] for r in rows])
print("peak footprint per run:", [r[4] for r in rows])
PY
