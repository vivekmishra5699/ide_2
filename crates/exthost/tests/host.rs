//! Drives the real extension-host binary over stdio, playing the editor's
//! side of the protocol against the fixture extensions in `tests/fixtures`.

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{channel, Receiver};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

struct Host {
    child: Child,
    stdin: ChildStdin,
    rx: Receiver<Value>,
    next_id: i64,
    /// Notifications from the host, oldest first.
    notes: VecDeque<Value>,
    /// Requests the host made (`workspace/applyEdit`, `ide2/quickPick`…).
    asked: Vec<Value>,
    /// What the "user" types into the next input boxes.
    inputs: VecDeque<&'static str>,
    pub root: PathBuf,
    pub storage: PathBuf,
}

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

fn uri_of(path: &Path) -> String {
    format!("file://{}", path.display())
}

impl Host {
    /// Start the host with the named fixture extensions and an empty
    /// temporary workspace.
    fn start(extensions: &[&str], name: &str) -> Host {
        let base = std::env::temp_dir().join(format!("ide2-exthost-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let root = base.join("workspace");
        let storage = base.join("storage");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&storage).unwrap();
        // /var → /private/var on macOS: use the real path, as the editor does.
        let root = root.canonicalize().unwrap();
        let storage = storage.canonicalize().unwrap();
        std::fs::write(root.join("notes.txt"), "first\n").unwrap();
        std::fs::write(root.join("other.txt"), "second\n").unwrap();

        let mut child = Command::new(env!("CARGO_BIN_EXE_ide2-exthost"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("start the extension host");
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let mut r = BufReader::new(stdout);
            loop {
                let mut len = None;
                loop {
                    let mut line = String::new();
                    if r.read_line(&mut line).unwrap_or(0) == 0 {
                        return;
                    }
                    let line = line.trim_end();
                    if line.is_empty() {
                        break;
                    }
                    if let Some(v) = line.strip_prefix("Content-Length:") {
                        len = v.trim().parse::<usize>().ok();
                    }
                }
                let Some(len) = len else { continue };
                let mut body = vec![0u8; len];
                if r.read_exact(&mut body).is_err() {
                    return;
                }
                if let Ok(v) = serde_json::from_slice::<Value>(&body) {
                    if tx.send(v).is_err() {
                        return;
                    }
                }
            }
        });
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                eprintln!("[host] {line}");
            }
        });

        let mut host = Host { child, stdin, rx, next_id: 1, notes: VecDeque::new(), asked: Vec::new(), inputs: VecDeque::new(), root: root.clone(), storage: storage.clone() };
        let exts: Vec<Value> = extensions.iter().map(|e| json!({ "dir": fixtures().join(e) })).collect();
        let init = host.request(
            "initialize",
            json!({
                "processId": null,
                "rootUri": uri_of(&root),
                "workspaceFolders": [{ "uri": uri_of(&root), "name": "workspace" }],
                "capabilities": {},
                "initializationOptions": {
                    "extensions": exts,
                    "globalStorage": storage.join("global"),
                    "workspaceStorage": storage.join("ws"),
                    "settingsFile": storage.join("settings.json"),
                    "settings": { "editor.tabSize": 2 },
                    "allowEval": true,
                },
            }),
        );
        assert_eq!(init["capabilities"]["textDocumentSync"]["change"], 2);
        host.notify("initialized", json!({}));
        host
    }

    fn send(&mut self, v: &Value) {
        let text = v.to_string();
        write!(self.stdin, "Content-Length: {}\r\n\r\n{}", text.len(), text).unwrap();
        self.stdin.flush().unwrap();
    }

    fn notify(&mut self, method: &str, params: Value) {
        self.send(&json!({ "jsonrpc": "2.0", "method": method, "params": params }));
    }

    /// Answer a request the host made, the way a user at the editor would.
    fn answer(&mut self, msg: &Value) {
        let method = msg["method"].as_str().unwrap_or("");
        let result = match method {
            "workspace/applyEdit" => json!({ "applied": true }),
            "ide2/showMessage" => json!({ "index": 0 }),
            "ide2/quickPick" => json!({ "picked": [1] }),
            "ide2/inputBox" => match self.inputs.pop_front() {
                Some(text) => json!({ "value": text }),
                None => Value::Null,
            },
            // The editor knows one command of its own; the rest it declines.
            "ide2/executeCommand" if msg["params"]["command"] == "workbench.action.files.save" => json!({ "ok": true, "value": "saved" }),
            "ide2/executeCommand" => json!({ "ok": false }),
            _ => Value::Null,
        };
        self.asked.push(msg.clone());
        self.send(&json!({ "jsonrpc": "2.0", "id": msg["id"], "result": result }));
    }

    /// Read one message from the host, handling its requests and filing its
    /// notifications. Returns a response to one of our requests, if that is
    /// what arrived.
    fn pump(&mut self, wait: Duration) -> Option<Value> {
        let msg = self.rx.recv_timeout(wait).ok()?;
        if msg.get("method").is_some() {
            if msg.get("id").is_some_and(|i| !i.is_null()) {
                self.answer(&msg);
            } else {
                self.notes.push_back(msg);
            }
            return None;
        }
        Some(msg)
    }

    fn request_raw(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        self.send(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
        let deadline = Instant::now() + Duration::from_secs(20);
        while Instant::now() < deadline {
            if let Some(msg) = self.pump(Duration::from_millis(200)) {
                if msg["id"] == json!(id) {
                    return msg;
                }
            }
        }
        panic!("no reply to {method}");
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        let msg = self.request_raw(method, params);
        assert!(msg.get("error").is_none(), "{method} failed: {}", msg["error"]);
        msg["result"].clone()
    }

    /// Wait for a notification matching `pred` (also among those already
    /// received); it is removed from the queue.
    fn wait_note(&mut self, method: &str, pred: impl Fn(&Value) -> bool) -> Value {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            if let Some(i) = self.notes.iter().position(|n| n["method"] == method && pred(&n["params"])) {
                return self.notes.remove(i).unwrap()["params"].clone();
            }
            assert!(
                Instant::now() < deadline,
                "no {method} notification matched; of that kind: {:?}; all: {:?}",
                self.notes.iter().filter(|n| n["method"] == method).map(|n| n["params"].to_string()).collect::<Vec<_>>(),
                self.notes.iter().map(|n| n["method"].as_str().unwrap_or("").to_string()).collect::<Vec<_>>()
            );
            self.pump(Duration::from_millis(100));
        }
    }

    /// Let the host settle (timers of 0–30 ms batch its notifications).
    fn settle(&mut self) {
        let until = Instant::now() + Duration::from_millis(250);
        while Instant::now() < until {
            self.pump(Duration::from_millis(50));
        }
    }

    fn open(&mut self, file: &str, text: &str) -> String {
        let uri = uri_of(&self.root.join(file));
        self.notify("textDocument/didOpen", json!({ "textDocument": { "uri": uri, "languageId": "plaintext", "version": 1, "text": text } }));
        uri
    }

    fn show_editor(&mut self, uri: &str, line: u32, character: u32) {
        self.notify(
            "ide2/editors",
            json!({ "active": "0", "editors": [{ "id": "0", "uri": uri, "viewColumn": 1,
                "selections": [{ "anchor": { "line": line, "character": character }, "active": { "line": line, "character": character } }],
                "visibleRanges": [{ "start": { "line": 0, "character": 0 }, "end": { "line": 40, "character": 0 } }],
                "options": { "tabSize": 2, "insertSpaces": true } }] }),
        );
    }

    fn statuses(&mut self) -> Value {
        self.request("ide2/stats", json!({}))["extensions"].clone()
    }

    fn status_of(&mut self, id: &str) -> Value {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let all = self.statuses();
            let found = all.as_array().unwrap().iter().find(|e| e["id"] == id).cloned().unwrap_or(Value::Null);
            let state = found["state"].as_str().unwrap_or("");
            if state == "active" || state == "failed" || Instant::now() > deadline {
                return found;
            }
            self.settle();
        }
    }

    fn command(&mut self, id: &str, args: Value) -> Value {
        self.request("workspace/executeCommand", json!({ "command": id, "arguments": args }))
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(base) = self.root.parent() {
            let _ = std::fs::remove_dir_all(base);
        }
    }
}

