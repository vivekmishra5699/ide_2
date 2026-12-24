# ide_2 next to VS Code

The scripts behind the comparison in the main [README](../../README.md#next-to-vs-code). They open the installed copies of both editors, do the same work in each, and measure from outside.

## Run it

You need macOS, Node.js 22 or later, and both apps in `/Applications` (or set `CODE_APP` and `IDE2_BIN`).

```sh
export WORK=/some/scratch/folder
qa/vs-vscode/setup.sh          # fetches zod at a fixed commit and writes a 36 MB log
cd qa/vs-vscode
Z=$WORK/zod; F=$Z/packages/zod/src/v4/core/schemas.ts

node launch.mjs $Z $F 7                       # start to file on screen
node launch.mjs $Z $WORK/huge.log 5           # the same with the 36 MB log
node typing.mjs code $Z $F 1995               # CPU for each key; then the same with `ide2`
TRACE=1 node typing.mjs code $Z $F 1995       # work until each character is drawn
node rest.mjs empty                           # memory and idle CPU after 90 seconds
node rest.mjs zod $Z $F
```

Run the launch and typing tests one at a time on a quiet machine. After a restart, wait until macOS has finished its own background work.

## What is measured

- **Launch:** from starting the program until the file's text is there. For VS Code that is its own `code/didRestoreEditors` mark, with text lines on the page. For ide_2 it is the first frame. The first round fills the caches and is not counted.
- **Typing:** two lines of TypeScript, 156 keys at 10 a second. A run fails if the text or the pace comes out wrong.
  - *Work until drawn* is what the main thread does from the key press until the frame is handed over. ide_2's figure includes preparing the frame for the GPU. VS Code does that in other processes, so its figure leaves it out.
  - *CPU for each key* counts every process, with language servers apart from the editor.
- **Memory:** the physical footprint of every process, as Activity Monitor shows it.

## How the two are kept equal

- Each run starts with a new profile, and with the same window size, folder, file and line.
- VS Code runs without extensions, and with AI features, telemetry and updates off. That makes it lighter than most people's copy.
- Both windows are invisible and never take the focus. VS Code has no setting for that, so the scripts hide its window through its debugging port, and the time that takes is subtracted from its launch.
- VS Code gets a private home folder, so your own settings and recent files are not touched.
- Each script closes only the editors it opened, also when you stop it halfway.
