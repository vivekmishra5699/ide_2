# Outline — QA scripts

Symbols with and without a language server: the tree-sitter outline
(`outline.rs`), Go to Symbol on it, clickable breadcrumbs, the Outline view
(`outline_ui.rs`, drawn by `outline_view.rs`), symbol commands, syntax folds
and the call hierarchy.

Each script drives the real app (`IDE2_SCRIPT`, background window) against
a fresh copy of `project/` (TypeScript, Python, Rust, Go, CSS, Markdown,
JSON) and prints the `STATE outline…` lines. Build first
(`cargo build -p ide-app`), then from the repo root:

    qa/outline/run.sh qa/outline/01_ts_no_server.txt [OUT_DIR]
    OUTLINE_SERVERS=1 qa/outline/run.sh qa/outline/05_servers_calls.txt
    IDE2_PERF=1 OUTLINE_BIG=1 qa/outline/run.sh qa/outline/06_big_file_speed.txt
    qa/outline/run.sh qa/outline/07_folds_restored.1.txt OUT && OUTLINE_KEEP=1 qa/outline/run.sh qa/outline/07_folds_restored.2.txt OUT

(Prefix with the shared slot semaphore when other agents run the app.)

**No server by default.** The run's config dir has no `lsp-servers`, auto
install is off, and the app gets a PATH of `/usr/bin:/bin:/usr/sbin:/sbin`
and an empty `HOME` (the app also looks in `~/.cargo/bin` for
rust-analyzer): every file is the no-server case. `OUTLINE_SERVERS=1` links
the user's servers (TypeScript, Pyright, gopls…; rust-analyzer only with
`OUTLINE_RA=1`). `OUTLINE_BIG=1` adds `big/big.ts`, 20,000 lines.
`OUTLINE_KEEP=1` relaunches on what the previous run left (log in
`log2.txt`).

