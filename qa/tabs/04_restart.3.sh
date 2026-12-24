# A frame on a screen that is no longer there.
python3 -I - "$T/cfg/workspaces.json" <<'PY'
import json, sys
p = sys.argv[1]
d = json.load(open(p))
for w in d["workspaces"].values():
    w["window"] = {"x": 6000.0, "y": 4000.0, "w": 1100.0, "h": 700.0, "fullscreen": False, "maximized": False}
json.dump(d, open(p, "w"))
PY
