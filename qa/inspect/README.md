# Inspect to Source QA

Drives the real app (in the background, with its own config dir) and checks the
`STATE inspect…` lines its `dump` steps print, the `IDETOOL` answers of the
editor's tools and what would be sent to Claude.

```
cargo build -p ide-app                  # (via the build wrapper)
qa/inspect/run.sh static                # Live Preview of static/ (no network)
qa/inspect/run.sh vite                  # Vite + React 19 app (npm create vite; network)
qa/inspect/run.sh bun                   # Bun + React 19 + Tailwind v4 (bun init --react=tailwind; network)
qa/inspect/run.sh narrow                # the smallest browser panel (1000 px window, Claude panel open)
qa/inspect/run.sh all
```

`OUT=/dir` keeps logs, screenshots (`$OUT/shots`) and created projects there
(default: a temp dir). `VITE_PROJECT=/dir` / `BUN_PROJECT=/dir` reuse an
already created project (its `src/App.tsx` is swapped for `vite/App.tsx` /
`bun/App.tsx` during the run and put back). Dev servers are started in the
background and stopped by PID. Each check prints `ok` / `FAIL`; the script
exits 1 on any `FAIL`. No Claude prompt is sent (the chip's text is checked
with `cmd inspect:send`); the Claude panel is closed before anything is typed.

The harness hooks (`cmd inspect:…`, see `inspect_test_hook` in
`crates/app/src/inspect.rs`): `on` / `off` / `toggle`, `pick:SEL`,
`alt:SEL` (⌥-click: attach to Claude), `at:X:Y`, `hover:SEL`, `click:SEL` and
`click:js:EXPR` (mousedown/up/click dispatched at the element, as the page
would get them), `esc` (Escape pressed in the page), `crumb:N`, `rule:N`,
`class`, `source`, `ask`, `overlay` (the page script's state: on, box, label),
`send` (the text and images the attached chips add to a message), `reveal`,
`chippng:PATH` (the newest chip's screenshot), `native:move|click:X:Y[:alt]`
and `nativesel:move|click|altclick:SEL` (AppKit mouse events given to the
page view directly).

What each covers:

- `static` (`static.txt`, page in `static/`): ⌘⇧C turns inspect mode on;
  hover label; picks in a table without `<tbody>` (implied tbody crumb), a
  `<p>` styled by an inline `<style>`, an `<li>` with implied end tags, an
  element a script created (lands on its closest ancestor in the file, says
  so); the page's click handler does not run while inspecting and does after
  Esc; breadcrumb jump; CSS rule jump to `style.css`; a shadow-DOM host and an
  `<iframe>` (the host / frame element is picked, and the note says why);
  `browser_read` doesn't see the overlay; a scrolled page (box on the element,
  chip cropped from it); Reveal in Page from an HTML tag; Save → Live Preview
  reload → inspect mode re-armed, the tag found on its new line; a page not
  served from the workspace (says so); the empty Element tab; real AppKit
  mouse events handed to the page view (`inspect:nativesel:click:SEL`, the
  pointer itself doesn't move): a click while inspecting picks and the page's
  handler does not run, ⌥-click attaches to Claude, a click after Esc reaches
  the page; built CSS (`dist/theme.css`) followed through its source map to
  the Sass source (`src/theme.scss`, a nested `&.big` rule).
- `vite` (`vite.txt`, `vite/App.tsx`, `vite/App.css`): JSX lines for an
  element rendered in a list (`TodoItem`'s `<li>`, returned directly — WebKit
  drops that tail call's frame, so it is found from its child), one created
  with a frame of its own (`span.mark`), one returned by a component with no
  children (`<b>` in `Badge`, matched by tag in its component), `<header>`,
  `<ul>`, a `<button>`; crumbs jump to component definitions; CSS rule jump
  through Vite's `data-vite-dev-id` style tags; click swallowed; ⌥-click →
  chip with a cropped screenshot, removed with ×, added again with Ask
  Claude, and the exact text that would be sent; `browser_source_of` by
  selector, by index, and for no match; Esc; Reveal in Page from JSX (flashes
  all three `span.mark`); a hot update while inspecting (still on, box follows
  the new text, the h1 still maps to its line); navigation re-arms; the phone
  page width.
- `bun` (`bun.txt`, `bun/App.tsx`, `bun/card.css`): the same through Bun's
  bundle and source map (component renamed `App2` by the bundler shows as
  `App`); Tailwind utilities listed and "className" jumps to the attribute;
  `card.css` rules found through Bun's `/* src/card.css */` section comments;
  `browser_source_of`; the chip's utility-class line; Reveal in Page.

- `narrow` (`narrow.txt`, page in `static/`): a 1000×700 window with the
  Claude panel open leaves the browser panel at its minimum width; the
  strip's Console / Network / Element tabs (tighter, without count badges)
  must end before its clear / fold buttons (checked from the `zones` dump);
  ⌘⇧C pressed while the Claude prompt has the keyboard turns inspecting on.

Not covered by these scripts (done by hand once, see the report): a live
prompt to Claude with a chip and a live `browser_source_of` call by Claude.
