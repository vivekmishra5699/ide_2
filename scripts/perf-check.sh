#!/usr/bin/env bash
# Performance regression check for ide2.
#
#   scripts/perf-check.sh            build, measure, compare with the baseline
#   scripts/perf-check.sh --update   build, measure, write the baseline
#   scripts/perf-check.sh --no-build use the existing target/profiling/ide2
#
# Measures (each a real run of the app, driven by IDE2_SCRIPT; windows will
# appear for a few seconds each — don't type into them):
#   startup_ms        launch → first frame presented (median of 5)
#   type_p95_ms       CPU per frame while typing in a 14k-line Rust file
#   scroll_p95_ms     CPU per frame while scrolling that file
#   idle_fps          frames per second while idle (nothing to draw ≈ 0)
#   open_bg_ms        opening a 36 MB log in the background
#   footprint_mb      physical footprint with the Rust file open, idle
#
# Fails (exit 1) when a number is worse than the baseline by more than its
# tolerance. Baseline: scripts/perf-baseline.json (machine-specific; run
# --update on a new machine).
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
BASELINE="$ROOT/scripts/perf-baseline.json"
BIN="$ROOT/target/profiling/ide2"
MODE=check
BUILD=1
for a in "$@"; do
  case "$a" in
    --update) MODE=update ;;
    --no-build) BUILD=0 ;;
    *) echo "unknown option $a" >&2; exit 2 ;;
  esac
done

if [ "$BUILD" = 1 ]; then
  (cd "$ROOT" && cargo build --profile profiling -p ide-app 2>&1 | grep -E "^(error|warning: unused)|Finished" || true)
fi
[ -x "$BIN" ] || { echo "no binary at $BIN" >&2; exit 2; }

WORK="$(mktemp -d "${TMPDIR:-/tmp}/ide2-perf.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT
mkdir -p "$WORK/proj" "$WORK/cfg"

# Deterministic fixtures (the same bytes on every run).
python3 - "$WORK/proj" <<'EOF'
import random, sys, os
d = sys.argv[1]
r = random.Random(42)
with open(os.path.join(d, "big.rs"), "w") as f:
    for i in range(1400):
        f.write(f"/// Doc comment for item {i}.\n")
        f.write(f"pub fn handler_{i}(input: &str, count: usize) -> Result<Vec<String>, Error> {{\n")
        f.write(f"    let mut out = Vec::with_capacity(count + {r.randint(1, 99)});\n")
        f.write(f"    for (idx, part) in input.split(',').enumerate() {{\n")
        f.write(f"        if idx % {r.randint(2, 9)} == 0 {{ out.push(format!(\"{{}}-{{}}\", part.trim(), idx)); }}\n")
        f.write("    }\n")
        f.write(f"    let total: u64 = out.iter().map(|s| s.len() as u64).sum(); // {r.random():.6f}\n")
        f.write(f"    match total {{ 0 => Err(Error::Empty), n if n > {r.randint(100, 9999)} => Ok(out), _ => Ok(vec![]) }}\n")
        f.write("}\n\n")
with open(os.path.join(d, "huge.log"), "w") as f:
    for i in range(400000):
        f.write(f"2026-11-18T10:{i % 60:02d}:00Z INFO request id={i} path=/api/v1/items/{r.randint(1, 99999)} status=200 dur={r.random():.4f}\n")
EOF

run() { # run SCRIPT_TEXT [extra env...] → stderr+stdout of the app
  local script="$WORK/script.txt"
  printf '%b' "$1" > "$script"
  shift
  (cd "$WORK/proj" && env "$@" IDE2_BACKGROUND=1 IDE2_CONFIG_DIR="$WORK/cfg" IDE2_SCRIPT="$script" timeout 90 "$BIN" . 2>&1) | sed 's/\x1b\[[0-9;]*m//g'
}

echo "measuring (app windows will open and close)…"
# Warm-up run: fills the shell-PATH cache and the OS file cache.
run 'wait 800\nquit\n' >/dev/null

STARTUPS=()
for _ in 1 2 3 4 5; do
  ms=$(run 'wait 600\nquit\n' IDE2_LOG=info | sed -n 's/.*first frame presented \([0-9]*\) ms.*/\1/p' | head -1)
  STARTUPS+=("${ms:-9999}")
done

