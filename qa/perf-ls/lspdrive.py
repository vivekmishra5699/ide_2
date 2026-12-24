#!/usr/bin/env python3
"""Drive one language server like the editor does and time it.

Usage: lspdrive.py CONFIG.json
CONFIG: {cmd:[...], env:{}, root, file, lang, init:{}, settings:{}, push:bool,
         at:{hover:[l,c], complete:[l,c], define:[l,c]}, settle:secs,
         probe_after_diag: bool}
Prints one JSON line: timings (ms from spawn) and the footprint of the
server's process tree after `settle` seconds.
"""
import json, os, subprocess, sys, threading, time, re

cfg = json.load(open(sys.argv[1]))
root = cfg["root"]
path = os.path.join(root, cfg["file"])
uri = "file://" + path
text = open(path).read()
env = dict(os.environ)
env.update(cfg.get("env", {}))
t0 = time.time()
p = subprocess.Popen(cfg["cmd"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, cwd=root, env=env)
ms = lambda: round((time.time() - t0) * 1000)
lock = threading.Lock()
pending = {}
events = {}
diag_counts = []
nid = [0]


def send(obj):
    b = json.dumps(obj).encode()
    with lock:
        p.stdin.write(b"Content-Length: %d\r\n\r\n" % len(b) + b)
        p.stdin.flush()


def request(method, params, name=None):
    nid[0] += 1
    i = nid[0]
    ev = threading.Event()
    pending[i] = [ev, None, name or method, ms()]
    send({"jsonrpc": "2.0", "id": i, "method": method, "params": params})
    return i, ev


def notify(method, params):
    send({"jsonrpc": "2.0", "method": method, "params": params})


def section(settings, sec):
    if not sec:
        return settings
    v = settings
    for part in sec.split("."):
        if isinstance(v, dict) and part in v:
            v = v[part]
        else:
            return None
    return v


def reader():
    f = p.stdout
    while True:
        line = f.readline()
        if not line:
            return
        n = None
        while line.strip():
            m = re.match(rb"Content-Length: (\d+)", line)
            if m:
                n = int(m.group(1))
            line = f.readline()
        if n is None:
            continue
        msg = json.loads(f.read(n))
        if "id" in msg and "method" in msg:
            m = msg["method"]
            res = None
            if m == "workspace/configuration":
                res = [section(cfg.get("settings", {}), it.get("section", "")) for it in msg["params"].get("items", [])]
            send({"jsonrpc": "2.0", "id": msg["id"], "result": res})
        elif "id" in msg:
            e = pending.get(msg["id"])
            if e:
                e[1] = msg
                events.setdefault(e[2], ms() - 0)
                e.append(ms())
                e[0].set()
        else:
            m = msg.get("method")
            if m == "textDocument/publishDiagnostics" and msg["params"]["uri"] == uri:
                d = msg["params"]["diagnostics"]
                diag_counts.append((ms(), len(d)))
                events.setdefault("first_diag", ms())
                if d:
                    events.setdefault("first_nonempty_diag", ms())


threading.Thread(target=reader, daemon=True).start()


def tree_pids(pid):
    out = [pid]
    kids = subprocess.run(["pgrep", "-P", str(pid)], capture_output=True, text=True).stdout.split()
    for k in kids:
        out += tree_pids(int(k))
    return out

caps = json.load(open(os.path.join(os.path.dirname(__file__), "caps.json")))
i, ev = request("initialize", {"processId": os.getpid(), "rootUri": "file://" + root, "rootPath": root,
                               "workspaceFolders": [{"uri": "file://" + root, "name": os.path.basename(root)}],
                               "initializationOptions": cfg.get("init"), "capabilities": caps}, "initialize")
ev.wait(120)
init_ms = ms()
notify("initialized", {})
if cfg.get("push"):
    notify("workspace/didChangeConfiguration", {"settings": cfg.get("settings", {})})
notify("textDocument/didOpen", {"textDocument": {"uri": uri, "languageId": cfg["lang"], "version": 0, "text": text}})
open_ms = ms()
at = cfg.get("at", {})
res = {}


def tdp(lc):
    return {"textDocument": {"uri": uri}, "position": {"line": lc[0], "character": lc[1]}}


probes = []
if cfg.get("probe_after_diag"):
    while "first_diag" not in events and ms() < 60000:
        time.sleep(0.01)
for name, method in (("hover", "textDocument/hover"), ("complete", "textDocument/completion"), ("define", "textDocument/definition")):
    if name in at:
        probes.append((name, request(method, tdp(at[name]), name)))
for name, (i, ev) in probes:
    ev.wait(60)
    e = pending[i]
    r = e[1] or {}
    result = r.get("result")
    if name == "complete":
        items = result.get("items", []) if isinstance(result, dict) else (result or [])
        res[name] = {"ms": e[4] - e[3] if len(e) > 4 else None, "items": len(items)}
    elif name == "hover":
        res[name] = {"ms": e[4] - e[3] if len(e) > 4 else None, "ok": bool(result), "text": json.dumps(result)[:80] if result else None}
    else:
        res[name] = {"ms": e[4] - e[3] if len(e) > 4 else None, "ok": bool(result), "res": json.dumps(result)[:100] if result else None}
# Extra checks once settled.
settle = cfg.get("settle", 20)
track = []
nxt = 0
while ms() < settle * 1000:
    if cfg.get("track") and ms() >= nxt:
        nxt = ms() + cfg["track"] * 1000
        tot = 0
        for pid in tree_pids(p.pid):
            o = subprocess.run(["footprint", "-p", str(pid)], capture_output=True, text=True).stdout
            m = re.search(r"phys_footprint:\s+([\d.]+)\s+(\w+)", o)
            if m:
                tot += float(m.group(1)) * {"KB": 1 / 1024, "MB": 1, "GB": 1024, "B": 1 / 1048576}.get(m.group(2), 1)
        track.append((round(ms() / 1000), round(tot)))
    time.sleep(0.2)


def tree(pid):
    out = [pid]
    try:
        kids = subprocess.run(["pgrep", "-P", str(pid)], capture_output=True, text=True).stdout.split()
    except Exception:
        kids = []
    for k in kids:
        out += tree(int(k))
    return out


fp = {}
for pid in tree(p.pid):
    o = subprocess.run(["footprint", "-p", str(pid)], capture_output=True, text=True).stdout
    m = re.search(r"phys_footprint:\s+([\d.]+)\s+(\w+)", o)
    if not m:
        continue
    v = float(m.group(1)) * {"KB": 1 / 1024, "MB": 1, "GB": 1024, "B": 1 / 1048576}.get(m.group(2), 1)
    args = subprocess.run(["ps", "-o", "args=", "-p", str(pid)], capture_output=True, text=True).stdout.strip()
    args = re.sub(r"\S*/", "", args)[:70]
    fp[f"{pid} {args}"] = round(v)
for name in cfg.get("after", []):
    lc = at[name]
    method = {"hover": "textDocument/hover", "complete": "textDocument/completion", "define": "textDocument/definition"}[name]
    i, ev = request(method, tdp(lc), name + "2")
    ev.wait(30)
    e = pending[i]
    res[name + "_settled"] = e[4] - e[3] if len(e) > 4 else None
if cfg.get("repeat"):
    import statistics
    lat = {"complete": [], "hover": []}
    for rnd in range(cfg["repeat"]):
        for name in ("complete", "hover"):
            method = {"hover": "textDocument/hover", "complete": "textDocument/completion"}[name]
            i, ev = request(method, tdp(at[name]), f"{name}r{rnd}")
            ev.wait(30)
            e = pending[i]
            if len(e) > 4:
                lat[name].append(e[4] - e[3])
    for k, v in lat.items():
        v.sort()
        res[k + "_med"] = statistics.median(v) if v else None
        res[k + "_p90"] = v[int(len(v) * 0.9) - 1] if v else None
    # footprint after the repeated work
    fp2 = 0
    for pid in tree_pids(p.pid):
        o = subprocess.run(["footprint", "-p", str(pid)], capture_output=True, text=True).stdout
        m = re.search(r"phys_footprint:\s+([\d.]+)\s+(\w+)", o)
        if m:
            fp2 += float(m.group(1)) * {"KB": 1 / 1024, "MB": 1, "GB": 1024, "B": 1 / 1048576}.get(m.group(2), 1)
    res["total_after_repeat"] = round(fp2)
i, ev = request("shutdown", None, "shutdown")
ev.wait(5)
notify("exit", None)
try:
    p.wait(5)
except Exception:
    p.kill()
print(json.dumps({"label": cfg.get("label"), "init_ms": init_ms, "open_ms": open_ms, "events": {k: v for k, v in events.items() if k in ("first_diag", "first_nonempty_diag")},
                  "diags": diag_counts[-3:], "track": track, "probes": res, "footprint_mb": fp, "total_mb": sum(fp.values())}))
