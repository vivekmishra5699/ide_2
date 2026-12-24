#!/usr/bin/env python3
"""Keyboard truth table: a fixed set of important keys pressed in every focus
state `App::key_focus` can report (and a few more: vim modes, a diff tab's
two sides, Project Diff, PDF and image tabs, zen mode), recording what each
key did.

    python3 qa/keymap/truth_table.py OUT [--states s1,s2] [--keys k1,k2]

One app run per state (background window, fresh config, the stub Claude
CLI, debug adapters from $DEBUG_TOOLS so F5 never downloads). Before each
key the window is put back with `cmd qa:reset` (`qa_hooks.rs`) and the
state is set up again, a sentinel word is typed where the state takes text,
then: the keymap's troubleshooting trace (`KEYMAP …`: what the key resolved
to in which context), `dump` and every open buffer (`cmd qa:files`) before
and after the key.

Each cell is flagged when:
  HIDDEN-EDIT   a buffer changed although the focus was not that editor
  TYPED-CMD     the key's character landed in a text field / buffer
  SWALLOWED     the sentinel typed during set-up is nowhere (typing lost)
  SETUP         the state did not come up (the cell says nothing)
  PANIC         the run panicked
Output: OUT/<state>.log, OUT/table.txt (one line per cell: the trace and
what changed), OUT/flags.txt. Prefix app runs with RUNSLOT=…/runslot.
"""
import json, os, re, shutil, subprocess, sys

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.abspath(os.path.join(HERE, "..", ".."))
sys.path.insert(0, os.path.join(ROOT, "qa", "app"))
from sweep import png  # noqa: E402

STUB = os.path.join(ROOT, "qa", "claude", "stub_claude.py")
REAL = os.path.expanduser("~/Library/Application Support/ide2")
SENT = "zqk"  # the sentinel typed into fields

KEYS = [
    "cmd+c", "cmd+v", "cmd+x", "cmd+z", "cmd+shift+z", "cmd+a", "cmd+s", "cmd+f", "cmd+g", "cmd+w", "cmd+n", "cmd+p",
    "cmd+shift+p", "cmd+b", "cmd+k", "cmd+i", "cmd+/", "cmd+d", "cmd+e", "cmd+\\", "cmd+,", "ctrl+tab", "ctrl+`",
    "alt+cmd+c", "alt+cmd+y", "alt+cmd+z", "cmd+y", "f2", "f5", "f6", "f8", "f12", "alt+f3", "alt+f5", "ctrl+shift+up",
    "ctrl+cmd+z", "alt+cmd+j", "escape", "tab", "enter", "backspace", "cmd+k cmd+c",
]

MAIN = '"""Truth-table fixture."""\nimport os\n\n\ndef add(a, b):\n    return a + b\n\n\ndef sub(a, b):\n    return a - b\n'
OPEN = ["cmd open:main.py", "wait 200", "cmd goto:6:5"]
TERM = OPEN + ["cmd ToggleTerminal", "wait 400", "key ctrl+u", f"text echo {SENT}", "wait 300"]
CHAT = OPEN + ["cmd ToggleChat", "wait 300", "clickzone ChatFocusInput", f"text {SENT}"]

