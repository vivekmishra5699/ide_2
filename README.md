# ide_2

A native code editor for macOS, written in Rust. It draws its own interface on the GPU, with no Electron and no web view around the editor. Claude Code, a browser, a debugger, a profiler and a full history of your work are built in.

![Claude's edit to a Python file, shown as changes to keep or reject in the editor, with the conversation beside it](docs/screenshots/claude.png)

**Status:** version 0.1.0, for macOS 11 or later on Apple silicon and Intel. It covers day-to-day work, but it is young. [Known limits](#known-limits) lists what is missing.

[Next to VS Code](#next-to-vs-code) · [What makes it different](#what-makes-it-different) · [Everything else](#everything-else) · [Languages](#languages) · [Install](#install) · [Shortcuts](#shortcuts) · [Speed and memory](#speed-and-memory) · [How it is built](#how-it-is-built)

## Next to VS Code

Both editors did the same work on the same Mac: an M4 Mac mini with 16 GB of memory and macOS 27.2. VS Code ran without extensions and with its AI features off, which is lighter than most people's setup.

| | VS Code 1.149 | ide_2 0.1 |
| --- | ---: | ---: |
| **Size** | | |
| Download or disk image | 384 MB | **45 MB** |
| Installed | 1,027 MB | **109 MB** |
| **Start, until the file is on screen** | | |
| A project and a 5,300-line TypeScript file | 644 ms | **176 ms** |
| A 36 MB log | 740 ms | **198 ms** |
| **Memory** | | |
| Empty window | 455 MB | **52 MB** |
| Project open: the editor | 686 MB | **73 MB** |
| Project open: language servers | 867 MB | **409 MB** |
| **Typing, 10 keys a second** | | |
| Work before a character is drawn, median | 9.9 ms | **3.0 ms** |
| Work before a character is drawn, 95th percentile | 17.5 ms | **5.0 ms** |
| Processor time for each key: the editor | 52 ms | **24 ms** |
| Processor time for each key: language servers | **19 ms** | 37 ms |

The project is [zod](https://github.com/colinhacks/zod), with about 750 files. Memory was read 90 seconds after opening it.

Some things to know when you read these numbers:

- **You will notice the start and the memory more than the typing.** A screen refresh takes about 17 ms, so both editors usually draw a character within one.
- **ide_2's language servers work harder as you type.** They used twice the processor time of VS Code's.
- **Language servers are a separate download.** VS Code includes several. ide_2 fetches each one when you first need it: about 27 MB for TypeScript, and about 390 MB if you use every language.
- **Many heavy extensions narrow the memory gap.** In a November 2026 test on a larger project with 24 installed, VS Code used 1,746 MB in total and ide_2 used 1,462 MB.

The scripts and the method are in [qa/vs-vscode](qa/vs-vscode/README.md), so you can repeat the test.

### Features side by side

| | VS Code | ide_2 |
| --- | --- | --- |
| Completion, rename, quick fixes, formatting | Yes | Yes |
| Multiple cursors, folding, snippets, minimap, split editors | Yes | Yes |
| Search and replace across the project | Yes | Yes |
| Git: staging, branches, stash, merge conflicts | Yes | Yes |
| Debugger, test explorer, coverage, tasks | Yes | Yes |
| Terminal | Yes | Yes |
| Claude Code, with changes reviewed in the file | Extension | Built in |
| Vim mode | Extension | Built in |
| Structural search, profiler heat map, project map | Extensions, in part | Built in |
| Extensions | The full Marketplace | [Some of them](#extensions) |
| Several folders in one window | Yes | No |
| SSH, containers and WSL | Extensions | No |
| Jupyter notebooks | Extension | No |
| Live collaboration | Extension | No |
| Settings sync and profiles | Yes | No |
| Screen readers | Yes | No |
| Automatic updates | Yes | No |
| Windows and Linux | Yes | No |

If you write web, Python, Go or Rust code in one local folder on a Mac, most of what you use each day is here. If you depend on a row that says No, stay with VS Code for now.

## What makes it different

### Claude works in the editor, not beside it

Press `⌘L` to open the Claude panel. It runs [Claude Code](https://claude.com/claude-code) on your own account, and Claude gets the editor's tools as well as its own:

- **Review in place.** Each change Claude makes appears in the file with Keep and Reject buttons, as in the picture above.
- **A real debugger.** Claude can set breakpoints, step through a Python or Node.js program and read its variables. It asks before it starts a program.
- **Your browser panel.** Claude can open your page, click, type, take screenshots and read the console.
- **Your errors.** Claude sees the same problems your language servers report.

`⌘I` asks for a change right at the cursor, without opening the panel.

### Live Values

Open a page in the built-in browser, and what your code logs, fetches and throws shows up at the end of the line that did it. React components also show how often they render.

![JavaScript with the results of console.log and fetch calls at the end of each line, next to the running page](docs/screenshots/live-values.png)

### Inspect to source

Press `⇧⌘C` and click anything on the page. The editor opens the JSX or HTML line that made it, and lists the style rules that apply, each with its file and line.

### Profiler heat map

Press `⌃⌘R` to run a file with a profiler. Slow lines are shaded and labelled with the time they took. Run it again after a change, and the list shows what got faster or slower. Works with Python, Node.js and Bun.

![A Python file with its slowest lines shaded and labelled with times, above a ranked list of hot spots](docs/screenshots/profiler.png)

### Timeline

Press `⌃⇧T` for a history of the whole folder: your saves, each of Claude's turns, terminal commands, debug sessions and Git operations. Pick any moment to see what changed, then bring back one file or everything. Restoring is recorded too, so you can undo it.

![The Timeline with one Claude turn selected, showing the file it changed](docs/screenshots/timeline.png)

### Code Canvas

Press `⌥⌘M` to see the project as a map you can zoom, from every folder at once down to readable code. `⌘`-click a symbol to pull its definition out as a connected card. This is ide_2's own source:

![The whole project as a zoomable map of its files](docs/screenshots/canvas-map.png)

![The same map zoomed in, with structs and functions labelled in each file](docs/screenshots/canvas-files.png)

### Structural search and replace

Press `⌥⇧⌘F` to search by the shape of code instead of its text. `$X` stands for any expression, and every replacement is previewed. Works with JavaScript, TypeScript, Python, Rust and Go.

![A search for unwrap_or_else calls with a preview of each replacement](docs/screenshots/structural-search.png)

### Resource Meter

Press `⌃⇧M` to see what each language server, terminal, extension and page costs in memory and CPU. Language servers that sit idle go to sleep and wake when you need them.

![The Resource Meter listing each process with its memory, CPU use and a Sleep button](docs/screenshots/resource-meter.png)

## Everything else

| Area | What you get |
| --- | --- |
| **Editing** | Multiple cursors, folding, snippets, soft wrap, sticky scroll, a minimap, split panes, Vim mode, and unsaved work kept when you quit |
| **Finding things** | Files (`⌘P`), commands (`⇧⌘P`), symbols, and project-wide search and replace with regular expressions |
| **Code help** | Completion, hover, go to definition, references, rename, quick fixes, inlay hints and formatting, through language servers |
| **Git** | Stage by change, commit, branches, stash, blame, history, merge conflicts, and side-by-side, unified or structural diffs |
| **Debugging** | Conditional breakpoints, logpoints, watches, call stack, a debug console and `launch.json` |
| **Tests** | A test explorer, run buttons beside each test, and coverage |
| **Terminal** | Tabs, find, clickable paths and links, and automatic Python virtual environments |
| **Viewers** | Images, SVG, PDF and Markdown preview |

![A side-by-side diff with buttons to stage or revert each change](docs/screenshots/diff.png)

### Extensions

ide_2 installs from [Open VSX](https://open-vsx.org), not Microsoft's Marketplace. Themes, languages and snippets work. Extensions that run code are less certain. These were tested and work: ESLint, Prettier, Tailwind CSS, Auto Rename Tag, Code Spell Checker, Error Lens and indent-rainbow. Some others only start, or work in part. The Extensions view labels each one it knows: Works, Partly works, Built in or Doesn't work.

### Coming from VS Code

**File › Import from VS Code** brings over your settings, theme, shortcuts, snippets and extensions, and lets you choose what to take. It also finds Cursor, Windsurf and VSCodium. Most of the usual shortcuts already work.

![The Welcome page, with recent folders, a setup check and a choice of themes](docs/screenshots/welcome.png)

## Languages

| Support | Languages |
| --- | --- |
| Language server installed for you | TypeScript, JavaScript, Python, Go, HTML, CSS, SCSS, Less, JSON, Vue, Svelte, Astro, Markdown, YAML, TOML, Bash |
| Uses the language server you have | Rust (`rust-analyzer`), C and C++ (`clangd`), Dart and Flutter |
| Colours only, through an extension | Java, PHP, Kotlin, Swift, C#, Ruby, SQL and others |

Debugging is well tested for Python, Node.js, TypeScript and Dart. Rust, Go, C and C++ are supported but have had less testing.

## Install

**[Download ide_2 for Mac](https://github.com/vivekmishra5699/ide_2/releases/latest/download/ide_2-mac.dmg)** (macOS 11 or later, Apple silicon and Intel)

1. Open the disk image and drag ide_2 into **Applications**.
2. Open ide_2. macOS says it can't verify the app, because it isn't signed with an Apple developer certificate. Click **Done**.
3. Open **System Settings › Privacy & Security**, scroll down to the message about ide_2 and click **Open Anyway**. You only do this once.

Older versions and release notes are on the [Releases page](https://github.com/vivekmishra5699/ide_2/releases). ide_2 doesn't update itself, so check there for new ones.

**Optional tools.** The Claude panel needs [Claude Code](https://claude.com/claude-code), installed and signed in. Many language servers need Node.js. **Help › Setup Check** shows what is missing and can install most of it.

### Build it yourself

**You need**

- Xcode Command Line Tools: `xcode-select --install`
- Rust: [rustup.rs](https://rustup.rs)
- CMake: `brew install cmake`

**Build the app**

```sh
git clone https://github.com/vivekmishra5699/ide_2.git
cd ide_2
scripts/build-app.sh --native
```

This makes `target/release/ide_2.app` and a disk image in `dist/`. Without `--native`, the script builds one app for both Apple silicon and Intel, which takes longer.

**Or run it straight from the source**

```sh
cargo run --release -p ide-app -- path/to/your/project
```

### Publish a new version

1. Change `version` in `Cargo.toml`, run `cargo check` so that `Cargo.lock` follows, and describe the changes under `## Version X.Y.Z` in `crates/app/help/whats-new.md`.
2. Commit, then push a tag with the same number:

   ```sh
   git tag v0.2.0
   git push origin main v0.2.0
   ```

GitHub then builds the disk image and publishes it on the Releases page. The download link above always points to the newest version.

## Shortcuts

| Keys | What it does |
| --- | --- |
| `⇧⌘P` | Find any command |
| `⌘P` | Open a file by name |
| `⇧⌘F` | Search the project |
| `F12` / `⇧F12` | Go to the definition / find every use |
| `⌘.` | Fix or refactor at the cursor |
| `F2` | Rename everywhere |
| `⌘J` / `⌘B` | Show or hide the terminal / side bar |
| `⌘R` / `⇧⌘R` | Run this file / run the tests |
| `F9` / `F5` | Set a breakpoint / start debugging |
| `⌘L` / `⌘I` | Open Claude / ask Claude at the cursor |
| `⌥⌘↩` / `⌥⌘⌫` | Keep / reject a change Claude made |
| `⇧⌘B` | Open the browser panel |
| `⌘K ⌘S` | See and change every shortcut |

## Speed and memory

These are the project's own baseline figures, measured on the same Mac with an optimised build. For the comparison with VS Code, see [above](#next-to-vs-code).

| What | Result |
| --- | --- |
| Launch to first frame | 131 ms |
| Typing in a 14,000-line Rust file, CPU per frame (95th percentile) | 4.1 ms |
| Scrolling the same file (95th percentile) | 2.2 ms |
| Opening a 36 MB log while the editor is running | 40 ms |
| Memory with the Rust file open, without language servers | 90 MB |

The window redraws only when something changes, so an idle editor uses almost no CPU. To measure your own machine, run `scripts/perf-check.sh --update`. Windows open for a few seconds while it runs.

## Known limits

- **macOS only.** Some code for Linux and Windows exists, but nobody has built or tested it there.
- **One local folder per window.** There is no remote development, and no live collaboration or notebooks.
- **Many VS Code extensions don't work yet.** See [Extensions](#extensions).
- **No screen reader support, right-to-left text or font ligatures yet.**
- **No automatic updates or settings sync.**

ide_2 collects no usage data. It does go online for things you use: Claude, GitHub Copilot, extensions, Git remotes, and the language servers it installs.

## How it is built

The interface is made directly on [winit](https://github.com/rust-windowing/winit) for windows, [wgpu](https://github.com/gfx-rs/wgpu) for drawing and [cosmic-text](https://github.com/pop-os/cosmic-text) for text, with no UI framework on top. Syntax trees come from [tree-sitter](https://tree-sitter.github.io). Web pages in the browser panel use the system's WebKit.

| Folder | What is in it |
| --- | --- |
| `crates/app` | The application: window, drawing, panels and every feature you see. The program is called `ide2`. |
| `crates/editor` | Cursors, selections, folding, wrapping and Vim mode |
| `crates/buffer` | The text itself, with undo |
| `crates/lsp_client`, `crates/dap_client` | Connections to language servers and debuggers |
| `crates/jsonrpc` | The message format those two share |
| `crates/exthost` | Runs VS Code extensions on QuickJS, a small JavaScript engine |
| `crates/ai` | GitHub Copilot client |
| `crates/browser` | Chrome DevTools client, not used by the app at the moment |
| `qa` | Scripts that drive the real app and check what it does, one folder per feature |
| `scripts` | App build and performance check |

### Tests

```sh
cargo test --workspace
```

The scripts in `qa/` go further: they open the real app in an invisible window, press keys, click, and check the result. Each folder has a README that explains how to run it.

## License

Copyright (c) 2026 Vivek Mishra

ide_2 is released under the [MIT License](LICENSE). You can use, change and share it, as long as you keep the copyright notice above and the licence text with it. The icon fonts have their own licences, listed in [NOTICE.md](crates/app/assets/icons/NOTICE.md). The app also contains the licences of every library it uses, in `THIRD-PARTY-LICENSES.txt`.
