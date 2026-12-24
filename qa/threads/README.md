# Several Claude conversations — QA

Several conversations alive at once in the Claude panel, the conversations
strip, History, restore after a restart, find in a transcript, Follow and
export. Code: `crates/app/src/threads.rs` (model, routing, persistence,
keys), `threads_history.rs` (History), `threads_view.rs` (drawing); the
CLI side in `claude_cli.rs` (`ClaudeSession::for_conv`, tagged events and
request ids).

Every script runs the real app in the background against a fresh copy of
`project/` with **`qa/claude/stub_claude.py` standing in for the `claude`
CLI**: no prompt goes to Claude. The stub writes each conversation where the
real CLI keeps them (`IDE2_CLAUDE_PROJECTS=$OUT/projects`), so History lists,
searches, resumes and deletes them; the runner also puts there a
conversation "started in a terminal" in this project (`fixtures/terminal-session.jsonl`,
the word *pomegranate* only in its reply) and one of another project
(`fixtures/other-project.jsonl`). Stub markers used here: `[[slow N]]`,
`[[bash CMD]]` (asks approval), `[[edit FILE]]`, `[[ide NAME JSON]]` (calls
an editor MCP tool), `[[perm TOOL]]` (asks permission for a tool).

    qa/threads/run.sh qa/threads/01_parallel.txt        # OUT defaults to $W/tmp/threads/qa-01_parallel
    qa/threads/restore.sh                               # 04a, quit, 04b with the same config
    EXTRA_ENV=IDE2_HIBERNATE_SECS=5 qa/threads/run.sh qa/threads/08_autosleep.txt
    python3 qa/app/idle.py OUT threads                  # three idle conversations draw nothing

Assert on the `STATE threads …`, `STATE thread[i] …`, `STATE history …`,
`STATE threads find …` lines (and `stub.jsonl` for what the CLI was sent).

| Script | What it checks |
|---|---|
| `01_parallel.txt` | Two conversations streaming at once, each with its own CLI process (`pid`), transcript and queue: a message sent to the background one while it streams is queued there and goes when its turn ends; the background one that finishes is marked done/unread (green dot), the shown one is not |
| `02_background_approval.txt` | An approval (`[[bash]]`) waiting in a background conversation: amber "waiting for you" row, status-bar "1 waiting · 1 working"; the status-bar summary brings that conversation forward; ⌘Y answers it. Editor tools: `browser_read` from the front conversation runs; from a background one it is refused with a tool error naming both conversations; `diagnostics` works from the background; a permission request for `mcp__ide2__debug_start` from the background is denied with the same reason |
| `03_four_keys.txt` | Four conversations streaming at once; ⌘N in the prompt starts one beside the others; ⌘⇧] / ⌘⇧[ cycle (with wrap); rename; collapse the strip; a notification click (`threads:notify-click`) shows its conversation; panel hidden → the status-bar summary shows the working one and its click shows it; close one |
| `04_restore_a/b.txt` / `restore.sh` | Quit with three conversations (one streaming with two queued messages, drafts in two, a renamed one, a model set in one); after the restart all three come back in order with the same one shown, titles, drafts, model, the transcript read back from the CLI's file; the queue is **held** (caption "queued from last time · Send now starts them") and nothing reaches the CLI until Send now — then the rest follow in order (`restore.sh` prints what the CLI received) |
| `05_history.txt` | History (clock button / `/resume` / *Claude: Conversation History…*): this project's conversations incl. the one started in a terminal, newest first, with time and first prompt; search by title/prompt at once and by the whole text (*pomegranate* → the terminal conversation, "mentions …"); open resumes it as a live conversation (`--resume`), "All projects" lists the other project's (project chip) and resumes it in that folder (`cwd`); delete asks in the row, moves the file to the Trash (`cfg/test-trash`), refuses an open conversation |
| `06_find.txt` | ⌘F in the prompt opens find over the transcript (not the editor's): count, newest match first, Enter / ⇧Enter next / previous with wrap, the transcript scrolls to the match, highlights in prose, bold and inline code; smart case; Esc closes; ⌘F after clicking the editor is the editor's find |
| `07_memory.txt` | Footprint of 1, 2 and 4 idle conversations from the Resource Meter's own rows (`res-row key=claude…`), one row per conversation's CLI |
| `08_autosleep.txt` | With `IDE2_HIBERNATE_SECS=5`: idle background conversations' CLIs sleep (rows "asleep, auto"), the shown one stays while the panel is open and sleeps once it is hidden; a message wakes a conversation in the same session |
| `09_follow_export.txt` | Follow (eye in the header, *Claude: Follow the Agent*): the editor opens the file Claude edits as a preview tab; a background conversation's edit neither jumps nor opens its review tab — the tab opens when that conversation is shown; *Claude: Export Conversation as Markdown* opens the transcript in a new tab |
| `11_review_follows.txt` | The editor's per-hunk review (`agent_review.rs`) follows the conversation in view: the first conversation's three hunks in app.py (one kept), a second conversation's hunks in shop.py; with the second shown, app.py has no Claude blocks; back to the first, app.py shows its two remaining hunks with the kept one still kept and shop.py none |
| `12_rename_look.txt` | One conversation: no strip; *Claude: Rename Conversation* edits the title in place (the prompt shows no focus meanwhile); a second conversation brings the strip |
| `13_statusbar_widths.txt` | With `PROJ_SRC=qa/tests/project` at `IDE2_WINDOW_SIZE=1280x800` and `900x700`: the tests chip (a run of all tests) and the conversations summary sit side by side, clear of the right-hand items; at 900 px the summary keeps its numbers only (`● 1 ● 1`, words in its tooltip) |
| `14_same_file.txt` | Two conversations edit the **same file**: the first's three hunks in app.py (one kept), the second's one hunk (line 1); each shows only its own (`STATE review app.py: hunks=…`) and switching swaps them without losing either (the kept one stays kept); the second edits app.py again **in the background** while the first is shown with app.py on screen: the first's blocks stay as they were, the caret stays on its line (`STATE editor … cursor=9:1`; the reload used to keep the caret's offset, so an edit above it moved it lines away — `Ln 5, Col 20` in `14_03_…png`), no review tab opens; the second, shown, has one hunk; its Reject puts line 1 back; the first still has its two; a split shows them in both views (`blocks=2/2`); Reject all leaves the kept line only |
| `15_zen_deny_keys.txt` | ⌥⌘Z ("deny from anywhere") answers only a card the user can see: with zen mode hiding the panel it does nothing (card still pending); leaving zen shows the same conversation; with the other conversation shown (no card of its own) it does nothing to the background one's card; back on the card's conversation it denies |
| `10_real_two.txt` | **Real CLI** (`CLAUDE_BIN=$(which claude) CLAUDE_PROJECTS=$HOME/.claude/projects`, Haiku, a throwaway copy of `project/`): two conversations answering at once. Sends two one-word prompts on the user's subscription — run only on purpose |

Not covered by scripts: a real desktop notification and its click (test
runs only record what would be posted; `threads:notify-click` drives the
same path from the hook); a review tab's Accept for a background
conversation is exercised only through the tagged request id (`threads_review_elsewhere`).
