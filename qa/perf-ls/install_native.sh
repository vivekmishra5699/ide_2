#!/bin/bash
# typescript_server = native in a project without TypeScript 7: the IDE
# installs the native server into its own (here: a fresh, empty) language
# server folder on first use, then serves the file with it.
#   qa/perf-ls/install_native.sh SCRATCH_DIR
set -e
QA="$(cd "$(dirname "$0")" && pwd)"; WT="$(cd "$QA/../.." && pwd)"; BIN="${BIN:-$WT/target/debug/ide2}"
S="${1:?usage: install_native.sh SCRATCH_DIR}"; P="$S/plain-ts"; C="$S/cfg-install"
rm -rf "$P" "$C"; mkdir -p "$P/src" "$C/lsp-servers" "$S/logs"
REAL="$HOME/Library/Application Support/ide2"
ln -sfn "$REAL/node" "$C/node"; cp "$REAL/shell-path.txt" "$C/"
echo '{"typescript_server":"native"}' > "$C/settings.json"
echo '{ "compilerOptions": { "strict": true }, "include": ["src"] }' > "$P/tsconfig.json"
printf 'export function twice(n: number): number {\n  return n * 2\n}\nconst s: string = twice(2)\n' > "$P/src/a.ts"
printf 'wait 1000\ncmd open:src/a.ts\nwait 45000\ndump\ncmd goto:4:20\ncmd ShowHover\nwait 2000\ndump\nquit\n' > "$S/logs/install.script"
(cd "$P" && IDE2_LOG=info IDE2_BACKGROUND=1 IDE2_WINDOW_SIZE=1400x900 IDE2_CONFIG_DIR="$C" IDE2_SCRIPT="$S/logs/install.script" timeout 120 "$BIN" . > "$S/logs/install.log" 2>&1) || true
sed 's/\x1b\[[0-9;]*m//g' "$S/logs/install.log" | grep -E "nstall|STATE (lsp|diag|hover)|language server ready|Language server failed" | cut -c1-250
ls "$C/lsp-servers/npm/node_modules/@typescript/" 2>&1