#[test]
fn activates_on_language_and_publishes_what_the_extension_makes() {
    let mut h = Host::start(&["sample"], "activate");
    // Nothing has asked for it yet: the extension is not loaded.
    h.settle();
    assert_eq!(h.statuses()[0]["state"], "idle");

    let uri = h.open("notes.txt", "first TODO line\nsecond line   \nlast TODO\n");
    h.show_editor(&uri, 0, 3);
    let st = h.status_of("ide2test.sample");
    assert_eq!(st["state"], "active", "{st}");
    assert_eq!(st["activatedBy"], "onLanguage:plaintext");
    assert_eq!(st["missing"], json!([]));

    // Diagnostics for both markers, as LSP diagnostics.
    let diags = h.wait_note("textDocument/publishDiagnostics", |p| p["uri"] == uri && p["diagnostics"].as_array().is_some_and(|d| d.len() == 2));
    assert_eq!(diags["diagnostics"][0]["message"], "Marker found");
    assert_eq!(diags["diagnostics"][0]["severity"], 2);
    assert_eq!(diags["diagnostics"][0]["source"], "sample");
    assert_eq!(diags["diagnostics"][0]["range"]["start"], json!({ "line": 0, "character": 6 }));
    assert_eq!(diags["diagnostics"][1]["range"]["start"], json!({ "line": 2, "character": 5 }));

    // Status bar item, with its command behind a ticket.
    let sb = h.wait_note("ide2/statusBar", |p| p["visible"] == true);
    assert_eq!(sb["text"], "$(check) sample 42");
    assert_eq!(sb["alignment"], "right");
    assert_eq!(sb["priority"], 10);
    assert_eq!(sb["command"]["command"], "_ide2.ticket");
    let report = h.command("_ide2.ticket", sb["command"]["arguments"].clone());
    assert_eq!(report["arg"], "status");
    assert_eq!(report["argIsUri"], true, "arguments stay real objects inside the host");
    assert_eq!(report["files"], json!(["notes.txt", "other.txt"]));
    assert_eq!(report["active"], "notes.txt");
    assert_eq!(report["selection"], json!([0, 3]));
    assert_eq!(report["folder"], "workspace");
    assert_eq!(report["diagnostics"], json!(["Marker found@0", "Marker found@2"]));

    // Output channel, decorations, commands for the palette.
    let out = h.wait_note("ide2/output", |p| p["channel"] == "Sample" && p["op"] == "append");
    assert!(out["text"].as_str().unwrap().contains("activating ide2test.sample in sample"), "{out}");
    let deco_type = h.wait_note("ide2/decorationType", |p| p["options"].is_object());
    assert_eq!(deco_type["options"]["backgroundColor"], json!({ "id": "editorWarning.background" }));
    assert_eq!(deco_type["options"]["after"]["contentText"], " <- marker");
    let deco = h.wait_note("ide2/decorations", |p| p["uri"] == uri && p["ranges"].as_array().is_some_and(|r| r.len() == 2));
    assert_eq!(deco["key"], deco_type["key"]);
    let cmds = h.wait_note("ide2/commands", |p| p["commands"].as_array().is_some_and(|c| c.len() >= 5));
    assert!(cmds["commands"].as_array().unwrap().contains(&json!("sample.hello")));

    // Providers were announced as dynamic LSP capabilities.
    let methods: Vec<String> = h
        .asked
        .iter()
        .filter(|m| m["method"] == "client/registerCapability")
        .flat_map(|m| m["params"]["registrations"].as_array().cloned().unwrap_or_default())
        .map(|r| r["method"].as_str().unwrap_or("").to_string())
        .collect();
    for m in ["textDocument/completion", "textDocument/hover", "textDocument/formatting", "textDocument/codeAction"] {
        assert!(methods.iter().any(|x| x == m), "{m} not registered: {methods:?}");
    }
    let completion = h.asked.iter().flat_map(|m| m["params"]["registrations"].as_array().cloned().unwrap_or_default()).find(|r| r["method"] == "textDocument/completion").unwrap();
    assert_eq!(completion["registerOptions"]["triggerCharacters"], json!(["."]));
    assert_eq!(completion["registerOptions"]["resolveProvider"], true);
    assert_eq!(completion["registerOptions"]["languages"], json!(["plaintext"]));
}

