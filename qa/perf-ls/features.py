#!/usr/bin/env python3
"""Exercise the TypeScript features the editor uses against one server,
with the capabilities and settings the editor sends.

Usage: features.py tsserver|native PROJECT_WITH_TS7 [pullcaps]
PROJECT_WITH_TS7: a project whose node_modules holds TypeScript 7 (for the
native binary); a fixture (src/Feat.tsx, src/util.ts) is written next to it.
tsserver comes from the IDE's own install (~/Library/Application Support/ide2)."""
import json, os, re, subprocess, sys, threading, time

A = os.path.dirname(os.path.abspath(__file__))
NPM = os.path.expanduser("~/Library/Application Support/ide2/lsp-servers/npm/node_modules")


class bench:  # the editor's TypeScript settings (webdev.rs server_setup)
    TS_INIT = {
        "hostInfo": "ide2",
        "preferences": {
            "includeCompletionsForModuleExports": True, "includeCompletionsForImportStatements": True,
            "includeCompletionsWithSnippetText": True, "includeCompletionsWithInsertText": True,
            "includeAutomaticOptionalChainCompletions": True, "includeCompletionsWithClassMemberSnippets": True,
            "includeCompletionsWithObjectLiteralMethodSnippets": True, "useLabelDetailsInCompletionEntries": True,
            "allowIncompleteCompletions": True, "importModuleSpecifierPreference": "shortest",
            "jsxAttributeCompletionStyle": "auto", "providePrefixAndSuffixTextForRename": True,
            "allowRenameOfImportPath": True, "organizeImportsIgnoreCase": "auto",
        },
    }
    INLAY = {"includeInlayParameterNameHints": "literals", "includeInlayVariableTypeHints": True,
             "includeInlayPropertyDeclarationTypeHints": True, "includeInlayFunctionLikeReturnTypeHints": True, "includeInlayEnumMemberValueHints": True}
    TS_SETTINGS = {"typescript": {"inlayHints": INLAY, "suggest": {"completeFunctionCalls": False}},
                   "javascript": {"inlayHints": INLAY, "suggest": {"completeFunctionCalls": False}},
                   "completions": {"completeFunctionCalls": False}}


    NATIVE_INLAY = {"parameterNames": {"enabled": "literals", "suppressWhenArgumentMatchesName": True}, "parameterTypes": {"enabled": False},
                    "variableTypes": {"enabled": True, "suppressWhenTypeMatchesName": True}, "propertyDeclarationTypes": {"enabled": True},
                    "functionLikeReturnTypes": {"enabled": True}, "enumMemberValues": {"enabled": True}}
    NATIVE_LANG = {"inlayHints": NATIVE_INLAY, "suggest": {"completeFunctionCalls": False}}
    NATIVE_SETTINGS = {"js/ts": NATIVE_LANG, "typescript": NATIVE_LANG, "javascript": NATIVE_LANG}

    NODE = "/opt/homebrew/bin/node"
    TSLS = NPM + "/typescript-language-server/lib/cli.mjs"


WEB = os.path.abspath(sys.argv[2])
ROOT = WEB + "-feat"
if not os.path.isdir(ROOT):
    os.makedirs(ROOT + "/src")
    for f in ("package.json", "tsconfig.json", "tsconfig.app.json", "tsconfig.node.json"):
        if os.path.exists(WEB + "/" + f):
            open(ROOT + "/" + f, "w").write(open(WEB + "/" + f).read())
    os.symlink(WEB + "/node_modules", ROOT + "/node_modules")
open(ROOT + "/src/util.ts", "w").write("export function formatTitle(s: string): string {\n  return s.trim().toUpperCase()\n}\n\nexport const LIMIT = 10\n")
open(ROOT + "/src/Feat.tsx", "w").write(open(A + "/feat_fixture.tsx").read())
FILE = ROOT + "/src/Feat.tsx"
URI = "file://" + FILE
TEXT = open(FILE).read()
kind = sys.argv[1]
if kind == "native":
    cmd = [WEB + "/node_modules/@typescript/typescript-darwin-arm64/lib/tsc", "--lsp", "--stdio"]
else:
    cmd = [bench.NODE, bench.TSLS, "--stdio"]
caps = json.load(open(A + "/caps.json"))
if len(sys.argv) > 3 and sys.argv[3] == "pullcaps":
    caps["textDocument"]["diagnostic"] = {"dynamicRegistration": False, "relatedDocumentSupport": False}
    caps["workspace"]["diagnostics"] = {"refreshSupport": True}
p = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, cwd=ROOT)
lock = threading.Lock()
pending, pushed, notes, server_reqs = {}, [], [], []
nid = [0]


