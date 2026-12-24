#!/usr/bin/env python3
"""Play the editor against the real extension host, with real extensions.

Usage:
  hostdrive.py --ext DIR [--ext DIR…] --root PROJECT --open FILE
               [--wait S] [--ask METHOD:LINE:COL …] [--format] [--log OUT]

Starts `target/debug/ide2-exthost` (IDE2_EXTHOST overrides), initializes it
with the given extension folders, opens FILE, waits, then sends the asked
requests (`completion:3:10`, `hover:1:4`, `codeAction:2:0`, `formatting`)
and prints one line per thing that matters:

  EXT <id> <state> <ms> error=…        (ide2/extensions)
  DIAG <file> <n> <first message>      (textDocument/publishDiagnostics)
  ANSWER <method> <summary>
  MEM host=<MB> children=<pid:MB,…>    (footprint, at the end)

Used by qa/exthost/run_host.sh; nothing here touches the user's config.
"""
import argparse
import json
import os
import subprocess
import sys
import threading
import time
import queue

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.abspath(os.path.join(HERE, '..', '..'))


def uri(p):
    return 'file://' + os.path.abspath(p)


def footprint(pid):
    try:
        out = subprocess.run(['footprint', '-p', str(pid)], capture_output=True, text=True, timeout=20).stdout
    except Exception:
        return None
    for line in out.splitlines():
        line = line.strip()
        # "ide2-exthost [123]: 64-bit    Footprint: 12 MB (16384 bytes per page)"
        if 'Footprint:' in line:
            v = line.split('Footprint:')[1].split('(')[0].strip()
            num, unit = v.split()[0], v.split()[1]
            f = float(num)
            return f / 1024 if unit.startswith('KB') else f * 1024 if unit.startswith('GB') else f
    return None


def descendants(pid):
    out = subprocess.run(['ps', '-Ao', 'pid=,ppid=,comm='], capture_output=True, text=True).stdout
    kids = {}
    names = {}
    for line in out.splitlines():
        parts = line.split(None, 2)
        if len(parts) < 2:
            continue
        p, pp = int(parts[0]), int(parts[1])
        kids.setdefault(pp, []).append(p)
        names[p] = parts[2] if len(parts) > 2 else ''
    res = []
    stack = [pid]
    while stack:
        p = stack.pop()
        for k in kids.get(p, []):
            res.append((k, names.get(k, '')))
            stack.append(k)
    return res


