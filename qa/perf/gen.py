#!/usr/bin/env python3
"""Deterministic inputs for the large-input speed measurements (qa/perf).

    gen.py files   OUT        code files (Rust / TypeScript / Python at 1k, 20k, 200k
                              lines), minified JS + JSON with 100 KB lines, a 300 MB log
    gen.py project OUT N      a synthetic project of N source files plus an ignored
                              node_modules of N/2 files, a .gitignore and one 10,000-entry folder
    gen.py gitrepo OUT        a git repo of 3,000 files, then 2,000 modified + 2,000
                              untracked, and one 20,000-line file with every 10th line changed

Same bytes on every run (seeded RNG). Nothing here depends on the IDE.
"""
import os, random, subprocess, sys

R_IDENTS = ["buffer", "cursor", "offset", "range", "node", "parent", "child", "value", "count",
            "index", "line", "column", "text", "token", "state", "config", "result", "error",
            "handler", "request", "response", "payload", "item", "entry", "key", "map", "list"]
R_TYPES = ["usize", "u32", "i64", "String", "&str", "Vec<u8>", "Option<usize>", "bool", "f64"]


def rust_lines(n, seed=1):
    r = random.Random(seed)
    out = ["//! Generated Rust module for the qa/perf measurements.", "",
           "use std::collections::HashMap;", "use std::fmt;", ""]
    i = 0
    while len(out) < n:
        i += 1
        a, b, c = r.choice(R_IDENTS), r.choice(R_IDENTS), r.choice(R_IDENTS)
        t1, t2 = r.choice(R_TYPES), r.choice(R_TYPES)
        kind = i % 5
        if kind == 0:
            out += [f"/// A record that keeps the {a} and the {b}.",
                    "#[derive(Debug, Clone, PartialEq)]",
                    f"pub struct Item{i} {{",
                    f"    pub {a}: {t1},",
                    f"    pub {b}_{i}: {t2},",
                    f"    {c}: HashMap<String, Vec<usize>>,",
                    "}", ""]
        elif kind == 1:
            out += [f"impl Item{i - 1} {{",
                    f"    /// Build one from a {a} (see `{b}`).",
                    f"    pub fn new({a}: {t1}) -> Self {{",
                    f"        let {c} = HashMap::with_capacity({r.randint(1, 64)});",
                    f"        Self {{ {a}, {b}_{i - 1}: Default::default(), {c} }}",
                    "    }",
                    "",
                    f"    pub fn {c}_len(&self) -> usize {{",
                    f"        self.{c}.values().map(|v| v.len()).sum::<usize>() + {r.randint(0, 9)}",
                    "    }",
                    "}", ""]
        elif kind == 2:
            out += [f"pub fn process_{i}(input: &str, limit: usize) -> Result<Vec<String>, String> {{",
                    "    let mut out = Vec::new();",
                    "    for (idx, part) in input.split(',').enumerate() {",
                    f"        if idx >= limit {{ break; }} // stop at the {a} limit",
                    f"        let trimmed = part.trim_matches(|c: char| c == ' ' || c == '\\t');",
                    f"        match trimmed.len() {{",
                    f"            0 => return Err(format!(\"empty {b} at {{idx}}\")),",
                    f"            n if n > {r.randint(10, 99)} => out.push(trimmed[..{r.randint(1, 9)}].to_string()),",
                    "            _ => out.push(trimmed.to_uppercase()),",
                    "        }",
                    "    }",
                    "    Ok(out)",
                    "}", ""]
        elif kind == 3:
            out += [f"impl fmt::Display for Item{i - 3} {{",
                    "    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {",
                    f"        write!(f, \"Item({{:?}}, {{}})\", self.clone(), {r.random():.4f})",
                    "    }",
                    "}", ""]
        else:
            out += ["/*",
                    f" * Block comment {i}: the {a} goes through the {b} before the {c}.",
                    " */",
                    f"const LIMIT_{i}: usize = {r.randint(1, 100000)};",
                    f"static NAME_{i}: &str = \"{a}-{b}-{c}\";", ""]
    return out[:n]