#[test]
fn answers_language_requests_from_providers() {
    let mut h = Host::start(&["sample"], "providers");
    let uri = h.open("notes.txt", "alpha beta\nTODO gamma   \n");
    h.show_editor(&uri, 0, 0);
    assert_eq!(h.status_of("ide2test.sample")["state"], "active");
    let doc = json!({ "uri": uri });

    let hover = h.request("textDocument/hover", json!({ "textDocument": doc, "position": { "line": 0, "character": 7 } }));
    assert_eq!(hover["contents"]["value"], "word: `beta`");
    assert_eq!(hover["range"]["start"]["character"], 6);

    let list = h.request("textDocument/completion", json!({ "textDocument": doc, "position": { "line": 0, "character": 3 }, "context": { "triggerKind": 1 } }));
    let items = list["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["label"], "sampleItem");
    assert_eq!(items[0]["kind"], 3, "Function, in LSP numbering");
    assert_eq!(items[0]["insertText"], "sampleItem(${1:arg})");
    assert_eq!(items[0]["insertTextFormat"], 2);
    assert_eq!(items[0]["detail"], "word=alpha");
    let resolved = h.request("completionItem/resolve", items[0].clone());
    assert_eq!(resolved["documentation"]["value"], "**resolved** sampleItem");

    let edits = h.request("textDocument/formatting", json!({ "textDocument": doc, "options": { "tabSize": 2, "insertSpaces": true } }));
    assert_eq!(edits, json!([{ "range": { "start": { "line": 1, "character": 10 }, "end": { "line": 1, "character": 13 } }, "newText": "" }]));

    let diags = h.wait_note("textDocument/publishDiagnostics", |p| p["diagnostics"].as_array().is_some_and(|d| d.len() == 1));
    let actions = h.request(
        "textDocument/codeAction",
        json!({ "textDocument": doc, "range": diags["diagnostics"][0]["range"], "context": { "diagnostics": diags["diagnostics"], "triggerKind": 1 } }),
    );
    assert_eq!(actions[0]["title"], "Remove marker");
    assert_eq!(actions[0]["kind"], "quickfix");
    assert_eq!(actions[0]["edit"]["changes"][&uri][0]["newText"], "");
    assert_eq!(actions[0]["edit"]["changes"][&uri][0]["range"]["end"]["character"], 4);

    // Typing: an incremental change keeps the document, and what the
    // extension derives from it, in step.
    h.notify(
        "textDocument/didChange",
        json!({ "textDocument": { "uri": uri, "version": 2 }, "contentChanges": [{ "range": { "start": { "line": 0, "character": 0 }, "end": { "line": 0, "character": 5 } }, "text": "TODO" }] }),
    );
    let diags = h.wait_note("textDocument/publishDiagnostics", |p| p["diagnostics"].as_array().is_some_and(|d| d.len() == 2));
    assert_eq!(diags["diagnostics"][0]["range"]["start"], json!({ "line": 0, "character": 0 }));
    let hover = h.request("textDocument/hover", json!({ "textDocument": doc, "position": { "line": 0, "character": 6 } }));
    assert_eq!(hover["contents"]["value"], "word: `beta`");

    // A file the extension has no provider for: nothing, not an error.
    let rs = uri_of(&h.root.join("x.rs"));
    h.notify("textDocument/didOpen", json!({ "textDocument": { "uri": rs, "languageId": "rust", "version": 1, "text": "fn main() {}" } }));
    let none = h.request("textDocument/hover", json!({ "textDocument": { "uri": rs }, "position": { "line": 0, "character": 4 } }));
    assert!(none.is_null());

    h.notify("textDocument/didClose", json!({ "textDocument": { "uri": uri } }));
    h.wait_note("textDocument/publishDiagnostics", |p| p["uri"] == uri && p["diagnostics"].as_array().is_some_and(Vec::is_empty));
}

#[test]
fn commands_reach_the_user_interface_and_settings() {
    let mut h = Host::start(&["sample"], "commands");
    // A command activates its extension (no file of its language is open).
    let r = h.command("sample.hello", json!(["Vivek"]));
    assert_eq!(r["choice"], "Yes");
    assert_eq!(r["runs"], 1);
    assert_eq!(r["nested"], 2);
    let msg = h.asked.iter().find(|m| m["method"] == "ide2/showMessage").unwrap().clone();
    assert_eq!(msg["params"]["message"], "hi Vivek");
    assert_eq!(msg["params"]["items"], json!(["Yes", "No"]));
    assert_eq!(msg["params"]["type"], 3);
    assert_eq!(msg["params"]["source"], "Sample Extension", "display name comes from package.nls.json");

    assert_eq!(h.command("sample.pick", json!([])), "two");
    let pick = h.asked.iter().find(|m| m["method"] == "ide2/quickPick").unwrap().clone();
    assert_eq!(pick["params"]["placeHolder"], "choose");
    assert_eq!(pick["params"]["items"][1]["description"], "second");

    // The input box asks again when the extension rejects the value.
    h.inputs.extend(["ab", "abcd"]);
    assert_eq!(h.command("sample.input", json!([])), "abcd");
    let boxes: Vec<Value> = h.asked.iter().filter(|m| m["method"] == "ide2/inputBox").cloned().collect();
    assert_eq!(boxes.len(), 2);
    assert_eq!(boxes[1]["params"]["validationMessage"], "too short");
    assert_eq!(boxes[1]["params"]["value"], "ab");

    // An editor command edits through workspace/applyEdit.
    let uri = h.open("notes.txt", "body\n");
    h.show_editor(&uri, 0, 0);
    h.settle();
    h.command("sample.edit", json!([]));
    let edit = h.asked.iter().find(|m| m["method"] == "workspace/applyEdit").unwrap().clone();
    assert_eq!(edit["params"]["edit"]["changes"][&uri], json!([{ "range": { "start": { "line": 0, "character": 0 }, "end": { "line": 0, "character": 0 } }, "newText": "// edited\n" }]));

    // Settings: the user's file overrides the extension's default, and a
    // change on disk reaches the extension without a restart.
    std::fs::write(h.storage.join("settings.json"), "{\n  // comment\n  \"sample.greeting\": \"hello\",\n  \"sample.marker\": \"FIXME\",\n}\n").unwrap();
    let out = h.wait_note("ide2/output", |p| p["text"].as_str().is_some_and(|t| t.contains("config changed, greeting=hello")));
    assert!(out["channel"] == "Sample");
    let r = h.command("sample.hello", json!([]));
    assert_eq!(h.asked.iter().filter(|m| m["method"] == "ide2/showMessage").last().unwrap()["params"]["message"], "hello there");
    assert_eq!(r["choice"], "Yes");

    // A command nobody has: an error, after asking the editor for it.
    let missing = h.request_raw("workspace/executeCommand", json!({ "command": "no.such.command", "arguments": [] }));
    assert!(missing["error"]["message"].as_str().unwrap().contains("not found"), "{missing}");
    assert!(h.asked.iter().any(|m| m["method"] == "ide2/executeCommand" && m["params"]["command"] == "no.such.command"));
    // One the editor does have runs there.
    assert_eq!(h.command("workbench.action.files.save", json!([])), "saved");

    // State survives a restart of the host.
    h.request("shutdown", Value::Null);
    let saved = std::fs::read_to_string(h.storage.join("global/ide2test.sample/state.json")).unwrap();
    assert_eq!(serde_json::from_str::<Value>(&saved).unwrap()["runs"], 1);
}

#[test]
fn a_failing_extension_does_not_stop_the_others() {
    let mut h = Host::start(&["broken", "webviewer", "sample"], "failures");
    let broken = h.status_of("ide2test.broken");
    assert_eq!(broken["state"], "failed");
    assert!(broken["error"].as_str().unwrap().contains("activation exploded"), "{broken}");

    // Features that don't exist here are recorded, and the extension runs.
    let web = h.status_of("ide2test.webviewer");
    assert_eq!(web["state"], "active", "{web}");
    let missing: Vec<&str> = web["missing"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
    for want in ["vscode.SomethingBrandNew", "workspace.registerSomethingFuture"] {
        assert!(missing.contains(&want), "{want} not in {missing:?}");
    }
    // Views and webviews exist now: not reported as missing.
    for gone in ["webview panels", "webview views", "side bar views"] {
        assert!(!missing.contains(&gone), "{gone} in {missing:?}");
    }

    // The healthy one still works.
    assert_eq!(h.command("sample.pick", json!([])), "two");

    // Removing an extension at run time deactivates it.
    let keep = json!({ "extensions": [{ "dir": fixtures().join("sample") }] });
    h.notify("ide2/extensionsChanged", keep);
    h.settle();
    let ids: Vec<String> = h.statuses().as_array().unwrap().iter().map(|e| e["id"].as_str().unwrap().to_string()).collect();
    assert_eq!(ids, ["ide2test.sample"]);
}

#[test]
fn the_host_stays_small() {
    let mut h = Host::start(&["sample"], "memory");
    let uri = h.open("notes.txt", "TODO\n");
    h.show_editor(&uri, 0, 0);
    assert_eq!(h.status_of("ide2test.sample")["state"], "active");
    let stats = h.request("ide2/stats", json!({}));
    let used = stats["memory"]["used"].as_f64().unwrap();
    // The whole API, the Node layer and one active extension.
    assert!(used < 12.0 * 1024.0 * 1024.0, "JavaScript heap is {used} bytes");
    eprintln!("heap used with one extension active: {:.1} MB (allocated {:.1} MB)", used / 1048576.0, stats["memory"]["allocated"].as_f64().unwrap() / 1048576.0);
}

#[test]
fn timers_fire_after_activation() {
    let mut h = Host::start(&["sample"], "timers");
    let fired = |h: &mut Host| h.request("ide2/eval", json!({ "code": "return globalThis.__fired || []" }));
    h.request("ide2/eval", json!({ "code": "globalThis.__fired = []; setTimeout(() => __fired.push('a30'), 30); setTimeout(() => __fired.push('a0'), 0); return 1" }));
    h.settle();
    assert_eq!(fired(&mut h), json!(["a0", "a30"]));
    let uri = h.open("notes.txt", "TODO\n");
    h.show_editor(&uri, 0, 0);
    assert_eq!(h.status_of("ide2test.sample")["state"], "active");
    h.request("ide2/eval", json!({ "code": "setTimeout(() => __fired.push('b30'), 30); setTimeout(() => __fired.push('b0'), 0); return 1" }));
    h.settle();
    assert_eq!(fired(&mut h), json!(["a0", "a30", "b0", "b30"]));
}

// ------------------------------------------------------------ contributed UI

fn fixture_path(rel: &str) -> String {
    fixtures().join(rel).display().to_string()
}

fn find<'a>(list: &'a Value, key: &str, id: &str) -> &'a Value {
    list.as_array().unwrap().iter().find(|v| v[key] == id).unwrap_or_else(|| panic!("no {key}={id} in {list}"))
}

