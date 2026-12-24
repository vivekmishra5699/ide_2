#!/usr/bin/env python3
"""Robustness sweep: every `Command` (`Command::all()` in commands.rs) run
through `cmd <Name>` in each of several app states, looking for panics, hangs,
error logs and error toasts.

    python3 qa/app/sweep.py OUT [--states s1,s2] [--only Cmd1,Cmd2] [--chunk N]

States: nofile untitled text image diff split vim nogit debug panes4 sbs zen
threads nofolder (default: all).
Each state is one or more runs of the debug build (background window, fresh
config, the stub Claude CLI, no server installs, debug launches of lldb /
Delve only recorded). Before every command the state is set up again (open
the file, split…), then `cmd <Name>`, a short wait and two Escapes. A panic
ends a run: the next run starts after the command that panicked.

Commands that would reach outside the app are listed as "not run" with the
reason (BRIEF rule 8): the system clipboard, Chrome, Quit, installing the
CLI link, the extension gallery, profilers.

Prefix app runs with a semaphore via RUNSLOT=/path/to/runslot (optional).
DEBUG_TOOLS=… (py/ with debugpy) is needed for the `debug` state.
Output: OUT/<state>/run<k>.log, and the report on stdout (also OUT/report.txt).
"""
import os, re, shutil, struct, subprocess, sys, zlib

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.abspath(os.path.join(HERE, "..", ".."))
STUB = os.path.join(ROOT, "qa", "claude", "stub_claude.py")
REAL = os.path.expanduser("~/Library/Application Support/ide2")

NOT_RUN = {
    "Quit": "quits the app",
    "InstallCliCommand": "writes the ide2 link into /usr/local/bin or ~/.local/bin",
    "Copy": "system clipboard", "Cut": "system clipboard", "Paste": "reads the user's clipboard",
    "CopyPath": "system clipboard", "CopyRelativePath": "system clipboard", "GitCopyPermalink": "system clipboard",
    "ToggleBrowser": "may start Chrome", "LivePreview": "may start Chrome", "InspectElement": "may start Chrome",
    "RevealInPage": "may start Chrome", "ToggleLiveValues": "may start Chrome", "OpenDevServer": "may start Chrome",
    "StopLivePreview": "browser", "ClearLiveValues": "browser",
    "ShowExtensions": "fetches the extension gallery",
    "RunWithProfiler": "starts a profiler", "RunWithProfilerArgs": "starts a profiler",
    "TsCheckProject": "may run npx (download)",
}

STATES = ["nofile", "untitled", "text", "image", "diff", "split", "vim", "nogit", "debug", "panes4", "sbs", "zen", "threads", "nofolder"]


def commands():
    s = open(os.path.join(ROOT, "crates/app/src/commands.rs")).read()
    i = s.index("pub fn all() -> Vec<Command>")
    j = s.index("vec![", i) + 5
    body = re.sub(r"//[^\n]*", "", s[j:s.index("]", j)])
    return [n.strip() for n in body.split(",") if n.strip()]


def png(w, h):
    raw = b"".join(b"\x00" + b"".join(bytes([(x * 8) % 256, (y * 8) % 256, 128]) for x in range(w)) for y in range(h))
    def chunk(t, d):
        return struct.pack(">I", len(d)) + t + d + struct.pack(">I", zlib.crc32(t + d) & 0xFFFFFFFF)
    return b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0)) + chunk(b"IDAT", zlib.compress(raw)) + chunk(b"IEND", b"")


def fixture(dst, git):
    shutil.rmtree(dst, ignore_errors=True)
    os.makedirs(os.path.join(dst, "pkg"))
    open(os.path.join(dst, "main.py"), "w").write('"""Sweep fixture."""\nimport os\n\n\ndef add(a, b):\n    return a + b\n\n\nprint(add(1, 2))\n')
    open(os.path.join(dst, "loop.py"), "w").write("import time\n\ncount = 0\nwhile True:\n    count += 1\n    time.sleep(0.05)\n")
    open(os.path.join(dst, "notes.txt"), "w").write("one\ntwo\nthree\n")
    open(os.path.join(dst, "pkg", "util.py"), "w").write("def greet(n):\n    return 'hi ' + n\n")
    open(os.path.join(dst, "logo.png"), "wb").write(png(32, 32))
    if git:
        subprocess.run("git init -q && git add -A && git -c user.name=qa -c user.email=qa@local commit -qm init", shell=True, cwd=dst, check=True)
        # A change to diff against.
        with open(os.path.join(dst, "main.py"), "a") as f:
            f.write("print(add(3, 4))\n")