class Host:
    def __init__(self, exts, root, storage, settings, log):
        exe = os.environ.get('IDE2_EXTHOST') or os.path.join(ROOT, 'target', 'debug', 'ide2-exthost')
        env = dict(os.environ)
        env.setdefault('IDE2_EXTHOST_TRACE', '1')
        self.p = subprocess.Popen([exe, '--memory-limit-mb', '1024'], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, env=env, cwd=root)
        self.q = queue.Queue()
        self.log = open(log, 'w') if log else None
        self.next = 1
        self.waiting = {}
        self.diags = {}
        self.exts = {}
        self.registered = []
        self.applied = []
        threading.Thread(target=self._read, daemon=True).start()
        threading.Thread(target=self._err, daemon=True).start()
        self.root = root
        r = self.request('initialize', {
            'processId': os.getpid(),
            'rootUri': uri(root),
            'workspaceFolders': [{'uri': uri(root), 'name': os.path.basename(root)}],
            'capabilities': {},
            'initializationOptions': {
                'extensions': [{'dir': d} for d in exts],
                'globalStorage': os.path.join(storage, 'global'),
                'workspaceStorage': os.path.join(storage, 'ws'),
                'settingsFile': os.path.join(storage, 'settings.json'),
                'settings': settings,
                'allowEval': True,
                # As the editor sends it by default (lsp_node_compact).
                'nodeCompact': os.environ.get('NODE_COMPACT', '1') == '1',
            },
        }, timeout=30)
        assert r is not None, 'initialize failed'
        self.notify('initialized', {})

    def _err(self):
        for line in self.p.stderr:
            line = line.decode('utf8', 'replace').rstrip()
            if self.log:
                self.log.write('[stderr] ' + line + '\n')
                self.log.flush()

    def _read(self):
        f = self.p.stdout
        while True:
            n = None
            while True:
                line = f.readline()
                if not line:
                    self.q.put(None)
                    return
                line = line.decode().strip()
                if not line:
                    break
                if line.lower().startswith('content-length:'):
                    n = int(line.split(':')[1])
            body = f.read(n)
            self.q.put(json.loads(body))

    def send(self, msg):
        t = json.dumps(msg).encode()
        self.p.stdin.write(b'Content-Length: %d\r\n\r\n' % len(t) + t)
        self.p.stdin.flush()

    def notify(self, method, params):
        self.send({'jsonrpc': '2.0', 'method': method, 'params': params})

    def request(self, method, params, timeout=20):
        i = self.next
        self.next += 1
        self.send({'jsonrpc': '2.0', 'id': i, 'method': method, 'params': params})
        end = time.time() + timeout
        while time.time() < end:
            if i in self.waiting:
                return self.waiting.pop(i)
            self.pump(min(0.2, max(0.0, end - time.time())))
        return None

    def pump(self, secs):
        end = time.time() + secs
        while True:
            left = end - time.time()
            if left <= 0:
                return
            try:
                m = self.q.get(timeout=left)
            except queue.Empty:
                return
            if m is None:
                print('HOST EXITED', self.p.poll())
                return
            self.handle(m)

    def handle(self, m):
        if self.log:
            s = json.dumps(m)
            self.log.write(s[:2000] + '\n')
            self.log.flush()
        if 'method' in m and 'id' in m:
            meth = m['method']
            result = None
            if meth == 'client/registerCapability':
                self.registered += [r['method'] for r in m['params'].get('registrations', [])]
            elif meth == 'workspace/applyEdit':
                result = {'applied': True}
                self.applied.append(json.dumps(m['params'].get('edit'))[:300])
            elif meth == 'workspace/configuration':
                result = [None for _ in m['params'].get('items', [])]
            elif meth == 'ide2/executeCommand':
                result = {'ok': False}
            self.send({'jsonrpc': '2.0', 'id': m['id'], 'result': result})
            return
        if 'method' in m:
            meth, p = m['method'], m.get('params') or {}
            if meth == 'textDocument/publishDiagnostics':
                self.diags[p['uri']] = p['diagnostics']
                d = p['diagnostics']
                print('DIAG', os.path.basename(p['uri']), len(d), (d[0].get('source', ''), d[0]['message'][:80]) if d else '', flush=True)
            elif meth == 'ide2/extensions':
                for e in p.get('extensions', []):
                    key = (e.get('state'), e.get('error'))
                    if self.exts.get(e['id']) != key:
                        self.exts[e['id']] = key
                        print('EXT', e['id'], e.get('state'), e.get('activationMs'), 'missing=%s' % e.get('missing'), 'error=%r' % (e.get('error') or '')[:300], flush=True)
            elif meth == 'ide2/output' and p.get('op') == 'append':
                if os.environ.get('SHOW_OUTPUT'):
                    for line in p.get('text', '').splitlines():
                        print('OUT[%s] %s' % (p.get('channel'), line[:200]), flush=True)
            elif meth == 'ide2/message':
                print('MSG', p.get('type'), p.get('message', '')[:200], flush=True)
            elif meth == 'ide2/statusBar':
                if p.get('visible'):
                    print('STATUS', repr(p.get('text')), flush=True)
            return
        if 'id' in m:
            self.waiting[m['id']] = m.get('result') if 'error' not in m else {'error': m['error']}


