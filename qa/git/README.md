# Git QA (commits, hunks, AI messages)

Drives the real app (`IDE2_SCRIPT`, background window) against a scratch
repository made from `project/` for each script, then checks the result
with the `git` program (`CHECK` lines from `NN_*.check.sh`).

    qa/git/run.sh qa/git/04_hunks_navigate_expand.txt [OUT_DIR]
    qa/git/run_all.sh [OUT_BASE]        # everything but 07

`run.sh` makes `OUT/proj` (a fresh repo with one commit "Initial import"),
`OUT/remote.git` (a local bare remote, set as `origin`), `OUT/cfg` (the
app's config dir) and `OUT/shots`. Per script: `NN.setup.sh` runs in the
repo first (hooks, extra commits, settings), `NN.env` adds environment for
the app, `NN.check.sh` runs after. Git never reads the owner's config
(`GIT_CONFIG_GLOBAL` is a scratch file, no system config); signing uses a
stub `gpg.program`; the AI message uses `stub-claude.sh` unless `NN.env`
says otherwise. Hooks: `cmd git:…` (see `git_ui::git_test_hook`); `dump`
prints `STATE gitpanel` (message, amend, AI, staged/tracked, ahead/behind)
and `STATE hunks` (hunks as `line+added/-removed`, `S` = staged; inline
blocks; viewport rows).

| Script | What it proves |
|---|---|
| 01_commit_hooks | A rejecting pre-commit hook: commit refused, toast with the hook's first lines, full text in Output › Git; after the fix the commit runs the hooks and the commit-msg hook's trailer is in the message |
| 02_hook_rewrites_signed | Nothing staged → "Commit Tracked" commits the tracked change in one step; a pre-commit hook rewrites `var`→`let` and the open buffer reloads with it; `commit.gpgsign` with a stub gpg program → the commit has a `gpgsig` header |
| 03_template_amend_uncommit | `commit.template` fills the box (again after each commit); Amend pre-fills the last message and replaces the commit; Undo Last Commit soft-resets and puts the message back; undoing a pushed commit asks first (`IDE2_TEST_CONFIRM=no` → kept) |
| 04_hunks_navigate_expand | ⌥F3 / ⇧⌥F3 move through the three changes and wrap both ways; ⌘' shows a change inline (button row, removed lines, green added lines with word highlights); ↑/↓ step over the virtual rows; clicks below and inside a block land on the right lines; a gutter marker click expands another change; ↓ on a block moves the expansion |
| 05_hunk_staging | ⌥⌘Y stages one hunk (`git diff --cached` has only it), its marker turns hollow and its button says Unstage; ⇧⌥⌘Y stages and moves on; Unstage from the block; a deletion hunk stages; an unsaved edit turns a staged hunk back to unstaged |
| 06_ai_message | The sparkle button streams a message from the (stub) CLI into the box; a second click cancels; the stub received the staged diff and the expected flags; the message commits with its body |
| 07_ai_message_real_cli | Same through the real `claude` CLI (one call on the subscription; not in `run_all.sh`) |
| 08_remote_branches | Auto fetch at startup (setting on: behind=1), Pull (Rebase) gives linear history, Amend + Push (Force with Lease), Delete Branch… (merged, then unmerged after confirmation), Rename Branch… |
| 09_permalink | GitHub link to the caret line and to a selection (recorded, not put on the clipboard, in a background run) |
| 10_init_repo | "Initialize Repository" in a folder that is not a repository |
| 12_commit_tracked_format | (post-merge QA; links the IDE's TypeScript server, `format_on_save` on) "Commit Tracked" with unsaved edits in two JS files: Save All now waits on each file's formatter, and the commit waits for Save All — it used to run at once and commit what was on disk (the second file's edit was left out, `M src/two.js` after) |
| 13_gutter_clicks | (post-merge QA) The gutter is shared: a click in its breakpoint column of a changed line sets a breakpoint and opens no block; a click on the change marker opens the block and leaves the breakpoint; a right-click opens the breakpoint menu (debug track) |
| 11_wrap_fold_blocks | Expanded hunks with soft wrap (tint and word ranges follow wrapped rows; caret moves by rows) and inside a fold (hidden with the folded line) |
