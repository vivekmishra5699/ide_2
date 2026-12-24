#!/usr/bin/env python3
"""Idle costs nothing: after each scenario settles, with focus off, the
window must present 0 frames and the process must barely wake.

    python3 qa/app/idle.py OUT [scenario …] [--bin PATH]

Scenarios: empty ts search outline hunk diff projectdiff glide panes terminal debug chat threads chord keymapeditor zen testwatch
assist tests (default: all).
Each run: set the scenario up, `cmd focus:off`, wait 6 s to settle, then a
20 s idle window. During the window this script samples the process from
outside with `top` (CPU time and idle wake-ups, all threads) and `an.py`
counts the frames presented (`IDE2_PERF`). The event loop's own
heartbeat is one wake-up a second (`IDLE_HEARTBEAT`); a stale due time in
`about_to_wait` shows up as thousands of wake-ups and ~100 % CPU.

Env: RUNSLOT (semaphore wrapper, optional), DEBUG_TOOLS (py/ with debugpy,
for `debug`).
"""
import os, re, shutil, subprocess, sys, time

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.abspath(os.path.join(HERE, "..", ".."))
STUB = os.path.join(ROOT, "qa", "claude", "stub_claude.py")
AN = os.path.join(ROOT, "qa", "perf-accept", "an.py")
REAL = os.path.expanduser("~/Library/Application Support/ide2")

SCEN = {
    "empty": ["cmd CloseAllTabs", "wait 1500"],
    "ts": ["cmd open:src/index.ts", "wait 15000", "dump"],
    "search": ["cmd FocusSearch", "text greet", "key enter", "wait 2500", "dump"],
    # The Outline view following the caret (`outline_ui.rs`).
    "outline": ["cmd open:src/index.ts", "wait 3000", "cmd FocusOutline", "key escape", "cmd line:2", "wait 2000", "dump"],
    "hunk": ["cmd open:app.py", "wait 1500", "cmd line:2", "cmd GitToggleHunk", "wait 1000", "dump"],
    "diff": ["cmd open:app.py", "wait 1000", "cmd GitOpenChanges", "wait 1500", "dump"],
    "projectdiff": ["cmd GitOpenProjectDiff", "wait 2500", "dump"],
    # Smooth scrolling (polish): glides ran, then nothing is drawn.
    "glide": ["cmd polish:smooth:on", "cmd open:long.py", "wait 800", "key pagedown", "key pagedown", "cmd polish:scrollto:900", "wait 1000", "dump"],
    "panes": ["cmd open:app.py", "wait 800", "cmd SplitEditor", "cmd SplitEditorDown", "cmd panes:focus:0", "cmd SplitEditorDown", "wait 1500", "dump"],
    "terminal": ["cmd ToggleTerminal", "wait 3000", "text echo idle-test", "key enter", "wait 2000", "term"],
    "debug": ["cmd open:loop.py", "cmd line:5", "cmd ToggleBreakpoint", "cmd DebugStart", "wait 8000", "dump"],
    "chat": ["cmd ToggleChat", "wait 300", "cmd chatsend:hello", "wait 2000", "dump"],
    # Three idle conversations (threads), the panel showing one of them.
    "threads": ["cmd ToggleChat", "wait 300", "cmd chatsend:one", "wait 800", "cmd threads:new", "cmd chatsend:two", "wait 800",
                "cmd threads:new", "cmd chatsend:three", "wait 2000", "dump"],
    # 300 node:test tests (`tests_fixture`): the Test Explorer open, a run of
    # all of them done, run marks and results in the gutter.
    "tests": ["cmd open:suite/file00.test.js", "wait 1500", "cmd FocusTestExplorer", "wait 3000", "cmd RunAllTests", "wait 35000", "dump"],
    # A ⌘K chord left to time out (its 5 s status-bar timer) while the
    # window settles; the Keyboard Shortcuts editor open.
    "chord": ["cmd open:app.py", "wait 800", "key cmd+k", "wait 500", "dump"],
    "keymapeditor": ["cmd open:app.py", "wait 800", "cmd OpenKeyboardShortcuts", "text save", "wait 800", "dump"],
    # Zen mode with the blame column, test watching on (`tests` watcher).
    "zen": ["cmd open:app.py", "wait 800", "cmd ToggleBlameColumn", "cmd ToggleZenMode", "wait 1500", "dump"],
    "testwatch": ["cmd open:suite/file00.test.js", "wait 1500", "cmd ToggleTestWatch", "wait 3000", "dump"],
    # The inline assistant's answer waiting for Accept (qa/assist).
    "assist": ["cmd open:app.py", "wait 1000", "cmd line:1", "cmd assist:open", "cmd assist:prompt:add docs", "cmd assist:send", "wait 2500", "dump"],
}


