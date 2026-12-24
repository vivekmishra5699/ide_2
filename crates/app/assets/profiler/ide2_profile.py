"""ide2's sampling profiler for Python (written by the editor; safe to delete).

    python ide2_profile.py OUT_DIR SCRIPT [ARGS...]

Runs SCRIPT as __main__ exactly like `python SCRIPT ARGS` would (same argv,
import path, working directory and exit status) while a helper thread looks
at every thread's stack with sys._current_frames() a few hundred times a
second. When the program ends -- normally, through sys.exit, an uncaught
exception or Ctrl+C -- the samples go to OUT_DIR/profile-<pid>.json, which
the editor turns into a heat map on the code. No root, no packages needed.
"""
import os
import sys
import threading
import time


def _main():
    if len(sys.argv) < 3:
        sys.stderr.write("usage: ide2_profile.py OUT_DIR SCRIPT [ARGS...]\n")
        sys.exit(2)
    out_dir = sys.argv[1]
    script = sys.argv[2]
    del sys.argv[:2]  # now [SCRIPT, ARGS...], as the program expects
    here = os.path.abspath(__file__)
    # `python SCRIPT` puts the script's directory first on the import path.
    sys.path[0] = os.path.dirname(os.path.abspath(script))
    interval = float(os.environ.get("IDE2_PROFILE_INTERVAL", "0.002"))
    try:
        # The sampler needs the GIL to look; a shorter switch interval lets
        # it in on time without changing what the program computes.
        sys.setswitchinterval(float(os.environ.get("IDE2_PROFILE_SWITCH", "0.001")))
    except Exception:
        pass

    codes = {}  # id(code) -> code (kept alive so ids stay unique)
    stacks = {}  # (thread id, (code id, line, ...) leaf first) -> [count, seconds]
    names = {}
    state = {"ticks": 0, "stop": False, "exit": 0}
    t0 = time.time()
    p0 = time.perf_counter()

    def sample():
        me = threading.get_ident()
        current = sys._current_frames
        perf = time.perf_counter
        sleep = time.sleep
        active = getattr(threading, "_active", {})
        last = perf()
        while not state["stop"]:
            sleep(interval)
            now = perf()
            dt = now - last
            last = now
            frames = current()
            for tid, f in frames.items():
                if tid == me:
                    continue
                key = []
                while f is not None:
                    c = f.f_code
                    i = id(c)
                    if i not in codes:
                        codes[i] = c
                    key.append(i)
                    key.append(f.f_lineno or 0)
                    f = f.f_back
                k = (tid, tuple(key))
                s = stacks.get(k)
                if s is None:
                    stacks[k] = [1, dt]
                    if tid not in names:
                        t = active.get(tid)
                        names[tid] = t.name if t is not None else str(tid)
                else:
                    s[0] += 1
                    s[1] += dt
            del frames
            state["ticks"] += 1

    def ours(filename):
        if filename.startswith("<frozen runpy") or filename.endswith(os.sep + "runpy.py"):
            return True
        return filename == here or (filename.endswith("ide2_profile.py") and os.path.abspath(filename) == here)

    def write():
        if state["stop"]:
            return
        state["stop"] = True
        end = time.perf_counter()
        main_id = threading.main_thread().ident
        frames = []
        index = {}
        samples = []
        for (tid, key), (count, secs) in list(stacks.items()):
            stack = []
            for j in range(len(key) - 2, -1, -2):  # root first
                cid = key[j]
                c = codes[cid]
                # The profiler's own frames and runpy's under the program.
                if not stack and ours(c.co_filename):
                    continue
                fi = index.get(cid)
                if fi is None:
                    fi = index[cid] = len(frames)
                    frames.append([c.co_filename, getattr(c, "co_qualname", c.co_name), c.co_firstlineno])
                stack.append([fi, key[j + 1]])
            if stack:
                samples.append({"thread": names.get(tid, ""), "main": tid == main_id, "stack": stack, "count": count, "us": int(secs * 1e6)})
        doc = {
            "format": "ide2-python-profile",
            "version": 1,
            "python": sys.version.split()[0],
            "pid": os.getpid(),
            "start": t0,
            "duration_us": int((end - p0) * 1e6),
            "interval_us": int(interval * 1e6),
            "ticks": state["ticks"],
            "argv": sys.argv,
            "cwd": os.getcwd(),
            "exit_code": state["exit"],
            "frames": frames,
            "samples": samples,
        }
        try:
            import json

            os.makedirs(out_dir, exist_ok=True)
            final = os.path.join(out_dir, "profile-%d.json" % os.getpid())
            with open(final + ".tmp", "w") as fh:
                json.dump(doc, fh, separators=(",", ":"))
            os.replace(final + ".tmp", final)
        except Exception as e:  # never change the program's own outcome
            sys.stderr.write("ide2 profiler: could not write the profile: %s\n" % e)

    # Uncaught errors print from the program's own frames on, as they would.
    default_hook = sys.excepthook

    def excepthook(et, ev, tb):
        while tb is not None and ours(tb.tb_frame.f_code.co_filename):
            tb = tb.tb_next
        if ev is not None:
            # Newer Pythons print `ev.__traceback__`, not the `tb` argument.
            ev = ev.with_traceback(tb)
        default_hook(et, ev, tb)

    sys.excepthook = excepthook
    import atexit

    # Registered first, so it runs last: after the program's own exit
    # handlers and once its non-daemon threads have finished.
    atexit.register(write)
    threading.Thread(target=sample, name="ide2-profiler", daemon=True).start()
    import runpy

    try:
        runpy.run_path(script, run_name="__main__")
    except SystemExit as e:
        c = e.code
        state["exit"] = c if isinstance(c, int) else (0 if c is None else 1)
        raise
    except KeyboardInterrupt:
        state["exit"] = 130
        raise
    except BaseException:
        state["exit"] = 1
        raise


if __name__ == "__main__":
    _main()
