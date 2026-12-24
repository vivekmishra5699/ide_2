#!/bin/sh
# Screenshots of the new surfaces (04_surfaces.txt) at 1400×900 and
# 1280×800, and the activity bar at the minimum window height (880×520).
# Usage: qa/app/surfaces.sh OUT_DIR   (prefix with …/bin/runslot)
HERE=$(cd "$(dirname "$0")" && pwd)
OUT=$1
for size in 1400x900 1280x800; do
  O="$OUT/$size"
  mkdir -p "$O/cfg"
  rm -rf "$O/proj" "$O/cfg/sessions.json" "$O/cfg/chat-threads.json" "$O/cfg/backups"
  echo '{"lsp_auto_install": false}' > "$O/cfg/settings.json"
  cp -R "$HERE/../tests/project" "$O/proj"
  (cd "$O/proj" && git init -q && git add -A && git -c user.name=qa -c user.email=qa@local commit -qm init)
  printf '\n// a change for the diff views\nexport const VERSION = 2;\n' >> "$O/proj/src/calc.js"
  KEEP_CFG=1 IDE2_WINDOW_SIZE=$size QA_TIMEOUT=110 "$HERE/run.sh" "$HERE/04_surfaces.txt" "$O" > /dev/null
  grep -E "panicked|SCRIPT !" "$O/log.txt"
done
O="$OUT/880x520"; mkdir -p "$O"
printf 'wait 1500\ncmd open:main.py\nwait 600\nshot $OUT/shots/s14_activity_min_height.png\nzones\nquit\n' > "$O/act.txt"
IDE2_WINDOW_SIZE=880x520 "$HERE/run.sh" "$O/act.txt" "$O" > /dev/null
ls "$OUT"/*/shots/
