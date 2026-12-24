# Getting started: Welcome page, clone, import, setup check, Help

Drives the real app (`IDE2_SCRIPT`, background window) and checks its log
against `tests/NN_*.expect`.

    qa/onboarding/run.sh              # everything except *_big, 4 at a time
    qa/onboarding/run.sh 03 07        # some of them
    qa/onboarding/run.sh 12           # downloads Node.js (about 60 MB)

`IDE2_BIN` names the app to test (default `target/debug/ide2`), `OUTBASE` the
output folder, `JOBS` how many run at the same time. Each test gets its own
config folder, its own home folder (a clone goes to `~` by default, and must
not reach the real one), a scratch Git config and a made-up VS Code and Cursor
profile (`make_home.py`; nothing in it is real).

| Test | What it proves |
|---|---|
| 01_welcome | No folder: the page with recent folders, a missing one marked; Tab and Enter work; it closes, comes back from the command, and a recent folder opens |
| 02_clone | A missing repository is explained; a clone opens in the empty window; a taken folder is refused before starting; with a folder open it asks where to open |
| 03_import_net | Settings, theme, icons, shortcuts, snippets and extensions from the made-up profile; the sheet closed half way; the theme, icons and a snippet in use afterwards |
| 04_setup | A Mac with almost nothing installed: what is missing, and what each button would run (nothing is installed) |
| 05_help | The native menus, About, the guide, the release notes, a problem report without personal details, the snippets file |
| 06_looks | Light theme, a narrow window, scrolling to the end (for the screenshots) |
| 07_clone_interrupted | Stop during a clone; closing the sheet during one, then "Open" on the message (`slow_git.py` serves slowly on this Mac only) |
| 08_clone_real_net | `octocat/Hello-World` from GitHub by its short name |
| 09_extensions_net | The labels in the Extensions view; Install on one known not to work shows its page first |
| 10_restart | Unsaved text without a folder survives a restart; a launch with a folder isn't interrupted; "Open the last folder" |
| 11_idle | No frame is drawn while the page or a sheet is up and nothing changes |
| 12_node_big | Node.js really downloaded, checked and unpacked into the config folder, and found by the next launch |

Installers only run with `IDE2_SETUP_ALLOW_INSTALL=1`; otherwise a test run
prints what it would do as `STATE external: …`. `IDE2_EXACT_PATH=1` keeps the
app from adding the usual tool folders to `PATH`. Hooks: `cmd onb:state`,
`onb:clone:URL`, `onb:dir:PATH`, `onb:refocus`, `onb:menus`.

Not covered: a private repository's sign-in, ssh, the real installers of
Claude Code, Rust and Homebrew packages, the folder picker, and the menus
clicked by hand on a visible window.
