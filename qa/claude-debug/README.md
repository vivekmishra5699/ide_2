# Claude drives the debugger — QA scripts

Each script runs the real app (background window, isolated config dir) on a
copy of `proj/` and prints the tool answers as `IDETOOL` lines plus `STATE`
lines. Build first (`cb build -p ide-app`), then:

```
qa/claude-debug/run.sh python_basics.txt /tmp/somewhere/out1
qa/claude-debug/run.sh python_edges.txt  /tmp/somewhere/out2
qa/claude-debug/run.sh node.txt          /tmp/somewhere/out3
qa/claude-debug/run.sh ui_entry.txt      /tmp/somewhere/out4
```

The runner points the editor at the stub CLI (`qa/claude/stub_claude.py`)
for every script but `live_*`, so not even the Claude panel's start-up
handshake reaches the real CLI (`CLAUDE_BIN=$(which claude)` overrides);
`OUT/log.txt` keeps the whole log.

The first Python / Node run installs debugpy / vscode-js-debug into
`OUT/cfg/tools` (network) — unless `DEBUG_TOOLS=/dir` (with `py/` and
`js-debug/`) is set: it is linked as `OUT/cfg/tools` and nothing is
downloaded (post-merge QA ran it that way). The terminal's shell reads an
empty `ZDOTDIR` (`OUT/zdot`). Screenshots land in `OUT/`.

`cmd idetool:NAME:JSON` calls an editor tool exactly as Claude does (no Claude
CLI involved); the answer prints as
`IDETOOL <n> <tool> ok|ERROR after <ms> ms` followed by `IDETOOL <n> | …` lines.
A second answer to the same call would print `DUPLICATE-REPLY`. `dump` prints
`STATE claudedebug: … waits=[…] … harness_unanswered=[…]`: both must be empty
at the end of every script.

| Script | What it proves |
|---|---|
| `python_basics.txt` | errors that say what to do (no session, bad file, line out of range); breakpoint → `debug_start` blocks until the stop and returns location + source + locals + stack; variables by path, evaluate (and its error), stack trace, other frame, step, step ×3, continue across calls (output since last stop), status, clear, continue to exit (exit code + output). Shots: `py_stopped.png`, `py_exited.png`. |
| `python_edges.txt` | uncaught exception pauses with `Exception: KeyError: 'cid'`; second `debug_start` replaces a live session; conditional breakpoint and logpoint; timeout while the program runs on; continue + pause arriving together (both answered by the one stop); parallel inspections; step refused while running; user's Stop (`DebugStop`) while continue waits; program exits while continue waits; `debug_stop`. Shot: `edge_exception.png`. |
| `node.txt` | the same through js-debug: breakpoint, locals, evaluate, continue, step, stack trace without Node internals, exit; uncaught `TypeError` pauses. Shots: `node_stopped.png`, `node_exception.png`. |
| `reset_chip.txt` | starting the conversation over (`threads:clear`, what the header's New button did before conversations could run side by side; it now opens one beside) while `debug_start` waits on `loop.py` (never stops): the call is answered "The conversation was reset.", the program keeps running (`debug_status` says so), and `driving=` goes from `Some("start loop.py")` to `None` (the status-bar / Run and Debug "Claude" chips disappear). Shots: `reset_before.png`, `reset_after.png`. |
| `ui_prompts.txt` | the Allow prompts (the harness sends the CLI's permission request, `cmd idetool:ask:NAME:JSON`): a plain breakpoint is allowed without one (`asks=0`); `debug_start` (file with arguments, `python -m pytest -x`), a conditional breakpoint, a logpoint and `debug_evaluate` each get a card saying what runs: `$ python3 billing.py --verbose 'two words'`, the interpreter's path, the folder, the expression. Shots: `prompt_start.png`, `prompt_condition.png`, `prompt_evaluate.png`. |
| `user_session.txt` | the user's own paused session (F9 + F5 on `crash.py`): Claude's `debug_start` is refused ("The user started this debug session themselves …"), `debug_status` / `debug_variables` / `debug_evaluate` work on it; after the user's ⇧F5, `debug_start` runs. Shot: `user_session_kept.png`. |
| `take_over.txt` | while Claude drives: the "Claude is debugging · loop.py" bar at the foot of Run and Debug (Continue / Step / Stop / Take over), its Step button steps (line 1 → 3), the status-bar chip opens Run and Debug, Take over answers Claude's waiting `debug_continue` ("The user took over the debugger …"), refuses its next call, `driving=None`, the program keeps running. Shots: `bar_paused.png`, `bar_running.png`, `after_take_over.png`. |
| `threads_switch.txt` | two conversations (stub CLI, `[[ide …]]`): the first's `debug_start` on `loop.py` waits; the user switches to a second, which calls `debug_status` (allowed: it is on screen) and has its own turn stopped — the first's call is **not** answered "the user stopped Claude's turn" (`waits=["Start#1"]` stays); back in the first, Stop answers it there and the "Claude" chips go (`driving=None`). Shots: `switch_second_stopped.png`, `switch_first_stopped.png`. |
| `ui_entry.txt` | the Run and Debug view's "Ask Claude to debug it" button and the palette command *Debug: Ask Claude to Debug…* open the Claude panel with a prompt; the status-bar chip "Claude · step over ×2" and the view's "Claude" chip while Claude drives. Shots: `ui_empty_state.png`, `ui_ask_prefilled.png`, `ui_palette.png`, `ui_driving.png`. |

Live runs with the real Claude CLI (use the signed-in subscription; keep them
few). `debug_start`, `debug_evaluate` and conditional breakpoints / logpoints
ask the user first (the other debugger tools are pre-approved); these scripts
press Allow on each prompt:

| Script | Expect |
|---|---|
| `live_python.txt` | Claude sets breakpoints in `billing.py`, starts it, evaluates, continues across customers and explains that `Invoice.clone` shares the `Line` objects (alice's discounts leak into bob's and carol's). ~30 s. Read the CLI transcript in `~/.claude/projects/<slug>/<session>.jsonl` to see each `mcp__ide2__debug_*` call and answer. |
| `live_node.txt` | Claude finds that `stats.js` sorts numbers as strings (`sort()` without a comparator). ~20 s. |
| `live_stop.txt` | Claude's `debug_start` blocks on a program that never stops; the script presses the chat's Stop: `waits` goes from `["Start#1"]` to `[]`, the chat shows "■ Stopped"; a follow-up prompt pauses the still-running program and reads `count`. |
