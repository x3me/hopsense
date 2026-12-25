//! `hopsense-agent mcp` as an assistant runs it: the real binary, started
//! with pipes for its standard handles. On Windows the binary is a
//! GUI-subsystem program, and `main` must leave those pipes in place rather
//! than attach to the console of whoever started it, or every answer here
//! would go to that console instead of this test (CI runs it natively on
//! Linux, macOS and Windows). Nothing in the state directory changes.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use hopsense_core::minute::MinuteRow;
use hopsense_core::reportfile;
use hopsense_core::store::Store;
use serde_json::{Value, json};

/// The conformance fixture's minute rows, moved to end a minute before now
/// so they sit in the last hour, as `report_cli.rs` does.
fn recent_minutes() -> Vec<MinuteRow> {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../spec/conformance/report-inputs.json");
    let inputs: reportfile::Inputs =
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let now = hopsense_core::wire::unix_now();
    let last = now - now.rem_euclid(60) - 60;
    let n = inputs.minutes.len() as i64;
    inputs
        .minutes
        .into_iter()
        .enumerate()
        .map(|(i, mut m)| {
            m.ts = last - 60 * (n - 1 - i as i64);
            m
        })
        .collect()
}

fn files(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|e| {
            let e = e.unwrap();
            (
                e.file_name().to_string_lossy().into_owned(),
                std::fs::read(e.path()).unwrap(),
            )
        })
        .collect()
}

/// Every message on its own line into the binary's stdin, which is then
/// closed, as a client closes it to end the session; its answers, one
/// message a line, and what it wrote on stderr.
fn exchange(state: &Path, messages: &[Value]) -> (std::process::ExitStatus, Vec<Value>, String) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_hopsense-agent"))
        .arg("--state-dir")
        .arg(state)
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let mut stdin = child.stdin.take().unwrap();
        for m in messages {
            writeln!(stdin, "{m}").unwrap();
        }
    }
    let out = child.wait_with_output().unwrap();
    let text = String::from_utf8(out.stdout).expect("the answers are UTF-8");
    let answers = text
        .lines()
        .map(|l| serde_json::from_str(l).unwrap_or_else(|_| panic!("not one message: {l:.200}")))
        .collect();
    (
        out.status,
        answers,
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn session(calls: &[(&str, Value)]) -> Vec<Value> {
    let mut messages = vec![
        json!({ "jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": { "name": "mcp_cli", "version": "1" },
        }}),
        json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
        json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }),
    ];
    for (i, (tool, args)) in calls.iter().enumerate() {
        messages.push(
            json!({ "jsonrpc": "2.0", "id": 2 + i, "method": "tools/call",
                              "params": { "name": tool, "arguments": args } }),
        );
    }
    messages
}

/// The text of a tool's answer, as JSON, after checking it is not an error.
fn tool_answer(answer: &Value) -> Value {
    assert_eq!(answer["result"]["isError"], false, "{answer}");
    serde_json::from_str(answer["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
}

#[test]
fn an_assistant_on_pipes_is_answered_on_them_and_nothing_is_written() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("state");
    {
        let store = Store::open(&state.join("history.db")).unwrap();
        for m in recent_minutes() {
            store.put_minute(&m).unwrap();
        }
    }
    let before = files(&state);
    let calls = [
        ("status", json!({})),
        ("history", json!({ "span": "2h" })),
        ("events", json!({})),
        ("speed_checks", json!({})),
        ("report", json!({ "hours": 1 })),
    ];
    let (status, answers, stderr) = exchange(&state, &session(&calls));
    assert!(status.success(), "{status}: {stderr}");
    assert_eq!(answers.len(), 2 + calls.len(), "{answers:?}");
    assert_eq!(answers[0]["id"], 0);
    assert_eq!(answers[0]["result"]["serverInfo"]["name"], "hopsense");
    assert_eq!(answers[0]["result"]["protocolVersion"], "2025-06-18");
    let names: Vec<&str> = answers[1]["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        [
            "status",
            "history",
            "events",
            "speed_checks",
            "report",
            "run_speed_check"
        ]
    );
    let status = tool_answer(&answers[2]);
    assert!(
        status["reading"]
            .as_str()
            .unwrap()
            .starts_with("No live reading")
    );
    assert!(status["headline"].is_string() && status["band"].is_string());
    let history = tool_answer(&answers[3]);
    assert_eq!(
        history["rows"].as_array().unwrap().len(),
        59,
        "the fixture's hour, a row a minute"
    );
    for answer in &answers[4..] {
        tool_answer(answer);
    }
    assert_eq!(files(&state), before, "the state directory changed");
}

#[test]
fn an_assistant_pointed_at_no_agent_creates_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let absent = dir.path().join("never-ran");
    let (status, answers, stderr) = exchange(&absent, &session(&[("status", json!({}))]));
    assert!(status.success(), "{status}: {stderr}");
    assert_eq!(answers.len(), 3);
    let answer = tool_answer(&answers[2]);
    assert!(
        answer["reading"]
            .as_str()
            .unwrap()
            .starts_with("No live reading")
    );
    assert!(
        !absent.exists(),
        "no state directory, no history, no identity"
    );
}
