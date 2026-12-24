# Extension host QA

Real Open VSX extensions in the real app and in the real host, on the small
project in `project/` (ESLint flat config, `.prettierrc`, a Tailwind v4
stylesheet, an HTML page, a Vue file, a Markdown file with misspellings).

## Setup

Build the host too: `cargo build -p ide-app -p ide-exthost`. The app runs
`target/debug/ide2-exthost` when that file exists beside it (else itself
with `--extension-host`), and `cargo build -p ide-app` does not rebuild it:
a stale one runs the old `server.js` (qa2-nav lost a run to this).

    qa/exthost/fetch.sh $EXTS               # downloads the six targets from open-vsx.org

ESLint's server needs the `eslint` package in the project. `run.sh`,
`measure.sh` and `idle.py` link `$ESLINT_NODE_MODULES` as the project's
`node_modules` when it is set (a folder named `node_modules` holding
`eslint` and its dependencies; the QA runs used a copy of the npx cache's
eslint 10.4.1). Without it, ESLint activates and reports that no library
was found.

Every run starts from a fresh config dir (only `lsp-servers`, `node` and
`shell-path.txt` come from the real one) and a fresh copy of the project.

## Scripts (in the app)

    EXTS=$EXTS ESLINT_NODE_MODULES=… qa/exthost/run.sh SCRIPT OUT EXT_ID…

| Script | Extensions | Checks |
|---|---|---|
| `01_eslint.txt` | dbaeumer.vscode-eslint | diagnostics from the extension (`[exthost]`, source eslint), the built-in ESLint add-on not running, a quick fix applied (`;` added) |
| `02_prettier.txt` | esbenp.prettier-vscode | Format Document and format on save through the extension (an ES-module extension); run with `IDE2_TEST_SETTINGS='{"format_on_save": true}'` |
| `03_tailwind.txt` | bradlc.vscode-tailwindcss | hover (`.flex { display: flex }`), colour decorations, completion (`p-0`…); the built-in Tailwind add-on not running |
| `04_spell_rename.txt` | streetsidesoftware.code-spell-checker formulahendry.auto-rename-tag | misspellings as diagnostics; editing `<p>` renames `</p>` |
| `05_vue_builtin.txt` | Vue.volar | not run (needs VS Code's own TypeScript extension); the built-in Vue server serves `.vue`; the Extensions list says "Not run" |
| `06_builtin_baseline.txt` | none | the built-in ESLint / Tailwind servers on the same project (memory baseline in `STATE res-row`) |
| `07_settings_secrets.txt` | qa.settings-probe (in `fixtures/`, `EXTS=qa/exthost/fixtures`, `PROJECT=qa/exthost/project-settings`) | extension settings from the user's settings.json (`[javascript]` block too) and the project's `.ide2/settings.json`; `probe.binaryPath` refused from `.ide2` and `.vscode`; `configuration.update` writes the editor's files; `context.secrets` lands in the editor's secret store |
| `08_robustness.txt` | qa.looper (fixtures; `IDE2_EXTHOST_MEMORY_MB=96`) | a throw, an 8 s busy loop (toast with Restart after 5 s, gone after), a leak stopped by the memory cap, the host killed (restarted after 1 s), the toast's Restart button |
| `09_eslint_fix_on_save.txt` | dbaeumer.vscode-eslint (`IDE2_TEST_SETTINGS='{"eslint_fix_on_save": true}'`) | (qa2-nav) `eslint_fix_on_save` goes to the ESLint extension when it replaced the built-in server: ⌘S adds the missing `;` on lines 3 and 6 on disk (`DISK` lines, `run.sh` now prints `git diff`). Before the fix nothing was fixed (the setting only looked for the built-in server). |
| `10_slow_providers_watchdog.txt` | qa.looper (fixtures; `IDE2_EXTHOST_MEMORY_MB=96`) | (qa2-nav) `looper.providers` registers a workspace symbol provider that blocks the host 3 s and type definition / implementation / call hierarchy providers that throw: ⌘T, ⇧⌘F12, ⌘F12, ⇧⌥H still answer from TypeScript; the stuck-host toast and its Restart button over zen mode (`10_zen_toast.png`) and over the settings page (`10_settings_toast.png`). |
| `11_prettier_save_all.txt` | esbenp.prettier-vscode (`PROJECT=qa/exthost/project-saveall`, `IDE2_TEST_SETTINGS='{"format_on_save": true}'`) | (qa2-nav) Five dirty files, one with CRLF line endings: ⌥⌘S formats them one after another through the extension and writes each (no tab left modified; `DISK`: `const x = 'y';` at the top of each); `src/crlf.js` stays CRLF (`CRLF` line). |
| `12_ext_keybindings.txt` | qa.looper (fixtures) | (qa2-nav) The fixture binds ⌃⌥⇧L to `looper.hello`: the key runs it (`HELLO` in its channel); the Keyboard Shortcuts editor lists it as an Extension row; ⌘⌫ removes it (`-looper.hello` in keybindings.json); after Restart Extension Host it stays removed and the key does nothing. |
| `13_lens_rainbow.txt` | usernamehw.errorlens oderwat.indent-rainbow dbaeumer.vscode-eslint | `host-decos` holds Error Lens' messages and indent-rainbow's ranges; `lsp_ui inline … drawn=[]`: the editor doesn't write a message Error Lens has written on that line already |

Logs: `OUT/log.txt` (the app), `OUT/host.log` (the host's own stderr,
`IDE2_EXTHOST_LOG`); `IDE2_EXTHOST_WIRE=1` adds every message the host
receives to it.

## Without the editor

    EXTS=$EXTS ESLINT_NODE_MODULES=… qa/exthost/measure.sh OUT

Each target alone in the host (`hostdrive.py` plays the editor): activation,
what its providers answer, footprint of the host and of the servers it
started, CPU over a 10 s idle window. `hostdrive.py --help` for one-off
probes (`--ask completion:L:C`, `--change L:C:TEXT`, `--eval JS`).

## Idle

    EXTS=$EXTS ESLINT_NODE_MODULES=… python3 qa/exthost/idle.py OUT

ESLint, Prettier, Tailwind, the spell checker and Auto Rename Tag active;
after they answered, a 20 s idle window: frames presented, CPU and
wake-ups of the editor and of the host, CPU of each server.
