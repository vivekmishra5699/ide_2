# Claude panel extras — QA

Message queue, question forms (`AskUserQuestion`), notifications, the
`diagnostics` tool and `@diagnostics` / folder mentions, the edited-files bar,
keep-awake, approval keys, failed-turn Retry, the draft kept across restarts.
Code: `crates/app/src/chat_extras.rs` (logic), `chat_extras_view.rs`
(drawing), `notify.rs` (macOS notification + power assertion).

Every script runs the real app in the background against a fresh copy of
`project/` with **`stub_claude.py` standing in for the `claude` CLI**
(`IDE2_CLAUDE_BIN`): no prompt goes to Claude. The stub speaks the same
stream-json protocol; markers in a message pick what the turn does
(`[[slow N]]`, `[[edit FILE]]`, `[[write FILE]]`, `[[ask]]`, `[[bash CMD]]`,
`[[fail rate|context|conn|other]]`, `[[die]]`, `[[diag JSON]]`, `[[multi FILE]]`,
`[[spread FILE N]]`, `[[ide NAME JSON]]`, `[[perm TOOL]]`; see the top of
`stub_claude.py`; `[[edit]]` and `[[multi]]` keep a file's own line endings,
as the real Edit / Write tools do). Everything the editor sent it is in `OUT/stub.jsonl`.
`project/crlf.py` has Windows line endings (script 12).

    qa/claude/run.sh qa/claude/01_queue.txt        # OUT defaults to $W/tmp/claude/qa-01_queue
    qa/claude/awake.sh                              # 07 + pmset sampling from outside
    qa/claude/draft.sh                              # 09a, quit, 09b with the same config
    qa/claude/13.sh OUT                             # 13a, quit, 13b with the same config

