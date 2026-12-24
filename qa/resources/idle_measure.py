#!/usr/bin/env python3
"""Launch ide2 with a script and measure its CPU time between the
`cmd perf:reset` and `cmd perf:report:...` steps (ps cputime), and print
the perf report. Usage: idle_measure.py BINARY PROJECT CFG SCRIPT LOG"""
import subprocess, sys, os, time, re, ctypes
libc = ctypes.CDLL("/usr/lib/libSystem.B.dylib")
class RI(ctypes.Structure):
    _fields_ = [("uuid", ctypes.c_uint8 * 16)] + [(n, ctypes.c_uint64) for n in "user system pkg_idle intr pageins wired resident phys_footprint start exit cu cs cpi cii cp ce rd wr".split()]
tb = (ctypes.c_uint32 * 2)(); libc.mach_timebase_info(ctypes.byref(tb))
def rusage(pid):
    ri = RI(); libc.proc_pid_rusage(pid, 2, ctypes.byref(ri))
    return (ri.user + ri.system) * tb[0] / tb[1] / 1e9, ri.pkg_idle + ri.intr
binary, proj, cfg, script, log = sys.argv[1:6]
env = dict(os.environ, IDE2_BACKGROUND="1", IDE2_WINDOW_SIZE="1400x900", IDE2_CONFIG_DIR=cfg, IDE2_SCRIPT=script, IDE2_PERF="1")
p = subprocess.Popen(["timeout", "120", binary, "."], cwd=proj, env=env, stderr=subprocess.PIPE, stdout=subprocess.DEVNULL, text=True, errors="replace")
def cputime(pid):
    out = subprocess.run(["ps", "-o", "time=", "-p", str(pid)], capture_output=True, text=True).stdout.strip()
    if not out: return None
    m = re.match(r"(?:(\d+):)?(\d+):(\d+(?:\.\d+)?)", out)
    if not m: return None
    h = int(m.group(1) or 0); mi = int(m.group(2)); s = float(m.group(3))
    return h * 3600 + mi * 60 + s
def app_pid():
    # the ide2 child of `timeout`
    out = subprocess.run(["pgrep", "-P", str(p.pid)], capture_output=True, text=True).stdout.split()
    return int(out[0]) if out else None
t0 = c0 = None
with open(log, "w") as f:
    for line in p.stderr:
        line = re.sub(r"\x1b\[[0-9;]*m", "", line)
        f.write(line)
        if "SCRIPT cmd perf:reset" in line:
            pid = app_pid(); t0 = time.time(); c0 = cputime(pid); r0 = rusage(pid)
        elif "SCRIPT cmd perf:report" in line and t0 is not None:
            pid = app_pid(); t1 = time.time(); c1 = cputime(pid); r1 = rusage(pid)
            print(f"IDLE window {t1-t0:.1f}s: ps cputime {c1-c0:.2f}s = {100*(c1-c0)/(t1-t0):.2f}% | rusage cpu {r1[0]-r0[0]:.3f}s = {100*(r1[0]-r0[0])/(t1-t0):.2f}%, wakeups {r1[1]-r0[1]} ({(r1[1]-r0[1])/(t1-t0):.1f}/s) (pid {pid})")
        elif line.startswith("perf[") or "STATE res" in line or "SCRIPT !" in line or "panicked" in line:
            print(line.rstrip())
p.wait()
