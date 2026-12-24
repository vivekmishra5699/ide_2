# Vim mode — QA scripts

Each script drives the real app (scripted input, `IDE2_SCRIPT`) against a
fresh copy of `project/` (TypeScript with type errors, TSX, Python,
Markdown) and prints the `STATE vim` / `STATE editor` / `STATE groups`
lines, buffer lines (`BUF`) and messages that matter. Build first
(`cargo build -p ide-app`), then from the repo root:

    qa/vim/run.sh qa/vim/01_windows_and_ex.txt /tmp/vim-qa

`run.sh SCRIPT [OUT]` copies the project to `OUT/proj` (a git repo, so the
gutter shows changes), uses a fresh `OUT/cfg` as the config dir (emptied
first: hot exit would bring back the last run's unsaved buffers) (never the real
one; the language servers are symlinked from it), runs in the background
(`IDE2_BACKGROUND=1`: invisible window, vim's clipboard kept in-process)
and writes screenshots to `OUT/shots/`, the full log to `OUT/log.txt`.
The TypeScript server must be installed in the real config dir's
`lsp-servers` (02 needs its diagnostics, `gd`, `K`, `gr`, completion).

| Script | What it shows (expected) |
| --- | --- |
| `01_windows_and_ex.txt` | `:vs` → `STATE groups: count=2 focused=1`; `ctrl-w h` / `l` move focus 0 / 1; `:q` while split closes the group (count=1, tabs kept); `:sp util.py` opens util.py in a new group; `ctrl-w w` switches; `:only`; `ctrl-w v` + `ctrl-w c`; `:close` alone says `E444`; `:new` puts `untitled` in group 1; `:e notes.md`, `:bp`, `:bn`; `:cn` goes to a Problems row (`(1 of N) …`), not Code Actions; `:e` on a changed buffer says `E37`, `:e!` reloads it; `ctrl-w ]` on `total(` opens the split with the definition in it (`focused=1`, 15:17); `:only`, `:E`, `:tabo`, `:bd`. |
| `02_diagnostics_lsp_jumps.txt` | `]d` / `[d` move between app.ts's diagnostics (19:7, 26:7); `:cn` ×4 walks the Problems order across files (app.ts → other.ts → app.ts, `(k of 4)`), `:cp` back, `:cl` shows the Problems panel (`tab=Problems`), `:cc 1`; `G` then `ctrl-o` / `ctrl-i` (jump list); `gd` on `total(` → 15:17, `ctrl-o` back; `ctrl-]` / `ctrl-t`; `gy` / `gI` / `gD` run the language server's Go to Type Definition / Implementation / Declaration (since the merge; on `total(` the first two land on its definition, 15:17; typescript-language-server has no declarations: toast "The language server can't go to the declaration"); `K` → `STATE hover`; `gr` → "2 references"; insert `ctrl-n` opens completion, again moves the selection. |
| `03_folds_changes.txt` | `zc` inside `add()` → `folds=[(4, 6)]`, `j` steps over it (8:3), `k` back, `zo`, `zM` (3 folds), `zR`, `za`, `zfj`, `zE`; two edits then `]c` / `[c` walk the gutter changes (the git track's `goto_change` since the merge; vim still says "Change 1 of 2", wraps). Screenshots: `03_fold_closed.png`, `03_fold_all.png`. |
| `04_surround.txt` | On view.tsx: `dst`, `cst<em>`, `ysiw"`, `cs"'`, `ds'`, `ysiwtspan class="x"⏎`, `VS<section>` (tags on their own lines), `vat`, `dit`; on app.ts `ysiw]` + `.`, `cs](`, `cs"'`, `ds(`, visual `S}` (see `BUF` lines). |
| `05_textobjects_ts.txt` | app.ts (tree-sitter): `daf` removes `size()`, `cif` replaces `total`'s body, `daa` / `cia` on parameters and call arguments, `dac` removes the exported class, `]m` / `[m` / `]M` (5:3 → 10:3 → 15:1, back, end 12:3), `vif` / `vaf` select lines. |
| `06_textobjects_py.txt` | util.py: `daf` removes `shout` with its decorator, `dif` the body of `helper`, `daa` / `cia` on parameters, `dic`, `daa` on a call argument, `gcc` uses `#`, `]m` (5, 8, 13), `vaf`. |
| `07_rewrap.txt` | notes.md `gqip` (80 columns) and `gqq` on a list item (continuation indented under the text); app.ts `gqq` keeps `// `; `:set tw=40`; `:reflow 60`; undo restores each time; `gww` keeps the cursor; the Rewrap command (palette / ⌥Q, vim off) does nothing on code ("Nothing to rewrap here") and reflows the comment. |
| `08_extras.txt` | `cgn` + `..` renames three matches; `mA` in app.ts then `'A` from util.py opens app.ts at the mark; `ctrl-^` back; `'a` is per file; `:s/a/A/g` then `&`; `g;` twice; `:set ic` + `/HELPER` finds `helper`; `:noh` hides highlights, `n` shows them again; `ctrl-a` / `3 ctrl-x`; `] space`; insert `ctrl-v Tab`; `gx` (recorded as `STATE external: open …`, nothing opens); `gf` on `notes.md` opens it. |
| `09_wide_clusters.txt` | (post-merge QA) `wide.txt` (CJK, `e` + combining accent, 👍🏽, a ZWJ family, tabs): `x`, `3x`, `X`, `r`, `~~~`, `ylp`, `a`, `cl` take whole clusters (👍🏽 never loses or keeps half); `w` / `e` / `b` / `de` treat an accent as part of its letter; `diw`, `ysiw"` on CJK; a visual block from キ down covers the same screen cells on the ASCII line below (`jk`), `j` / `k` keep the screen column across two-cell characters (never landing inside one); `ve` + `p` carry `été` whole. Screenshots: `09_visual_block_cjk.png`, `09_block_cursor_cjk.png`. |

Engine unit tests: `cargo test -p ide-editor vim` (`crates/editor/src/vim.rs`
and `crates/editor/src/vim/more/tests.rs`) and `cargo test -p ide-editor
rewrap`; the tree-sitter side: `cargo test -p ide-app --bins vim_app`.

`STATE vim:` (in `dump`) has the mode, the status text, the last vim
message, the folds, the number of search highlights, the command line and
the length of the back / forward history.
