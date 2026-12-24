#!/bin/bash
# Retention and size limits. A workspace with 20 MB of untracked text (more
# than `timeline_max_mb`, here 16) and three saves: after a restart all three
# events must still be there (the workspace snapshot doesn't count against
# the history's limit). Then the oldest event is aged by 3 days and with
# `timeline_retention_days` = 1 a restart forgets it.
source "$(dirname "$0")/common.sh"
P="$S/prune"; rm -rf "$P"; mkdir -p "$P/proj/data" "$P/cfg"
REAL="$HOME/Library/Application Support/ide2"; ln -sfn "$REAL/lsp-servers" "$P/cfg/lsp-servers"; cp "$REAL/shell-path.txt" "$P/cfg/" 2>/dev/null
echo '{"timeline_max_mb": 16, "timeline_retention_days": 1}' > "$P/cfg/settings.json"
python3 - "$P/proj/data" <<'PY'
import random, sys
for i in range(20):
    random.seed(i)
    with open(f'{sys.argv[1]}/f{i:02}.csv', 'w') as f:
        while f.tell() < 1_000_000:
            f.write(','.join(str(random.randint(0, 99999)) for _ in range(12)) + '\n')
PY
printf 'small v0\n' > "$P/proj/small.txt"
printf 'wait 6000\ncmd open:small.txt\ncmd goto:1:0\ntext A\nkey cmd+s\nwait 3000\ntext B\nkey cmd+s\nwait 3000\ntext C\nkey cmd+s\nwait 3000\ncmd ToggleTimeline\nwait 300\ndump\nquit\n' > "$P/s1.txt"
printf 'wait 6000\ncmd ToggleTimeline\nwait 300\ndump\nquit\n' > "$P/s2.txt"
run() { (cd "$P/proj" && IDE2_BACKGROUND=1 IDE2_WINDOW_SIZE=1400x900 IDE2_CONFIG_DIR="$P/cfg" IDE2_SCRIPT="$P/$1.txt" timeout 90 "$IDE2" . 2>&1) | sed 's/\x1b\[[0-9;]*m//g' | grep -E "STATE timeline:|panic" | grep -o "events=[0-9]*\|panic.*"; }
echo "session 1 (3 saves):        $(run s1)"
echo "restart (expect 3):         $(run s2)"
F=$(ls "$P"/cfg/timeline/*/events.jsonl)
python3 - "$F" <<'PY'
import json, sys
p = sys.argv[1]; rows = [json.loads(l) for l in open(p)]
first = min(r['id'] for r in rows if r['t'] == 'e')
for r in rows:
    if (r['t'] == 'e' and r['id'] == first) or (r['t'] == 'c' and r['ev'] == first):
        r['ts'] -= 3 * 86400000
        if 'end' in r: r['end'] -= 3 * 86400000
open(p, 'w').write(''.join(json.dumps(r) + '\n' for r in rows))
PY
echo "oldest aged 3 days (expect 2): $(run s2)"
du -sh "$P"/cfg/timeline/*
