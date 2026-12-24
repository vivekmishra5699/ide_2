//! Runs `tests/fixtures/node_layer.js` in the host: Node's modules as
//! extensions use them (events, fs, streams, child processes, sockets…).

use std::path::Path;
use std::process::Command;

#[test]
fn node_modules_behave_like_node() {
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/node_layer.js");
    let out = Command::new(env!("CARGO_BIN_EXE_ide2-exthost")).arg("--run").arg(&script).output().expect("run the host");
    // console.log goes to the host's log (stderr): stdout carries the protocol.
    let text = String::from_utf8_lossy(&out.stderr);
    let summary = text.lines().rev().find(|l| l.contains(" failed of ")).unwrap_or_else(|| panic!("no summary:\n{text}"));
    assert!(summary.starts_with("0 failed of "), "{text}");
    let total: usize = summary.rsplit(' ').next().and_then(|n| n.parse().ok()).unwrap_or(0);
    assert!(total >= 22, "only {total} cases ran:\n{text}");
}

#[test]
fn servers_timers_and_line_readers_behave_like_node() {
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/node_server.js");
    let out = Command::new(env!("CARGO_BIN_EXE_ide2-exthost")).arg("--run").arg(&script).output().expect("run the host");
    let text = String::from_utf8_lossy(&out.stderr);
    for expected in [
        r#"200 {"method":"POST","body":"hello","ua":"yes"}"#,
        "200 one,two,three",
        "404 ",
        "upgrade ok",
        "timer function function true",
        r#"decoder "|€|""#,
        r#"lines ["a","bc","d"]"#,
        "closed",
    ] {
        assert!(text.lines().any(|l| l.trim_end() == expected.trim_end()), "missing {expected:?} in:\n{text}");
    }
    assert!(!text.contains("FAILED") && !text.contains("should not print"), "{text}");
}