#[test]
fn contributions_follow_the_manifest_and_the_context() {
    let mut h = Host::start(&["uitest"], "contributions");
    // From the manifest alone, before the extension runs.
    let c = h.wait_note("ide2/contributions", |_| true);
    assert_eq!(
        c["containers"],
        json!([{ "id": "uitest-box", "title": "UI Box", "icon": fixture_path("uitest/media/box.svg"), "extension": "ide2test.uitest", "location": "activitybar" }]),
        "the panel container's `when` is false and the explorer view is hidden"
    );
    assert_eq!(c["views"].as_array().unwrap().len(), 4);
    let tree = find(&c["views"], "id", "uitest.tree");
    assert_eq!(*tree, json!({ "id": "uitest.tree", "name": "Things", "container": "uitest-box", "type": "tree", "extension": "ide2test.uitest", "visible": true, "ready": false }));
    assert_eq!(find(&c["views"], "id", "uitest.web")["type"], "webview");
    let explorer = find(&c["views"], "id", "uitest.explorerView");
    assert_eq!(explorer["container"], "ext:ide2test.uitest");
    assert_eq!(explorer["visible"], false);
    assert_eq!(c["titleButtons"], json!([]), "no editor open, context key unset");
    assert_eq!(
        c["viewTitleButtons"],
        json!([{ "view": "uitest.tree", "command": "uitest.refresh", "title": "Refresh", "icon": fixture_path("uitest/media/refresh-dark.svg") }])
    );
    let mac = cfg!(target_os = "macos");
    assert_eq!(c["keybindings"], json!([{ "key": if mac { "shift+cmd+u" } else { "ctrl+shift+u" }, "command": "uitest.openPanel" }]));

    // A file editor: `resourceScheme == file` holds.
    let uri = h.open("notes.txt", "x\n");
    h.show_editor(&uri, 0, 0);
    let c = h.wait_note("ide2/contributions", |p| p["titleButtons"].as_array().is_some_and(|b| b.len() == 1));
    assert_eq!(c["titleButtons"][0], json!({ "command": "uitest.refresh", "title": "Refresh", "icon": fixture_path("uitest/media/refresh-dark.svg"), "extension": "ide2test.uitest" }));

    // The extension sets a context key: its button appears, ordered by `@n`.
    h.command("uitest.flip", json!([]));
    let c = h.wait_note("ide2/contributions", |p| p["titleButtons"].as_array().is_some_and(|b| b.len() == 2));
    let cmds: Vec<&str> = c["titleButtons"].as_array().unwrap().iter().map(|b| b["command"].as_str().unwrap()).collect();
    assert_eq!(cmds, ["uitest.refresh", "uitest.openPanel"]);
    assert_eq!(c["titleButtons"][1]["icon"], "$(preview)");
    assert_eq!(c["titleButtons"][1]["title"], "UI Test: Open Panel");
    assert_eq!(find(&c["views"], "id", "uitest.tree")["ready"], true, "the tree view is registered once active");

    // The editor reports focus: the chord keybinding's `when` holds.
    h.notify("ide2/uiContext", json!({ "keys": { "editorTextFocus": true } }));
    let c = h.wait_note("ide2/contributions", |p| p["keybindings"].as_array().is_some_and(|k| k.len() == 2));
    assert_eq!(c["keybindings"][1], json!({ "key": if mac { "cmd+k cmd+l" } else { "ctrl+k ctrl+l" }, "command": "uitest.leaf", "args": { "from": "key" } }));

    // Flipping back hides the button again.
    h.command("uitest.flip", json!([]));
    h.wait_note("ide2/contributions", |p| p["titleButtons"].as_array().is_some_and(|b| b.len() == 1));

    // A setting shows the explorer view, in a container made for the extension.
    h.notify("workspace/didChangeConfiguration", json!({ "settings": { "editor.tabSize": 2, "uitest.showExplorer": true } }));
    let c = h.wait_note("ide2/contributions", |p| p["containers"].as_array().is_some_and(|b| b.len() == 2));
    assert_eq!(c["containers"][1], json!({ "id": "ext:ide2test.uitest", "title": "UI Test", "icon": fixture_path("uitest/media/logo.png"), "extension": "ide2test.uitest", "location": "activitybar" }));

    // Nothing changed: nothing is resent.
    h.notify("ide2/uiContext", json!({ "keys": { "editorTextFocus": true } }));
    h.settle();
    assert!(!h.notes.iter().any(|n| n["method"] == "ide2/contributions"), "an identical snapshot was sent again");

    // Commands that show views reach the editor.
    h.command("uitest.show", json!([]));
    assert_eq!(h.wait_note("ide2/showView", |_| true), json!({ "container": "uitest-box" }));
    assert_eq!(h.wait_note("ide2/showView", |_| true), json!({ "view": "uitest.tree" }));
    assert_eq!(h.wait_note("ide2/showView", |_| true), json!({ "action": "focusSideBar" }));
    assert_eq!(h.wait_note("ide2/showView", |_| true), json!({ "action": "toggleSideBar" }));
}

