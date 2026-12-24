#!/bin/bash
# The zsh shim must be invisible: run the same commands in an IDE terminal
# of this build and of BASE (a build without the Timeline; optional) with a
# realistic user zsh config (fake ZDOTDIR / HOME in $QA_DIR), and diff what
# the terminal shows. Expected difference: only `__ide2_precmd` /
# `__ide2_preexec` existing in the shell. Also runs: shell integration off,
# an XDG-style config (~/.zshenv sets ZDOTDIR) and bash as $SHELL.
source "$(dirname "$0")/common.sh"
Z="$S/zsh"; rm -rf "$Z"; mkdir -p "$Z/zuser" "$Z/home" "$Z/xdg/.config/zsh" "$Z/proj" "$Z/out"
echo 'export QA_ZSHENV=1' > "$Z/zuser/.zshenv"; echo 'export QA_ZPROFILE=1' > "$Z/zuser/.zprofile"
cat > "$Z/zuser/.zshrc" <<'R'
export QA_RC_COUNT=$(( ${QA_RC_COUNT:-0} + 1 ))
alias ll='ls -ld'
qafunc() { echo "qafunc ran $1"; }
PROMPT='qa-prompt %1~ %# '
precmd() { true; }
R
cp "$Z/zuser/".z* "$Z/home/"; echo 'PROMPT="home-prompt %1~ %# "' >> "$Z/home/.zshrc"
echo 'ZDOTDIR=$HOME/.config/zsh; export QA_ZSHENV=1' > "$Z/xdg/.zshenv"; cp "$Z/zuser/.zshrc" "$Z/xdg/.config/zsh/"
echo hi > "$Z/proj/a.txt"
sed "s#@S@#$Z/out#g" "$HERE/shell.txt" > "$Z/script.txt"
one() { # TAG BIN [env…]
  local tag=$1 bin=$2; shift 2; local cfg="$Z/cfg-$tag"; rm -rf "$cfg"; mkdir -p "$cfg"
  local REAL="$HOME/Library/Application Support/ide2"; ln -sfn "$REAL/lsp-servers" "$cfg/lsp-servers"; cp "$REAL/shell-path.txt" "$cfg/" 2>/dev/null
  [ -n "$SETTINGS" ] && echo "$SETTINGS" > "$cfg/settings.json"
  (cd "$Z/proj" && env -u ZDOTDIR "$@" IDE2_BACKGROUND=1 IDE2_WINDOW_SIZE=1400x900 IDE2_CONFIG_DIR="$cfg" IDE2_SCRIPT="$Z/script.txt" timeout 90 "$bin" . 2>&1) \
    | sed 's/\x1b\[[0-9;]*m//g' | grep -E "^TERM|panic|SCRIPT !" | grep -v "^TERM cursor" | sed "s#$Z#\$Z#g" > "$Z/out/$tag.txt"
}
one new-zd "$IDE2" ZDOTDIR="$Z/zuser"; one new-home "$IDE2" HOME="$Z/home"; one new-xdg "$IDE2" HOME="$Z/xdg"
SETTINGS='{"timeline_shell_integration": false}' one new-off "$IDE2" HOME="$Z/home"
one new-bash "$IDE2" HOME="$Z/home" SHELL=/bin/bash
if [ -n "$BASE" ]; then
  one base-zd "$BASE" ZDOTDIR="$Z/zuser"; one base-home "$BASE" HOME="$Z/home"; one base-xdg "$BASE" HOME="$Z/xdg"
  for t in zd home xdg; do echo "=== diff base-$t new-$t"; diff "$Z/out/base-$t.txt" "$Z/out/new-$t.txt"; done
fi
echo "=== new-zd"; cat "$Z/out/new-zd.txt"; echo "=== new-off (no hook functions)"; grep -A1 "whence" "$Z/out/new-off.txt"; echo "=== bash"; cat "$Z/out/new-bash.txt"
