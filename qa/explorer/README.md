# Explorer — QA scripts

Each script drives the real app (scripted input, `IDE2_SCRIPT`) against a
fresh copy of `project/` (a few folders and files, committed to a new git
repository so git letters show) and checks the result. Build first
(`cargo build -p ide-app`), then from the repo root:

    qa/explorer/run.sh qa/explorer/01_multiselect.txt /tmp/explorer-qa

`run.sh SCRIPT [OUT]` copies the project to `OUT/proj`, makes files "outside"
the project in `OUT/outside/` (for Finder paste and drop), uses a fresh
`OUT/cfg` as the config dir (never the real one), runs in the background
(`IDE2_BACKGROUND=1`: invisible window, nothing outside the app is touched)
and writes screenshots to `OUT/shots/`, the full log to `OUT/log.txt`. It
prints the `STATE explorer…` lines, `git status` of the project, what went
to the test trash, and the script's checks:

    #! exists REL     the file exists in the project afterwards
    #! missing REL    it does not
    #! log TEXT       some log line contains TEXT
    #! nolog TEXT     none does
    #! contains REL|TEXT   the file on disk has TEXT afterwards (`lacks`: hasn't)

(All checks run after the script, on the final state.)

`SCRIPT.setup.sh` (before the launch) and `SCRIPT.during.sh` (in the
background while the app runs) may change the project; they get `OUT`.

In a test run deletes go to `OUT/cfg/test-trash/` instead of the Trash, the
file clipboard stays inside the app (`STATE external: pasteboard files …`
records what would have been put on the system pasteboard), Reveal in Finder
and Copy Path are recorded, not done. Files "copied in Finder" and "dropped
from Finder" are injected with `cmd explorer:finder-copy:A|B` and
`cmd explorer:drop:X,Y,PATH` — a real Finder drag can't be scripted.

| Script | What it shows |
| --- | --- |
| `01_multiselect.txt` | ⌘-click adds / removes (a folder is selected, not expanded), ⇧-click and ⇧↓ extend a range from the anchor, ⌘A selects every row, a plain ↓ ends it; the selection survives a file created outside the app (`.during.sh`) and Refresh from the menu; ⌘⌫ trashes both selected files. |
| `02_clipboard.txt` | ⌘C then ⌘V three times into `docs`: `app.js`, `app copy.js`, `app copy 2.js`; ⌘X dims `notes.txt` until ⌘V moves it into `src` — its open tab follows (`src/notes.txt`), no "changed on disk"; ⌘Z moves it back; ⌘D makes `README copy.md` and opens its name for editing (renamed to `README-2.md`); Copy / Paste from the context menu; a file and a folder "copied in Finder" paste in. |
| `03_drag_drop.txt` | A drag moves `app.js` into `src` with a toast whose Undo puts it back; two selected files dragged together; a folder dropped on its own child is refused; a collapsed folder held over for 0.9 s opens, the drop target is outlined (screenshot), ⌥ at the drop copies; a drag onto the editor opens the file; Finder drops copy into the folder under the pointer, or the root below the rows, and open the file over the editor. |
| `04_big_copy.txt` | 10,000 files in 100 folders (`.setup.sh`) copied with ⌘C ⌘V: off the UI thread with a counting progress toast, then "Copied big copy (10101 files and folders)"; ⌘Z sends the copy to the trash. |
| `05_markers.txt` | Pyright's error and warning on `src/main.py` (a red count, red dots on `src`), injected warnings on `docs/guide.md` (yellow count and dot), an error on a closed file in `src/lib`; git `M` and `U` beside them; clearing diagnostics removes the dot. Needs the IDE's own Pyright (the real config's `lsp-servers`, linked by `run.sh`). |
| `06_context_menu.txt` | The menu's entries on a row and on the empty space (the root); Open in Integrated Terminal starts the shell in that folder (`pwd`); Reveal in Finder and Copy Path (recorded); New File inside a folder; Rename; Move to Trash on two selected entries; Collapse All. |
| `08_open_files.txt` | (post-merge QA) Operations on open files: Move to Trash of the file in the preview tab closes it; ⌘D of a file with unsaved text copies the file on disk; a dirty `notes.txt` cut and pasted into `src` keeps a usable path (it used to end in `/`: "Save failed: Not a directory"), no "changed on disk" toast, ⌘S writes `src/notes.txt`; an F9 breakpoint in `app.js` follows it into `docs` (`STATE dbg bps`); a folder move takes its open files along (they save there) and ⌘Z brings them back. |
| `07_compact_filter_reveal_undo.txt` | `deep/a/b` on one row (compact folders), turned off on the settings page; type-to-filter (`util` → `src/util.py` only; Backspace back; `zzz` → nothing, red; `help` + Enter opens `src/lib/helpers.py` in the whole tree); auto-reveal on, then off on the settings page; F2 rename undone with ⌘Z. |

Hooks: `cmd explorer:click:REL` / `dclick:REL` / `rclick:REL` press on the
row showing REL (it must be visible; a compact row is its deepest folder).

Unit tests: `cargo test -p ide-app --bins -- tree:: explorer` (copy names,
recursive copies, refused moves, selection model, compact chains, filter).
