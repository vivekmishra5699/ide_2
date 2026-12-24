#!/usr/bin/env bash
# Run one qa/perf scenario against the optimised build and print its timing lines.
#
#   qa/perf/run.sh SCRIPT.txt PROJECT_DIR [OUT_DIR]
#
# SCRIPT.txt is an IDE2_SCRIPT file; `@IN@` in it is replaced by $IN (the
# folder gen.py wrote, default ../../agents/perf-speed relative to nothing —
# set IN), `@OUT@` by OUT_DIR. Prints `perf[...]` (renderer CPU per frame),
# `busy[...]` (all UI-thread work per frame: input handling + events + frame),
# `stall[...]` (one handler over IDE2_STALL_MS, default 50 ms), `TIMING ...`
# and `STATE ...` lines. Env: IDE2_BIN (default target/profiling/ide2),
# SIZE (window, default 1920x1080), LSP=1 to keep language servers (default:
# off, so measurements are of the editor alone), TIMEOUT (default 120 s).
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
SCRIPT="$1"; PROJ="$2"; OUT="${3:-${TMPDIR:-/tmp}/ide2-qa-perf}"
BIN="${IDE2_BIN:-$ROOT/target/profiling/ide2}"
IN="${IN:-$OUT/../files}"
mkdir -p "$OUT/cfg" "$OUT/zdot"
REAL="$HOME/Library/Application Support/ide2"
rm -f "$OUT/cfg/lsp-servers" "$OUT/cfg/node"
if [ "${LSP:-0}" = 1 ]; then
  ln -sfn "$REAL/lsp-servers" "$OUT/cfg/lsp-servers"; ln -sfn "$REAL/node" "$OUT/cfg/node"
  cp "$REAL/shell-path.txt" "$OUT/cfg/"
  printf '{ "lsp_auto_install": false }\n' > "$OUT/cfg/settings.json"
else
  # No language servers (none installed, none on PATH, no auto-install):
  # these runs measure the editor itself; LSP=1 keeps the real ones.
  printf '/usr/bin:/bin:/usr/sbin:/sbin\n' > "$OUT/cfg/shell-path.txt"
  printf '{ "lsp_auto_install": false }\n' > "$OUT/cfg/settings.json"
fi
sed -e "s#@OUT@#$OUT#g" -e "s#@IN@#$IN#g" "$SCRIPT" | grep -v '^#' > "$OUT/script.txt"
(cd "$PROJ" && ZDOTDIR="$OUT/zdot" IDE2_PERF=1 IDE2_BACKGROUND=1 IDE2_WINDOW_SIZE="${SIZE:-1920x1080}" \
  IDE2_CONFIG_DIR="$OUT/cfg" IDE2_SCRIPT="$OUT/script.txt" IDE2_LOG="${IDE2_LOG:-info}" \
  timeout "${TIMEOUT:-120}" "$BIN" . 2>&1) | sed 's/\x1b\[[0-9;]*m//g' > "$OUT/log.txt" || true
grep -E '^(perf|busy|stall)\[|TIMING|^STATE|first frame presented|SCRIPT !|panicked' "$OUT/log.txt" || true
