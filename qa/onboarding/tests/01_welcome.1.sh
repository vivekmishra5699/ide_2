# Recent folders, one of them gone.
mkdir -p "$OUT/projects/storefront" "$OUT/projects/api-server" "$OUT/projects/notes"
python3 - "$CFG/workspaces.json" "$OUT/projects" <<'PY'
import json, sys
p = sys.argv[2]
names = ["storefront", "api-server", "gone-project", "notes"]
json.dump({"recent": [{"path": f"{p}/{n}", "opened": 1790000000 - i} for i, n in enumerate(names)]}, open(sys.argv[1], "w"))
PY