| Script | What it checks (assert on the `STATE chatx …` lines) |
|---|---|
| `01_queue.txt` | Enter while a reply streams queues (chips above the prompt); edit a queued message in the prompt (Enter saves), remove one; the rest go out in order when the turn ends |
| `02_sendnow_stop.txt` | Esc leaves editing; Send now interrupts the turn and sends that message first, the rest follow; after Stop the queue stays (not sent) until Send now |
| `03_question.txt` | `AskUserQuestion` as a form: Submit refused until every question is answered; single + multi select + "Other" text; the answer reaches the stub as `answers: {question: label, question: [labels…, other]}`; answered and skipped cards in the transcript |
| `04_notify_keys.txt` | "would notify" records for a finished turn, an approval and a question while unfocused; none while focused; `always` / `off`; ⌥⌘Z denies from the editor, ⌘Y allows from the prompt, ⌥⌘Y always-allows from the prompt; outside the prompt ⌘Y is Redo and ⌥⌘Y is Stage Change (toast "No change at the cursor", card stays); the buttons show ⌘Y / ⌥⌘Y only while the prompt has focus (`02_card_editor_focus.png` vs `03_card_prompt_focus.png`) |
| `05_edits.txt` | Edit automatically and Auto modes: files Claude changed listed with +/− (created file marked new); diff tab; Reject takes Claude's hunks out (open buffer updated in place and written, as it had no unsaved edits; a created file is deleted); Keep; Reject all / Keep all; fold. (Since the per-hunk review, `agent_review.rs`, the counts and Reject go through Claude's hunks: see `qa/assist`.) |
| `06_retry.txt` | Failure cards: usage limit (with reset time), context too long (Compact), connection lost, CLI died; Retry resends the same message (twice in `stub.jsonl`) and restarts a dead CLI |
| `07_awake.txt` / `awake.sh` | The power assertion "ide2: Claude is working" exists only while a turn works: released at the end, on Stop, when the conversation is started over (`threads:clear`; the header's New button now opens a conversation beside it, and the old one keeps its turn and its assertion), when the CLI dies, while a card waits; none left after exit (`pmset.txt`) |
| `08_mentions_diag.txt` | Diagnostics tool text for a file / the project / a closed file / a missing file; the stub calls the `diagnostics` MCP tool through the control channel; `@` menu lists `diagnostics` and folders; the sent text carries the folder (marked "(folder)") and the problems list |
| `09_draft_a/b.txt` / `draft.sh` | An unsent prompt is back after quitting and starting again (`cfg/chat-drafts.json`) |
| `12_edits_cross.txt` | The edited-files bar against the other tracks: Reject on a CRLF file opened in a preview tab (bytes back exactly, `eol=CRLF`, buffer clean); a file shown in a split with its git change expanded inline (`STATE hunks … blocks=[git@1…]` in the second view too), Keep then a second edit and Reject; the user saves a file with Claude's change still unreviewed (two lines added at the end, ⌘S): the change stays reviewable — `util.py +1 -1`, `STATE review util.py: … hunks=[1+1/-1] … blocks=1`, `seq` one up (the save is folded in as the user's: `hunks::rebase` carries the user's lines into the baseline, never Claude's); the user's saved lines are not counted (it was `+3 -1` before the per-hunk review); Reject with unsaved typing in the file takes out Claude's line only and keeps the typing, still unsaved (it used to be refused) — after that nothing of Claude's is left, so the second Reject after saving finds no row (`SCRIPT ! no zone`, expected); a file renamed in the explorer since is refused ("now crlf2.py", no second copy at the old path; the row reads "renamed → crlf2.py" and keeps its counts, `crlf.py +1 -1 moved` — it showed the old path's deletion, `+0 -6`) and Keep clears it. (`proj/crlf2.py` ends with `\r\n` lines: the stub kept them; the restore wrote the original bytes back before the rename.) |
| `14_save_dirty_crlf.txt` | Claude edits a file that has **unsaved typing** in the editor: its replacement goes into the buffer as well (one undo step, toast "Claude's change to util.py was added to your unsaved edits"), the typing stays unsaved, the bar lists `util.py +1 -1` with one `claude@` block, no "changed on disk" conflict toast; ⌘S writes both (`proj/util.py` has Claude's line and the typing) and the hunk stays. (Before: the buffer kept the old text, the file left the bar at once — the review saw no change of Claude's in the buffer — and the save silently wrote over Claude's change; that is the "row gone" seen after a save.) Three hunks in app.py, the user types elsewhere and saves within the Timeline's 3 s grace for Claude's turn, then types more and Save All: still three hunks, the user's lines never counted. Reject hunk 1, ⌘Z, ⇧⌘Z: "n of m reviewed" keeps its total (an undone Reject is to review again: `reviewed` 1 → 0 → 1; it used to read "1 of 4"). `[[multi crlf.py]]` on a CRLF file: three hunks, Reject one and Keep one by the blocks, ⌘S: the file keeps `\r\n` (check `proj/crlf.py`). Unsaved typing that changes the very text Claude replaces: not merged, the toast says saving would overwrite Claude's change and how to take it (Reload File from Disk) |
| `13_interleave_a/b.txt` / `13.sh` | Queue, question form and approval card interleaved: queued messages wait while a form or card is open (a message typed then joins the queue), Skip and ⌥⌘Z each let the next one go, in order; starting the conversation over (`threads:clear`) empties the queue (nothing sent); quitting with a queued message, a draft and an unsaved file: the draft, the unsaved file (hot exit) and — since the threads pass (`qa/threads`) — the queued message come back; the queue is held until Send now |
| `10_real_question.txt`, `11_real_tools_edit.txt` | **Real CLI** (`CLAUDE_BIN=$(which claude)`, Haiku, a throwaway copy of `project/`): a multi-select question answered through the form; the `diagnostics` tool (no prompt) and an Edit in Edit-automatically mode landing in the bar. Each sends one small prompt on the user's subscription — run only on purpose. |

Not covered by scripts: a real desktop notification and the click that
brings the window forward (test runs only record what would be posted; the
code path is written but was not run), and Retry against a real rate limit.
