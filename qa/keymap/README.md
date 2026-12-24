# Keymap — QA (`keymap` track)

Keys the user can own: `when` clauses over the app's focus, two-stroke
chords, `keybindings.json` in VS Code's format with live reload and errors
with line and column, command ids with VS Code aliases, Import from VS Code,
and the Keyboard Shortcuts editor (⌘K ⌘S). Code: `crates/app/src/keymap.rs`
(bindings, defaults, resolution, contexts), `keymap_when.rs` (the `when`
language), `keymap_file.rs` (the file: parse with places, minimal edits),
`keymap_app.rs` (the app side: the step at the top of `handle_key`, context
actions, reload, import, hooks), `keymap_editor.rs` + `keymap_view.rs` (the
editor).

Run one script (background window, empty config dir, fresh copy of
`project/`, the stub Claude CLI):

    …/bin/runslot qa/keymap/run.sh qa/keymap/01_chords.txt OUT_DIR

A script may come with companions of the same name: `.keybindings.json`
(copied into the config dir before launch), `.vscode.json` (VS Code's file
for Import, through `IDE2_VSCODE_KEYBINDINGS`, honoured in background runs
only) and `.hook.sh` (run in the background while the app runs; it edits
`keybindings.json` from outside). `OUT_DIR/keybindings.after.json` is the
file as the run left it.

Hooks for scripts: `cmd keymap:context` (`STATE keymap-context`: the focus
and the context keys that are true), `cmd keymap:resolve:KEYS` (what `cmd+k`
or `cmd+k cmd+s` runs here), `cmd keymap:shortcut:Command` (what menus and
the palette show), `cmd keymap:file` (`KEYFILE` lines), `cmd keymap:import`,
`cmd keymap:editor:open|search:TEXT|select:ID[@KEYS]|conflicts|record|close`.
`dump` prints `STATE keymap:` (user entries, problems, the pending chord,
the status-bar line, the focus), `STATE keymap-trace:` while troubleshooting
is on, and `STATE keymap-editor:` / `STATE keymap-row:` while the editor is
open.

