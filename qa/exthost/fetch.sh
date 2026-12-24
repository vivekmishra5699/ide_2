#!/bin/sh
# Download the target extensions from open-vsx.org and unpack each one's
# `extension/` folder into EXTS_DIR/<id>-<version>/ (what run.sh, measure.sh
# and idle.py copy into their test config dirs). Nothing is installed into
# the real config.
#   qa/exthost/fetch.sh EXTS_DIR [publisher/name …]
set -e
DEST=${1:?usage: fetch.sh EXTS_DIR [publisher/name …]}
shift
[ $# -eq 0 ] && set -- dbaeumer/vscode-eslint esbenp/prettier-vscode bradlc/vscode-tailwindcss Vue/volar formulahendry/auto-rename-tag streetsidesoftware/code-spell-checker
mkdir -p "$DEST"
DL=$(mktemp -d)
for id in "$@"; do
  n=$(echo "$id" | tr / .)
  mkdir -p "$DL/$n"
  curl -sfL --max-time 30 "https://open-vsx.org/api/$id" -o "$DL/$n/meta.json"
  url=$(python3 -I -c "import json,sys;print(json.load(open(sys.argv[1]))['files']['download'])" "$DL/$n/meta.json")
  ver=$(python3 -I -c "import json,sys;print(json.load(open(sys.argv[1]))['version'])" "$DL/$n/meta.json")
  curl -sfL --max-time 180 "$url" -o "$DL/$n/pkg.vsix"
  rm -rf "$DEST/$n-$ver" "$DL/$n/x"
  mkdir -p "$DL/$n/x"
  (cd "$DL/$n/x" && unzip -q ../pkg.vsix 'extension/*')
  mv "$DL/$n/x/extension" "$DEST/$n-$ver"
  echo "$n $ver"
done
rm -rf "$DL"