def tests_fixture(dst):
    """30 files × 10 node:test tests (one failing per file), for `tests`."""
    os.makedirs(os.path.join(dst, "suite"), exist_ok=True)
    for f in range(30):
        lines = ["const { test, describe } = require('node:test');", "const assert = require('node:assert');", "", f"describe('file{f:02}', () => {{"]
        for t in range(10):
            body = "assert.strictEqual(1 + 1, 3);" if t == 6 else f"assert.ok({t} >= 0);"
            lines.append(f"  test('case {t}', () => {{ {body} }});")
        lines.append("});")
        open(os.path.join(dst, "suite", f"file{f:02}.test.js"), "w").write("\n".join(lines) + "\n")


def fixture(dst):
    shutil.rmtree(dst, ignore_errors=True)
    os.makedirs(os.path.join(dst, "src"))
    open(os.path.join(dst, "app.py"), "w").write("def greet(name):\n    return 'hi ' + name\n\n\nprint(greet('x'))\n")
    open(os.path.join(dst, "long.py"), "w").write("".join(f"value_{i} = {i}  # line {i}\n" for i in range(2000)))
    open(os.path.join(dst, "loop.py"), "w").write("import time\n\ncount = 0\nwhile True:\n    count += 1\n    time.sleep(0.05)\n")
    open(os.path.join(dst, "src", "index.ts"), "w").write("export function greet(name: string): string {\n  return `hi ${name}`;\n}\n\nconst n: number = greet('x');\n")
    open(os.path.join(dst, "tsconfig.json"), "w").write('{ "compilerOptions": { "strict": true, "target": "es2020" }, "include": ["src"] }\n')
    subprocess.run("git init -q && git add -A && git -c user.name=qa -c user.email=qa@local commit -qm init", shell=True, cwd=dst, check=True)
    with open(os.path.join(dst, "app.py"), "a") as f:
        f.write("print(greet('changed'))\n")
    p = os.path.join(dst, "app.py")
    s = open(p).read().replace("return 'hi ' + name", "return 'hello ' + name")
    open(p, "w").write(s)


def top(pid):
    """(cpu seconds, idle wake-ups) of the process, or None."""
    r = subprocess.run(["top", "-l", "1", "-pid", str(pid), "-stats", "pid,idlew,time"], capture_output=True, text=True)
    for line in r.stdout.splitlines():
        f = line.split()
        if f and f[0] == str(pid) and len(f) >= 3:
            t = f[2]
            m = re.match(r"(?:(\d+):)?(\d+):(\d+)(?:\.(\d+))?", t)
            if not m:
                return None
            h, mi, s, frac = m.groups()
            secs = int(h or 0) * 3600 + int(mi) * 60 + int(s) + (int(frac) / 10 ** len(frac) if frac else 0)
            return secs, int(f[1].rstrip("+"))
    return None