def setup(state):
    """(steps once at start, steps before every command)."""
    if state == "nofile":
        return ["cmd CloseAllTabs"], ["cmd CloseAllTabs"]
    if state == "untitled":
        return ["cmd CloseAllTabs", "cmd NewFile"], []
    if state == "image":
        return [], ["cmd open:logo.png"]
    if state == "diff":
        return [], ["cmd open:main.py", "cmd GitOpenChanges", "wait 150"]
    if state == "split":
        return [], ["cmd JoinEditorGroups", "cmd open:main.py", "cmd SplitEditor"]
    if state == "debug":
        return ["cmd open:loop.py", "cmd line:5", "cmd ToggleBreakpoint", "cmd DebugStart", "wait 6000", "dump"], []
    # A 2×2 pane tree (panes track): split right, then each column down.
    if state == "panes4":
        return [], ["cmd JoinEditorGroups", "cmd open:main.py", "cmd SplitEditor", "cmd SplitEditorDown", "cmd panes:focus:0", "cmd SplitEditorDown"]
    # A side-by-side working-tree diff tab (diff track).
    if state == "sbs":
        return [], ["cmd open:main.py", "cmd GitOpenChanges", "wait 150", "cmd diff:mode:side_by_side"]
    if state == "zen":
        return [], ["cmd open:main.py", "cmd qa:zen:on"]
    # Two conversations with the stub CLI (threads track), the panel shown.
    if state == "threads":
        return ["cmd ToggleChat", "wait 300", "cmd chatsend:one", "wait 800", "cmd threads:new", "cmd chatsend:two", "wait 1500"], ["cmd open:main.py", "cmd qa:chat:on"]
    # No folder open, the Welcome page in front (onboarding.rs).
    if state == "nofolder":
        return ["dump"], ["cmd Welcome"]
    return [], ["cmd open:main.py"]


def order(state, cmds):
    # Deleting the fixture file would leave the rest of the run without it.
    cmds = [c for c in cmds if c != "DeleteFile"] + (["DeleteFile"] if "DeleteFile" in cmds else [])
    if state == "debug":
        last = ["DebugStop", "DebugRestart", "CloseAllTabs", "KillTerminal", "DeleteFile"]
        return [c for c in cmds if c not in last] + [c for c in last if c in cmds]
    if state == "nogit":
        return [c for c in cmds if c != "GitInit"] + (["GitInit"] if "GitInit" in cmds else [])
    return cmds


def script_for(state, cmds):
    once, pre = setup(state)
    lines = ["wait 1500"] + once
    for c in cmds:
        lines += pre
        lines += [f"cmd {c}", "wait 120", "key escape", "key escape"]
        if c == "ToggleVimMode":
            lines += ["cmd ToggleVimMode"]  # put it back for the next commands
        if state == "untitled" and (c.startswith("Close") or c in ("ReopenClosedTab",)):
            lines += ["cmd NewFile"]
    lines += ["wait 500", "dump", "quit"]
    return "\n".join(lines) + "\n"


def run(state, cmds, out, k):
    proj = os.path.join(out, "proj")
    fixture(proj, git=(state != "nogit"))
    cfg = os.path.join(out, f"cfg{k}")
    shutil.rmtree(cfg, ignore_errors=True)
    os.makedirs(cfg)
    for d in ("lsp-servers", "node"):
        if os.path.exists(os.path.join(REAL, d)):
            os.symlink(os.path.join(REAL, d), os.path.join(cfg, d))
    if os.path.exists(os.path.join(REAL, "shell-path.txt")):
        shutil.copy(os.path.join(REAL, "shell-path.txt"), cfg)
    tools = os.environ.get("DEBUG_TOOLS")
    if tools:
        os.symlink(tools, os.path.join(cfg, "tools"))
    settings = {"lsp_auto_install": False}
    if state == "vim":
        settings["vim_mode"] = True
    import json
    json.dump(settings, open(os.path.join(cfg, "settings.json"), "w"))
    zdot = os.path.join(out, "zdot")
    os.makedirs(zdot, exist_ok=True)
    clidir = os.path.join(out, "clibin")
    os.makedirs(clidir, exist_ok=True)
    script = os.path.join(out, f"run{k}.txt")
    open(script, "w").write(script_for(state, cmds))
    log = os.path.join(out, f"run{k}.log")
    env = dict(os.environ, IDE2_BACKGROUND="1", IDE2_CONFIG_DIR=cfg, IDE2_SCRIPT=script, ZDOTDIR=zdot,
               IDE2_CLAUDE_BIN=STUB, IDE2_STUB_LOG=os.path.join(out, "stub.jsonl"), IDE2_DEBUG_DRYRUN="1",
               IDE2_CLI_INSTALL_DIR=clidir, IDE2_EVENT_TRACE="1", IDE2_WINDOW_SIZE="1400x900")
    argv = [os.path.join(ROOT, "target/debug/ide2"), proj]
    if state == "nofolder":
        # Started where there is no project, with a home folder of its own:
        # terminals start there and clones go there.
        argv, proj = argv[:1], os.path.join(out, "home")
        os.makedirs(proj, exist_ok=True)
        env["HOME"] = proj
    slot = os.environ.get("RUNSLOT")
    argv = (["timeout", "115"] + argv)
    if slot:
        argv = [slot] + argv
    with open(log, "w") as f:
        subprocess.run(argv, cwd=proj, env=env, stdout=f, stderr=subprocess.STDOUT)
    return log