# state → (steps once at the start, steps after each reset, focus expected, sentinel expected)
STATES = {
    "editor": ([], OPEN, "editor", False),
    "vim_normal": (["cmd vim:on"], OPEN + ["key escape"], "editor", False),
    "vim_insert": (["cmd vim:on"], OPEN + ["key i"], "editor", False),
    "vim_visual": (["cmd vim:on"], OPEN + ["key escape", "key v", "key l"], "editor", False),
    "terminal": (["cmd ToggleTerminal", "wait 3000", "cmd ToggleTerminal"], TERM, "terminal", True),
    "term_find": (["cmd ToggleTerminal", "wait 3000", "cmd ToggleTerminal"], TERM + ["key cmd+f", f"text {SENT}"], "termFind", True),
    "explorer": ([], OPEN + ["cmd FocusExplorer", "wait 100"], "explorer", False),
    "explorer_rename": ([], OPEN + ["cmd FocusExplorer", "wait 100", "key f2", f"text {SENT}"], "treeEdit", True),
    "search_view": ([], OPEN + ["cmd FocusSearch", f"text {SENT}"], "searchView", True),
    "find_bar": ([], OPEN + ["key cmd+f", f"text {SENT}"], "findBar", True),
    "git_commit": ([], OPEN + ["cmd FocusSourceControl", "wait 200", f"text {SENT}"], "gitPanel", True),
    "chat": ([], CHAT, "chat", True),
    "chat_approval": ([], CHAT + ["cmd chatdemo", "wait 100", "clickzone ChatFocusInput"], "chat", True),
    "chat_find": ([], CHAT + ["key cmd+f", "text add"], "chat", False),
    "debug_console": ([], OPEN + ["cmd ToggleDebugConsole", "wait 200", f"text {SENT}"], "debugConsole", True),
    "debug_field": ([], OPEN + ["cmd DebugAddWatch", "wait 200", f"text {SENT}"], "debugField", True),
    "assist_field": ([], OPEN + ["cmd InlineAssist", "wait 200", f"text {SENT}"], "assistField", True),
    "palette": ([], OPEN + ["key cmd+shift+p", f"text {SENT}"], "palette", True),
    "switcher": ([], ["cmd open:notes.txt", "wait 100"] + OPEN + ["key ctrl+tab"], "popup", False),
    "quick_finder": ([], OPEN + ["cmd QuickTextSearch", "wait 100", f"text {SENT}"], "quickFinder", True),
    "symbols": ([], OPEN + ["cmd GoToSymbol", "wait 200", "text a"], "symbols", False),
    "crumbs": ([], OPEN + ["wait 200", "clickzone Crumb"], "crumbs", False),
    "outline_view": ([], OPEN + ["cmd FocusOutline", "wait 300"], "outline", False),
    "test_filter": ([], OPEN + ["cmd FocusTestExplorer", "wait 300", "clickzone Tests(Filter", f"text {SENT}"], "testFilter", True),
    "settings": ([], OPEN + ["cmd OpenSettings", "wait 100", f"text {SENT}"], "settings", True),
    "keymap_editor": ([], OPEN + ["cmd OpenKeyboardShortcuts", "wait 200", f"text {SENT}"], "keymapEditor", True),
    "diff_right": ([], OPEN + ["cmd GitOpenChanges", "wait 600", "cmd diff:cursor:3"], "editor", False),
    "diff_left": ([], OPEN + ["cmd GitOpenChanges", "wait 600", "click 500 120"], "editor", False),
    "project_diff": ([], OPEN + ["cmd GitOpenProjectDiff", "wait 800"], "editor", False),
    "pdf": ([], OPEN + ["cmd open:guide.pdf", "wait 1200"], "editor", False),
    "image": ([], OPEN + ["cmd open:logo.png", "wait 300"], "image", False),
    "zen": ([], OPEN + ["cmd ToggleZenMode", "wait 200"], "editor", False),
}

NOISE = re.compile(
    r"^STATE (res|resources|res-row|res-group|timeline|lsp|lsp_ui|caret|livevalues|inspect|settings values|settings global|settings file|"
    r"tests:|tabranges|window|claudedebug|perf|smooth|recent|keymap-trace|outline:|syntax_folds|qa-reset)"
    r"|^AT |^EVT |^SCRIPT|^QAMARK|^KEYMAP|^TERM cursor"
)


def fixture(dst):
    shutil.rmtree(dst, ignore_errors=True)
    os.makedirs(os.path.join(dst, "pkg"))
    open(os.path.join(dst, "main.py"), "w").write(MAIN)
    open(os.path.join(dst, "notes.txt"), "w").write("one\ntwo\nthree\n")
    open(os.path.join(dst, "test_main.py"), "w").write("from main import add\n\n\ndef test_add():\n    assert add(1, 2) == 3\n")
    open(os.path.join(dst, "pkg", "util.py"), "w").write("def greet(n):\n    return 'hi ' + n\n")
    open(os.path.join(dst, "logo.png"), "wb").write(png(32, 32))
    pdf = os.path.join(ROOT, "qa", "polish", "project", "guide.pdf")
    if os.path.exists(pdf):
        shutil.copy(pdf, dst)
    subprocess.run("git init -q && git add -A && git -c user.name=qa -c user.email=qa@local commit -qm init", shell=True, cwd=dst, check=True)
    # Working-tree changes to diff against (main.py: one line changed, one added).
    open(os.path.join(dst, "main.py"), "w").write(MAIN.replace("return a + b", "return a + b  # sum") + "\n\nprint(add(1, 2))\n")


def script_for(cells):
    """One run over several cells: (state, key) pairs, in order."""
    lines = ["wait 1500", "cmd ToggleKeybindingsTroubleshooting"]
    done_once, vim = set(), False
    for state, k in cells:
        once, pre, _, _ = STATES[state]
        if state.startswith("vim") != vim:
            vim = state.startswith("vim")
            lines += ["cmd vim:on" if vim else "cmd vim:off"]
        if once and tuple(once) not in done_once and not state.startswith("vim"):
            done_once.add(tuple(once))
            lines += once
        lines += ["cmd qa:reset"] + pre + ["wait 150", f"cmd qa:mark:BEGIN {state} {k}", "cmd keymap:context", "dump", "cmd qa:files"]
        if state.startswith("term"):
            lines += ["term"]
        lines += [f"key {s}" for s in k.split(" ")] + ["wait 300", f"cmd qa:mark:AFTER {state} {k}", "cmd keymap:context", "dump", "cmd qa:files"]
        if state.startswith("term"):
            lines += ["wait 150", "term"]
        lines += [f"cmd qa:mark:END {state} {k}"]
    lines += ["cmd qa:reset", "wait 300", "quit"]
    return "\n".join(lines) + "\n"


