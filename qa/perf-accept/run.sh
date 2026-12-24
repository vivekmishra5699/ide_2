#!/bin/bash
# run.sh NAME PROJDIR SCRIPT [SETTINGS_JSON]  -> $S/runs/NAME/log.txt
# Fresh config dir each run unless KEEPCFG=1. BIN overrides the binary.
S=${OUT:?set OUT to a scratch dir}
WT="$(cd "$(dirname "$0")/../.." && pwd)"
BIN=${BIN:-$WT/target/debug/ide2}
D=$S/runs/$1; mkdir -p $D
CFG=${CFG:-$D/cfg}
if [ -z "$KEEPCFG" ]; then rm -rf $CFG; fi
mkdir -p $CFG $D/zdot
REAL="$HOME/Library/Application Support/ide2"
if [ -z "$NOSRV" ]; then ln -sfn "$REAL/lsp-servers" $CFG/lsp-servers; ln -sfn "$REAL/node" $CFG/node; cp "$REAL/shell-path.txt" $CFG/ 2>/dev/null; fi
if [ -n "$NOSRV" ]; then export PATH=/usr/bin:/bin IDE2_NO_SHELL_ENV=1; fi
if [ -n "$4" ]; then echo "$4" > $CFG/settings.json; fi
cp "$3" $D/script.txt
(cd "$2" && ZDOTDIR=$D/zdot IDE2_EVENT_TRACE=1 IDE2_GPU_TRACE=${GPU:-1} IDE2_LOG=${LOG:-info} IDE2_BACKGROUND=1 IDE2_WINDOW_SIZE=${SIZE:-1400x900} IDE2_CONFIG_DIR=$CFG IDE2_SCRIPT=$D/script.txt /usr/bin/timeout ${TO:-120} $BIN . ${EXTRA} > $D/log.txt 2>&1)
echo "exit=$? log=$D/log.txt"