fn rows_of(tree: &Value) -> Vec<String> {
    tree["rows"].as_array().unwrap().iter().map(|r| format!("{}{}", "  ".repeat(r["depth"].as_u64().unwrap() as usize), r["label"].as_str().unwrap())).collect()
}

fn handle_of(tree: &Value, label: &str) -> Value {
    tree["rows"].as_array().unwrap().iter().find(|r| r["label"] == label).unwrap_or_else(|| panic!("no row {label}"))["handle"].clone()
}

#[test]
fn tree_views_show_rows_expand_and_run_commands() {
    let mut h = Host::start(&["uitest"], "tree");
    // Showing the view activates the extension (`onView:`), then rows come.
    h.notify("ide2/viewVisible", json!({ "view": "uitest.tree", "visible": true }));
    let t = h.wait_note("ide2/tree", |p| p["view"] == "uitest.tree");
    assert_eq!(t["title"], "Things");
    assert_eq!(t["message"], "hello tree");
    assert_eq!(t["badge"], Value::Null);
    assert_eq!(rows_of(&t), ["alpha", "  a1", "  a2", "beta"], "alpha starts expanded");
    let alpha = &t["rows"][0];
    assert_eq!(alpha["description"], "d-alpha");
    assert_eq!(alpha["tooltip"], "**alpha**");
    assert_eq!(alpha["icon"], "$(symbol-file)");
    assert_eq!(alpha["expandable"], true);
    assert_eq!(alpha["expanded"], true);
    assert_eq!(t["rows"][1]["expanded"], false);
    assert_eq!(t["rows"][2]["hasCommand"], true);
    assert_eq!(t["rows"][2]["expandable"], false);
    assert_eq!(t["rows"][3]["icon"], fixture_path("uitest/media/beta-dark.svg"));
    let alpha_handle = alpha["handle"].clone();

    // Expand a1.
    let a1 = handle_of(&t, "a1");
    h.notify("ide2/treeToggle", json!({ "view": "uitest.tree", "handle": a1 }));
    let t = h.wait_note("ide2/tree", |p| p["rows"].as_array().is_some_and(|r| r.len() == 5));
    assert_eq!(rows_of(&t), ["alpha", "  a1", "    a1x", "  a2", "beta"]);

    // Clicking a leaf with a command runs it.
    h.notify("ide2/treeClick", json!({ "view": "uitest.tree", "handle": handle_of(&t, "a2") }));
    h.settle();
    // Clicking a1 (no command) collapses it.
    h.notify("ide2/treeClick", json!({ "view": "uitest.tree", "handle": a1 }));
    let t = h.wait_note("ide2/tree", |p| p["rows"].as_array().is_some_and(|r| r.len() == 4));
    assert_eq!(rows_of(&t), ["alpha", "  a1", "  a2", "beta"]);
    let log = h.command("uitest.log", json!([]));
    assert_eq!(log, json!(["treeVisible:true", "expand:a1", "select:a2", "leaf:a2", "select:a1", "collapse:a1"]), "visibility reaches listeners added after createTreeView");

    // One element changes: its row is refreshed.
    h.command("uitest.rename", json!([]));
    let t = h.wait_note("ide2/tree", |p| p["rows"].as_array().is_some_and(|r| r.iter().any(|x| x["label"] == "BETA")));
    assert_eq!(rows_of(&t), ["alpha", "  a1", "  a2", "BETA"]);
    // Everything changes: a new root, handles stay the same.
    h.command("uitest.addRoot", json!([]));
    let t = h.wait_note("ide2/tree", |p| p["rows"].as_array().is_some_and(|r| r.len() == 5));
    assert_eq!(rows_of(&t), ["alpha", "  a1", "  a2", "BETA", "gamma"]);
    assert_eq!(t["rows"][0]["handle"], alpha_handle);
    assert_eq!(handle_of(&t, "a1"), a1);

    // Reveal opens the ancestors of an element not fetched yet.
    h.command("uitest.reveal", json!([]));
    let t = h.wait_note("ide2/tree", |p| p["rows"].as_array().is_some_and(|r| r.iter().any(|x| x["label"] == "a1x")));
    assert_eq!(rows_of(&t), ["alpha", "  a1", "    a1x", "  a2", "BETA", "gamma"]);
    assert_eq!(h.wait_note("ide2/showView", |_| true), json!({ "view": "uitest.tree" }));

    // Hidden: no rows are sent for changes.
    h.notify("ide2/viewVisible", json!({ "view": "uitest.tree", "visible": false }));
    h.settle();
    h.notes.clear();
    h.command("uitest.refresh", json!([]));
    h.settle();
    assert!(!h.notes.iter().any(|n| n["method"] == "ide2/tree"));
    let log = h.command("uitest.log", json!([]));
    assert!(log.as_array().unwrap().contains(&json!("treeVisible:false")), "{log}");
}

