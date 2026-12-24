# Tabs and workspace lifecycle — QA scripts

Each test drives the real app (scripted input, `IDE2_SCRIPT`) against a fresh
copy of `project/` (plain `.conf` files with indented blocks, so no language
server starts; `07` adds a Python file for Pyright). A test can have several
**phases**: each phase is a new launch against the *same* project copy and
config dir, so what a phase finds is what the app saved and restored. Build
first (`cargo build -p ide-app`), then from the repo root:

    qa/tabs/run.sh            # every test
    qa/tabs/run.sh 04 06      # some

`run.sh` copies the project to `$OUT/NN/proj` (`OUT` defaults to
`/tmp/ide2-tabs-qa`), uses `$OUT/NN/cfg` as the config dir (never the real
one), runs in the background (`IDE2_BACKGROUND=1`: invisible window), writes
`log.N.txt` per phase and screenshots to `shots/`, then checks every line of
`NN_name.expect` (`N regex` must match phase N's log, `N !regex` must not)
and prints PASS / FAIL. `NN_name.N.sh` runs before phase N (it changes files
on disk, seeds `workspaces.json` or `settings.json`). Set `RUNSLOT` to a
launcher wrapper if launches must be rationed.

| Test | What it shows |
| --- | --- |
| `01_menu` | Right-click on a tab: Close, Close Others / Left / Right / Saved / All, Pin, Copy Path, Copy Relative Path, Reveal in Explorer / Finder, Split Right / Down / Left / Up (19 rows; the pane tree added the last three). Pinning moves the tab to the front with a pin; Close to the Right / Others / Saved / Left / All leave pinned tabs; closing two unsaved tabs asks **once** listing both (Cancel keeps everything, Don't Save closes); the palette commands do the same; Reveal in Finder is only recorded in a test; Split Right shows the file in both groups; two `util.conf` show their folder. |
| `02_preview` | An explorer click opens an italic preview tab; the next click reuses it; double-clicking the tab, typing, saving and dragging the tab keep it; a double-click in the explorer opens a kept tab at once; a project-search result opens as a preview and the next explorer click replaces it. Phase 2: `preview_tabs` off. |
| `03_switcher` | ⌃Tab: the group's tabs by recency (unsaved dot, pin), opening on the previous file; ⌃Tab again moves down, letting go of ⌃ (`tabs:release`) switches; a quick tap flips between the last two files; ⌃⇧Tab starts at the bottom; Esc cancels; ↓ + Enter and a click pick. |
| `04_restart` | Phase 1: two folds and the cursor in `alpha.conf`, unsaved text in `beta.conf`, a pinned tab, `delta.conf` split into the second group with `notes.conf`, an untitled buffer, a window frame; quit (no question). Before phase 2 `beta.conf` changes on disk. Phase 2: the same groups and tabs, the pin, both unsaved buffers back (toasts say so, and that `beta.conf` changed on disk; the unsaved version is kept), undo returns to the file as it is on disk, folds and cursor back, the window frame. `alpha.conf` is closed. Phase 3 (frame moved to a screen that does not exist): reopening `alpha.conf` brings back its folds and cursor; the frame lands on this screen. |
| `05_recent` | File › Open Recent in the native menu (missing folder greyed out); ⌥⌘O lists recent folders (the missing one dimmed, "not found"), typing filters, ⌘⌫ forgets one, Enter opens the folder here without the unsaved-changes question; Clear Recently Opened. |
| `06_hot_exit` | Unsaved text is copied a second after typing stops, so it survives a crash (`tabs:crash` exits without quitting); with `hot_exit` off nothing comes back and the copies are deleted. |
| `08_hot_exit_all` | (post-merge QA) Hot exit with everything at once, then a crash: a pinned unsaved tab, a clean preview, an untitled buffer, a split with two views of one unsaved file, an unsaved CRLF file, an unsaved file renamed (F2) in the explorer after its copy was made — the copy follows the new name with no other edit (it used to keep the old name, and the tab's path ended in `/`, so it came back "deleted"), an unsaved file moved to the Trash from the explorer (its copy goes), one deleted outside the app (comes back marked deleted). Phase 2: all back; saving the CRLF file keeps CRLF (phase 3 counts the `\r`). |
| `09_preview_everywhere` | (post-merge QA) Preview from every way in: explorer click (preview), ↓ + Enter and type-to-filter + Enter (kept, as in Zed), Space (the preview, the tree keeps the keys — it used to open a kept tab per file); a double click on a file over 4 MB (background load) arrives kept (it stayed a preview); a picture gets its own tab; a pinned former preview isn't replaced by the next click; after a split each group has its own preview; Close Other Editors closes the group's preview, not its pin; ⌃Tab. |
| `07_strip` | Tab titles: red with an error (Pyright on `broken.py`), blue for a file changed in git; two `util.conf` with their folders; an overflowing strip scrolls with the wheel and brings the active tab back into view. |

Script hooks (`cmd tabs:…`, see `tabs::tabs_test_hook`): `rclick:NAME`,
`click:NAME`, `dclick:NAME`, `drag:NAME` (real mouse events on that tab),
`menu:LABEL` (choose in the open right-click menu), `release` (let go of ⌃),
`answer:save|discard|cancel` (the next "save before closing?" — tests can't
answer a dialog; the question is logged as `STATE tabs: asked once …`),
`frame:X,Y,W,H`, `preview:PATH`, `crash`. `dump` adds `STATE tabstrip`
(groups, `pin:`, `preview:`, `*` unsaved, `>` active), `tabranges`,
`tabtints`, `mru`, `tabpopup`, `folds`, `window`, `recent`, `hotexit`.

Not covered by a script: the real ⌃ key release from a keyboard (winit's
`ModifiersChanged`, which `tabs:release` stands in for); moving / resizing /
full-screening a visible window (background runs only record the frame they
would restore); the save dialog's buttons; Go to Definition opening a preview
(it needs a language server answering a definition in another file).

Unit tests: `cargo test -p ide-app --bins tabs hot_exit workspace_store`.