def send(o):
    b = json.dumps(o).encode()
    with lock:
        p.stdin.write(b"Content-Length: %d\r\n\r\n" % len(b) + b)
        p.stdin.flush()


def req(method, params, timeout=30):
    nid[0] += 1
    i = nid[0]
    ev = threading.Event()
    pending[i] = [ev, None]
    t = time.time()
    send({"jsonrpc": "2.0", "id": i, "method": method, "params": params})
    ev.wait(timeout)
    r = pending[i][1] or {"error": "timeout"}
    return r.get("result"), r.get("error"), round((time.time() - t) * 1000)


def reader():
    f = p.stdout
    while True:
        line = f.readline()
        if not line:
            return
        n = None
        while line.strip():
            m = re.match(rb"Content-Length: (\d+)", line)
            if m:
                n = int(m.group(1))
            line = f.readline()
        msg = json.loads(f.read(n))
        if "id" in msg and "method" in msg:
            server_reqs.append(msg["method"])
            res = None
            if msg["method"] == "workspace/configuration":
                print("  [config asked]", json.dumps(msg["params"])[:300])
                S = bench.NATIVE_SETTINGS if kind == "native" else bench.TS_SETTINGS
                res = [S.get(it.get("section", ""), None) if it.get("section") else S for it in msg["params"]["items"]]
            send({"jsonrpc": "2.0", "id": msg["id"], "result": res})
        elif "id" in msg:
            if msg["id"] in pending:
                pending[msg["id"]][1] = msg
                pending[msg["id"]][0].set()
        else:
            if msg.get("method") == "textDocument/publishDiagnostics" and msg["params"]["uri"] == URI:
                pushed.append(msg["params"]["diagnostics"])
            else:
                notes.append(msg.get("method"))


threading.Thread(target=reader, daemon=True).start()
init, err, ms = req("initialize", {"processId": os.getpid(), "rootUri": "file://" + ROOT, "rootPath": ROOT, "workspaceFolders": [{"uri": "file://" + ROOT, "name": "proj-feat"}],
                                   "initializationOptions": bench.TS_INIT, "capabilities": caps})
sc = init["capabilities"]
print("server:", (init.get("serverInfo") or {}), "init", ms, "ms")
print("capabilities:", sorted(k for k, v in sc.items() if v))
print("diagnosticProvider:", sc.get("diagnosticProvider"), "| completion triggers:", (sc.get("completionProvider") or {}).get("triggerCharacters"), "resolve:", (sc.get("completionProvider") or {}).get("resolveProvider"))
print("codeActionKinds:", (sc.get("codeActionProvider") or {}) if isinstance(sc.get("codeActionProvider"), dict) else sc.get("codeActionProvider"))
print("executeCommand:", (sc.get("executeCommandProvider") or {}).get("commands"))
print("textDocumentSync:", sc.get("textDocumentSync"))
send({"jsonrpc": "2.0", "method": "initialized", "params": {}})
send({"jsonrpc": "2.0", "method": "workspace/didChangeConfiguration", "params": {"settings": bench.NATIVE_SETTINGS if kind == "native" else bench.TS_SETTINGS}})
send({"jsonrpc": "2.0", "method": "textDocument/didOpen", "params": {"textDocument": {"uri": URI, "languageId": "typescriptreact", "version": 0, "text": TEXT}}})
td = {"uri": URI}
P = lambda l, c: {"textDocument": td, "position": {"line": l, "character": c}}


def show(name, res, err, ms, summary):
    print(f"  {name:22} {ms:5} ms  {'ERR ' + str(err)[:120] if err else summary}")


time.sleep(1.5)
r, e, ms = req("textDocument/diagnostic", {"textDocument": td}) if sc.get("diagnosticProvider") else (None, "no pull", 0)
show("pull diagnostics", r, e, ms, r and [(d["range"]["start"]["line"], d.get("code"), d["message"][:50]) for d in r.get("items", [])])
time.sleep(1.0)
show("pushed diagnostics", None, None, 0, [[(d["range"]["start"]["line"], d.get("code"), d["message"][:40]) for d in ds] for ds in pushed[-1:]])
r, e, ms = req("textDocument/completion", P(13, 24))
items = (r.get("items") if isinstance(r, dict) else r) or []
ft = [i for i in items if i.get("label") == "formatTitle"]
show("completion formatTi|", r, e, ms, f"{len(items)} items, formatTitle: {bool(ft)} edits={bool(ft and ft[0].get('additionalTextEdits'))} data={bool(ft and ft[0].get('data'))}")
if ft:
    r, e, ms = req("completionItem/resolve", ft[0])
    show("  resolve", r, e, ms, r and {"detail": (r.get("detail") or "")[:40], "additionalTextEdits": [x["newText"].strip() for x in r.get("additionalTextEdits") or []], "command": (r.get("command") or {}).get("command")})