#[test]
fn webview_views_and_panels_exchange_messages() {
    let mut h = Host::start(&["uitest"], "webviews");
    let ext_dir = fixture_path("uitest");

    // A webview view is resolved when it is first shown.
    h.notify("ide2/viewVisible", json!({ "view": "uitest.web", "visible": true }));
    let open = h.wait_note("ide2/webview/open", |p| p["kind"] == "view");
    let id = open["id"].clone();
    assert_eq!(open["view"], "uitest.web");
    assert_eq!(open["viewType"], "uitest.web");
    assert_eq!(open["title"], "Web");
    assert_eq!(open["icon"], "");
    assert_eq!(open["extension"], "ide2test.uitest");
    assert_eq!(open["extensionDir"], ext_dir);
    assert_eq!(open["enableScripts"], true, "options set in resolveWebviewView count");
    assert_eq!(open["localResourceRoots"], json!([ext_dir, h.root.display().to_string()]));
    assert_eq!(open["preserveFocus"], false);
    assert_eq!(h.wait_note("ide2/webview/html", |p| p["id"] == id)["html"], "<p>view</p>");
    assert_eq!(h.wait_note("ide2/webview/post", |p| p["id"] == id)["message"], json!({ "hello": 1 }), "posted before the editor knew the view");
    // Messages both ways.
    h.notify("ide2/webview/message", json!({ "id": id, "message": { "ping": 2 } }));
    assert_eq!(h.wait_note("ide2/webview/post", |p| p["id"] == id)["message"], json!({ "got": { "ping": 2 } }));
    h.notify("ide2/webview/state", json!({ "id": id, "visible": false, "active": false }));
    h.settle();

    // A panel opened by a command.
    let r = h.command("uitest.openPanel", json!([]));
    assert_eq!(r["uri"], format!("ide2res://file{}/media/main%20file.js", ext_dir));
    assert_eq!(r["scheme"], "ide2res");
    assert_eq!(r["csp"], "ide2res:");
    assert_eq!(r["other"], "https://example.com/x");
    let open = h.wait_note("ide2/webview/open", |p| p["kind"] == "panel");
    let pid = open["id"].clone();
    assert_ne!(pid, id);
    assert_eq!(open["view"], "");
    assert_eq!(open["viewType"], "uitest.panel");
    assert_eq!(open["title"], "Panel");
    assert_eq!(open["enableScripts"], true);
    assert_eq!(open["localResourceRoots"], json!([ext_dir]));
    assert_eq!(h.wait_note("ide2/webview/html", |p| p["id"] == pid)["html"], "<p>panel</p>");
    // The focused panel sets `activeWebviewPanelId`, which a keybinding uses.
    let c = h.wait_note("ide2/contributions", |p| p["keybindings"].as_array().is_some_and(|k| k.iter().any(|x| x["command"] == "uitest.closePanel")));
    assert!(c["keybindings"].as_array().unwrap().len() == 2);
    h.notify("ide2/webview/message", json!({ "id": pid, "message": "hi" }));
    assert_eq!(h.wait_note("ide2/webview/post", |p| p["id"] == pid)["message"], json!({ "echo": "hi" }));
    h.notify("ide2/webview/state", json!({ "id": pid, "visible": true, "active": false }));
    h.wait_note("ide2/contributions", |p| !p["keybindings"].as_array().unwrap().iter().any(|x| x["command"] == "uitest.closePanel"));

    h.command("uitest.retitle", json!([]));
    assert_eq!(h.wait_note("ide2/webview/title", |p| p["id"] == pid && p["title"] == "Renamed")["icon"], "");
    let t = h.wait_note("ide2/webview/title", |p| p["id"] == pid && p["icon"] != "");
    assert_eq!(t["icon"], fixture_path("uitest/media/panel.svg"));
    assert_eq!(h.wait_note("ide2/webview/reveal", |p| p["id"] == pid), json!({ "id": pid, "preserveFocus": true }));

    // The extension closes it.
    h.command("uitest.closePanel", json!([]));
    assert_eq!(h.wait_note("ide2/webview/close", |_| true), json!({ "id": pid }));
    // The user closes a second one.
    h.command("uitest.openPanel", json!([]));
    let second = h.wait_note("ide2/webview/open", |p| p["kind"] == "panel")["id"].clone();
    h.notify("ide2/webview/closed", json!({ "id": second }));
    h.settle();
    assert!(!h.notes.iter().any(|n| n["method"] == "ide2/webview/close"), "a panel the user closed is not closed again");
    let log = h.command("uitest.log", json!([]));
    let log: Vec<&str> = log.as_array().unwrap().iter().filter_map(Value::as_str).collect();
    assert!(log.contains(&"resolved:Web"), "{log:?}");
    assert!(log.contains(&"viewVisible:false"), "{log:?}");
    assert!(log.contains(&"panelState:false,true,true"), "{log:?}");
    assert_eq!(log.iter().filter(|l| **l == "panelDisposed").count(), 2, "{log:?}");
}

