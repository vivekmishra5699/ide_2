#!/usr/bin/env python3
"""synccheck.py LOG [server-substring]: for every dump that follows a `buf` listing
(or the last buf before it), compare `STATE diag` lines with where each `nopeN`
identifier is in the buffer. Prints OK/BAD per checkpoint.
Expected: one diagnostic mentioning 'nopeN' at line:col-line:col+len (char columns);
any diagnostic not about a nope name is listed as UNEXPECTED."""
import re, sys
log = sys.argv[1]; srv = sys.argv[2] if len(sys.argv) > 2 else ''
ansi = re.compile(r'\x1b\[[0-9;]*m')
lines = [ansi.sub('', l.rstrip('\n')) for l in open(log, errors='replace')]
# group: a checkpoint = consecutive STATE diag lines (from a dump) + the next BUF block
chk = []; cur = None
for l in lines:
    if l.startswith('SCRIPT dump'):
        cur = {'diags': [], 'buf': {}}; chk.append(cur); continue
    if cur is None: continue
    m = re.match(r'STATE diag: \[([^\]]+)\] (\d+):(\d+)-(\d+):(\d+) sev=(\d) (.*)', l)
    if m:
        cur['diags'].append((m.group(1), int(m.group(2)), int(m.group(3)), int(m.group(4)), int(m.group(5)), int(m.group(6)), m.group(7))); continue
    m = re.match(r'BUF +(\d+) \| ?(.*)', l)
    if m:
        cur['buf'][int(m.group(1))] = m.group(2)
    m2 = re.match(r'STATE editor: .* diagnostics=(\d+)', l)
    if m2: cur['ndiag'] = int(m2.group(1))
ok_all = True
for k, c in enumerate(chk):
    if not c['buf']:
        continue
    want = {}
    for ln, text in c['buf'].items():
        for m in re.finditer(r'nope\d+', text):
            want[(m.group(0), ln, m.start())] = m.end()
    got = {}; unexpected = []
    for d in c['diags']:
        if srv and srv not in d[0]: continue
        m = re.search(r"nope\d+", d[6])
        if m and d[5] in (1,):
            got.setdefault((m.group(0), d[1], d[2]), []).append(d[4])
        elif d[5] == 1:
            unexpected.append(d)
    missing = [w for w in want if w not in got]
    extra = [g for g in got if g not in want]
    ok = not missing and not extra and not unexpected
    ok_all &= ok
    print(f"checkpoint {k}: {'OK' if ok else 'BAD'} want={len(want)} got={len(got)} diags={len(c['diags'])} ndiag={c.get('ndiag')}")
    for w in missing: print("   MISSING", w)
    for g in extra: print("   EXTRA (wrong place)", g)
    for u in unexpected: print("   UNEXPECTED", u)
print("ALL OK" if ok_all else "SOME BAD")
