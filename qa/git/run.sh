#!/bin/sh
# Run one git QA script against a fresh scratch repository made from
# qa/git/project. Usage: qa/git/run.sh SCRIPT.txt [OUT_DIR]
#   OUT_DIR (default $TMPDIR/ide2-git-qa) gets the repository (proj/), a
#   bare remote (remote.git), the config dir (cfg/), screenshots (shots/)
#   and the log (log.txt).
#   SCRIPT.setup.sh (if present) runs in proj/ before the app starts;
#   SCRIPT.check.sh runs after it and prints CHECK lines from `git`.
# Scripts refer to $OUT for paths; it is substituted before the run.
# Git never sees the owner's config: GIT_CONFIG_GLOBAL points at a scratch
# file, system config is off, signing uses a stub gpg program.
set -e
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../.." && pwd)
SCRIPT=$(cd "$(dirname "$1")" && pwd)/$(basename "$1")
BASE=${SCRIPT%.txt}
OUT=${2:-${TMPDIR:-/tmp}/ide2-git-qa}
rm -rf "$OUT/proj" "$OUT/remote.git" "$OUT/other" "$OUT/shots" "$OUT/zdot"
mkdir -p "$OUT/cfg" "$OUT/shots" "$OUT/zdot"
REAL="$HOME/Library/Application Support/ide2"
[ -f "$REAL/shell-path.txt" ] && cp "$REAL/shell-path.txt" "$OUT/cfg/"
# No language servers are needed here (none linked, none installed): keep
# runs light.
printf '{"lsp_auto_install":false,"minimap":true,"theme":"midnight"}\n' > "$OUT/cfg/settings.json"
export GIT_CONFIG_GLOBAL="$OUT/gitconfig"
export GIT_CONFIG_NOSYSTEM=1
printf '[user]\n\tname = QA\n\temail = qa@local\n[init]\n\tdefaultBranch = main\n[commit]\n\tgpgsign = false\n' > "$GIT_CONFIG_GLOBAL"
cp -R "$HERE/project" "$OUT/proj"
(cd "$OUT/proj" && git init -q && git add -A && git commit -qm "Initial import")
git init -q --bare "$OUT/remote.git"
(cd "$OUT/proj" && git remote add origin "$OUT/remote.git")
export OUT
[ -f "$BASE.setup.sh" ] && (cd "$OUT/proj" && sh "$BASE.setup.sh")
# SCRIPT.env: extra environment for the app (IDE2_TEST_CONFIRM=no…).
[ -f "$BASE.env" ] && { set -a; . "$BASE.env"; set +a; }
sed "s#\$OUT#$OUT#g" "$SCRIPT" > "$OUT/script.txt"
(cd "$OUT/proj" && ZDOTDIR="$OUT/zdot" IDE2_BACKGROUND=1 IDE2_WINDOW_SIZE=${IDE2_WINDOW_SIZE:-1400x900} IDE2_CONFIG_DIR="$OUT/cfg" \
  IDE2_CLAUDE_BIN=${IDE2_CLAUDE_BIN:-$HERE/stub-claude.sh} IDE2_SCRIPT="$OUT/script.txt" \
  timeout ${QA_TIMEOUT:-90} "$ROOT/target/debug/ide2" . 2>&1) | sed 's/\x1b\[[0-9;]*m//g' > "$OUT/log.txt" || true
grep -E "^(SCRIPT|STATE (gitpanel|hunks|editor|git:|external)|BUF|GITOUT)|toasts=|panicked|ERROR" "$OUT/log.txt" | sed -E 's/^STATE workspace: .*toasts=/TOASTS /; s/ encoding=.*//' || true
[ -f "$BASE.check.sh" ] && (cd "$OUT/proj" && sh "$BASE.check.sh")
exit 0