def ts_lines(n, seed=2):
    r = random.Random(seed)
    out = ["// Generated TypeScript module for the qa/perf measurements.",
           "import { readFileSync } from 'fs';", ""]
    i = 0
    while len(out) < n:
        i += 1
        a, b, c = r.choice(R_IDENTS), r.choice(R_IDENTS), r.choice(R_IDENTS)
        if i % 3 == 0:
            out += [f"export interface Shape{i} {{", f"  {a}: number;", f"  {b}?: string;", f"  {c}: Array<{{ id: number; name: string }}>;", "}", ""]
        elif i % 3 == 1:
            out += [f"/** Process the {a} into {b}. */",
                    f"export function process{i}({a}: string, limit = {r.randint(1, 99)}): string[] {{",
                    "  const out: string[] = [];",
                    f"  for (const [idx, part] of {a}.split(',').entries()) {{",
                    "    if (idx >= limit) break;",
                    f"    out.push(`${{part.trim()}}-${{idx}}-{c}`);",
                    "  }",
                    "  return out;",
                    "}", ""]
        else:
            out += [f"export class Store{i} {{",
                    f"  private {a} = new Map<string, number>();",
                    f"  get(key: string): number | undefined {{ return this.{a}.get(key) ?? {r.randint(0, 9)}; }}",
                    f"  set(key: string, v: number) {{ this.{a}.set(key, v * {r.random():.3f}); }}",
                    "}", ""]
    return out[:n]


def py_lines(n, seed=3):
    r = random.Random(seed)
    out = ['"""Generated Python module for the qa/perf measurements."""', "import os", "from typing import Optional", ""]
    i = 0
    while len(out) < n:
        i += 1
        a, b, c = r.choice(R_IDENTS), r.choice(R_IDENTS), r.choice(R_IDENTS)
        if i % 2 == 0:
            out += [f"class Thing{i}:", f'    """Keeps the {a}."""', "",
                    f"    def __init__(self, {a}: int, {b}: Optional[str] = None):",
                    f"        self.{a} = {a}", f"        self.{b} = {b} or '{c}'", "",
                    f"    def total(self) -> int:", f"        return sum(x * {r.randint(1, 9)} for x in range(self.{a}))", ""]
        else:
            out += [f"def process_{i}({a}: str, limit: int = {r.randint(1, 99)}) -> list:",
                    "    out = []",
                    f"    for idx, part in enumerate({a}.split(',')):",
                    "        if idx >= limit:",
                    "            break",
                    f"        out.append(f'{{part.strip()}}-{{idx}}-{c}')  # {r.random():.4f}",
                    "    return out", "", ""]
    return out[:n]


def write_lines(path, lines):
    with open(path, "w") as f:
        f.write("\n".join(lines))
        f.write("\n")


def gen_files(out):
    os.makedirs(out, exist_ok=True)
    for n, tag in [(1000, "1k"), (20000, "20k"), (200000, "200k")]:
        write_lines(os.path.join(out, f"rust_{tag}.rs"), rust_lines(n))
        write_lines(os.path.join(out, f"ts_{tag}.ts"), ts_lines(n))
        write_lines(os.path.join(out, f"py_{tag}.py"), py_lines(n))
    r = random.Random(4)
    # Minified JS: 5 lines of ~200 KB each.
    with open(os.path.join(out, "minified.js"), "w") as f:
        for li in range(5):
            parts = []
            size = 0
            while size < 200_000:
                k = r.randint(0, 99999)
                s = f"function f{k}(a,b){{var c=a+b*{k};return c>{k % 97}?\"x{k}\":[a,b,c].join(\",\")}}"
                parts.append(s)
                size += len(s) + 1
            f.write(";".join(parts) + "\n")
    # JSON: one 100 KB+ line per record array, 4 lines.
    with open(os.path.join(out, "big.json"), "w") as f:
        f.write("[")
        for li in range(4):
            items = ",".join(f'{{"id":{i},"name":"item-{i}","tags":["a{i % 7}","b{i % 11}"],"v":{r.random():.5f}}}' for i in range(li * 2000, li * 2000 + 2000))
            f.write(items + ("," if li < 3 else "") + "\n")
        f.write("]\n")
    # 300 MB log (~3.1M lines).
    log = os.path.join(out, "huge300.log")
    if not os.path.exists(log) or os.path.getsize(log) < 290_000_000:
        with open(log, "w") as f:
            buf = []
            for i in range(3_100_000):
                buf.append(f"2026-11-18T10:{i // 60 % 60:02d}:{i % 60:02d}Z INFO worker-{i % 16} request id={i} path=/api/v1/items/{(i * 7919) % 99991} status={200 if i % 17 else 500} dur={(i % 1000) / 997:.4f}\n")
                if len(buf) >= 20000:
                    f.write("".join(buf))
                    buf.clear()
            f.write("".join(buf))
    # Paste payload: 10,000 lines of Rust.
    write_lines(os.path.join(out, "paste10k.txt"), rust_lines(10000, seed=9))


