# Settings — QA scripts

Each script drives the real app (scripted input, `IDE2_SCRIPT`) against a
fresh copy of `project/` with `user-settings.json` as the user's
`settings.json`, and prints the `STATE settings…`, `STATE inline…` and
`STATE secrets…` lines that matter, plus `CHECK` lines from the companion
shell scripts. Build first (`cargo build -p ide-app`), then from the repo
root:

    qa/settings/run.sh qa/settings/01_jsonc_wrong_value_targeted_save.txt /tmp/settings-qa

`run.sh SCRIPT [OUT]` copies the project to `OUT/proj`, uses `OUT/cfg` as the
config dir (never the real one; `lsp-servers` and `node` are symlinked from
it), runs in the background (`IDE2_BACKGROUND=1`, invisible window) and
writes screenshots to `OUT/shots/`, the full log to `OUT/log.txt`.
`IDE2_COPILOT_STUB=OUT/copilot-requests.jsonl` is always set: Copilot
inline-completion requests are written there (one JSON line each) and
answered with `stub_suggestion()`; nothing goes to GitHub. Optional
companions next to a script: `NN.setup.sh` (before launch), `NN.during.sh`
(runs alongside the app — hand edits of files on disk), `NN.after.sh`
(checks after exit).

| Script | What it shows |
| --- | --- |
| `01_jsonc_wrong_value_targeted_save` | `settings.json` with comments, a trailing comma, an unknown key, `"[python]"` / `"[markdown]"` blocks and `"font_size": "big"` loads: tab_width 5, minimap off, font size back to 14 only (toast "“font_size” should be a number, not string "big"; using 14.0"). Toggling Minimap on the settings page changes exactly one line of the file (`CHECK` diff); comments, the unknown key and the untouched bad value stay. |
| `02_live_reload_and_syntax_error` | While the app runs: tab_width 5 → 6 by hand applies by itself (no page reopened); a removed comma gives the toast "settings.json has an error at line 7, column 3: expected `,` or `}`" and the settings stay; a toggle on the page then refuses to save ("nothing was written"), and the broken file is byte-for-byte untouched; fixing it applies tab_width 8. |
| `03_project_language_editorconfig` | Per-file results for every layer: `app.py` tab 3 (project `[python]` over user `[python]` 7), trim off (project); `src/util.ts` 2 spaces, `max_line_length` 100, charset (`.editorconfig` `[src/**.ts]`); `src/main.go` tabs, width 4 (`[*.{go,mk}]`); `Makefile` tabs; `docs/README.md` word wrap off and inline completions off (user `[markdown]`); `docs/notes.txt` opens as Windows 1252 (`charset = latin1`). The settings page shows "Project [python]: 3" by Tab size. Then the project file and `.editorconfig` change on disk: app.py becomes tab 6, trim on, `end_of_line` crlf, live. Saves follow the file's settings (`CHECK` tails: app.py trimmed, Makefile keeps its trailing spaces). The project's `extension_host`, `lsp_auto_install` and `inline_completions: true` are refused (toast). |
| `04_open_project_settings` | No `.ide2/` yet: the palette's "Open Project Settings" creates `.ide2/settings.json` with a short explanation and opens it; typing `"tab_width": 2,` and saving applies at once (app.py 7 → 2: the project's top level beats the user's `[python]`). |
| `05_inline_completions_privacy` | With the Copilot stub: typing in `.env` sends nothing (`blocked`), status bar "Copilot: not this file"; typing in `app.py` sends a request and the ghost text shows; `README.md` sends nothing (`"[markdown]": { "inline_completions": false }`); the status-bar switch turns it off (and writes `"inline_completions": false` into settings.json in place), after which app.py sends nothing either. `CHECK`: 2 requests, both app.py, no `.env` text in any. |
| `06_copilot_token_migration` | An old plain-text `copilot-auth.json` (no token in it, so nothing reaches GitHub) moves into the secret store at startup and is deleted. Test runs use the file-backed store (`secrets.json`, mode 600), never the Keychain. |
| `07_text_prefs_live` | (post-merge QA) Indentation and line endings follow every layer, live, for files opened before and after a change (`ind/`, nothing indented, so the settings decide): `x.ts` spaces 5 (user) → after `ind/.editorconfig` appears (`[*.ts]` tab, size 3, crlf) tabs 3, the status bar says "Tab Size: 3", Tab inserts `09`, the file keeps LF (files with lines keep their own); `new.ts` (empty) becomes CRLF and is saved `0d0a`; `Makefile` tabs (forced) → spaces 2 (an `.editorconfig` rule for the file beats the forced tabs; `m.go` with no rule stays tabs); `y.py` spaces 3 → tabs 3 (project `[python]` `insert_spaces: false`); `indented.ts` (indented with 2 spaces) detected spaces 2 → tabs 3 (a declared `.editorconfig` style beats what the text shows, as the EditorConfig extension does in VS Code), while `tabbed.mk` (tab recipes) stays tabs under `[*.mk] indent_style = space` (make needs them); ⌥Q and vim's `gqq` on `prose.txt` wrap at `max_line_length = 30`; "Indent Using Spaces: 2" from the status-bar menu stays when `.editorconfig` changes again (size 4), while `later.ts` follows it. `CHECK` lines: the bytes saved. |

Harness hooks (`cmd settings:…`): `settings:ghost` (ask for ghost text now,
skipping the 350 ms debounce), `settings:toggle-inline` (the status-bar
switch), `settings:project` (Open Project Settings), `settings:page`
(refresh the page's override notes), `settings:reload` (re-read
settings.json). Click zones: `StatusInlineCompletions`,
`SettingsOpenProjectJson`, `SettingsOpenJson`, `SettingAct(i, d)` (schema
index; indices move when settings are added before them, so scripts click a
setting's control by id: `cmd qa:setting:minimap`, `qa_hooks.rs`).

Unit tests: `cargo test -p ide-app --bins -- settings_layers editorconfig
inline_policy secrets settings::` (JSONC positions, in-place edits, per-key
fallback, layer order, project refusals, `.editorconfig` globs and the
nearest-file rule, the exclusion globs and the request seam, the file-backed
secret store and the migration).