def run(name, out, binp):
    d = os.path.join(out, name)
    shutil.rmtree(d, ignore_errors=True)
    os.makedirs(d)
    proj = os.path.join(d, "proj")
    fixture(proj)
    if name in ("tests", "testwatch"):
        tests_fixture(proj)
    cfg = os.path.join(d, "cfg")
    os.makedirs(cfg)
    for x in ("lsp-servers", "node"):
        if os.path.exists(os.path.join(REAL, x)):
            os.symlink(os.path.join(REAL, x), os.path.join(cfg, x))
    if os.path.exists(os.path.join(REAL, "shell-path.txt")):
        shutil.copy(os.path.join(REAL, "shell-path.txt"), cfg)
    if os.environ.get("DEBUG_TOOLS"):
        os.symlink(os.environ["DEBUG_TOOLS"], os.path.join(cfg, "tools"))
    open(os.path.join(cfg, "settings.json"), "w").write('{"lsp_auto_install": false}\n')
    zdot = os.path.join(d, "zdot")
    os.makedirs(zdot)
    script = os.path.join(d, "script.txt")
    open(script, "w").write("\n".join(["wait 1500"] + SCEN[name] + ["cmd focus:off", "wait 6000", "cmd perf:reset", "wait 20000", "cmd perf:report:idle", "dump", "quit"]) + "\n")
    log = os.path.join(d, "log.txt")
    env = dict(os.environ, IDE2_BACKGROUND="1", IDE2_CONFIG_DIR=cfg, IDE2_SCRIPT=script, ZDOTDIR=zdot, IDE2_CLAUDE_BIN=STUB,
               IDE2_STUB_LOG=os.path.join(d, "stub.jsonl"), IDE2_DEBUG_DRYRUN="1", IDE2_EVENT_TRACE="1", IDE2_PERF="1",
               IDE2_LOG="info", IDE2_WINDOW_SIZE="1400x900")
    with open(log, "w") as f:
        p = subprocess.Popen(["timeout", "110", binp, proj], cwd=proj, env=env, stdout=f, stderr=subprocess.STDOUT)
        # The app's pid: the child of `timeout`.
        pid = None
        t0 = time.time()
        while pid is None and time.time() - t0 < 10:
            r = subprocess.run(["pgrep", "-P", str(p.pid)], capture_output=True, text=True)
            pid = int(r.stdout.split()[0]) if r.stdout.split() else None
            time.sleep(0.2)
        a = b = None
        while p.poll() is None:
            txt = open(log, errors="replace").read()
            if "SCRIPT wait 20000" in txt:
                time.sleep(1.5)
                a = top(pid)
                time.sleep(17)
                b = top(pid)
                break
            time.sleep(0.3)
        p.wait()
    an = subprocess.run([sys.executable, AN, log], capture_output=True, text=True).stdout
    # Frames presented in the window (IDE2_PERF; not IDE2_GPU_TRACE, whose
    # footprint sampler wakes the process every 5 ms).
    frames = None
    for line in open(log, errors="replace"):
        if line.startswith("SCRIPT cmd perf:report:idle"):
            frames = 0  # nothing printed when no frame was drawn
        m = re.match(r"perf\[idle\]: (\d+) frames", line)
        if m:
            # Less the one frame every script step asks for (the reset's).
            frames = max(0, int(m.group(1)) - 1)
    res = {"frames": frames}
    # Event-loop wake-ups during the window (`AT … wakes=N`, IDE2_EVENT_TRACE).
    txt = open(log, errors="replace").read()
    m = re.search(r"SCRIPT wait 20000\nAT (\d+) ms wakes=(\d+).*?\nSCRIPT cmd perf:report:idle\nAT (\d+) ms wakes=(\d+)", txt, re.S)
    if m:
        t0, w0, t1, w1 = map(int, m.groups())
        res["loop_wakes_per_s"] = round((w1 - w0) * 1000 / max(1, t1 - t0), 2)
    if a and b:
        res["cpu_ms_per_s"] = round((b[0] - a[0]) * 1000 / 17, 1)
        res["wakes_per_s"] = round((b[1] - a[1]) / 17, 1)
    panics = [l for l in open(log, errors="replace") if "panicked" in l]
    return res, an, panics


def main():
    args = sys.argv[1:]
    if not args:
        print(__doc__); sys.exit(2)
    out = os.path.abspath(args[0])
    binp = os.path.join(ROOT, "target/debug/ide2")
    names = []
    i = 1
    while i < len(args):
        if args[i] == "--bin":
            binp = os.path.abspath(args[i + 1]); i += 2
        else:
            names.append(args[i]); i += 1
    names = names or list(SCEN)
    for n in names:
        res, an, panics = run(n, out, binp)
        print(f"{n:9} frames in 20 s idle={res.get('frames')}  cpu={res.get('cpu_ms_per_s')} ms/s  process wake-ups={res.get('wakes_per_s')}/s  event-loop wake-ups={res.get('loop_wakes_per_s')}/s" + (f"  PANIC {panics[0].strip()}" if panics else ""), flush=True)
        open(os.path.join(out, n, "an.txt"), "w").write(an)


if __name__ == "__main__":
    main()
