#!/usr/bin/env python3
"""pngdiff.py A.png B.png [SKIP_BOTTOM] — exit 0 when the two screenshots
have the same pixels (the bottom SKIP_BOTTOM rows left out: the status bar's
memory figure differs from run to run), else print how many differ and
their bounding box. Plain zlib PNG
decoding (8-bit RGB / RGBA, not interlaced): no PIL needed."""
import struct, sys, zlib


def pixels(path):
    data = open(path, "rb").read()
    assert data[:8] == b"\x89PNG\r\n\x1a\n", path
    pos, idat, w = 8, b"", 0
    while pos < len(data):
        n, kind = struct.unpack(">I4s", data[pos:pos + 8])
        body = data[pos + 8:pos + 8 + n]
        if kind == b"IHDR":
            w, h, depth, ctype = struct.unpack(">IIBB", body[:10])
            assert depth == 8 and ctype in (2, 6), (depth, ctype)
            bpp = 3 if ctype == 2 else 4
        elif kind == b"IDAT":
            idat += body
        pos += 12 + n
    raw = zlib.decompress(idat)
    stride = w * bpp
    rows, prev = [], bytearray(stride)
    for y in range(h):
        f = raw[y * (stride + 1)]
        line = bytearray(raw[y * (stride + 1) + 1:(y + 1) * (stride + 1)])
        for i in range(stride):
            a = line[i - bpp] if i >= bpp else 0
            b = prev[i]
            c = prev[i - bpp] if i >= bpp else 0
            if f == 1:
                line[i] = (line[i] + a) & 255
            elif f == 2:
                line[i] = (line[i] + b) & 255
            elif f == 3:
                line[i] = (line[i] + (a + b) // 2) & 255
            elif f == 4:
                p = a + b - c
                pa, pb, pc = abs(p - a), abs(p - b), abs(p - c)
                line[i] = (line[i] + (a if pa <= pb and pa <= pc else b if pb <= pc else c)) & 255
        rows.append(bytes(line))
        prev = line
    return w, h, bpp, rows


def main():
    a, b = sys.argv[1], sys.argv[2]
    skip = int(sys.argv[3]) if len(sys.argv) > 3 else 0
    if open(a, "rb").read() == open(b, "rb").read():
        return 0
    wa, ha, pa, ra = pixels(a)
    wb, hb, pb, rb = pixels(b)
    if (wa, ha, pa) != (wb, hb, pb):
        print(f"  {a}: size {wa}x{ha} vs {wb}x{hb}")
        return 1
    n, box = 0, [wa, ha, -1, -1]
    for y in range(ha - skip):
        if ra[y] == rb[y]:
            continue
        for x in range(wa):
            if ra[y][x * pa:(x + 1) * pa] != rb[y][x * pa:(x + 1) * pa]:
                n += 1
                box = [min(box[0], x), min(box[1], y), max(box[2], x), max(box[3], y)]
    if n == 0:
        return 0
    print(f"  {a}: {n} pixels differ in x {box[0]}..{box[2]}, y {box[1]}..{box[3]}")
    return 1


if __name__ == "__main__":
    sys.exit(main())
