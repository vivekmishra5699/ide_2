#!/usr/bin/env python3
"""Run ide2 with a script; each time `dump` prints `STATE res-group` lines,
measure the same pids from outside (footprint, ps) and print both.
Usage: verify.py BINARY PROJECT CFG SCRIPT LOG [extra env K=V...]"""
import subprocess, sys, os, re, collections
binary, proj, cfg, script, log = sys.argv[1:6]
# Terminals get an empty zsh config so the user's shell history is untouched.
zdot = os.path.join(os.path.dirname(os.path.abspath(log)), "zdot"); os.makedirs(zdot, exist_ok=True)
env = dict(os.environ, ZDOTDIR=zdot, IDE2_BACKGROUND="1", IDE2_WINDOW_SIZE="1400x900", IDE2_CONFIG_DIR=cfg, IDE2_SCRIPT=script)
for kv in sys.argv[6:]:
    k, v = kv.split("=", 1); env[k] = v
p = subprocess.Popen(["timeout", "120", binary, "."], cwd=proj, env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, errors="replace")
groups = collections.OrderedDict()
seen = {}
def external(pids):
    fp = {}
    out = subprocess.run(["footprint", "--noCategories", "-f", "bytes"] + [str(x) for x in pids], capture_output=True, text=True).stdout
    for m in re.finditer(r"\[(\d+)\]: \S+\s+Footprint: (\d+) B", out):
        fp[int(m.group(1))] = int(m.group(2))
    ps = {}
    out = subprocess.run(["ps", "-o", "pid=,ppid=,rss=,%cpu=,command=", "-p", ",".join(str(x) for x in pids)], capture_output=True, text=True).stdout
    for line in out.splitlines():
        parts = line.split(None, 4)
        if len(parts) >= 5:
            ps[int(parts[0])] = (int(parts[1]), int(parts[2]), parts[3], parts[4][:70])
    return fp, ps
with open(log, "w") as f:
    for line in p.stdout:  # the log (stdout) and STATE lines (stderr) together
        line = re.sub(r"\x1b\[[0-9;]*m", "", line)
        f.write(line)
        if line.startswith("STATE res-group"):
            m = re.match(r"STATE res-group (\S+) pids=(\S+)", line)
            groups[m.group(1)] = [(int(a), b, int(c)) for a, b, c in (x.split(":") for x in m.group(2).split(","))]
        elif groups and not line.startswith("STATE res"):
            pids = [pid for g in groups.values() for pid, _, _ in g]
            gone = [pid for pid in seen if pid not in pids]
            if gone:
                alive = subprocess.run(["ps", "-o", "pid=", "-p", ",".join(map(str, gone))], capture_output=True, text=True).stdout.split()
                for pid in gone:
                    print(f"  no longer listed: pid {pid} ({seen[pid]}) -> {'STILL RUNNING' if str(pid) in alive else 'process gone (ps)'}")
                    del seen[pid]
            for key, members in groups.items():
                for pid, _, _ in members:
                    seen[pid] = key
            fp, ps = external(pids)
            print(f"{'group':18} {'pid':>6} {'meter KB':>9} {'footprint KB':>12} {'diff%':>6} {'ps rss KB':>9} {'ps %cpu':>7}  command")
            for key, members in groups.items():
                for pid, name, kb in members:
                    f_kb = fp.get(pid, 0) // 1024
                    diff = (kb - f_kb) * 100.0 / f_kb if f_kb else float('nan')
                    pp = ps.get(pid, (0, 0, "-", "(gone)"))
                    print(f"{key:18} {pid:>6} {kb:>9} {f_kb:>12} {diff:>6.1f} {pp[1]:>9} {pp[2]:>7}  {pp[3]}")
            groups.clear()
        if line.startswith("STATE res") or "SCRIPT !" in line or "panicked" in line or line.startswith("STATE lsp-check") or line.startswith("perf[") \
                or re.match(r"STATE (completion|hover|actions|popups|editor):", line) or "resources: waking" in line or " asleep (" in line:
            print(line.rstrip())
p.wait()