r, e, ms = req("textDocument/completion", {**P(11, 22), "context": {"triggerKind": 2, "triggerCharacter": "."}}) if False else (None, None, 0)
r, e, ms = req("textDocument/hover", P(9, 20))
show("hover useState", r, e, ms, r and json.dumps(r.get("contents"))[:90])
r, e, ms = req("textDocument/definition", P(12, 3))
show("definition show()", r, e, ms, r and json.dumps(r)[:110])
r, e, ms = req("textDocument/definition", P(9, 20))
show("definition useState", r, e, ms, r and json.dumps(r)[:110])
r, e, ms = req("textDocument/references", {**P(2, 6), "context": {"includeDeclaration": True}})
show("references Todo", r, e, ms, r and [(x["range"]["start"]["line"]) for x in r])
r, e, ms = req("textDocument/prepareRename", P(2, 6))
show("prepareRename Todo", r, e, ms, json.dumps(r)[:90])
r, e, ms = req("textDocument/rename", {**P(2, 6), "newName": "Task"})
ch = (r or {}).get("changes") or {}
dc = (r or {}).get("documentChanges") or []
show("rename Todo→Task", r, e, ms, f"changes={ {k[-12:]: len(v) for k, v in ch.items()} } documentChanges={[ (d['textDocument']['uri'][-12:], len(d['edits'])) for d in dc]}")
r, e, ms = req("textDocument/formatting", {"textDocument": td, "options": {"tabSize": 2, "insertSpaces": True}})
show("formatting", r, e, ms, r and [x["newText"] for x in r][:6])
diag_items = []
r, e, ms = req("textDocument/codeAction", {"textDocument": td, "range": {"start": {"line": 14, "character": 13}, "end": {"line": 14, "character": 24}},
                                           "context": {"diagnostics": [{"range": {"start": {"line": 14, "character": 13}, "end": {"line": 14, "character": 24}}, "severity": 1, "code": 2304, "source": "ts", "message": "Cannot find name 'formatTitle'."}], "triggerKind": 1}})
show("codeAction at formatTi", r, e, ms, r and [(a.get("title"), a.get("kind"), bool(a.get("edit")), bool(a.get("data"))) for a in r][:6])
r, e, ms = req("textDocument/codeAction", {"textDocument": td, "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 0}},
                                           "context": {"diagnostics": [], "only": ["source.organizeImports"]}})
show("organizeImports", r, e, ms, r and [(a.get("title"), a.get("kind"), bool(a.get("edit")), (a.get("command") or {}).get("command") if isinstance(a.get("command"), dict) else a.get("command")) for a in r])
r, e, ms = req("textDocument/inlayHint", {"textDocument": td, "range": {"start": {"line": 0, "character": 0}, "end": {"line": 19, "character": 0}}})
show("inlay hints", r, e, ms, r and [(h["position"]["line"], h["label"] if isinstance(h["label"], str) else "".join(x["value"] for x in h["label"])) for h in r][:8])
r, e, ms = req("textDocument/signatureHelp", P(12, 7))
show("signatureHelp show(", r, e, ms, r and [s["label"] for s in r.get("signatures", [])])
r, e, ms = req("textDocument/documentSymbol", {"textDocument": td})
show("documentSymbol", r, e, ms, r and [s["name"] for s in r][:10])
r, e, ms = req("textDocument/documentHighlight", P(9, 10))
show("documentHighlight", r, e, ms, r and len(r))
# an edit: fix the error and see diagnostics update
send({"jsonrpc": "2.0", "method": "textDocument/didChange", "params": {"textDocument": {"uri": URI, "version": 1}, "contentChanges": [{"range": {"start": {"line": 10, "character": 22}, "end": {"line": 10, "character": 28}}, "text": "42"}]}})
time.sleep(1.0)
r, e, ms = req("textDocument/diagnostic", {"textDocument": td}) if sc.get("diagnosticProvider") else (None, "no pull", 0)
show("pull after fix", r, e, ms, r and [(d["range"]["start"]["line"], d.get("code")) for d in r.get("items", [])])
show("pushed after fix", None, None, 0, [[(d["range"]["start"]["line"], d.get("code")) for d in ds] for ds in pushed[-1:]])
print("server requests:", sorted(set(server_reqs)), "notifications:", sorted(set(n for n in notes if n)))
req("shutdown", None, 5)
send({"jsonrpc": "2.0", "method": "exit"})
p.kill()
