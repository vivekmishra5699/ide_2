#!/bin/sh
# Run one threads QA script against a fresh copy of the fixture project, with
# the stub CLI (qa/claude/stub_claude.py) standing in for `claude`: no prompt
# goes to Claude. Usage: qa/threads/run.sh SCRIPT.txt [OUT_DIR]
#   OUT_DIR gets proj/ (the project copy), cfg/ (config dir), projects/ (the
#   CLI's conversation store: the stub writes there, History reads there),
#   shots/, log.txt and stub.jsonl. Scripts refer to $OUT for paths.
#   KEEP_CFG=1 keeps cfg/, proj/ and projects/ from the previous run (restart tests).
#   CLAUDE_BIN=… runs another CLI (the real one — see README).
set -e
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../.." && pwd)
W=$(cd "$ROOT/../.." && pwd)
SCRIPT=$1
OUT=${2:-$W/tmp/threads/qa-$(basename "$SCRIPT" .txt)}
mkdir -p "$OUT/cfg" "$OUT/shots"
OUT=$(cd "$OUT" && pwd)
REAL="$HOME/Library/Application Support/ide2"
[ -e "$OUT/cfg/lsp-servers" ] || ln -sfn "$REAL/lsp-servers" "$OUT/cfg/lsp-servers"
[ -e "$OUT/cfg/node" ] || ln -sfn "$REAL/node" "$OUT/cfg/node"
[ -f "$REAL/shell-path.txt" ] && cp "$REAL/shell-path.txt" "$OUT/cfg/"
if [ -z "$KEEP_CFG" ]; then
  rm -f "$OUT/cfg/settings.json" "$OUT/cfg/sessions.json" "$OUT/cfg/chat-drafts.json" "$OUT/cfg/chat-threads.json" "$OUT/cfg/workspaces.json"
  rm -rf "$OUT/cfg/timeline" "$OUT/cfg/backups" "$OUT/cfg/test-trash"
  rm -rf "$OUT/proj" "$OUT/projects"
  cp -R "${PROJ_SRC:-$HERE/project}" "$OUT/proj"
  (cd "$OUT/proj" && git init -q && git add -A && git -c user.name=qa -c user.email=qa@local commit -qm init)
  # The CLI's store: a conversation started in a terminal in this project,
  # and one of another project.
  PROJ=$(cd "$OUT/proj" && pwd -P)
  SLUG=$(printf '%s' "$PROJ" | sed 's/[^A-Za-z0-9]/-/g')
  mkdir -p "$OUT/projects/$SLUG" "$OUT/projects/-work-billing"
  sed "s#PROJ#$PROJ#g" "$HERE/fixtures/terminal-session.jsonl" > "$OUT/projects/$SLUG/term-0001.jsonl"
  sed "s#OTHER#/work/billing#g" "$HERE/fixtures/other-project.jsonl" > "$OUT/projects/-work-billing/other-0001.jsonl"
  touch -t 202611301200 "$OUT/projects/$SLUG/term-0001.jsonl" "$OUT/projects/-work-billing/other-0001.jsonl"
fi
rm -f "$OUT/stub.jsonl"
mkdir -p "$OUT/zdot"
sed "s#\$OUT#$OUT#g" "$SCRIPT" > "$OUT/script.txt"
(cd "$OUT/proj" && IDE2_BACKGROUND=1 IDE2_WINDOW_SIZE=${IDE2_WINDOW_SIZE:-1600x1000} IDE2_CONFIG_DIR="$OUT/cfg" ZDOTDIR="$OUT/zdot" \
  IDE2_CLAUDE_BIN="${CLAUDE_BIN:-$ROOT/qa/claude/stub_claude.py}" IDE2_STUB_LOG="$OUT/stub.jsonl" IDE2_CLAUDE_PROJECTS="${CLAUDE_PROJECTS:-$OUT/projects}" \
  IDE2_SCRIPT="$OUT/script.txt" \
  env $EXTRA_ENV "$W/bin/runslot" timeout ${QA_TIMEOUT:-90} "$ROOT/target/debug/ide2" "$OUT/proj" 2>&1) | sed 's/\x1b\[[0-9;]*m//g' > "$OUT/log.txt" || true
grep -E "^(SCRIPT|STATE (threads|thread\[|history|chatx (queue|awake)|chat:|external))|panicked" "$OUT/log.txt" || true
