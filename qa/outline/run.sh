#!/bin/sh
# Run one outline QA script against a fresh copy of the fixture project.
# Usage (from the repo root, through the slot semaphore when shared):
#   qa/outline/run.sh qa/outline/01_ts_no_server.txt [OUT_DIR]
#   OUTLINE_SERVERS=1  with the language servers (TypeScript, Pyright…) —
#                      by default neither lsp-servers nor the user's PATH
#                      is given, so every file is the no-server case;
#   OUTLINE_RA=1       keep rust-analyzer on PATH (dropped by default);
#   OUTLINE_BIG=1      add big/big.ts, 20,000 lines (the speed script).
# OUT_DIR (default: a new directory under $TMPDIR) gets the project copy
# (proj/), the config dir (cfg/), screenshots (shots/) and the log
# (log.txt). Scripts refer to $OUT for paths; it is substituted first.
set -e
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../.." && pwd)
SCRIPT=$1
OUT=${2:-$(mktemp -d "${TMPDIR:-/tmp}/ide2-outline-qa.XXXXXX")}
mkdir -p "$OUT"
OUT=$(cd "$OUT" && pwd)
# A fresh config dir each run (hot exit would bring the last run's edits
# back), and a fresh project — unless OUTLINE_KEEP=1: a second phase that
# relaunches on what the first left (folds restored, session).
if [ -n "$OUTLINE_KEEP" ] && [ -d "$OUT/proj" ]; then
  sed "s#\$OUT#$OUT#g" "$SCRIPT" > "$OUT/script.txt"
  (cd "$OUT/proj" && HOME="$OUT/home" PATH=/usr/bin:/bin:/usr/sbin:/sbin ZDOTDIR="$OUT/cfg" IDE2_BACKGROUND=1 IDE2_WINDOW_SIZE=${IDE2_WINDOW_SIZE:-1400x900} IDE2_CONFIG_DIR="$OUT/cfg" IDE2_SCRIPT="$OUT/script.txt" \
    /usr/bin/timeout ${QA_TIMEOUT:-100} "$ROOT/target/debug/ide2" . 2>&1) | sed 's/\x1b\[[0-9;]*m//g' > "$OUT/log2.txt" || true
  echo "OUT $OUT (phase 2: log2.txt)"
  grep -E "^(SCRIPT|STATE (outline|syntax_folds|folds|editor|tabs))|panicked|ERROR" "$OUT/log2.txt" || true
  exit 0
fi
rm -rf "$OUT/cfg" "$OUT/shots" "$OUT/proj"
mkdir -p "$OUT/cfg" "$OUT/shots"
REAL="$HOME/Library/Application Support/ide2"
if [ -n "$OUTLINE_SERVERS" ]; then
  ln -sfn "$REAL/lsp-servers" "$OUT/cfg/lsp-servers"
  ln -sfn "$REAL/node" "$OUT/cfg/node"
  if [ -n "$OUTLINE_RA" ]; then
    cp "$REAL/shell-path.txt" "$OUT/cfg/"
  else
    tr ':' '\n' < "$REAL/shell-path.txt" | grep -v '\.cargo' | paste -sd: - > "$OUT/cfg/shell-path.txt"
  fi
else
  # No language server can be found (nor installed): the system's own
  # folders only, for the app and the login shell it asks for a PATH.
  printf '/usr/bin:/bin:/usr/sbin:/sbin\n' > "$OUT/cfg/shell-path.txt"
  RUN_PATH=/usr/bin:/bin:/usr/sbin:/sbin
  # The app also looks in ~/.cargo/bin (rust-analyzer) and the like: an
  # empty home has none.
  mkdir -p "$OUT/home"
  RUN_HOME="$OUT/home"
fi
# Never download a server during a test.
SETTINGS=${OUTLINE_SETTINGS:-'{"lsp_auto_install": false}'}
printf '%s\n' "$SETTINGS" > "$OUT/cfg/settings.json"
cp -R "$HERE/project" "$OUT/proj"
if [ -n "$OUTLINE_BIG" ]; then
  mkdir -p "$OUT/proj/big"
  python3 - "$OUT/proj/big/big.ts" <<'PY'
import sys
out = []
for c in range(500):
    out.append(f"export class Widget{c} {{")
    for m in range(4):
        out.append(f"  method{m}(a: number, b: string): number {{")
        out.append(f"    const x{m} = a + {m};")
        out.append(f"    return x{m} * b.length;")
        out.append("  }")
        out.append("")
    out.append("}")
    out.append("")
    out.append(f"export function helper{c}(v: number): number {{")
    out.append(f"  return v * {c};")
    out.append("}")
while len(out) < 20000:
    out.append("// padding")
open(sys.argv[1], "w").write("\n".join(out[:20000]) + "\n")
PY
fi
(cd "$OUT/proj" && git init -q && git add -A && git -c user.name=qa -c user.email=qa@local commit -qm init)
sed "s#\$OUT#$OUT#g" "$SCRIPT" > "$OUT/script.txt"
(cd "$OUT/proj" && HOME=${RUN_HOME:-$HOME} PATH=${RUN_PATH:-$PATH} ZDOTDIR="$OUT/cfg" IDE2_BACKGROUND=1 IDE2_WINDOW_SIZE=${IDE2_WINDOW_SIZE:-1400x900} IDE2_CONFIG_DIR="$OUT/cfg" IDE2_SCRIPT="$OUT/script.txt" \
  /usr/bin/timeout ${QA_TIMEOUT:-100} "$ROOT/target/debug/ide2" . 2>&1) | sed 's/\x1b\[[0-9;]*m//g' > "$OUT/log.txt" || true
echo "OUT $OUT"
# A server installed despite the setting would be a bug; never keep one.
[ -d "$OUT/cfg/lsp-servers" ] && [ ! -L "$OUT/cfg/lsp-servers" ] && echo "WARNING: a language server was installed" && rm -rf "$OUT/cfg/lsp-servers"
grep -E "^(SCRIPT|STATE (outline|outline_panel|crumbs|symbols_picker|syntax_folds|folds|calls|outline copied|editor|toast|perf)|BUF|PERF)|panicked|ERROR" "$OUT/log.txt" || true