def analyse(log, script):
    """→ (swept commands reached, panics, hangs, errors, toasts, external).
    The log's `SCRIPT` lines follow the script's steps one to one; a swept
    command is a `cmd` step followed by `wait 120`."""
    steps = [l for l in open(script).read().split("\n") if l]
    swept = {i: steps[i][4:] for i in range(len(steps) - 1) if steps[i].startswith("cmd ") and steps[i + 1] == "wait 120"}
    ansi = re.compile(r"\x1b\[[0-9;]*m")
    n = -1          # index of the step being run
    cur = None      # the swept command it belongs to
    prev = None     # (step index, AT ms) of the previous step
    panics, hangs, errors, toasts, external, reached = [], [], [], [], [], []
    def expected(i):
        st = steps[i] if 0 <= i < len(steps) else ""
        if st.startswith("wait "):
            return int(st.split()[1])
        return 350 if st.startswith("shot ") else 90
    for line in open(log, errors="replace"):
        line = ansi.sub("", line.rstrip("\n"))
        if line.startswith("SCRIPT ") and not line.startswith(("SCRIPT !", "SCRIPT  ")):
            n += 1
            if n in swept:
                cur = swept[n]
                reached.append(cur)
            continue
        m = re.match(r"AT (\d+) ms", line)
        if m:
            t = int(m.group(1))
            if prev is not None:
                gap = t - prev[1] - expected(prev[0])
                if gap > 2000:
                    hangs.append((cur, gap, steps[prev[0]] if prev[0] < len(steps) else "?"))
            prev = (n, t)
            continue
        if "panicked" in line:
            panics.append((cur, line.strip()))
        elif re.search(r"\b(ERROR|WARN)\b", line) and not line.startswith("EVT "):
            errors.append((cur, line.strip()[:220]))
        elif line.startswith("TOAST error:"):
            toasts.append((cur, line[12:].strip()[:200]))
        elif line.startswith("STATE external:"):
            external.append(line[15:].strip())
    return reached, panics, hangs, errors, toasts, external


ALL = set()


def main():
    args = sys.argv[1:]
    if not args:
        print(__doc__)
        sys.exit(2)
    out = os.path.abspath(args[0])
    states = STATES
    only = None
    chunk = 60
    i = 1
    while i < len(args):
        if args[i] == "--states":
            states = args[i + 1].split(","); i += 2
        elif args[i] == "--only":
            only = args[i + 1].split(","); i += 2
        elif args[i] == "--chunk":
            chunk = int(args[i + 1]); i += 2
        else:
            print("unknown", args[i]); sys.exit(2)
    cmds = commands()
    ALL.update(cmds)
    report = []
    def say(s=""):
        print(s, flush=True)
        report.append(s)
    say("not run: " + ", ".join(f"{c} ({r})" for c, r in NOT_RUN.items() if c in cmds))
    for state in states:
        todo = [c for c in order(state, cmds) if c not in NOT_RUN and (only is None or c in only)]
        sdir = os.path.join(out, state)
        shutil.rmtree(sdir, ignore_errors=True)
        os.makedirs(sdir)
        k = 0
        allp, allh, alle, allt, allx = [], [], [], [], []
        while todo:
            part = todo[:chunk]
            k += 1
            log = run(state, part, sdir, k)
            reached, p, h, e, t, x = analyse(log, os.path.join(sdir, f"run{k}.txt"))
            allp += p; allh += h; alle += e; allt += t; allx += x
            done = 0
            if p:
                # Restart after the command that panicked.
                bad = p[0][0]
                done = part.index(bad) + 1 if bad in part else len(part)
            else:
                last = reached[-1] if reached else None
                if last in part and part.index(last) < len(part) - 1 and not p:
                    # The run ended early (timeout or exit): go on after it.
                    say(f"  [{state}] run {k} stopped after {last} (timeout or exit)")
                    done = part.index(last) + 1
                else:
                    done = len(part)
            todo = todo[done:]
        say(f"== {state}: panics={len(allp)} hangs={len(allh)} error-logs={len(alle)} error-toasts={len(allt)}")
        for c, l in allp:
            say(f"  PANIC after cmd {c}: {l}")
        for c, d, st in allh:
            say(f"  HANG {d} ms in step {st!r} (cmd {c})")
        seen = set()
        for c, l in alle:
            key = (c, re.sub(r"\d+", "#", l[-120:]))
            if key in seen:
                continue
            seen.add(key)
            say(f"  LOG cmd {c}: {l}")
        seen = set()
        for c, l in allt:
            if (c, l) in seen:
                continue
            seen.add((c, l))
            say(f"  TOAST cmd {c}: {l}")
        for x in sorted(set(allx)):
            say(f"  external (recorded, not opened): {x}")
    open(os.path.join(out, "report.txt"), "w").write("\n".join(report) + "\n")


if __name__ == "__main__":
    main()
