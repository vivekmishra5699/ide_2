# The whole app — QA (`qa-app` pass on the merged build)

Checks that cut across the tracks: every command in many states, idle cost,
the settings page, which key reaches which panel. All runs are background
windows with a fresh config folder, the stub Claude CLI
(`qa/claude/stub_claude.py`), `lsp_auto_install` off, an empty `ZDOTDIR` and
`IDE2_DEBUG_DRYRUN=1` (lldb / Delve launches only recorded). Build first:
`…/bin/cg build -p ide-app`. Prefix with the run semaphore
(`RUNSLOT=…/bin/runslot` for the Python drivers, `…/bin/runslot qa/app/run.sh …`).

| Script | What it shows |
|---|---|
| `sweep.py OUT [--states …] [--only …]` | Every `Command::all()` through `cmd <Name>` in fourteen states — no file open, an untitled buffer, a text file, an image tab, a diff tab, a split, vim mode, no git repository, a paused Python debug session (needs `DEBUG_TOOLS`), and (qa2-app) `panes4` a 2×2 pane tree, `sbs` a side-by-side working-tree diff, `zen` zen mode (`cmd qa:zen:on`), `threads` two conversations with the stub CLI (`cmd qa:chat:on`). The state is set up again before each command, then the command, a short wait and two Escapes. Reports panics (the next run starts after the command), hangs (a step over 2 s late, from `IDE2_EVENT_TRACE`'s `AT` lines), ERROR / WARN log lines, error toasts (`TOAST error:` in test runs) and what was recorded instead of opened (`STATE external`). Commands that reach outside the app are listed as not run (clipboard, Chrome, Quit, the CLI link, the extension gallery, profilers). |
| `idle.py OUT [scenario…] [--bin PATH]` | After each scenario settles with focus off, a 20 s idle window: frames presented (`IDE2_PERF`, less the one the reset step asks for), event-loop wake-ups (`AT … wakes=N`), and the process's CPU time and idle wake-ups from `top`. Scenarios: empty window, TypeScript file with its server, search view with results, the Outline view, an expanded git hunk, a diff tab, Project Diff, finished glides, four panes, a finished terminal command, a paused debug session, the Claude panel after a reply, three conversations, 300 tests run, the inline assistant's answer, and (qa2-app) `chord` (a ⌘K left to time out), `keymapeditor` (the Keyboard Shortcuts editor open), `zen` (zen mode with the blame column), `testwatch` (test watching on). |
| `settings_check.py OUT [id…]` | Each setting the eleven tracks and the Zed gap pass (steps 2–3: `diff_view`, `diff_ignore_whitespace`, `smooth_scrolling`, `zen_*`, `claude_review_in_editor`, `inline_assist_model`, `test_gutter`) added: found on the settings page by its title, its control changes the value (`STATE settings values`), `settings.json` gets exactly that one key, the value is there after a restart. Then a screenshot of every category at 1280×800. |
| `01_key_focus.txt` (`run.sh SCRIPT OUT`) | With the find bar open, a click in the Claude prompt keeps the typing there (the query is untouched) and a click on the bar takes it back; in the terminal ⌥⌫ / ⌃U / ⌃A / ⌃K reach the shell and ⌘Z, ⌘/, ⌥↑ leave the file behind it alone; in the explorer ⇧⌘Z / ⌘Y do not redo the editor; after ⌘B hides the Search view, typing goes to the editor. |
| `02_terminal_allow.txt` (`run.sh SCRIPT OUT`) | The terminal's allow-list (acceptance pass): from a focused terminal ⌘S saves the file behind it (toast "Saved main.py"), ⌘P opens Go to File, ⌘\\ splits the editor; ⌃C interrupts `sleep 30`, ⌃R / ⌃G reach the shell; ⌘D, ⌘K, ⌘L, ⇧⌘K leave the file alone (`BUF 1 | # dirtydef add…`); ⌃` hides the terminal. ⌘K clears the terminal, as in VS Code (a `terminalFocus` binding, `keymap.rs`): the `term` dump after it shows only the prompt. |

| `05_panel_keys.txt` (qa2-app) | Keys that move to a panel give it the keyboard: after ⌃` from the Claude prompt, the explorer and the Outline view the typing reaches the shell; ⌘F from the commit box and the Outline view types into the find bar; ⌘/ in the Outline view comments nothing; ⌘, from a focused terminal: the settings page has the keys (`focus=settings`, nothing typed in the shell); ⇧⌘P over the settings page opens the palette; ⌘K clears the Debug Console. |
| `06_click_focus.txt` (qa2-app) | A click in the terminal or the Claude prompt takes the keyboard from the explorer, the Outline view, the Test Explorer's filter, the commit box and the Search view (after the commit box the terminal's typing went into the commit message). |
| `restore_all.sh OUT` (qa2-app) | Start-up and restore with everything at once: `03_restore_all_a.txt` sets up a 2×2 pane tree, a pinned tab, a preview tab, unsaved edits in two files (hot exit), two breakpoints, two conversations (one streaming with a queued message and a draft), with a custom `keybindings.json`, `.ide2/settings.json` and an `.editorconfig`, and quits; `03_restore_all_b.txt` launches three times on the same config: the session lines are identical each time (panes, pins, preview, dirty buffers and their text, breakpoints, the held queue and the draft, the keymap, `tab_width` 2 from the project). Not restored, by design: the Claude panel's visibility. |
| `surfaces.sh OUT` (qa2-app) | Screenshots of the new surfaces (`04_surfaces.txt`) at 1400×900 and 1280×800 — four panes, side-by-side diff, Project Diff, blame column, Outline view, Test Explorer with results and coverage, the inline assistant's field and streamed answer, conversations strip and History, Keyboard Shortcuts editor, zen mode, jump labels — and the activity bar at the minimum window height (880×520). |

Hooks (`qa_hooks.rs`): `cmd qa:reset` (nothing modal, one group, no tabs —
edits dropped —, panels closed, the sidebar on the explorer, the debugger
stopped), `qa:files` (`STATE qa-file:` every buffer's text), `qa:mark:TEXT`,
`qa:ctx:LABEL` (click an open context menu's item by label),
`qa:setting:ID` (click a setting's control on the settings page by id),
`qa:zen:on`, `qa:chat:on`.

Results on the merged build (2 Dec): see the QA report. Not covered: real
focus changes (only `cmd focus:off`), a real system notification.
