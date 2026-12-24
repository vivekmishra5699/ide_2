#!/usr/bin/env python3
"""an.py LOG [-v]: frames per script window; events that asked for no frame;
events after which no frame was drawn before the next script step."""
import re, sys, collections
log = sys.argv[1]; verbose = '-v' in sys.argv
ansi = re.compile(r'\x1b\[[0-9;]*m')
items = []  # (kind, t, text)
pending_step = None
for line in open(log, errors='replace'):
    line = ansi.sub('', line.rstrip('\n'))
    if line.startswith('SCRIPT '):
        pending_step = line[7:]
        continue
    m = re.match(r'AT (\d+) ms', line)
    if m and pending_step is not None:
        items.append(('step', int(m.group(1)), pending_step)); pending_step = None; continue
    m = re.match(r'GPU frame (\d+) at (\d+) ms', line)
    if m:
        items.append(('frame', int(m.group(2)), m.group(1))); continue
    m = re.match(r'INPUT (\w+) at (\d+) ms', line)
    if m:
        items.append(('input', int(m.group(2)), m.group(1))); continue
    m = re.match(r'EVT (.*) redraw=(\d+) at (\d+) ms', line)
    if m:
        items.append(('evt', int(m.group(3)), (m.group(1), int(m.group(2))))); continue
# windows: from each wait step to the next step
print("== frames during waits (window start, length, frames, events)")
steps = [i for i, it in enumerate(items) if it[0] == 'step']
for k, si in enumerate(steps):
    st = items[si]
    if not st[2].startswith('wait'):
        continue
    end = steps[k+1] if k+1 < len(steps) else len(items)
    t_end = items[end][1] if end < len(items) else (items[-1][1] if items else st[1])
    fr = [it for it in items[si+1:end] if it[0] == 'frame']
    ev = [it for it in items[si+1:end] if it[0] == 'evt']
    inp = [it for it in items[si+1:end] if it[0] == 'input']
    if verbose or len(fr) or int(st[2].split()[1]) >= 3000:
        print(f"  t={st[1]:>7} {st[2]:<14} span={t_end-st[1]:>6}ms frames={len(fr):>4} events={len(ev)}" + (f"  REAL INPUT x{len(inp)} ({','.join(sorted(set(i[2] for i in inp)))})" if inp else ""))
        if '-t' in sys.argv and fr:
            print("      frame offsets:", ' '.join(str(f[1]-st[1]) for f in fr))
print("== events with redraw=0 (name: count)")
c = collections.Counter()
for it in items:
    if it[0] == 'evt' and it[2][1] == 0:
        name = re.split(r"[ ({]", it[2][0], maxsplit=1)[0]
        sub = it[2][0][:70]
        c[name] += 1
for n, k in c.most_common():
    print(f"  {n}: {k}")
print("== events not followed by any frame before the next step")
c2 = collections.Counter(); ex = {}
for i, it in enumerate(items):
    if it[0] != 'evt':
        continue
    j = i + 1; framed = False
    while j < len(items) and items[j][0] != 'step':
        if items[j][0] == 'frame':
            framed = True; break
        j += 1
    if not framed:
        name = re.split(r"[ ({]", it[2][0], maxsplit=1)[0]
        c2[name] += 1; ex.setdefault(name, (it[1], it[2][0][:110]))
for n, k in c2.most_common():
    print(f"  {n}: {k}   e.g. t={ex[n][0]} {ex[n][1]}")
