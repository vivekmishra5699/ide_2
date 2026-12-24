#!/bin/bash
# Resource Meter QA: builds a small TypeScript + Python project, a config
# folder (language servers linked from the real one, two fixture
# extensions), and runs the scripts against the real app in the background.
#
#   qa/resources/run.sh SCRATCH_DIR [SCRIPT…]     (default: every script)
#
# Each run prints the meter's STATE lines next to what `footprint` and `ps`
# say about the same pids, and "process gone" for every pid that left the
# meter. Screenshots land in SCRATCH_DIR/shots.
set -e
QA="$(cd "$(dirname "$0")" && pwd)"
WT="$(cd "$QA/../.." && pwd)"
BIN="$WT/target/debug/ide2"
S="${1:?usage: run.sh SCRATCH_DIR [script.txt…]}"; shift
REAL="$HOME/Library/Application Support/ide2"
mkdir -p "$S/proj/src" "$S/cfg" "$S/cfg-ext/extensions/vsx" "$S/shots" "$S/logs" "$S/scripts"
# Debug adapters (07) come from $DEBUG_TOOLS; a test never installs one.
DEBUG_TOOLS=${DEBUG_TOOLS:-$REAL/tools}
for c in cfg cfg-ext; do
  ln -sfn "$REAL/lsp-servers" "$S/$c/lsp-servers"; ln -sfn "$REAL/node" "$S/$c/node"; cp "$REAL/shell-path.txt" "$S/$c/" 2>/dev/null || true
  [ -d "$DEBUG_TOOLS/py" ] && { rm -rf "$S/$c/tools"; ln -sfn "$DEBUG_TOOLS" "$S/$c/tools"; }
  echo '{"introSeen":true}' > "$S/$c/resource-meter.json"
done
rm -rf "$S/cfg-ext/extensions/vsx/"ide2test.* "$S/cfg-ext/extensions/state.json"
cp -R "$WT/crates/exthost/tests/fixtures/costly" "$S/cfg-ext/extensions/vsx/ide2test.costly-0.1.0"
cp -R "$WT/crates/exthost/tests/fixtures/quiet" "$S/cfg-ext/extensions/vsx/ide2test.quiet-0.1.0"
cd "$S/proj"
[ -d .git ] || git init -q
cat > tsconfig.json <<'X'
{ "compilerOptions": { "target": "es2020", "module": "commonjs", "strict": true }, "include": ["src"] }
X
cat > src/app.ts <<'X'
export interface User {
  name: string;
  age: number;
}

export function greet(user: User): string {
  return `Hello, ${user.name}`;
}

const u: User = { name: "Ada", age: 36 };
console.log(greet(u));

const wrong: number = "not a number";
X
cat > src/util.ts <<'X'
import { greet, User } from "./app";

export function many(users: User[]): string[] {
  return users.map(greet);
}
X
cat > main.py <<'X'
import os


def area(width: float, height: float) -> float:
    """Area of a rectangle."""
    return width * height


class Box:
    def __init__(self, w: float, h: float):
        self.w = w
        self.h = h

    def size(self) -> float:
        return area(self.w, self.h)


print(Box(2, 3).size(), os.getcwd())
X
cat > server.js <<'X'
// A long-lived child process for the terminal test: a tiny HTTP server.
const http = require('http');
const big = Buffer.alloc(30 * 1024 * 1024, 1); // hold some memory
http.createServer((req, res) => res.end('ok ' + big.length)).listen(5199, () => console.log('listening on http://localhost:5199'));
X
printf 'some notes\nTODO later\n' > notes.txt
cd "$QA"
scripts=("$@")
[ ${#scripts[@]} -eq 0 ] && scripts=([0-9][0-9]_*.txt)
for f in "${scripts[@]}"; do
  name="$(basename "$f" .txt)"
  sed "s#@OUT@#$S/shots#g" "$QA/$name.txt" > "$S/scripts/$name.txt"
  cfg="$S/cfg"; extra=()
  case "$name" in
    04_extensions|11_host_restart) cfg="$S/cfg-ext" ;;
    03_hibernate) extra=(IDE2_HIBERNATE_SECS=8) ;;
    09_intro_light) rm -f "$S/cfg/resource-meter.json" ;;
    07_debug) if ! ls -d "$DEBUG_TOOLS"/py/lib/python3*/site-packages/debugpy >/dev/null 2>&1; then echo "=== $name skipped: no debugpy in \$DEBUG_TOOLS"; continue; fi ;;
  esac
  echo "=== $name"
  python3 "$QA/verify.py" "$BIN" "$S/proj" "$cfg" "$S/scripts/$name.txt" "$S/logs/$name.log" "${extra[@]}"
done