| Script | Servers | What it shows |
| --- | --- | --- |
| `01_ts_no_server.txt` | none | `shapes.ts` outline from tree-sitter (`source=tree-sitter`, 22 symbols: const / var / interface with members / enum with members / type / classes with fields, constructors, methods / functions with nested arrow functions); ⌃⇧O focuses the Outline view; ↓ selects and reveals in the editor (`cursor=5:18`); the caret moved to line 34 → the row `area@33` follows; typing `sca` filters to `Square › scale` (ancestors kept), Enter jumps (25:3) and gives the editor the keys; sort by name and by kind; Collapse All (10 rows). |
| `02_picker_rust.txt` | none (no rust-analyzer) | ⇧⌘O lists the tree-sitter symbols of `main.rs`; `@fn` keeps functions and methods (7); ↓ previews `dist` in the editor (caret 16:12) and Esc puts the caret and scroll back (41:1, top 22); `:` groups by kind with VS Code's labels (`modules (1)`, `methods (4)`…, `02_grouped.png`); `dist` + Enter jumps, ⌃- comes back to line 41. |
| `03_breadcrumbs_python.txt` | none | `py › app.py › class Dog › def fetch`: a click on `def fetch` opens its siblings (`speak`, `*fetch`), ↑ Enter jumps to `speak`; `class Dog` → the top level; `py` → the folder's entries, Enter on `rs` lists that folder (`..`, `main.rs`), Enter opens `main.rs`. Right-click on `py` copies the folder's path, on a symbol `…/app.py:29` (`STATE outline copied`). Double-click on a row jumps and hands the keys to the editor (`focused=false`). |
| `04_folds_symbols.txt` | none | Markdown: ⌥⌘[ on `## Install` folds its section (4, 11) — indentation could not; Fold All, Fold Level 2 (the three `##` sections). CSS outline (rules, `@media` with nested rules, `@keyframes` with `from` / `to`) and its folds. Rust: Fold All Function Bodies (6 folds, signatures stay), ⌃⇧↓ ×3 / ⌃⇧↑ walk the symbols, Select Enclosing Symbol twice (`dist`, then `impl Point`), Fold Level 1. |
| `05_servers_calls.txt` | `OUTLINE_SERVERS=1` | tsserver's symbols (`source=server`, 29 with locals); an edit gives `source=merged` at once (tree-sitter ranges, server names), then `server` again ~0.5 s later. ⇧⌥H on `total`: the CALLS tab, incoming `main`, `helper` (main.ts); expanding `main` asks for its callers lazily; Outgoing: `reduce`, `map`, `area`; clicking a caller opens `main.ts:3`. In Go (gopls) on a non-function line: "No call hierarchy at the caret". |
| `06_big_file_speed.txt` | none, `OUTLINE_BIG=1`, `IDE2_PERF=1` | 20,000-line file: 3,000 symbols, worker time (`worker_ms`, debug build ≈ 280 ms first parse, ≈ 160 ms after an edit, off the UI thread), rows rebuilt in ≈ 0.5 ms (`build_us`), only on change. Frame times with the view hidden vs shown (caret jumps, PageDown ×8; typing 60 keys) and while scrolling the view; the sticky parent row while scrolled. |
| `08_panes_breadcrumbs.txt` | none | Two panes (`app.py` left, `main.rs` right): each pane's breadcrumbs open their own drop-down under their own strip (`speak`/`fetch` on the left, `new`/`dist` on the right, `08_right_menu.png`) and jump in that pane; a click on the other pane's crumbs focuses it first; right-click copies the right pane's `main.rs:12`; its folder segment lists the root with `*rs`. (Zone order follows the focused pane, so the script clicks by position.) |
| `07_folds_restored.{1,2}.txt` | none | Phase 1 folds a Markdown section in `docs/notes.md` (4, 11) and a Python method; phase 2 (relaunch) has both back — the Markdown one once the grammar's ranges arrive (indentation cannot place it). Also ⇧⌥H without a server: "Call hierarchy needs a language server". |
| `09_folds_startup_hotexit.{1,2}.txt` | none | (qa2-nav) The file opened at startup (`README.md`, no session yet) gets its fold back on relaunch (it is not installed through `install_file`: `tabs_startup_file_state`); `py/app.py` left unsaved with a fold comes back through hot exit with that fold, not with the whole file folded at line 1 (replacing the whole text stretched the fold's anchors over everything: `Buffer::resolve_span` drops a fold whose ends met). Run phase 2 with `OUTLINE_KEEP=1` as for 07. |
| `10_follow_stale.txt` | `OUTLINE_BIG=1` | (qa2-nav) Follow-cursor never uses an older text's ranges: on big.ts with the panel shown, Enter at the start of line 5 (`  }` of `method0`) leaves the selection on `method0@2` while the outline is for the previous version (`version=0/1`), and after the parse (`1/1`). Before the fix it jumped to `Widget0@1` (line 6 was the blank line between the methods in the old ranges). |
| `11_folds_cross.txt` | none | (qa2-nav) Grammar folds against the rest in `py/app.py`: vim `zc` folds `fetch` `(28, 29)`, `zM` the five top regions, `zR` opens; ⌘F `times` + Enter inside a folded `fetch` opens it; Enter + text at the end of folded `speak`'s header opens it (the text on a new line 27); a parse error midway (`@property(`) still lets `fetch` fold; smooth scrolling over Fold All ends its glides (`animating=false`). |

Hooks (`cmd outline:…`): `filter:TEXT`, `follow:on|off`,
`sort:position|name|kind`, `row:N` (reveal the N-th shown row), `scroll:N`.
Zones: `Outline(Row(n))`, `Outline(Twisty(n))`, `Outline(Tab(1))`,
`Outline(CallsDirection)`, `Outline(CallRow(n))`, `Outline(CrumbPath(i))`,
`Outline(CrumbSym(i, line))`, `Outline(CrumbItem(n))`.

`dump` lines: `STATE outline:` (source, versions, symbol and test counts,
fold count, worker time, the tree as `kind name@line{children}` with `!`
on tests), `STATE outline_panel:` (rows shown, selection, sticky rows,
build time), `STATE crumbs:`, `STATE symbols_picker:`, `STATE calls:`,
`STATE syntax_folds:`.