#[test]
fn when_clauses_evaluate_like_vscode() {
    let mut h = Host::start(&["uitest"], "when");
    h.command("uitest.flip", json!([])); // uitest.ready = true
    h.notify("ide2/uiContext", json!({ "keys": { "sideBarVisible": true, "focusedView": "uitest.tree", "list": ["a", "b"], "map": { "k": 1 }, "count": 3 } }));
    let uri = h.open("notes.md", "# x\n");
    h.show_editor(&uri, 0, 0);
    h.settle();
    let mac = cfg!(target_os = "macos");
    let cases: Vec<(&str, Value, bool)> = vec![
        ("", json!({}), true),
        ("true", json!({}), true),
        ("false", json!({}), false),
        ("uitest.ready", json!({}), true),
        ("!uitest.ready", json!({}), false),
        ("unknown.key", json!({}), false),
        ("!unknown.key", json!({}), true),
        ("uitest.ready && sideBarVisible", json!({}), true),
        ("uitest.ready && !sideBarVisible", json!({}), false),
        ("unknown || sideBarVisible", json!({}), true),
        ("!(unknown || sideBarVisible)", json!({}), false),
        ("a && b || c", json!({ "a": false, "b": true, "c": true }), true),
        ("a && (b || c)", json!({ "a": false, "b": true, "c": true }), false),
        ("focusedView == uitest.tree", json!({}), true),
        ("focusedView == 'uitest.tree'", json!({}), true),
        ("focusedView === \"uitest.tree\"", json!({}), true),
        ("focusedView != uitest.tree", json!({}), false),
        ("focusedView !== other", json!({}), true),
        ("view == foo", json!({ "view": "foo" }), true),
        ("view == foo", json!({}), false),
        ("!view == foo", json!({ "view": "bar" }), true),
        ("resourceScheme == file", json!({}), true),
        ("resourceExtname == .md", json!({}), true),
        ("resourceFilename == notes.md", json!({}), true),
        ("resourceLangId == markdown && editorLangId == markdown", json!({}), true),
        ("editorIsOpen", json!({}), true),
        ("resourcePath =~ /notes\\.md$/", json!({}), true),
        ("resourcePath =~ /NOTES/i", json!({}), true),
        ("resourcePath =~ /NOTES/", json!({}), false),
        ("resourcePath =~ /a\\/b/ || true", json!({}), true),
        ("x =~ /^[/]x$/", json!({ "x": "/x" }), true),
        ("count > 2", json!({}), true),
        ("count >= 3 && count <= 3", json!({}), true),
        ("count < 3", json!({}), false),
        ("count == 3", json!({}), true),
        ("sideBarVisible == true", json!({}), true),
        ("unknown == false", json!({}), true),
        ("a in list", json!({ "a": "b" }), true),
        ("a in list", json!({ "a": "z" }), false),
        ("a not in list", json!({ "a": "z" }), true),
        ("a in map", json!({ "a": "k" }), true),
        ("config.uitest.showExplorer", json!({}), false),
        ("!config.uitest.showExplorer", json!({}), true),
        ("config.editor.tabSize == 2", json!({}), true),
        ("isMac", json!({}), mac),
        ("isMac || isLinux || isWindows", json!({}), true),
        ("claude-code:doesNotSupportSecondarySidebar", json!({ "claude-code:doesNotSupportSecondarySidebar": true }), true),
        ("activeWebviewPanelId == 'claudeVSCodePanel'", json!({}), false),
        // Malformed: false, never an error.
        ("a &&", json!({ "a": true }), false),
        ("(a", json!({ "a": true }), false),
        ("a == 'open", json!({ "a": true }), false),
        ("a = b", json!({ "a": true }), false),
        ("a b", json!({ "a": true }), false),
    ];
    for (clause, binding, want) in cases {
        let code = format!("return host.ui.evalWhen({}, {})", json!(clause), binding);
        let got = h.request("ide2/eval", json!({ "code": code }));
        assert_eq!(got, json!(want), "`{clause}` with {binding}");
    }
    let keys = [("Cmd+Shift+P", "shift+cmd+p"), ("meta+k meta+s", "cmd+k cmd+s"), ("shift+ctrl+alt+win+X", "ctrl+shift+alt+cmd+x"), ("ctrl++", "ctrl++"), ("option+F1", "alt+f1")];
    for (raw, want) in keys {
        let got = h.request("ide2/eval", json!({ "code": format!("return host.ui.normalizeKey({})", json!(raw)) }));
        assert_eq!(got, json!(want), "{raw}");
    }
}