def run(name, cells, out):
    base = os.path.join(out, name)
    proj = os.path.join(base, "proj")
    fixture(proj)
    cfg = os.path.join(base, "cfg")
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
    json.dump({"lsp_auto_install": False}, open(os.path.join(cfg, "settings.json"), "w"))
    zdot = os.path.join(base, "zdot")
    os.makedirs(zdot, exist_ok=True)
    script = os.path.join(base, "script.txt")
    open(script, "w").write(script_for(cells))
    log = os.path.join(out, f"{name}.log")
    env = dict(os.environ, IDE2_BACKGROUND="1", IDE2_CONFIG_DIR=cfg, IDE2_SCRIPT=script, ZDOTDIR=zdot,
               IDE2_CLAUDE_BIN=STUB, IDE2_STUB_LOG=os.path.join(base, "stub.jsonl"), IDE2_DEBUG_DRYRUN="1",
               IDE2_WINDOW_SIZE="1400x900")
    argv = ["timeout", "118", os.path.join(ROOT, "target/debug/ide2"), proj]
    if os.environ.get("RUNSLOT"):
        argv = [os.environ["RUNSLOT"]] + argv
    with open(log + ".part", "w") as f:
        subprocess.run(argv, cwd=proj, env=env, stdout=f, stderr=subprocess.STDOUT)
    os.replace(log + ".part", log)
    shutil.rmtree(base, ignore_errors=True)
    return log


def parse(log):
    """→ {key: {'before': [...], 'after': [...], 'trace': [...]}}, panics"""
    ansi = re.compile(r"\x1b\[[0-9;]*m")
    cells, cur, part, panics = {}, None, None, []
    for line in open(log, errors="replace"):
        line = ansi.sub("", line.rstrip("\n"))
        m = re.match(r"QAMARK (BEGIN|AFTER|END) (\S+) (.*)$", line)
        if m:
            what, st, key = m.groups()
            if what == "BEGIN":
                cur = cells.setdefault((st, key), {"before": [], "after": [], "trace": [], "complete": False})
                part = "before"
            elif what == "AFTER":
                part = "after"
            else:
                if cur is not None:
                    cur["complete"] = True
                cur, part = None, None
            continue
        if "panicked" in line:
            panics.append(line.strip())
        if cur is None:
            continue
        if line.startswith("KEYMAP ") and part == "before":
            cur["trace"].append(line[7:])
        cur[part].append(line)
    return cells, panics


def field(lines, prefix):
    return next((l for l in lines if l.startswith(prefix)), "")


def files_of(lines):
    out = {}
    for l in lines:
        m = re.match(r"STATE qa-file: (\d+)\*? (\S+) group=\d+ dirty=(\w+) text=(.*)$", l)
        if m:
            out.setdefault(m.group(2), []).append((m.group(3), m.group(4)))
    return out


def judge(state, key, cell):
    _, _, focus_want, sent_want = STATES[state]
    flags = []
    before, after = cell["before"], cell["after"]
    ctx = field(before, "STATE keymap-context:")
    m = re.search(r"focus=(\w+)", field(before, "STATE keymap:"))
    focus = m.group(1) if m else "?"
    if focus != focus_want:
        flags.append(f"SETUP(focus={focus})")
    if sent_want and not any(SENT in l for l in before if l.startswith(("STATE", "TERM"))):
        flags.append("SWALLOWED")
    fb, fa = files_of(before), files_of(after)
    editor_like = focus == "editor" and state not in ("pdf", "image")
    for name, views in fa.items():
        old = fb.get(name)
        # A new text (a second view of the same text, a split, is not an edit).
        if old is None or set(v[1] for v in views) <= set(v[1] for v in old):
            continue
        if not editor_like:
            flags.append(f"HIDDEN-EDIT({name})")
    # The key's character typed into a field or a buffer.
    last = key.split(" ")[-1].split("+")[-1]
    if len(last) == 1 and any(m in key for m in ("cmd", "ctrl", "alt")):
        if any((SENT + last) in l for l in after) and not any((SENT + last) in l for l in before):
            flags.append("TYPED-CMD")
    m = re.search(r"focus=(\w+)", field(after, "STATE keymap:"))
    focus_after = m.group(1) if m else "?"
    trace = "; ".join(t.split(" | ")[0] for t in cell["trace"]) or "-"
    changed = [l for l in after if l not in before and not NOISE.match(l)]
    return flags, focus, focus_after, trace, changed, ctx