def gen_project(out, n):
    r = random.Random(n)
    os.makedirs(out, exist_ok=True)
    with open(os.path.join(out, ".gitignore"), "w") as f:
        f.write("node_modules/\ntarget/\n*.log\n")
    with open(os.path.join(out, "package.json"), "w") as f:
        f.write('{ "name": "synthetic", "version": "1.0.0" }\n')
    body = "\n".join(ts_lines(40, seed=7)) + "\n"
    # Source tree: dirs of ~50 files, nested 3 deep.
    made = 0
    d = 0
    while made < n:
        sub = os.path.join(out, "src", f"pkg{d // 100:03d}", f"mod{d % 100:02d}")
        os.makedirs(sub, exist_ok=True)
        for k in range(min(50, n - made)):
            name = f"{r.choice(R_IDENTS)}_{r.choice(R_IDENTS)}_{made}.ts"
            with open(os.path.join(sub, name), "w") as f:
                f.write(body)
            made += 1
        d += 1
    # One wide folder: 10,000 entries (or n/2 for small projects).
    wide = os.path.join(out, "wide")
    os.makedirs(wide, exist_ok=True)
    for k in range(min(10000, max(500, n // 2))):
        with open(os.path.join(wide, f"entry_{k:05d}.json"), "w") as f:
            f.write('{"k": %d}\n' % k)
    # Ignored node_modules: n/2 files.
    nm = os.path.join(out, "node_modules")
    for k in range(n // 2):
        sub = os.path.join(nm, f"lib{k // 200:04d}", "dist")
        if k % 200 == 0:
            os.makedirs(sub, exist_ok=True)
        with open(os.path.join(sub, f"index{k % 200}.js"), "w") as f:
            f.write("module.exports = function () { return 1; };\n")


def git(cwd, *args):
    subprocess.run(["git", "-c", "user.name=perf", "-c", "user.email=perf@local", *args], cwd=cwd, check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)


def gen_gitrepo(out):
    os.makedirs(out, exist_ok=True)
    git(out, "init", "-q")
    body = "\n".join(py_lines(30, seed=5)) + "\n"
    for k in range(3000):
        sub = os.path.join(out, "pkg", f"d{k // 100:02d}")
        os.makedirs(sub, exist_ok=True)
        with open(os.path.join(sub, f"m{k}.py"), "w") as f:
            f.write(body)
    big = py_lines(20000, seed=6)
    write_lines(os.path.join(out, "big.py"), big)
    git(out, "add", "-A")
    git(out, "commit", "-q", "-m", "base")
    for k in range(0, 2000):
        sub = os.path.join(out, "pkg", f"d{k // 100:02d}")
        with open(os.path.join(sub, f"m{k}.py"), "a") as f:
            f.write(f"# changed {k}\n")
    for k in range(2000):
        sub = os.path.join(out, "new", f"u{k // 100:02d}")
        os.makedirs(sub, exist_ok=True)
        with open(os.path.join(sub, f"n{k}.py"), "w") as f:
            f.write("x = 1\n")
    write_lines(os.path.join(out, "big.py"), [l + "  # edited" if i % 10 == 0 else l for i, l in enumerate(big)])


if __name__ == "__main__":
    cmd = sys.argv[1]
    if cmd == "files":
        gen_files(sys.argv[2])
    elif cmd == "project":
        gen_project(sys.argv[2], int(sys.argv[3]))
    elif cmd == "gitrepo":
        gen_gitrepo(sys.argv[2])
    else:
        sys.exit(__doc__)
