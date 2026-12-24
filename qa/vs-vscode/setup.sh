#!/bin/bash
# Prepare what the comparison opens, in $WORK: zod at a fixed commit, a 36 MB log
# that is the same every time, and the helper that reads CPU time.
set -euo pipefail
: "${WORK:?set WORK to a scratch folder}"; HERE="$(cd "$(dirname "$0")" && pwd)"; mkdir -p "$WORK"
cc -O2 -o "$WORK/pcpu" "$HERE/pcpu.c"
if [ ! -d "$WORK/zod/.git" ]; then
  git init -q "$WORK/zod"
  git -C "$WORK/zod" fetch -q --depth 1 https://github.com/colinhacks/zod.git 43ef1883df72bf73116cd49c5f9e5be057a6ced1
  git -C "$WORK/zod" checkout -q FETCH_HEAD
fi
[ -f "$WORK/huge.log" ] || python3 - "$WORK/huge.log" <<'P'
import random, sys
r = random.Random(42)
with open(sys.argv[1], 'w') as f:
    for i in range(400000):
        f.write(f"2026-11-18T10:{i % 60:02d}:00Z INFO request id={i} path=/api/v1/items/{r.randint(1, 99999)} status=200 dur={r.random():.4f}\n")
P
echo "ready: $WORK"
