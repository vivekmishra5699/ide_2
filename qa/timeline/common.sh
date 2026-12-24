# Shared by the Timeline QA scripts. QA_DIR: scratch folder (project, config,
# logs, screenshots); IDE2: the binary (default: this checkout's debug build).
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$HERE/../.." && pwd)"
S="${QA_DIR:-/tmp/ide2-qa-timeline}"
IDE2="${IDE2:-$ROOT/target/debug/ide2}"
mkdir -p "$S/shots" "$S/zdot"

# A fresh project (a git repo with a few files) and config dir.
qa_setup() {
  rm -rf "$S/proj" "$S/cfg"
  mkdir -p "$S/proj/src" "$S/cfg"
  local REAL="$HOME/Library/Application Support/ide2"
  ln -sfn "$REAL/lsp-servers" "$S/cfg/lsp-servers"; ln -sfn "$REAL/node" "$S/cfg/node"; cp "$REAL/shell-path.txt" "$S/cfg/" 2>/dev/null
  # Debug adapters for sC (js-debug) from a folder that has them, so nothing
  # is downloaded: DEBUG_TOOLS=<dir with js-debug/>.
  [ -n "$DEBUG_TOOLS" ] && ln -sfn "$DEBUG_TOOLS" "$S/cfg/tools"
  printf 'def greet(name):\n    return f"Hello, {name}!"\n\n\nif __name__ == "__main__":\n    print(greet("world"))\n' > "$S/proj/app.py"
  printf 'def add(a, b):\n    return a + b\n' > "$S/proj/src/util.py"
  printf 'Shopping list\n- milk\n- eggs\n' > "$S/proj/notes.txt"
  printf '# Demo project\n\nA tiny project for the Timeline QA.\n' > "$S/proj/README.md"
  printf '__pycache__/\n' > "$S/proj/.gitignore"
  (cd "$S/proj" && git init -q && git add -A && git -c user.name=qa -c user.email=qa@local commit -qm initial)
}

# Run one script (`@S@` in it is replaced by the scratch folder). Terminals
# get an empty zsh config (ZDOTDIR) so the user's history isn't touched.
qa_run() {
  local script="$S/$(basename "$1")"
  sed "s#@S@#$S#g" "$1" > "$script"
  (cd "$S/proj" && env ZDOTDIR="$S/zdot" IDE2_BACKGROUND=1 IDE2_WINDOW_SIZE=1400x900 IDE2_CONFIG_DIR="$S/cfg" IDE2_SCRIPT="$script" \
    timeout "${TMO:-150}" "$IDE2" . 2>&1) | sed 's/\x1b\[[0-9;]*m//g'
}
