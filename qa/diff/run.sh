#!/bin/sh
# Run one diff-view QA script against a fresh scratch repository made from
# qa/diff/project. Usage: qa/diff/run.sh SCRIPT.txt [OUT_DIR]
#   OUT_DIR (default $W/tmp/diff/qa-NAME, else $TMPDIR) gets the repository
#   (proj/), a bare remote (remote.git), the config dir (cfg/, fresh each
#   run: hot exit would bring the last run's edits back), screenshots
#   (shots/) and the log (log.txt).
#   SCRIPT.setup.sh (if present) runs in proj/ before the app starts;
#   SCRIPT.check.sh runs after it and prints CHECK lines from `git`.
# Scripts refer to $OUT for paths; it is substituted before the run.
# Git never sees the owner's config: GIT_CONFIG_GLOBAL points at a scratch
# file and system config is off. The app runs through $W/bin/runslot when
# it exists (the shared test semaphore), always in the background.
set -e
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../.." && pwd)
SCRIPT=$(cd "$(dirname "$1")" && pwd)/$(basename "$1")
BASE=${SCRIPT%.txt}
NAME=$(basename "$BASE")
W=${W:-$ROOT/../..}
if [ -d "$W/tmp" ]; then DEF="$W/tmp/diff/qa-$NAME"; else DEF="${TMPDIR:-/tmp}/ide2-diff-qa-$NAME"; fi
OUT=${2:-$DEF}
rm -rf "$OUT/proj" "$OUT/remote.git" "$OUT/shots" "$OUT/zdot" "$OUT/cfg"
mkdir -p "$OUT/cfg" "$OUT/shots" "$OUT/zdot"
OUT=$(cd "$OUT" && pwd)
# SCRIPT.env: extra environment (IDE2_WINDOW_SIZE, IDE2_PERF, DIFF_SETTINGS
# = more settings.json entries, IDE2_CLAUDE_BIN…).
[ -f "$BASE.env" ] && { set -a; . "$BASE.env"; set +a; }
REAL="$HOME/Library/Application Support/ide2"
[ -f "$REAL/shell-path.txt" ] && cp "$REAL/shell-path.txt" "$OUT/cfg/"
# No language servers are needed (none linked, none installed).
printf '{"lsp_auto_install":false,"minimap":true,"theme":"midnight"%s}\n' "${DIFF_SETTINGS:-}" > "$OUT/cfg/settings.json"
export GIT_CONFIG_GLOBAL="$OUT/gitconfig"
export GIT_CONFIG_NOSYSTEM=1
printf '[user]\n\tname = QA\n\temail = qa@local\n[init]\n\tdefaultBranch = main\n[commit]\n\tgpgsign = false\n' > "$GIT_CONFIG_GLOBAL"
cp -R "$HERE/project" "$OUT/proj"
(cd "$OUT/proj" && git init -q && git add -A && git commit -qm "Initial import")
git init -q --bare "$OUT/remote.git"
(cd "$OUT/proj" && git remote add origin "$OUT/remote.git")
export OUT
[ -f "$BASE.setup.sh" ] && (cd "$OUT/proj" && sh "$BASE.setup.sh")
sed "s#\$OUT#$OUT#g" "$SCRIPT" > "$OUT/script.txt"
RUN=""
[ -x "$W/bin/runslot" ] && RUN="$W/bin/runslot"
(cd "$OUT/proj" && $RUN env ZDOTDIR="$OUT/zdot" IDE2_BACKGROUND=1 IDE2_WINDOW_SIZE=${IDE2_WINDOW_SIZE:-1400x900} IDE2_CONFIG_DIR="$OUT/cfg" \
  IDE2_SCRIPT="$OUT/script.txt" timeout ${QA_TIMEOUT:-90} "$ROOT/target/debug/ide2" . 2>&1) | sed 's/\x1b\[[0-9;]*m//g' > "$OUT/log.txt" || true
grep -E "^(SCRIPT|STATE (diff|hunks|tabs|editor|groups|external|blame)|BUF|PERF|FRAME)|perf\[|toasts=|panicked|ERROR" "$OUT/log.txt" | sed -E 's/^STATE workspace: .*toasts=/TOASTS /; s/ encoding=.*//' || true
[ -f "$BASE.check.sh" ] && (cd "$OUT/proj" && sh "$BASE.check.sh")
exit 0
