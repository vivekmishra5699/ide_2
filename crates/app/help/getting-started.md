# Getting started

## Open your code

- **Open a folder** with ⌘O. The folder you open is your project: search, Git, terminals and Claude all work inside it.
- **Clone a repository** with File › Clone Repository. An https or ssh address works, and so does `owner/repository` for GitHub.
- **Go back** to a folder you had open with ⌥⌘O.
- **From a terminal**, run `ide2 .` in a project. Help › Setup Check can install the command.

## Coming from VS Code

File › Import from VS Code brings over your settings, theme, keyboard shortcuts, snippets and extensions. It lists everything first, and you choose what to take. It also finds Cursor, Windsurf and VSCodium.

Most of VS Code's usual shortcuts work here already.

Extensions come from Open VSX. Not every VS Code extension works here. A label shows how well the tested ones do, and the page of an extension says more.

## The keys worth knowing first

| Keys | What it does |
| --- | --- |
| ⇧⌘P | Find any command |
| ⌘P | Open a file by name |
| ⇧⌘F | Search the whole project |
| ⇧⌘O | Go to a function or class in this file |
| F12 | Go to the definition |
| ⇧F12 | Find every use |
| ⌘. | Fix or refactor at the cursor |
| F2 | Rename everywhere |
| ⌘J | Show or hide the terminal |
| ⌘B | Show or hide the side bar |
| ⌘, | Settings |
| ⌘K ⌘S | See and change every shortcut |

## Run, test and debug

- ⌘R runs the file you are in.
- ⇧⌘R runs the tests. ⌃⌘T runs the test at the cursor.
- F9 sets a breakpoint and F5 starts debugging.

## Claude

- ⌘L opens the Claude panel. Claude can read and change the files of the open folder.
- ⌘I asks for a change right where the cursor is.
- Changes Claude makes are marked in the file. Keep one with ⌥⌘↩ or undo it with ⌥⌘⌫.

This needs Claude Code. Help › Setup Check installs it and shows how to sign in.

## Things you may not expect

- **Timeline** (⌃⇧T) keeps the history of your files, including what Claude and your commands changed, and can put any version back.
- **Code Canvas** (⌥⌘M) shows the whole project as a map you can zoom into.
- **Browser** (⇧⌘B) shows your web app beside the code. ⇧⌘C picks an element on the page and opens its source.
- **Resource Meter** (⌃⇧M) shows what uses memory, and can put language servers to sleep.

## If something doesn't work

1. Open Help › Setup Check. It shows what is missing on this Mac and can install most of it.
2. Look at the Output tab of the bottom panel for messages from extensions.
3. Help › Report an Issue writes up a report with the version details filled in. It never includes your files.