def cost(state):
    """Seconds a cell takes in a run (set-up and two dumps)."""
    return 3.0 if state.startswith("term") or state in ("pdf", "project_diff", "diff_left", "diff_right", "chat_approval") else 2.2


def main():
    args = sys.argv[1:]
    if not args:
        print(__doc__)
        sys.exit(2)
    out = os.path.abspath(args[0])
    states = list(STATES)
    keys = KEYS
    if "--states" in args:
        states = args[args.index("--states") + 1].split(",")
    if "--keys" in args:
        k = args[args.index("--keys") + 1]
        keys = [x for x in k.split(";" if ";" in k else ",") if x]
    workers = int(args[args.index("--workers") + 1]) if "--workers" in args else 2
    os.makedirs(out, exist_ok=True)
    if "--probe" in args:
        probe(states, out)
        return
    # Cells already in OUT's logs are kept (a run can be resumed).
    have, panics = {}, []
    for f in sorted(os.listdir(out)):
        if f.endswith(".log"):
            c, p = parse(os.path.join(out, f))
            have.update({k: v for k, v in c.items() if v["complete"]})
            panics += [(f, x) for x in p]
    order = [s for s in states if not s.startswith("vim")] + [s for s in states if s.startswith("vim")]
    todo = [(s, k) for s in order for k in keys if (s, k) not in have]
    chunks, cur, t = [], [], 0.0
    for c in todo:
        if cur and t + cost(c[0]) > 100:
            chunks.append(cur)
            cur, t = [], 0.0
        cur.append(c)
        t += cost(c[0])
    if cur:
        chunks.append(cur)
    first = 1 + max([int(m.group(1)) for f in os.listdir(out) for m in [re.match(r"chunk(\d+)\.log$", f)] if m] or [0])
    print(f"{len(have)} cells done, {len(todo)} to run in {len(chunks)} runs", flush=True)
    from concurrent.futures import ThreadPoolExecutor
    with ThreadPoolExecutor(max_workers=workers) as ex:
        for log in ex.map(lambda ic: run(f"chunk{first + ic[0]}", ic[1], out), enumerate(chunks)):
            c, p = parse(log)
            have.update({k: v for k, v in c.items() if v["complete"]})
            panics += [(os.path.basename(log), x) for x in p]
            print(f"  {os.path.basename(log)}: {len(c)} cells, {len(p)} panics", flush=True)
    rows, flagged = [], []
    for f, p in panics:
        flagged.append(f"PANIC in {f}: {p[:240]}")
    for st in states:
        for k in keys:
            c = have.get((st, k))
            if c is None:
                rows.append(f"{st:16} {k:14} NOT REACHED")
                flagged.append(f"{st:16} {k:14} NOT REACHED")
                continue
            flags, f0, f1, trace, changed, _ = judge(st, k, c)
            summary = " | ".join(x[:160] for x in changed[:8])
            row = f"{st:16} {k:14} {f0:>12}→{f1:<12} {' '.join(flags) or 'ok':24} trace: {trace[:110]}\n{'':32}changed: {summary}"
            rows.append(row)
            if flags:
                flagged.append(row)
    open(os.path.join(out, "table.txt"), "w").write("\n".join(rows) + "\n")
    open(os.path.join(out, "flags.txt"), "w").write("\n".join(flagged) + "\n")
    print("\n".join(flagged))
    print(f"{len(rows)} cells, {len(flagged)} flagged → {out}/table.txt")


def probe(states, out):
    """One run through every state's set-up: does each come up?"""
    order = [s for s in states if not s.startswith("vim")] + [s for s in states if s.startswith("vim")]
    lines = ["wait 1500"]
    for st in order:
        once, pre, want, _ = STATES[st]
        lines += ["cmd qa:reset"] + once + pre + ["wait 250", f"cmd qa:mark:PROBE {st} {want}", "cmd keymap:context", "dump", "cmd qa:files"]
    lines += ["cmd qa:reset", "quit"]
    global script_for
    script_for = lambda cells: "\n".join(lines) + "\n"
    log = run("probe", [], out)
    cur = None
    for line in open(log, errors="replace"):
        if line.startswith("QAMARK PROBE"):
            cur = line.split()[2:]
        elif cur and line.startswith("STATE keymap:"):
            got = re.search(r"focus=(\w+)", line).group(1)
            print(f"{cur[0]:16} want={cur[1]:14} got={got}" + ("" if got == cur[1] else "   <-- SETUP FAILS"))
            cur = None
        elif "panicked" in line:
            print("PANIC", line.strip())


if __name__ == "__main__":
    main()
