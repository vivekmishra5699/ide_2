# Live Values QA

Drives the real app (in the background, with its own config dir) and checks
the `STATE linenote:` / `STATE livevalues:` lines its `dump` steps print.

```
cargo build -p ide-app                     # (via the build wrapper)
qa/livevalues/run.sh static                # Live Preview of static/ (no network)
qa/livevalues/run.sh vite                  # creates a Vite + React 19 app (npm, network)
qa/livevalues/run.sh bun                   # creates a Bun + React 19 app (bun init, network)
```

`OUT=/dir` keeps logs, screenshots (`$OUT/shots`) and created projects there
(default: a temp dir). `VITE_PROJECT=/dir` / `BUN_PROJECT=/dir` reuse an
already created project. Each prints `ok` / `FAIL` per check and exits 1 on
any `FAIL`.

What each covers:

- `static` (`static.txt`, page in `static/`): console.log / warn / error,
  a loop (`×12`), `fetch` 200 / 404 / network failure, an uncaught error and
  an unhandled rejection, an inline `<script>` in the HTML; hover popup;
  click → Network tab with the request selected; typing a line above moves the
  notes, editing a noted line hides its note; Toggle Live Values off clears
  them; reload brings fresh values mapped onto the edited buffer; code run from
  the Console input line or by an editor tool (`browser_eval`) gets no note; the strip chip's popup.
- `vite` (`vite.txt`, `vite/App.tsx`): values through inline source maps onto
  the `.tsx` lines, React render counts at each component definition, console calls that are
  an arrow function's whole body (`onClick={() => console.log(…)}`: WebKit
  drops that frame, the call is placed by its text; two identical candidates
  get no note), a hot
  update after Save (new line → its value appears on it, the rest move).
- `bun` (`bun.txt`, `bun/App.tsx`): the same through Bun's bundle + external
  source map; after Save, the hot update runs from a `blob:` URL whose map the
  page points to. Bun's dev server does not always push hot updates to a
  window in the background, so the check for the new line's value is a `WARN`,
  not a `FAIL` (the moved notes are still checked).
