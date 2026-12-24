#!/usr/bin/env python3
"""Add src/big.ts (20,000 lines, 3,000 symbols, as qa/outline's speed
script) to the project folder given: python3 gen_big20k.py OUT/big"""
import os, sys

out = []
for c in range(500):
    out.append(f"export class Widget{c} {{")
    for m in range(4):
        out.append(f"  method{m}(a: number, b: string): number {{")
        out.append(f"    const x{m} = a + {m};")
        out.append(f"    return x{m} * b.length;")
        out.append("  }")
        out.append("")
    out.append("}")
    out.append("")
    out.append(f"export function helper{c}(v: number): number {{")
    out.append(f"  return v * {c};")
    out.append("}")
while len(out) < 20000:
    out.append("// padding")
os.makedirs(os.path.join(sys.argv[1], "src"), exist_ok=True)
open(os.path.join(sys.argv[1], "src", "big.ts"), "w").write("\n".join(out[:20000]) + "\n")
