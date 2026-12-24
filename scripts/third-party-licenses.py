#!/usr/bin/env python3
"""Write the licence texts of every library inside the app to one file.

    python3 scripts/third-party-licenses.py OUTPUT

The texts come from the library sources Cargo has already downloaded. A few
libraries are published without their licence file; theirs are kept in
scripts/licenses/, one file per upstream repository. A library with neither
stops the build, so that a new dependency can't be shipped without its notice.
"""

import collections
import json
import os
import re
import subprocess
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
EXTRA = os.path.join(ROOT, "scripts", "licenses")
TARGETS = ["aarch64-apple-darwin", "x86_64-apple-darwin"]
APP_PACKAGES = {"ide-app", "ide-exthost"}
LICENCE_FILE = re.compile(r"^(licen[cs]e|copying|notice|unlicense|copyright)", re.I)
CODE = (".rs", ".py", ".js", ".ts", ".c", ".h", ".toml", ".json")
SKIP_DIRS = {"tests", "test", "examples", "benches", "node_modules"}
# These licences ask for no notice.
NO_NOTICE = {"CC0-1.0", "Unlicense", "0BSD"}


def shipped_packages():
    """The outside packages linked into the app, on either kind of Mac."""
    found = {}
    for target in TARGETS:
        meta = json.loads(subprocess.check_output(
            ["cargo", "metadata", "--locked", "--format-version", "1", "--filter-platform", target], cwd=ROOT))
        packages = {p["id"]: p for p in meta["packages"]}
        nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}
        todo = [p["id"] for p in meta["packages"] if p["name"] in APP_PACKAGES]
        seen = set()
        while todo:
            node = todo.pop()
            if node in seen:
                continue
            seen.add(node)
            # Build scripts and tests are not part of the app.
            todo += [d["pkg"] for d in nodes[node]["deps"] if any(k["kind"] is None for k in d["dep_kinds"])]
        found.update((i, packages[i]) for i in seen if packages[i]["source"])
    return sorted(found.values(), key=lambda p: (p["name"], p["version"]))


def licence_texts(package):
    texts = []
    for folder, dirs, files in os.walk(os.path.dirname(package["manifest_path"])):
        dirs[:] = sorted(d for d in dirs if d not in SKIP_DIRS)
        for name in sorted(files):
            if LICENCE_FILE.match(name) and not name.lower().endswith(CODE):
                with open(os.path.join(folder, name), encoding="utf-8", errors="replace") as f:
                    texts.append(f.read())
    if not texts:
        repo = (package["repository"] or "").rstrip("/").removesuffix(".git").rsplit("/", 1)[-1].lower()
        path = os.path.join(EXTRA, repo + ".txt")
        if os.path.exists(path):
            with open(path, encoding="utf-8") as f:
                texts.append(f.read())
    return [t.strip() for t in texts if t.strip()]


def main():
    if len(sys.argv) != 2:
        sys.exit(__doc__)
    packages = shipped_packages()
    users = collections.OrderedDict()  # text without spacing -> (text, packages)
    missing = []
    for p in packages:
        texts = licence_texts(p)
        if not texts and p["license"] not in NO_NOTICE:
            missing.append(f"{p['name']} {p['version']} ({p['license']}) {p['repository']}")
        for text in texts:
            entry = users.setdefault(" ".join(text.split()), (text, []))
            label = f"{p['name']} {p['version']}"
            if label not in entry[1]:
                entry[1].append(label)
    if missing:
        sys.exit("No licence text for these libraries. Add one to scripts/licenses/<repository>.txt:\n  "
                 + "\n  ".join(missing))

    with open(os.path.join(EXTRA, "rust.txt"), encoding="utf-8") as f:
        rust = f.read().strip()
    line = "=" * 78
    with open(sys.argv[1], "w", encoding="utf-8") as out:
        out.write("ide_2 is built with the open-source libraries below. Each keeps its own licence.\n"
                  "The icon fonts are covered in NOTICE.md.\n\n")
        for p in packages:
            out.write(f"{p['name']} {p['version']}  {p['license'] or 'see text'}  {p['repository'] or ''}\n")
        out.write("Rust standard library  MIT OR Apache-2.0  https://github.com/rust-lang/rust\n")
        for text, names in list(users.values()) + [(rust, ["Rust standard library"])]:
            out.write(f"\n{line}\n{', '.join(names)}\n{line}\n\n{text}\n")
    print(f"{len(packages)} libraries, {len(users) + 1} licence texts")


if __name__ == "__main__":
    main()
