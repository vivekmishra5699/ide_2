#!/usr/bin/env python3
"""Write a project with 300 node:test tests (30 files × 10; the 7th test
of each file fails) to the folder given: python3 gen_big.py OUT/big"""
import os, sys

dst = sys.argv[1]
os.makedirs(os.path.join(dst, "test"), exist_ok=True)
open(os.path.join(dst, "package.json"), "w").write('{"name": "big", "private": true, "scripts": {"test": "node --test"}}\n')
for f in range(30):
    lines = ["const { test, describe } = require('node:test');", "const assert = require('node:assert');", "", f"describe('file{f:02}', () => {{"]
    for t in range(10):
        body = "assert.strictEqual(1 + 1, 3);" if t == 6 else f"assert.ok({t} >= 0);"
        lines.append(f"  test('case {t}', () => {{ {body} }});")
    lines.append("});")
    open(os.path.join(dst, "test", f"file{f:02}.test.js"), "w").write("\n".join(lines) + "\n")
