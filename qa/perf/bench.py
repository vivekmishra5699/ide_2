#!/usr/bin/env python3
"""Large-input speed scenarios for ide2 (see README.md in this folder).

    bench.py IN_DIR OUT_DIR [--only SUBSTR,...] [--runs N] [--bin PATH]

IN_DIR is where `gen.py files/project/gitrepo` wrote (files/, proj1k/, proj20k/,
proj200k/, gitrepo/). Each scenario is one run of the app (background window,
own config dir, no language servers unless the scenario says so) driven by an
IDE2_SCRIPT; every `perfh:mark:NAME` in it names the measurements that follow
(`busy` = all UI-thread work per frame incl. input handling, `perf` = renderer
only, `stall` = one handler over 50 ms). Prints one row per measurement:
the median over runs of p50 / p95 / max busy ms, plus the worst stall.
"""
import os, re, statistics, subprocess, sys, shutil

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(os.path.dirname(HERE))
REAL = os.path.expanduser("~/Library/Application Support/ide2")


def scroll_steps(n, dy=-40, x=900, y=500):
    return [f"scroll {x} {y} {dy}" if i % 2 == 0 else "wait 16" for i in range(2 * n)]


def file_scenarios(name, lines):
    """Editor interactions on one file of `lines` lines."""
    mid, end = max(1, lines // 2), lines
    return [
        f"perfh:mark:open {name}", "perf:reset", f"cmd open:@IN@/files/{name}", "wait 2500", "perf:report:x",
        f"perfh:mark:type start {name}", "cmd line:1", "wait 300", "cmd bench:type60", "wait 2500",
        f"perfh:mark:type middle {name}", f"cmd line:{mid}", "wait 300", "cmd bench:type60", "wait 2500",
        f"perfh:mark:type end {name}", f"cmd line:{end}", "wait 300", "cmd bench:type60", "wait 2500",
        f"perfh:mark:scroll wheel {name}", f"cmd line:{mid}", "wait 300", "perf:reset", *scroll_steps(60), "perf:report:x",
        f"perfh:mark:jump end+start {name}", "perf:reset", "key cmd+down", "wait 400", "key cmd+up", "wait 400", "perf:report:x",
        f"perfh:mark:scrollbar drag {name}", "perf:reset", "drag 1910 120 1910 900", "wait 300", "drag 1910 900 1910 200", "wait 300", "perf:report:x",
        f"perfh:mark:go to line {name}", "perf:reset", "key ctrl+g", "wait 100", f"text {mid}", "key enter", "wait 400", "perf:report:x",
        f"perfh:mark:find typing {name}", "perf:reset", "key cmd+f", "wait 200", "text self", "wait 600", "perf:report:x", "key escape", "wait 200",
        f"perfh:mark:fold all {name}", "perf:reset", "cmd FoldAll", "wait 500", "perf:report:x",
        f"perfh:mark:unfold all {name}", "perf:reset", "cmd UnfoldAll", "wait 500", "perf:report:x",
        f"perfh:mark:minimap off+on {name}", "perf:reset", "cmd ToggleMinimap", "wait 300", "cmd ToggleMinimap", "wait 300", "perf:report:x",
        f"perfh:mark:select all+indent {name}", "perf:reset", "key cmd+a", "wait 200", "key cmd+]", "wait 800", "perf:report:x",
        f"perfh:mark:undo indent {name}", "perf:reset", "key cmd+z", "wait 800", "perf:report:x",
        f"perfh:mark:paste 10k {name}", f"cmd line:{mid}", "wait 300", "perf:reset", "cmd perfh:paste:@IN@/files/paste10k.txt", "wait 1200", "perf:report:x",
        f"perfh:mark:undo paste {name}", "perf:reset", "key cmd+z", "wait 1200", "perf:report:x",
        f"perfh:mark:redo paste {name}", "perf:reset", "key cmd+shift+z", "wait 1200", "perf:report:x",
        f"perfh:mark:1000 cursors type {name}", f"cmd line:{max(1, mid - 500)}", "wait 200", f"cmd perfh:cursors:{min(1000, lines - 1)}", "wait 300", "cmd bench:type30", "wait 3000", "key escape",
        f"perfh:mark:diags 5000 publish {name}", "perf:reset", "cmd perfh:diags:5000", "wait 1000", "perf:report:x",
        f"perfh:mark:type w/ 5000 diags {name}", f"cmd line:{mid}", "wait 300", "cmd bench:type60", "wait 2500",
        f"perfh:mark:split + type {name}", "cmd SplitEditor", "wait 600", "cmd bench:type60", "wait 2500",
    ]


SCENARIOS = {}
for n in ["rust_1k.rs", "rust_20k.rs", "rust_200k.rs", "ts_20k.ts", "py_20k.py", "ts_200k.ts", "py_200k.py"]:
    lines = {"1k": 1000, "20k": 20000, "200k": 200000}[n.split("_")[1].split(".")[0]]
    SCENARIOS[f"file:{n}"] = ("proj1k", file_scenarios(n, lines))

def typing_scenario(name, lines):
    """The keystroke path alone (A/B runs): plain typing, 1,000 cursors, split view."""
    mid = lines // 2
    return [
        f"cmd open:@IN@/files/{name}", "wait 2500",
        f"perfh:mark:typing {name}", f"cmd line:{mid}", "wait 300", "cmd bench:type120", "wait 4000",
        f"perfh:mark:1000 cursors {name}", f"cmd line:{mid - 500}", "wait 200", "cmd perfh:cursors:1000", "wait 300", "cmd bench:type30", "wait 3000", "key escape", "wait 300",
        f"perfh:mark:split typing {name}", f"cmd line:{mid}", "cmd SplitEditor", "wait 800", "cmd bench:type60", "wait 3000",
    ]


for n, l in [("rust_20k.rs", 20000), ("ts_20k.ts", 20000), ("py_200k.py", 200000)]:
    SCENARIOS[f"typing:{n}"] = ("proj1k", typing_scenario(n, l))

SCENARIOS["longlines"] = ("proj1k", [
    "perfh:mark:open minified.js", "perf:reset", "cmd open:@IN@/files/minified.js", "wait 2000", "perf:report:x",
    "perfh:mark:type in 200KB line", "cmd goto:3:100000", "wait 300", "cmd bench:type60", "wait 2500",
    "perfh:mark:scroll minified", "perf:reset", *scroll_steps(30), "perf:report:x",
    "perfh:mark:word wrap on minified", "perf:reset", "cmd ToggleWordWrap", "wait 800", "perf:report:x",
    "perfh:mark:scroll wrapped minified", "perf:reset", *scroll_steps(30), "perf:report:x",
    "perfh:mark:type wrapped minified", "cmd goto:3:100000", "wait 300", "cmd bench:type60", "wait 2500",
    "cmd ToggleWordWrap", "wait 300",
    "perfh:mark:open big.json", "perf:reset", "cmd open:@IN@/files/big.json", "wait 2000", "perf:report:x",
    "perfh:mark:type big.json", "cmd goto:2:50000", "wait 300", "cmd bench:type60", "wait 2500",
])

SCENARIOS["log300"] = ("proj1k", [
    "perfh:mark:open 300MB log (bg)", "perf:reset", "cmd openbg:@IN@/files/huge300.log", "wait 6000", "perf:report:x",
    "perfh:mark:scroll 300MB log", "cmd line:1500000", "wait 300", "perf:reset", *scroll_steps(40), "perf:report:x",
    "perfh:mark:type 300MB log", "cmd line:1500000", "wait 300", "cmd bench:type40", "wait 3000",
    "perfh:mark:find in 300MB log", "perf:reset", "key cmd+f", "wait 200", "text status=500", "wait 3000", "perf:report:x", "key escape",
])


def project_scenarios(proj):
    return [
        f"perfh:mark:startup idle {proj}", "wait 6000", "perf:report:x",
        f"perfh:mark:file finder open {proj}", "perf:reset", "key cmd+p", "wait 400", "perf:report:x",
        f"perfh:mark:file finder per key {proj}", "perf:reset", *[s for ch in "bufferstate" for s in (f"text {ch}", "wait 30")], "wait 300", "perf:report:x", "key escape", "wait 200",
        f"perfh:mark:command palette {proj}", "perf:reset", "key cmd+shift+p", "wait 300", "text toggle", "wait 500", "perf:report:x", "key escape", "wait 200",
        f"perfh:mark:project search per key {proj}", "perf:reset", "key cmd+shift+f", "wait 300", *[s for ch in "cursor" for s in (f"text {ch}", "wait 30")], "key enter", "wait 4000", "perf:report:x", "dump",
        f"perfh:mark:project search regex {proj}", "perf:reset", "key cmd+alt+r", "key cmd+a", "text cur.*idx", "key enter", "wait 4000", "perf:report:x", "dump",
        f"perfh:mark:explorer {proj}", "perf:reset", "cmd FocusExplorer", "wait 500", "perf:report:x",
    ]


for p in ["proj1k", "proj20k", "proj200k"]:
    SCENARIOS[f"project:{p}"] = (p, project_scenarios(p))

SCENARIOS["git"] = ("gitrepo", [
    "perfh:mark:startup idle gitrepo", "wait 5000", "perf:report:x",
    "perfh:mark:open big.py (diff gutter)", "perf:reset", "cmd open:big.py", "wait 3000", "perf:report:x",
    "perfh:mark:type big.py (diff gutter)", "cmd line:10000", "wait 300", "cmd bench:type60", "wait 3000",
    "perfh:mark:source control view", "perf:reset", "cmd FocusSourceControl", "wait 2500", "perf:report:x",
    "perfh:mark:source control scroll", "perf:reset", *scroll_steps(30, x=150, y=400), "perf:report:x",
])

SCENARIOS["panels"] = ("proj1k", [
    "cmd open:@IN@/files/py_20k.py", "wait 1500",
    "perfh:mark:problems 50000 publish", "perf:reset", "cmd perfh:diags:50000", "wait 3000", "perf:report:x",
    "perfh:mark:problems panel open", "perf:reset", "cmd ToggleProblems", "wait 1500", "perf:report:x",
    "perfh:mark:problems scroll", "perf:reset", *scroll_steps(30, y=850), "perf:report:x",
    "perfh:mark:type w/ problems open", "cmd line:10000", "wait 300", "cmd bench:type60", "wait 3000",
    "perfh:mark:50 tabs open", "perf:reset", "cmd perfh:tabs:@IN@/proj20k/src/pkg000/mod00:50", "wait 2000", "perf:report:x",
    "perfh:mark:tab switching", "perf:reset", *[s for _ in range(20) for s in ("key ctrl+tab", "wait 60")], "perf:report:x",
])

SCENARIOS["explorer"] = ("proj20k", [
    "wait 2500", "cmd FocusExplorer", "wait 500",
    "key down", "wait 100", "key down", "wait 200",
    "perfh:mark:explorer expand 10k folder", "perf:reset", "key right", "wait 1500", "perf:report:x", "dump",
    "perfh:mark:explorer scroll 10k folder", "perf:reset", *scroll_steps(40, x=150, y=500), "perf:report:x",
    "perfh:mark:window resize x10", "perf:reset", *[s for k in range(10) for s in (f"cmd perfh:resize:{1400 + 40 * k}x{800 + 20 * k}", "wait 80")], "wait 500", "perf:report:x",
])

SCENARIOS["timeline"] = ("proj1k", [
    "wait 2500",
    "perfh:mark:timeline 10k events open", "perf:reset", "cmd ToggleTimeline", "wait 2000", "perf:report:x", "dump",
    "perfh:mark:timeline fit + scrub", "perf:reset", "cmd timeline:fit", "wait 300", *[s for k in range(20) for s in (f"move {300 + 60 * k} 950", "wait 40")], "perf:report:x",
    "perfh:mark:typing with timeline open", "cmd open:@IN@/files/rust_20k.rs", "wait 1500", "cmd line:10000", "wait 300", "cmd bench:type60", "wait 3000",
])

SCENARIOS["ssr"] = ("proj20k", [
    "wait 4000",
    "perfh:mark:ssr search many matches", "perf:reset", "cmd StructuralSearch", "wait 300", "cmd ssr:pattern:$A.push($B)", "wait 8000", "perf:report:x", "dump",
    "perfh:mark:ssr scroll results", "perf:reset", *scroll_steps(30, x=150, y=500), "perf:report:x",
])

SCENARIOS["canvas"] = ("proj20k", [
    "wait 4000",
    "perfh:mark:canvas open 20k files", "perf:reset", "cmd ToggleCodeCanvas", "wait 6000", "perf:report:x", "dump",
    "perfh:mark:canvas pan", "perf:reset", *scroll_steps(30, x=900, y=500), "perf:report:x",
    "perfh:mark:canvas zoom", "perf:reset", *[s for k in range(10) for s in ("pinch 900 500 0.15", "wait 40")], "perf:report:x",
])

# With a language server attached (pyright from the real install, LSP=1 in
# run_one): typing, and the server's own publications while typing.
SCENARIOS["lsp:py_20k"] = ("proj1k", [
    "cmd open:@IN@/files/py_20k.py", "wait 15000",
    "perfh:mark:typing with pyright py_20k", "cmd line:10000", "wait 300", "cmd bench:type120", "wait 4000",
    "perfh:mark:idle after typing with pyright", "perf:reset", "wait 6000", "perf:report:x",
])

SCENARIOS["terminal"] = ("proj1k", [
    "cmd ToggleTerminal", "wait 2500",
    "perfh:mark:terminal yes|head -5000000", "perf:reset", "text yes | head -5000000 > /dev/null; yes | head -2000000", "key enter", "wait 8000", "perf:report:x",
    "perfh:mark:terminal cat 20k", "perf:reset", "text cat @IN@/files/rust_200k.rs", "key enter", "wait 6000", "perf:report:x",
    "perfh:mark:terminal type while idle", "perf:reset", "text echo hello world", "wait 500", "perf:report:x",
])


def seed_timeline_events(cfg, root, n):
    """N saved/external/terminal events in the Timeline's log for `root`."""
    import hashlib, json, time
    root = os.path.realpath(root)
    b = root.encode()
    key = hashlib.sha1(b"blob %d\0" % len(b) + b).hexdigest()
    name = "".join(c if c.isalnum() or c in "-_" else "_" for c in os.path.basename(root))[:32]
    d = os.path.join(cfg, "timeline", f"{name}-{key[:12]}")
    os.makedirs(d, exist_ok=True)
    now = int(time.time() * 1000)
    kinds = [("save", "Saved"), ("external", "Changed outside"), ("terminal", "cargo test")]
    with open(os.path.join(d, "events.jsonl"), "w") as f:
        for i in range(n):
            k, l = kinds[i % 3]
            ts = now - (n - i) * 3000
            f.write(json.dumps({"t": "e", "id": i + 1, "ts": ts, "k": k, "l": l, "d": f"src/file_{i % 200}.ts"}) + "\n")
            f.write(json.dumps({"t": "c", "ev": i + 1, "q": i + 1, "ts": ts, "p": f"src/file_{i % 200}.ts", "b": "?", "a": "?", "ad": 1, "rm": 0}) + "\n")


def run_one(binary, proj_dir, steps, out, in_dir, lsp=False, size="1920x1080", timeout=240, seed_timeline=False):
    os.makedirs(out, exist_ok=True)
    cfg = os.path.join(out, "cfg")
    shutil.rmtree(cfg, ignore_errors=True)
    os.makedirs(cfg)
    os.makedirs(os.path.join(out, "zdot"), exist_ok=True)
    if lsp:
        os.symlink(os.path.join(REAL, "lsp-servers"), os.path.join(cfg, "lsp-servers"))
        os.symlink(os.path.join(REAL, "node"), os.path.join(cfg, "node"))
        shutil.copy(os.path.join(REAL, "shell-path.txt"), cfg)
    else:
        open(os.path.join(cfg, "shell-path.txt"), "w").write("/usr/bin:/bin:/usr/sbin:/sbin\n")
    open(os.path.join(cfg, "settings.json"), "w").write('{ "lsp_auto_install": false }\n')
    if seed_timeline:
        seed_timeline_events(cfg, proj_dir, 10000)
    script = os.path.join(out, "script.txt")
    with open(script, "w") as f:
        f.write("wait 1000\n")
        for s in steps:
            s = s.replace("@IN@", in_dir).replace("@OUT@", out)
            if not s.split(" ", 1)[0] in ("wait", "key", "text", "click", "drag", "scroll", "wheel", "cmd", "dump", "shot", "move", "zones", "buf", "term", "quit", "clickzone", "dclick"):
                s = "cmd " + s
            f.write(s + "\n")
        f.write("wait 300\nquit\n")
    env = dict(os.environ, ZDOTDIR=os.path.join(out, "zdot"), IDE2_PERF="1", IDE2_BACKGROUND="1", IDE2_WINDOW_SIZE=size,
               IDE2_CONFIG_DIR=cfg, IDE2_SCRIPT=script, IDE2_LOG=os.environ.get("IDE2_LOG", "info"))
    p = subprocess.run(["timeout", str(timeout), binary, "."], cwd=proj_dir, env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    log = re.sub(r"\x1b\[[0-9;]*m", "", p.stdout.decode("utf-8", "replace"))
    open(os.path.join(out, "log.txt"), "w").write(log)
    return log


LINE = re.compile(r"^(busy|perf)\[[^\]]*\]: (\d+) frames\s+p50 ([\d.]+) ms\s+p95 ([\d.]+) ms\s+max ([\d.]+) ms")
STALL = re.compile(r"^stall\[([^\]]*)\] ([\d.]+) ms (.*)")


def parse(log):
    """→ {mark: {"busy": (n,p50,p95,max), "perf": ..., "stalls": [(ms, what)]}} in order."""
    res, order, cur = {}, [], "startup"
    res[cur] = {"stalls": []}
    order.append(cur)
    for line in log.splitlines():
        if line.startswith("TIMING ") and " at " in line and "SCRIPT" not in line:
            name = line[len("TIMING "):line.rindex(" at ")]
            cur = name
            res.setdefault(cur, {"stalls": []})
            if cur not in order:
                order.append(cur)
            continue
        m = LINE.match(line)
        if m:
            res[cur].setdefault(m.group(1), tuple(float(x) for x in m.groups()[1:]))
            continue
        m = STALL.match(line)
        if m:
            res[cur]["stalls"].append((float(m.group(2)), f"{m.group(1)} {m.group(3)[:60]}"))
            continue
        m = re.search(r"search \"(.*)\": (\d+) results in ([\d.]+) ms", line)
        if m:
            res[cur].setdefault("search", []).append(f"{m.group(1)}:{m.group(3)}ms/{m.group(2)}")
            continue
        m = re.search(r"first frame presented (\d+) ms", line)
        if m:
            res["startup"]["first_frame"] = float(m.group(1))
    return res, order


def main():
    args = sys.argv[1:]
    only, runs, binary = None, 1, os.path.join(ROOT, "target/profiling/ide2")
    pos = []
    i = 0
    while i < len(args):
        if args[i] == "--only":
            only = args[i + 1].split(","); i += 2
        elif args[i] == "--runs":
            runs = int(args[i + 1]); i += 2
        elif args[i] == "--bin":
            binary = args[i + 1]; i += 2
        else:
            pos.append(args[i]); i += 1
    in_dir, out_dir = os.path.abspath(pos[0]), os.path.abspath(pos[1])
    for name, (proj, steps) in SCENARIOS.items():
        if only and not any(o in name for o in only):
            continue
        all_runs = []
        for r in range(runs):
            log = run_one(binary, os.path.join(in_dir, proj), steps, os.path.join(out_dir, name.replace(":", "_").replace("/", "_"), f"run{r}"), in_dir, seed_timeline=(name == "timeline"), lsp=name.startswith("lsp:"))
            all_runs.append(parse(log))
        order = all_runs[0][1]
        print(f"== {name}")
        if "first_frame" in all_runs[0][0]["startup"]:
            ff = statistics.median(rr[0]["startup"].get("first_frame", 0) for rr in all_runs)
            print(f"   {'first frame (ms)':42} {ff:8.0f}")
        for mark in order:
            rows = [rr[0].get(mark, {}) for rr in all_runs]
            busy = [r["busy"] for r in rows if "busy" in r]
            stalls = [s for r in rows for s in r.get("stalls", [])]
            if not busy and not stalls:
                continue
            if busy:
                med = lambda k: statistics.median(b[k] for b in busy)
                cell = f"n={int(med(0)):4d} p50 {med(1):7.2f} p95 {med(2):7.2f} max {med(3):8.2f}"
            else:
                cell = " " * 46
            worst = max(stalls, default=None)
            st = f"  stall {worst[0]:.0f} ms ({len(stalls)}x) {worst[1]}" if worst else ""
            srch = rows[0].get("search")
            sr = f"  search done: {' '.join(srch[-2:])}" if srch else ""
            print(f"   {mark[:42]:42} {cell}{st}{sr}")
        sys.stdout.flush()


if __name__ == "__main__":
    main()