TYPE_SCROLL=$(run "cmd open:big.rs\nwait 1200\ncmd line:7000\nwait 400\ncmd bench:type120\nwait 4000\ncmd perf:reset\n$(for i in $(seq 1 60); do printf 'scroll 700 400 -40\\nwait 16\\n'; done)cmd perf:report:scroll\nquit\n" IDE2_PERF=1)
TYPE_P95=$(echo "$TYPE_SCROLL" | sed -n 's/^perf\[typing\].*p95 \([0-9.]*\) ms.*/\1/p')
SCROLL_P95=$(echo "$TYPE_SCROLL" | sed -n 's/^perf\[scroll\].*p95 \([0-9.]*\) ms.*/\1/p')

# Idle: count frames over 8 s, and read the footprint meanwhile.
FOOT_FILE="$WORK/footprint.txt"
# The lowest of four samples a second apart: one frame (the caret settling,
# the status bar's memory figure) makes the graphics driver hold tens of MB
# for about a second, which is not what the editor rests at.
(
  sleep 6
  pid=$(pgrep -n -f "$BIN" || true)
  if [ -n "$pid" ]; then
    for _ in 1 2 3 4; do
      footprint "$pid" 2>/dev/null | sed -n 's/.*Footprint: \([0-9.]*\) \([KMG]B\).*/\1 \2/p' | head -1
      sleep 1
    done | awk '{ v = $1; if ($2 == "KB") v /= 1024; if ($2 == "GB") v *= 1024; if (min == "" || v < min) min = v } END { if (min != "") printf "%.1f MB\n", min }' > "$FOOT_FILE"
  fi
) &
IDLE=$(run 'cmd open:big.rs\nwait 3000\ncmd perf:reset\nwait 8000\ncmd perf:report:idle\nquit\n' IDE2_PERF=1)
wait
IDLE_FRAMES=$(echo "$IDLE" | sed -n 's/^perf\[idle\]: \([0-9]*\) frames.*/\1/p')
FOOT=$(cat "$FOOT_FILE" 2>/dev/null || echo "")

OPEN=$(run 'wait 800\ncmd openbg:huge.log\nwait 3000\nquit\n' IDE2_LOG=info)
OPEN_MS=$(echo "$OPEN" | sed -n 's/.*opened .*huge.log in the background in \([0-9.]*\) ms.*/\1/p' | head -1)

python3 - "$MODE" "$BASELINE" "${STARTUPS[*]}" "${TYPE_P95:-}" "${SCROLL_P95:-}" "${IDLE_FRAMES:-}" "${OPEN_MS:-}" "$FOOT" <<'EOF'
import json, statistics, sys
mode, baseline_path, startups, type_p95, scroll_p95, idle_frames, open_ms, foot = sys.argv[1:9]

def num(s):
    try:
        return float(s)
    except ValueError:
        return None

def mb(s):
    parts = s.split()
    if len(parts) != 2:
        return None
    v = float(parts[0])
    return {"KB": v / 1024, "MB": v, "GB": v * 1024}[parts[1]]

now = {
    "startup_ms": statistics.median(float(x) for x in startups.split()),
    "type_p95_ms": num(type_p95),
    "scroll_p95_ms": num(scroll_p95),
    "idle_fps": (num(idle_frames) or 0) / 8.0 if idle_frames else None,
    "open_bg_ms": num(open_ms),
    "footprint_mb": mb(foot),
}
# Allowed regression: ratio of the baseline plus an absolute slack (timing
# noise on a busy machine).
tolerance = {
    "startup_ms": (1.25, 40),
    "type_p95_ms": (1.30, 1.0),
    "scroll_p95_ms": (1.30, 1.0),
    "idle_fps": (1.00, 1.0),
    "open_bg_ms": (1.30, 30),
    "footprint_mb": (1.15, 15),
}

if mode == "update":
    json.dump(now, open(baseline_path, "w"), indent=2)
    open(baseline_path, "a").write("\n")
    for k, v in now.items():
        print(f"  {k:15} {v}")
    print(f"baseline written to {baseline_path}")
    sys.exit(0)

try:
    base = json.load(open(baseline_path))
except FileNotFoundError:
    print("no baseline yet — run with --update first")
    sys.exit(2)

failed = False
print(f"  {'metric':15} {'baseline':>10} {'now':>10}  limit")
for k, v in now.items():
    b = base.get(k)
    ratio, slack = tolerance[k]
    if v is None:
        print(f"  {k:15} {b!s:>10} {'missing':>10}  FAIL (not measured)")
        failed = True
        continue
    if b is None:
        print(f"  {k:15} {'-':>10} {v:10.2f}  (new)")
        continue
    limit = b * ratio + slack
    bad = v > limit
    failed |= bad
    print(f"  {k:15} {b:10.2f} {v:10.2f}  {limit:.2f}{'  FAIL' if bad else ''}")
print("FAIL: performance regressed" if failed else "ok")
sys.exit(1 if failed else 0)
EOF
