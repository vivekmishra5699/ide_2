#!/usr/bin/env python3
"""A made-up home folder with VS Code and Cursor profiles for the import tests.

    make_home.py DIR

Nothing in it comes from a real profile.
"""
import json, os, sys

home = sys.argv[1]


def put(path, text):
    p = os.path.join(home, path)
    os.makedirs(os.path.dirname(p), exist_ok=True)
    with open(p, "w", encoding="utf-8") as f:
        f.write(text)


code = "Library/Application Support/Code/User"
put(code + "/settings.json", """// My settings
{
  "editor.fontSize": 15,
  "editor.fontFamily": "Menlo, Monaco, 'Courier New', monospace",
  "editor.tabSize": 2,
  "editor.formatOnSave": true,
  "editor.minimap.enabled": false,
  "editor.wordWrap": "on",
  "editor.rulers": [80, 120],
  "files.autoSave": "afterDelay",
  "files.autoSaveDelay": 1000,
  "editor.linkedEditing": true, // no counterpart
  "workbench.startupEditor": "none",
  "workbench.colorTheme": "Dracula Theme",
  "workbench.iconTheme": "material-icon-theme",
  "[python]": { "editor.tabSize": 4 },
  "cSpell.words": ["ide2", "winit"],
}
""")
put(code + "/keybindings.json", """[
  { "key": "cmd+shift+j", "command": "workbench.action.togglePanel" },
  { "key": "ctrl+alt+t", "command": "workbench.action.terminal.new" },
  { "key": "cmd+k cmd+d", "command": "editor.action.revealDefinitionAside" },
  { "key": "cmd+shift+9", "command": "some.unknownCommand" }
]
""")
put(code + "/snippets/python.json", json.dumps({
    "Main guard": {"prefix": "ifmain", "body": ["if __name__ == \"__main__\":", "    ${1:main()}$0"], "description": "Run as a script"},
    "Dataclass": {"prefix": "dcls", "body": ["@dataclass", "class ${1:Name}:", "    $0"]},
}, indent=2))
put(code + "/snippets/mine.code-snippets", json.dumps({
    "Todo": {"prefix": "tdo", "body": "TODO($1): $0", "scope": ""},
}))

ext = ".vscode/extensions"


def extension(pub, name, ver, title, pkg):
    d = f"{ext}/{pub}.{name}-{ver}"
    put(d + "/package.json", json.dumps({"publisher": pub, "name": name, "version": ver, "displayName": title, "engines": {"vscode": "^1.80.0"}, **pkg}))
    return d


entries = []
for pub, name, ver, title, pkg in [
    ("dracula-theme", "theme-dracula", "2.25.1", "Dracula Theme Official", {"contributes": {"themes": [{"label": "Dracula Theme", "uiTheme": "vs-dark", "path": "./theme/dracula.json"}]}}),
    ("PKief", "material-icon-theme", "5.10.0", "Material Icon Theme", {"main": "./dist/extension.js", "contributes": {"iconThemes": [{"id": "material-icon-theme", "label": "Material Icon Theme", "path": "./dist/material-icons.json"}]}}),
    ("streetsidesoftware", "code-spell-checker", "4.0.0", "Code Spell Checker", {"main": "./dist/extension.js", "contributes": {"configuration": {"properties": {"cSpell.words": {"type": "array"}}}}}),
    ("esbenp", "prettier-vscode", "11.0.0", "Prettier - Code formatter", {"main": "./dist/extension.js", "contributes": {}}),
    ("eamodio", "gitlens", "16.0.0", "GitLens", {"main": "./dist/gitlens.js", "contributes": {}}),
    ("ms-python", "vscode-pylance", "2025.1.1", "Pylance", {"main": "./dist/extension.js", "contributes": {}}),
    ("nobody-here-qa", "does-not-exist-qa", "1.0.0", "A Private Extension", {"main": "./x.js", "contributes": {}}),
]:
    d = extension(pub, name, ver, title, pkg)
    entries.append({"identifier": {"id": f"{pub}.{name}"}, "version": ver, "relativeLocation": os.path.basename(d)})
put(ext + "/extensions.json", json.dumps(entries))

cursor = "Library/Application Support/Cursor/User"
put(cursor + "/settings.json", '{ "editor.fontSize": 18, "workbench.colorTheme": "Default Light Modern" }')
put(".cursor/extensions/extensions.json", "[]")