/// The Resource Meter's per-extension accounting (`ide2/costs`): CPU time in
/// each kind of callback is measured per extension, calls are counted, and
/// the memory estimate for loading is reported; an extension that does
/// nothing stays near zero.
#[test]
fn costs_are_measured_per_extension() {
    let mut h = Host::start(&["costly", "quiet"], "costs");
    let uri = h.open("notes.txt", "hello\n");
    h.show_editor(&uri, 0, 1);
    assert_eq!(h.status_of("ide2test.costly")["state"], "active");
    assert_eq!(h.status_of("ide2test.quiet")["state"], "active");
    // A command, a hover (provider), an edit (event); the timer fires by itself.
    assert_eq!(h.command("costly.burn", json!([40])), json!(200000));
    let hover = h.request("textDocument/hover", json!({ "textDocument": { "uri": uri }, "position": { "line": 0, "character": 1 } }));
    assert!(hover.to_string().contains("costly hover"), "{hover}");
    h.notify("textDocument/didChange", json!({ "textDocument": { "uri": uri, "version": 2 }, "contentChanges": [{ "text": "hello again\n" }] }));
    h.settle();
    let costs = h.request("ide2/costs", json!({}));
    let of = |id: &str| costs["extensions"].as_array().unwrap().iter().find(|e| e["id"] == id).cloned().unwrap_or(Value::Null);
    let costly = of("ide2test.costly");
    let quiet = of("ide2test.quiet");
    eprintln!("costs: {costs}");
    let cpu = costly["cpuMs"].as_f64().unwrap();
    // 20 (activate) + 40 (command) + 15 (hover) + 10 (event) + 10 (timer).
    assert!(cpu >= 80.0, "costly cpu {cpu} ms: {costly}");
    assert!(costly["activationCpuMs"].as_f64().unwrap() >= 18.0, "{costly}");
    assert_eq!(costly["commands"], 1, "{costly}");
    assert!(costly["requests"].as_u64().unwrap() >= 1, "{costly}");
    assert!(costly["events"].as_u64().unwrap() >= 1, "{costly}");
    assert!(costly["timers"].as_u64().unwrap() >= 1, "{costly}");
    assert!(costly["loadBytes"].as_f64().is_some(), "{costly}");
    assert!(quiet["cpuMs"].as_f64().unwrap() < 15.0, "{quiet}");
    assert_eq!(quiet["commands"], 0, "{quiet}");
    // The thread total covers everything attributed, and then some.
    let thread = costs["threadCpuMs"].as_f64().unwrap();
    assert!(thread >= cpu, "thread {thread} < attributed {cpu}");
    assert!(costs["footprint"].as_f64().unwrap() > 1e6, "{costs}");
    // Nothing else broke: the provider still answers through the proxy, and
    // the command's return value came back.
    let again = h.command("costly.burn", json!([1]));
    assert_eq!(again, json!(200000));
    let costs = h.request("ide2/costs", json!({}));
    let costly2 = costs["extensions"].as_array().unwrap().iter().find(|e| e["id"] == "ide2test.costly").cloned().unwrap();
    assert_eq!(costly2["commands"], 2);
}

/// `createRequire(import.meta.url)` in a bundled ES module reaches the same
/// `vscode` as its imports (Code Spell Checker 4.11 starts this way).
#[test]
fn an_es_module_extension_can_require_vscode() {
    let mut h = Host::start(&["esmodule"], "esmodule");
    let uri = h.open("notes.txt", "hello\n");
    h.show_editor(&uri, 0, 1);
    assert_eq!(h.status_of("ide2test.esmodule")["state"], "active", "{}", h.status_of("ide2test.esmodule"));
    assert_eq!(h.command("esmodule.check", json!([])), json!({ "window": true, "twice": 42, "inner": "function" }));
}