| Script | What it shows |
|---|---|
| `01_chords.txt` | ⌘K: "(⌘K) was pressed. Waiting for second key of chord…" in the status bar and `pending=⌘K`; Esc cancels; ⌘K ⌘9 says "The key combination (⌘K, ⌘9) is not a command."; ⌘K ⌘C twice comments once, ⌘K ⌘U twice uncomments once; ⌘K ⌘0 / ⌘K ⌘J fold / unfold all; ⌘K M the language picker; ⌘K ⌘S the editor, and its "Here" filter (a cheat sheet: only the bindings that win where it was opened from — from the terminal ⌘K is Clear Terminal and Undo is absent); single keys (⌘/) still work; in a focused terminal ⌘K clears it (no chord there); `resolve` shows ⌘K = Clear in the terminal, a chord prefix elsewhere. |
| `02_user_file.txt` (+ `.keybindings.json`, `.hook.sh`) | A user file with comments and a trailing comma: ⇧⌘K comments in Python only (`when: editorLangId == python`), does nothing in Markdown (the default Delete Line removed with `-editor.action.deleteLines`), ⌘K ⌘D deletes the line (an added chord), ⌘S no longer saves and ⌃⌥S does; `shortcut` and the native menu (`nativemenu:dump`: `Save [s 0xc0000]`) show ⌃⌥S. The hook rewrites the file from outside at 9 s: applied without a save in the app (⇧⌘K deletes in Markdown, the menu shows ⌥⌘S). At 17 s it writes a broken file: `TOAST error: keybindings.json has an error at line 2, column 26…`, the shortcuts in use stay, the file is left as written. |
| `03_editor.txt` (+ `.keybindings.json`) | The editor: search by name; Record Keys with ⌥⌘C lists the six bindings of that key (since qa2-app only the two plain defaults, Copy Path and the find bar's Toggle Match Case, say "also bound to" each other: the context rows override by design); change Delete Line to ⌃⌥D (two lines appended to the file, the user's comment and entry untouched); add ⌘D as a second binding — the capture box and the row say it is also bound to Add Selection to Next Find Match and Explorer: Duplicate; the conflicts filter; a `when` set on the user's entry in place; a bad `when` refused with the reason; remove a user binding (its line goes), remove a default (a `-` entry); Reset (the command's entries go, ⇧⌘K is back). Screenshots in `shots/`. |
| `04_import.txt` (+ `.vscode.json`) | Import Keybindings from VS Code: 4 applied (a `when`, a chord, a removal, `ctrl+r`), 2 unknown (an extension's command, a VS Code command with no counterpart); a second import adds nothing ("4 already there"); the imported chord ⌘K ⌘E saves. |
| `05_chord_edges.txt` (qa2-app) | Chords against everything else: ⌘K in the editor then a click in the terminal ends the chord (all of `echo chordtest` reaches the shell); ⌘K then a focus change to the explorer, ⌘C: "(⌘K, ⌘C) is not a command" (editing chords need the editor's keyboard), ⌘/ there comments nothing; a palette opened mid-chord takes the next key; vim normal mode: ⌘K Z is zen, Esc Esc leaves it; IME: the composed é is the chord's second key ("not a command"); after the 5 s timeout ⌘C copies; ⌘K ⌘C in the find bar, the Search view and the Claude prompt is not run (`main.py` stays uncommented); ⌘K ⌘W from the commit box closes all editors (VS Code's, no `when`). |
| `06_user_edges.txt` (+ `.keybindings.json` with a BOM, `.hook.sh`) | `"key": "a"` is reported ("alone is typing, not a shortcut") and `a` types; a user chord ⌘E ⌘E makes ⌘E its prefix (⌘E ⌘E deletes the line) and the conflicts filter lists both rows; `-workbench.action.terminal.clear` makes ⌘K a chord prefix in the terminal (as VS Code); a default removed and added back on the same key still works; Record Keys while a chord waits records ⌘K ⌘S; the hook replaces the file atomically (temporary file + rename) at 10 s: ⌃⌥S saves, ⌘E is Use Selection for Find again. |
| `07_import_when.txt` (+ `.vscode.json`) | Import from VS Code with `when` clauses we do not know (`editorHoverVisible`, `=~` regex, `view == …`, `config.…`, `in`, `isLinux`, `activeEditorGroupIndex`): none fires in `main.py`'s editor except `editorTextFocus && !suggestWidgetVisible`; the `in` clause is reported (line 15) and skipped, never applied unconditionally. |
| `truth_table.py OUT [--states …] [--keys …] [--workers N]` (qa2-app) | 42 keys (⌘C … ⌫ and ⌘K ⌘C) in 32 focus states (every `key_focus` state plus vim modes, the diff tab's sides, Project Diff, PDF, image, zen). Per cell: `cmd qa:reset` (`qa_hooks.rs`), the state set up again with a sentinel typed into its field, the troubleshooting trace (`KEYMAP …`), `dump` and every buffer (`cmd qa:files`) before and after. Flags HIDDEN-EDIT (a buffer changed while the focus was not its editor), TYPED-CMD, SWALLOWED, SETUP, PANIC. Runs are batched (~45 cells, < 118 s each) and resumable (cells already in OUT's logs are kept). `OUT/table.txt`, `OUT/flags.txt`; `--probe` checks that every state comes up. |

Regression for the `handle_key` migration: the key-pressing scripts of the
other suites (see the track report): `qa/app/01_key_focus.txt`,
`02_terminal_allow.txt`, `sweep.py`, `qa/terminal/08` and `14`,
`qa/claude/04`, `qa/explorer` 01–08, `qa/search`, `qa/tabs/03`, `qa/vim`,
`qa/git/05`, `qa/debug/05a`, and after the merges with the other tracks:
`qa/panes` 01–08, `qa/assist` 01–07, `qa/outline` 01–05 and 08,
`qa/tests` 01–03, 06–08, 10–12, 14, `qa/threads` 01–06, 08, 09, 11–13,
`qa/diff` 01–10, `qa/polish` 01–09. (On the final merge three checks fail
for reasons outside the keymap: `qa/panes/08` clicks editor text at a fixed
x that the 14 px wider gutter moved — it passes with `click 614 162`; and
`qa/explorer/01` / `06` count and click the explorer's right-click menu by
position, which `diff`'s new "Select for Compare" item shifted.)

Adding a key that means something else where the focus is (what used to be
a `handle_key` branch): a row in `keymap::CONTEXT_DEFAULTS` with its `when`;
a context key the app does not report yet goes in `KeyContext` (and a new
focus state in `App::key_focus`, in `handle_key`'s order); an action that
is not a `Command` becomes a `keymap::Widget` with an arm in
`App::keymap_widget`. A new `BINDINGS` row of a command that is not safe
while typing gets the implied `!terminalFocus` by itself; one that must run
from the terminal goes in `keymap::runs_from_terminal`.

Truth table on the merged build (qa2-app, 2 Dec): 1,344 cells (32 states ×
42 keys). Flagged and fixed: ⌘K ⌘C edited the file behind the find bar,
the Search view, the terminal's find field (and, untested by the table,
the Claude prompt and the explorer); ⌘/ commented the file from the
explorer and the Outline view; ⌘V / ⌘/ / Tab / Enter / ⌘K ⌘C edited a PDF
tab's hidden buffer (marked unsaved); ⌃` from the Claude prompt, the
explorer or the Outline view and ⌘F from the commit box, the Outline view
or the Test filter left the typing where it was; ⌘, from the terminal, the
inline-assist field or the find bar left the typing there; ⌘K in the Debug
Console started a chord; the settings page swallowed ⇧⌘P, ⌘P, ⌘S, ⌘B.
Re-run of those states with the keys concerned after the fixes: no cell
flagged but the inline assistant's Enter (it sends the prompt; the answer
streams into the file on screen, as designed). Flags that are the
detector's, not the app's: SWALLOWED in the settings page and the Debug
Console (their field text is not in `dump`).

Changed by the QA pass after the merge (qa2-app): a chord or a context
binding with no `when` of its own whose command edits the editor
(`keymap::edits_editor`: the Edit category, Format, Organize Imports, Fix
All, Revert Change, the multi-cursor and selection commands) runs only
while the editor has the keyboard — from the find bar, the Search view, the
Claude prompt, the commit box, the terminal's find field or the explorer it
is "not a command" (⌘K ⌘C commented the file behind them); the explorer
swallows the editing keys too (⌘/ commented the open file); a click ends a
waiting chord; ⌘K in the Debug Console clears it (`inDebugRepl`, a widget:
the keymap step had made it a chord prefix there); a plain-letter key in
keybindings.json is reported, not listed; the conflicts filter leaves out
context defaults against the plain bindings they override and flags a user
chord whose first key is a key of its own.

Behaviour that changed on purpose: ⌘K clears a focused terminal (VS Code's
binding; it did nothing before) — `qa/app/02_terminal_allow.txt`'s `term`
output is empty after it; ⌘A in a focused terminal no longer selects the
file behind it; ⌃C … ⌃Z in the explorer (macOS) are no longer the
explorer's clipboard keys (⌘ only); ⌥⌘Z denies a waiting Claude approval
also while the find bar or the Search view has the keyboard; ⌃Tab no longer
opens the switcher while a modal field (quick finder, rename box, inline
explorer rename…) has the keyboard.
