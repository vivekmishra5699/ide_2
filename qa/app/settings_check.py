#!/usr/bin/env python3
"""Settings added by the eleven tracks, end to end on the settings page:
each is found by its title, its control changes it (the in-memory value in
`STATE settings values`), `settings.json` gets exactly that one key, and the
value is still there after a restart. Also screenshots every category at
1280×800 (look for clipping).

    python3 qa/app/settings_check.py OUT [id …]

Env: RUNSLOT (optional semaphore wrapper).
"""
import json, os, re, shutil, subprocess, sys

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.abspath(os.path.join(HERE, "..", ".."))

NEW = ["insert_spaces", "detect_indentation", "end_of_line", "render_whitespace", "rulers", "inline_completions",
       "inline_diagnostics", "document_highlights", "search_smart_case", "preview_tabs", "hot_exit",
       "explorer_compact_folders", "explorer_auto_reveal", "terminal_link_browser", "terminal_activate_env",
       "terminal_option_as_meta", "terminal_shell", "git_ai_model", "git_auto_fetch_minutes",
       "claude_notifications", "preferred_line_length",
       # The Zed gap pass, steps 2 and 3 (qa2-app).
       "diff_view", "diff_ignore_whitespace", "smooth_scrolling", "zen_centered_width", "zen_line_numbers",
       "zen_full_screen", "claude_review_in_editor", "inline_assist_model", "test_gutter"]
BASE = {"lsp_auto_install": False}


def schema():
    s = open(os.path.join(ROOT, "crates/app/src/settings.rs")).read()
    body = s[s.index("pub const SCHEMA: &[SettingDef] = &["):]
    out = []
    for m in re.finditer(r'SettingDef \{ id: "([^"]+)", category: (\d+), title: "((?:[^"\\]|\\.)*)"', body):
        out.append((m.group(1), int(m.group(2)), m.group(3)))
    cats = re.search(r'pub const CATEGORIES: &\[&str\] = &\[([^\]]*)\]', s).group(1)
    return out, [c.strip().strip('"') for c in cats.split(",")]


def run(out, name, steps, cfg, size="1400x900"):
    proj = os.path.join(out, "proj")
    if not os.path.exists(proj):
        os.makedirs(proj)
        open(os.path.join(proj, "a.py"), "w").write("x = 1\n")
    script = os.path.join(out, name + ".txt")
    open(script, "w").write("\n".join(["wait 1200"] + steps + ["quit"]) + "\n")
    log = os.path.join(out, name + ".log")
    env = dict(os.environ, IDE2_BACKGROUND="1", IDE2_CONFIG_DIR=cfg, IDE2_SCRIPT=script, IDE2_WINDOW_SIZE=size,
               ZDOTDIR=os.path.join(out, "zdot"))
    os.makedirs(env["ZDOTDIR"], exist_ok=True)
    argv = ["timeout", "60", os.path.join(ROOT, "target/debug/ide2"), proj]
    if os.environ.get("RUNSLOT"):
        argv = [os.environ["RUNSLOT"]] + argv
    with open(log, "w") as f:
        subprocess.run(argv, cwd=proj, env=env, stdout=f, stderr=subprocess.STDOUT)
    return open(log, errors="replace").read()


def page_values(log):
    vals = None
    for line in log.splitlines():
        if line.startswith("STATE settings values: "):
            vals = dict(kv.split("=", 1) for kv in line[len("STATE settings values: "):].split(" | "))
    return vals or {}


def main():
    if len(sys.argv) < 2:
        print(__doc__); sys.exit(2)
    out = os.path.abspath(sys.argv[1])
    ids = sys.argv[2:] or NEW
    sch, cats = schema()
    index = {sid: i for i, (sid, _, _) in enumerate(sch)}
    shutil.rmtree(out, ignore_errors=True)
    os.makedirs(out)
    ok = True
    for sid in ids:
        if sid not in index:
            print(f"{sid:26} MISSING from SCHEMA"); ok = False; continue
        i = index[sid]
        _, cat, title = sch[i]
        cfg = os.path.join(out, "cfg-" + sid)
        os.makedirs(cfg)
        json.dump(BASE, open(os.path.join(cfg, "settings.json"), "w"))
        log1 = run(out, sid + "-1", ["cmd OpenSettings", "wait 300", "text " + title, "wait 300", "dump",
                                     f"clicknth 0 SettingAct({i},", "wait 300", "dump"], cfg)
        before_after = [page_values(b) for b in log1.split("SCRIPT clicknth")]
        v0 = before_after[0].get(sid)
        v1 = before_after[1].get(sid) if len(before_after) > 1 else None
        clicked = re.search(rf"SCRIPT   -> SettingAct\({i},", log1) is not None
        try:
            now = json.load(open(os.path.join(cfg, "settings.json")))
        except Exception as e:
            now = {"<unreadable>": str(e)}
        changed = sorted(k for k in set(now) | set(BASE) if now.get(k) != BASE.get(k))
        log2 = run(out, sid + "-2", ["dump"], cfg)
        v2 = page_values(log2).get(sid)
        good = clicked and v0 != v1 and changed == [sid] and v2 == v1
        ok &= good
        print(f"{sid:26} [{cats[cat]}] {'ok ' if good else 'BAD'} found={clicked} {v0!r} -> {v1!r} json_changed={changed} after_restart={v2!r}", flush=True)
    # Every category at 1280x800.
    cfg = os.path.join(out, "cfg-shots")
    os.makedirs(cfg)
    steps = ["cmd OpenSettings", "wait 300"]
    for c in range(len(cats)):
        steps += [f"clickzone SettingCat({c})", "wait 250", f"shot {out}/cat{c}.png"]
    run(out, "categories", steps, cfg, size="1280x800")
    print("category screenshots:", " ".join(f"{out}/cat{c}.png ({n})" for c, n in enumerate(cats)))
    sys.exit(0 if ok else 1)


if __name__ == "__main__":
    main()