def summarize(method, r):
    if r is None:
        return 'null'
    if isinstance(r, dict) and 'error' in r:
        return 'error ' + json.dumps(r['error'])[:200]
    if method == 'textDocument/completion':
        items = r.get('items', r) if isinstance(r, dict) else r
        return '%d items: %s' % (len(items), ', '.join(i.get('label', '') if isinstance(i.get('label'), str) else str(i.get('label')) for i in items[:8]))
    if method == 'textDocument/hover':
        c = r.get('contents')
        return json.dumps(c)[:200]
    if method == 'textDocument/codeAction':
        return '%d actions: %s' % (len(r), ' | '.join(a.get('title', '') for a in r[:6]))
    if method in ('textDocument/formatting', 'textDocument/rangeFormatting'):
        return '%d edits: %s' % (len(r), json.dumps(r)[:300])
    return json.dumps(r)[:300]


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('--ext', action='append', default=[])
    ap.add_argument('--root', required=True)
    ap.add_argument('--open', action='append', default=[])
    ap.add_argument('--lang', default=None)
    ap.add_argument('--wait', type=float, default=8)
    ap.add_argument('--ask', action='append', default=[])
    ap.add_argument('--settings', default='{}')
    ap.add_argument('--storage', default=None)
    ap.add_argument('--log', default=None)
    ap.add_argument('--eval', action='append', default=[], help='JavaScript run in the host after the wait (gets host, state; `api` = the first extension\'s vscode API)')
    ap.add_argument('--change', action='append', default=[], help='LINE:COL:TEXT inserted into the first open file (didChange) after the wait')
    ap.add_argument('--delay-open', type=float, default=0, help='seconds to wait before opening the files (extensions start first)')
    ap.add_argument('--idle', type=float, default=0, help='seconds to watch CPU time of host + children while idle')
    a = ap.parse_args()
    storage = a.storage or os.path.join(a.root, '..', 'storage')
    os.makedirs(storage, exist_ok=True)
    t0 = time.time()
    h = Host(a.ext, os.path.abspath(a.root), storage, json.loads(a.settings), a.log)
    langs = {'.js': 'javascript', '.ts': 'typescript', '.vue': 'vue', '.html': 'html', '.css': 'css', '.tsx': 'typescriptreact', '.jsx': 'javascriptreact', '.md': 'markdown', '.json': 'json', '.txt': 'plaintext'}
    docs = []
    if a.delay_open:
        h.pump(a.delay_open)
    for f in a.open:
        p = os.path.join(a.root, f)
        text = open(p).read()
        lang = a.lang or langs.get(os.path.splitext(f)[1], 'plaintext')
        h.notify('textDocument/didOpen', {'textDocument': {'uri': uri(p), 'languageId': lang, 'version': 1, 'text': text}})
        h.notify('ide2/editors', {'active': '0', 'editors': [{'id': '0', 'uri': uri(p), 'viewColumn': 1, 'selections': [{'anchor': {'line': 0, 'character': 0}, 'active': {'line': 0, 'character': 0}}], 'visibleRanges': [{'start': {'line': 0, 'character': 0}, 'end': {'line': 40, 'character': 0}}], 'options': {'tabSize': 2, 'insertSpaces': True}}]})
        docs.append((p, text))
    h.pump(a.wait)
    print('REGISTERED', sorted(set(h.registered)), flush=True)
    target = docs[0][0] if docs else None
    for ask in a.ask:
        parts = ask.split(':')
        meth = parts[0]
        full = 'textDocument/' + meth
        params = {'textDocument': {'uri': uri(target)}}
        if meth in ('completion', 'hover', 'signatureHelp', 'definition'):
            params['position'] = {'line': int(parts[1]), 'character': int(parts[2])}
        elif meth == 'codeAction':
            line = int(parts[1])
            diags = [d for d in h.diags.get(uri(target), []) if d['range']['start']['line'] == line]
            params['range'] = {'start': {'line': line, 'character': 0}, 'end': {'line': line, 'character': 200}}
            params['context'] = {'diagnostics': diags, 'triggerKind': 1}
        elif meth in ('formatting',):
            params['options'] = {'tabSize': 2, 'insertSpaces': True}
        t = time.time()
        r = h.request(full, params, timeout=30)
        print('ANSWER %s %.0fms %s' % (meth, (time.time() - t) * 1000, summarize(full, r)), flush=True)
    version = 1
    for ch in a.change:
        line, col, text = ch.split(':', 2)
        version += 1
        pos = {'line': int(line), 'character': int(col)}
        h.notify('textDocument/didChange', {'textDocument': {'uri': uri(target), 'version': version}, 'contentChanges': [{'range': {'start': pos, 'end': pos}, 'text': text}]})
        h.pump(2)
        print('CHANGED', ch, 'applyEdit requests so far:', h.applied, flush=True)
    for code in a.eval:
        wrapped = 'const ext = Array.from(state.extensions.values())[0]; const api = ext && ext.api; return (async () => { ' + code + ' })();'
        r = h.request('ide2/eval', {'code': wrapped}, timeout=30)
        print('EVAL', json.dumps(r)[:1500], flush=True)
    if a.idle:
        def cpu(pids):
            out = subprocess.run(['ps', '-o', 'time=', '-p', ','.join(str(p) for p in pids)], capture_output=True, text=True).stdout
            tot = 0.0
            for l in out.split():
                m, s = l.split(':')
                tot += int(m) * 60 + float(s)
            return tot
        pids = [h.p.pid] + [p for p, _ in descendants(h.p.pid)]
        c0 = cpu(pids)
        h.pump(a.idle)
        c1 = cpu(pids)
        print('IDLE %.1fs cpu=%.2fs (%.1f%%)' % (a.idle, c1 - c0, 100 * (c1 - c0) / a.idle), flush=True)
    mem = footprint(h.p.pid)
    kids = descendants(h.p.pid)
    print('MEM host=%.1fMB children=%s total=%.1fs' % (mem or -1, ','.join('%s:%s:%.1fMB' % (pid, os.path.basename(n), footprint(pid) or -1) for pid, n in kids), time.time() - t0), flush=True)
    try:
        h.request('shutdown', None, timeout=5)
        h.notify('exit', None)
    except Exception:
        pass
    time.sleep(0.5)
    if h.p.poll() is None:
        h.p.kill()
    for pid, _ in kids:
        try:
            os.kill(pid, 0)
            print('LEFTOVER child', pid, flush=True)
            os.kill(pid, 9)
        except OSError:
            pass


if __name__ == '__main__':
    main()
