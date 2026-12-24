# The session format from before panes: two groups side by side and one
# ratio, no tree.
python3 - "$T/cfg/workspaces.json" <<'PY'
import json, sys
p = sys.argv[1]
d = json.load(open(p))
for w in d["workspaces"].values():
    lay = w["layout"]
    root = [t for t in lay["tabs"]][0]["path"].rsplit("/", 1)[0]
    lay.pop("tree", None)
    lay.pop("zoom", None)
    lay["groups"] = 2
    lay["ratio"] = 0.3
    lay["tabs"] = [
        {"path": root + "/alpha.conf", "group": 0, "pinned": False, "preview": False},
        {"path": root + "/notes.conf", "group": 0, "pinned": False, "preview": False},
        {"path": root + "/beta.conf", "group": 1, "pinned": True, "preview": False},
    ]
    lay["active"] = 2
    lay["group_active"] = [1, 2]
json.dump(d, open(p, "w"))
PY
rm -rf "$T/cfg/backups"
