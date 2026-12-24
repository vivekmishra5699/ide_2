#!/usr/bin/env python3
"""Idle with extensions active: after ESLint, Prettier, Tailwind and the
spell checker have started and answered, an idle window must present 0
frames, and neither the editor, the extension host nor the servers the
host started may keep working.

    python3 qa/exthost/idle.py OUT [EXT_ID …]

EXTS (unpacked extensions, see fetch.sh) and ESLINT_NODE_MODULES as for
run.sh. Prints frames, CPU (ms per second) and wake-ups for the editor and
for the host, and CPU for each server the host started.
"""
import os, re, shutil, subprocess, sys, time

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.abspath(os.path.join(HERE, "..", ".."))
sys.path.insert(0, os.path.join(ROOT, "qa", "app"))
import idle as app_idle  # noqa: E402  (top(), the same sampling)

REAL = os.path.expanduser("~/Library/Application Support/ide2")
DEFAULT = ["dbaeumer.vscode-eslint", "esbenp.prettier-vscode", "bradlc.vscode-tailwindcss", "streetsidesoftware.code-spell-checker", "formulahendry.auto-rename-tag"]


def children(pid):
    out = subprocess.run(["ps", "-Ao", "pid=,ppid=,comm="], capture_output=True, text=True).stdout
    kids = {}
    names = {}
    for line in out.splitlines():
        f = line.split(None, 2)
        if len(f) >= 2:
            kids.setdefault(int(f[1]), []).append(int(f[0]))
            names[int(f[0])] = f[2] if len(f) > 2 else ""
    return kids, names


def cpu_of(pids):
    if not pids:
        return {}
    out = subprocess.run(["ps", "-o", "pid=,time=", "-p", ",".join(map(str, pids))], capture_output=True, text=True).stdout
    res = {}
    for line in out.splitlines():
        pid, t = line.split()
        m = re.match(r"(?:(\d+):)?(\d+):(\d+(?:\.\d+)?)", t)
        h, mi, s = m.groups()
        res[int(pid)] = int(h or 0) * 3600 + int(mi) * 60 + float(s)
    return res


def main():
    args = sys.argv[1:]
    if not args:
        print(__doc__)
        sys.exit(2)
    out = os.path.abspath(args[0])
    ids = args[1:] or DEFAULT
    exts = os.environ.get("EXTS", os.path.join(out, "..", "exts"))
    shutil.rmtree(out, ignore_errors=True)
    os.makedirs(out)
    proj = os.path.join(out, "proj")
    shutil.copytree(os.path.join(HERE, "project"), proj)
    if os.environ.get("ESLINT_NODE_MODULES"):
        os.symlink(os.environ["ESLINT_NODE_MODULES"], os.path.join(proj, "node_modules"))
    subprocess.run("git init -q && git add -A && git -c user.name=qa -c user.email=qa@local commit -qm init", shell=True, cwd=proj, check=True)
    cfg = os.path.join(out, "cfg")
    os.makedirs(os.path.join(cfg, "extensions", "vsx"))
    for x in ("lsp-servers", "node"):
        os.symlink(os.path.join(REAL, x), os.path.join(cfg, x))
    if os.path.exists(os.path.join(REAL, "shell-path.txt")):
        shutil.copy(os.path.join(REAL, "shell-path.txt"), cfg)
    for i in ids:
        src = [d for d in os.listdir(exts) if d.startswith(i + "-")]
        if not src:
            print("missing", i, "in", exts)
            sys.exit(2)
        shutil.copytree(os.path.join(exts, src[0]), os.path.join(cfg, "extensions", "vsx", src[0]))
    open(os.path.join(cfg, "settings.json"), "w").write('{"lsp_auto_install": false}\n')
    zdot = os.path.join(out, "zdot")
    os.makedirs(zdot)
    steps = ["wait 2500", "cmd open:src/lint.js", "wait 5000", "cmd open:index.html", "wait 6000", "cmd lsp:hover:5:20", "wait 2000",
             "cmd open:notes.md", "wait 5000", "cmd open:src/ugly.js", "wait 1500", "cmd FormatDocument", "wait 3000", "key escape",
             "dump", "cmd focus:off", "wait 8000", "cmd perf:reset", "wait 20000", "cmd perf:report:idle", "dump", "quit"]
    script = os.path.join(out, "script.txt")
    open(script, "w").write("\n".join(steps) + "\n")
    log = os.path.join(out, "log.txt")
    env = dict(os.environ, IDE2_BACKGROUND="1", IDE2_CONFIG_DIR=cfg, IDE2_SCRIPT=script, ZDOTDIR=zdot, IDE2_EVENT_TRACE="1", IDE2_PERF="1", IDE2_LOG="info", IDE2_WINDOW_SIZE="1400x900")
    with open(log, "w") as f:
        p = subprocess.Popen(["timeout", "120", os.path.join(ROOT, "target/debug/ide2"), proj], cwd=proj, env=env, stdout=f, stderr=subprocess.STDOUT)
        pid = None
        t0 = time.time()
        while pid is None and time.time() - t0 < 10:
            r = subprocess.run(["pgrep", "-P", str(p.pid)], capture_output=True, text=True)
            pid = int(r.stdout.split()[0]) if r.stdout.split() else None
            time.sleep(0.2)
        res = {}
        while p.poll() is None:
            if "SCRIPT wait 20000" in open(log, errors="replace").read():
                time.sleep(1.5)
                kids, names = children(pid)
                host = next((k for k in kids.get(pid, []) if "exthost" in names.get(k, "") or "ide2" in names.get(k, "")), None)
                servers = kids.get(host, []) if host else []
                a_app, a_host = app_idle.top(pid), app_idle.top(host) if host else None
                c0 = cpu_of(servers)
                time.sleep(17)
                b_app, b_host = app_idle.top(pid), app_idle.top(host) if host else None
                c1 = cpu_of(servers)
                if a_app and b_app:
                    res["editor"] = "cpu=%.1f ms/s wake-ups=%.1f/s" % ((b_app[0] - a_app[0]) * 1000 / 17, (b_app[1] - a_app[1]) / 17)
                if a_host and b_host:
                    res["host"] = "cpu=%.1f ms/s wake-ups=%.1f/s" % ((b_host[0] - a_host[0]) * 1000 / 17, (b_host[1] - a_host[1]) / 17)
                res["servers"] = ", ".join("%s:%s %.1f ms/s" % (s, os.path.basename(names.get(s, "")), (c1.get(s, 0) - c0.get(s, 0)) * 1000 / 17) for s in servers)
                break
            time.sleep(0.3)
        p.wait()
    frames = None
    for line in open(log, errors="replace"):
        if line.startswith("SCRIPT cmd perf:report:idle"):
            frames = 0
        m = re.match(r"perf\[idle\]: (\d+) frames", line)
        if m:
            frames = max(0, int(m.group(1)) - 1)
    states = [l.strip() for l in open(log, errors="replace") if l.startswith("STATE host-ext")]
    print("frames in 20 s idle=%s" % frames)
    for k in ("editor", "host", "servers"):
        print("%-8s %s" % (k, res.get(k)))
    for s in sorted(set(states)):
        print(s[:160])
    panics = [l for l in open(log, errors="replace") if "panicked" in l]
    if panics:
        print("PANIC", panics[0].strip())


if __name__ == "__main__":
    main()
