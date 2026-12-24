#!/usr/bin/env python3
"""imgdiff.py A.png B.png: bounding boxes (row bands) where the two PNGs differ (via sips -> BMP)."""
import subprocess, sys, struct, tempfile, os
def load(p):
    t = tempfile.mktemp(suffix='.bmp')
    subprocess.run(['sips', '-s', 'format', 'bmp', p, '--out', t], capture_output=True)
    d = open(t, 'rb').read(); os.unlink(t)
    off = struct.unpack_from('<I', d, 10)[0]; w, h = struct.unpack_from('<ii', d, 18); bpp = struct.unpack_from('<H', d, 28)[0]
    row = ((w * bpp // 8) + 3) & ~3
    return w, abs(h), bpp, row, off, d, h < 0
wa, ha, ba, ra, oa, da, ta = load(sys.argv[1]); wb, hb, bb, rb, ob, db, tb = load(sys.argv[2])
assert (wa, ha, ba) == (wb, hb, bb), ((wa, ha, ba), (wb, hb, bb))
rows = []
for y in range(ha):
    yy = y if ta else ha - 1 - y
    a = da[oa + yy * ra: oa + yy * ra + wa * ba // 8]; b = db[ob + yy * rb: ob + yy * rb + wb * bb // 8]
    if a != b:
        px = ba // 8
        xs = [x for x in range(wa) if a[x*px:(x+1)*px] != b[x*px:(x+1)*px]]
        rows.append((y, xs[0], xs[-1], len(xs)))
if not rows: print("identical"); sys.exit()
# group consecutive rows
bands = []; cur = None
for y, x0, x1, n in rows:
    if cur and y == cur[1] + 1:
        cur[1] = y; cur[2] = min(cur[2], x0); cur[3] = max(cur[3], x1); cur[4] += n
    else:
        cur = [y, y, x0, x1, n]; bands.append(cur)
for b in bands: print(f"rows {b[0]}-{b[1]} x {b[2]}-{b[3]} ({b[4]} px)")
