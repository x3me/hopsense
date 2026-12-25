//! `hopsense-agent mcp`'s tests: the protocol through in-memory readers
//! and writers, each tool over a state directory built with the store's
//! own API, and the gate that matters most, that nothing a tool does
//! changes a byte in that directory.

use std::collections::BTreeMap;
use std::io::Cursor;
use std::path::Path;

use hopsense_core::minute::MinuteRow;
use hopsense_core::series::Stats;
use hopsense_core::store::Store;
use hopsense_core::wire::{Link, Network, NetworkKind, PublicAddr, TestRecord};
use serde_json::{Value, json};

use super::tools::{self, MAX_TEXT_CHARS, NAMES, READ_ONLY, mask_public};
use super::{MAX_LINE_BYTES, Now, PROTOCOL_VERSIONS, Server};
use crate::daemon::AGENT_VERSION;

/// 2026-10-05 21:26:16 on a computer in India.
const NOW: f64 = 1_791_215_776.0;
const TZ: i32 = 19_800;
/// The minute the newest row is stamped with: the one before `NOW`'s.
const LAST: i64 = 1_791_215_700;
const HOME: &str = "5d1f0c2a9b7e4411";
const CAFE: &str = "a3c4a782b0596708";

fn server(dir: &Path) -> Server {
    Server::new(dir, || Now {
        t: NOW,
        tz_offset_s: TZ,
    })
}

fn ask(s: &mut Server, message: Value) -> Option<Value> {
    s.handle_line(message.to_string().as_bytes())
}

fn request(id: i64, method: &str, params: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })
}

/// A tool's answer: whether it is an error, and its text.
fn call(s: &mut Server, tool: &str, args: Value) -> (bool, String) {
    let answer = ask(
        s,
        request(7, "tools/call", json!({ "name": tool, "arguments": args })),
    )
    .expect("a request is answered");
    let result = &answer["result"];
    assert_eq!(result["content"][0]["type"], "text", "{answer}");
    (
        result["isError"].as_bool().expect("isError is said"),
        result["content"][0]["text"]
            .as_str()
            .expect("a text")
            .to_string(),
    )
}

/// A tool's answer that must not be an error, as JSON.
fn answer(s: &mut Server, tool: &str, args: Value) -> Value {
    let (error, text) = call(s, tool, args);
    assert!(!error, "{tool} failed: {text}");
    serde_json::from_str(&text).expect("the answer is JSON")
}

fn error_code(answer: &Option<Value>) -> i64 {
    answer.as_ref().expect("answered")["error"]["code"]
        .as_i64()
        .expect("an error code")
}

// ---------------------------------------------------------------- fixtures

fn stats(p50: f64, p95: f64, loss: f64) -> Stats {
    Stats {
        count: 120,
        loss: Some(loss),
        p50: Some(p50),
        p75: Some((p50 + p95) / 2.0),
        p95: Some(p95),
        jitter: Some(1.5),
        last: Some(p50),
        max: Some(p95 + 5.0),
    }
}

/// A healthy minute on the home Wi-Fi.
fn minute(ts: i64) -> MinuteRow {
    MinuteRow {
        observed: Default::default(),
        kind: "minute".into(),
        ts,
        local: stats(3.0, 6.0, 0.0),
        edge: None,
        internet: stats(15.0, 22.0, 0.0),
        wan: Some(stats(12.0, 16.0, 0.0)),
        pairs: None,
        instruments: vec!["icmp-anchor".into()],
        lag_icmp: Some(15.0),
        lag_idle: Some(15.0),
        lag_loaded: None,
        drain_ms: None,
        drain_settled: None,
        drain_source: None,
        drain_unresolved: None,
        rx_bps: None,
        tx_bps: None,
        rx_pps: None,
        tx_pps: None,
        traffic: Some(hopsense_core::traffic::MinuteTraffic {
            span_s: 60.0,
            rx_bytes: 75_000_000,
            tx_bytes: 7_500_000,
            rx_packets: 50_000,
            tx_packets: 20_000,
            rx_mean_bps: 1_250_000.0,
            tx_mean_bps: 125_000.0,
            rx_peak_bps: None,
            tx_peak_bps: None,
            rx_mean_pps: 833.0,
            tx_mean_pps: 333.0,
            rx_peak_pps: None,
            tx_peak_pps: None,
        }),
        load: "idle".into(),
        link: Link {
            rssi_dbm: Some(-58),
            band_mhz: Some(5180),
            tx_rate_mbps: Some(866),
            ..Link::of_kind("wifi")
        },
        network: Some(Network {
            fingerprint: HOME.into(),
            kind: NetworkKind::Private,
            gateway: Some("192.168.1.1".into()),
            public: Some(PublicAddr {
                ip: "203.0.113.45".into(),
                country: Some("IN".into()),
                colo: Some("BOM".into()),
            }),
        }),
        metered: false,
        tz_offset_s: Some(TZ),
        vpn: None,
        blocked: Vec::new(),
        captive: false,
        outage: None,
    }
}

/// A minute at the café, on IPv6.
fn cafe_minute(ts: i64) -> MinuteRow {
    let mut m = minute(ts);
    m.network = Some(Network {
        fingerprint: CAFE.into(),
        kind: NetworkKind::Public,
        gateway: None,
        public: Some(PublicAddr {
            ip: "2001:db8:5:6::7".into(),
            country: Some("IN".into()),
            colo: None,
        }),
    });
    m
}

fn check(ts: i64, down: Option<f64>, failure: Option<&str>, vpn: Option<&str>) -> TestRecord {
    TestRecord {
        kind_tag: "test".into(),
        kind: "content".into(),
        ts,
        engine: "cloudflare".into(),
        down_mbps: down,
        up_mbps: down.map(|d| d / 5.0),
        ping_idle: Some(8.0),
        ping_loaded: Some(30.0),
        jitter: Some(1.0),
        bytes: Some(20_000_000),
        ok: down.is_some(),
        network: Network {
            fingerprint: HOME.into(),
            kind: NetworkKind::Private,
            gateway: Some("192.168.1.1".into()),
            public: Some(PublicAddr {
                ip: "203.0.113.45".into(),
                country: Some("IN".into()),
                colo: Some("BOM".into()),
            }),
        },
        dns_ms: None,
        connect_ms: None,
        tls_ms: None,
        wait_ms: None,
        ttfb_ms: None,
        vpn: vpn.map(str::to_string),
        quiet_s: None,
        awake_s: None,
        asked: false,
        failure: failure.map(str::to_string),
        band_mhz: None,
    }
}

fn live(t: f64) -> Value {
    json!({
        "t": t,
        "agent_version": "0.1.0",
        "spec_version": "1.3.4",
        "state": "ok",
        "paused": false,
        "route": { "iface": "wlan0", "kind": "wifi", "gateway": "192.168.1.1",
                   "fingerprint": HOME, "network_kind": "private" },
        "vpn": null,
        "local": stats(2.4, 9.2, 0.0),
        "edge": null,
        "internet": stats(8.2, 12.1, 0.01),
        "wan": stats(4.1, 6.6, 0.0),
        "edge_legs": null,
        "lag": 11.9,
        "scored_lag": 14.1,
        "link": { "kind": "wifi", "rssi_dbm": -58, "band_mhz": 5180, "width_mhz": 80,
                  "tx_rate_mbps": 866, "rx_rate_mbps": 866, "phy": "ax" },
        "own_traffic": { "window_s": 12.0, "down_mbps": 280.0, "up_mbps": 2.0,
                         "line_down_mbps": 300.0, "down_share": 0.93, "down_busy": true,
                         "up_busy": false, "level": "most" },
        "update": { "latest": "9.9.9", "checked_ts": 1_791_215_000 },
        "content": { "last_ts": LAST - 1800, "last_down_mbps": 290.0, "score": 93.0,
                     "samples": 3, "scored": true, "baseline_down_mbps": 300.0,
                     "running": false },
        "tray": {
            "enrolled": true,
            "device_id": "d_SECRET",
            "tenant": "Example ISP",
            "dashboard_url": "https://sink.example/d/0123456789abcdef",
            "index": 91,
            "band": "excellent",
            "verdict": "Your connection is fine",
            "verdict_long": "Your connection is fine \u{b7} 91",
            "lines": ["Your connection is fine", "Wi-Fi 2.4 ms", "Past router 4.1 ms",
                      "\u{2584}\u{2584}\u{2586}\u{2584}\u{2583}"],
        },
        "notifications": ["Your speed is low"],
        "upload": { "enrolled": true, "device_id": "d_SECRET", "sink": "https://sink.example",
                    "last_upload_ts": NOW - 30.0 },
    })
}

/// A state directory as a running agent leaves it once it has stopped:
/// three hours on the home Wi-Fi with a 40-minute nap, ten minutes at a
/// café before that, events of several kinds, hourly checks, and a live
/// snapshot written `age` seconds before `NOW` (none for `None`).
fn state(dir: &Path, age: Option<f64>) {
    let store = Store::open(&dir.join("history.db")).unwrap();
    let start = LAST - 3 * 3600;
    for ts in (start - 600..start).step_by(60) {
        store.put_minute(&cafe_minute(ts)).unwrap();
    }
    for ts in (start..=LAST).step_by(60) {
        let nap = (LAST - 7200..LAST - 4800).contains(&ts);
        if !nap {
            store.put_minute(&minute(ts)).unwrap();
        }
    }
    let closed = |ts: i64, end: i64, kind: &str, leg: &str, detail: &str| {
        let id = store.open_event(ts, kind, "warn", leg, detail).unwrap();
        store.close_event(id, end).unwrap();
    };
    closed(
        LAST - 9000,
        LAST - 8900,
        "outage",
        "local",
        "router unreachable",
    );
    closed(
        LAST - 6000,
        LAST - 5990,
        "disruption",
        "wan",
        "brief interruption",
    );
    closed(
        LAST - 3000,
        LAST - 3000,
        "roam",
        "local",
        "Roamed to another access point",
    );
    store
        .put_away(LAST - 7200, LAST - 4800, "the computer was asleep")
        .unwrap();
    // Left open by a run that stopped, and swept at the next start.
    store
        .open_event(LAST - 10_000, "outage", "critical", "wan", "router answers")
        .unwrap();
    store.close_orphans().unwrap();
    // Still going as `NOW` reads it.
    store
        .open_event(LAST - 120, "dns-failing", "warn", "", "Name lookups failed")
        .unwrap();
    for (k, ts) in (LAST - 3 * 3600..LAST).step_by(3600).enumerate() {
        store
            .put_test(&check(ts, Some(280.0 + k as f64), None, None))
            .unwrap();
    }
    store
        .put_test(&check(LAST - 900, None, Some("down:http-429"), None))
        .unwrap();
    store
        .put_test(&check(LAST - 600, Some(50.0), None, Some("wg0")))
        .unwrap();
    store.meta_set("tenant", "Example ISP").unwrap();
    drop(store);
    if let Some(age) = age {
        std::fs::write(
            dir.join("live.json"),
            serde_json::to_vec(&live(NOW - age)).unwrap(),
        )
        .unwrap();
    }
}

/// Every file in `dir` and its bytes.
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

/// Every tool, with the arguments that reach the most of it.
fn every_call() -> Vec<(&'static str, Value)> {
    vec![
        ("status", json!({})),
        ("history", json!({})),
        ("history", json!({ "span": "3h" })),
        ("history", json!({ "span": "7d", "bucket": "1h" })),
        (
            "history",
            json!({ "from": "2026-10-05T18:00", "to": "2026-10-05T19:00" }),
        ),
        ("events", json!({})),
        ("events", json!({ "span": "7d", "kinds": ["outage"] })),
        ("speed_checks", json!({})),
        ("report", json!({})),
        ("report", json!({ "hours": 24, "include_figures": true })),
    ]
}

// ---------------------------------------------------------------- protocol

#[test]
fn initialize_answers_the_version_asked_for_and_the_newest_otherwise() {
    let dir = tempfile::tempdir().unwrap();
    for asked in PROTOCOL_VERSIONS {
        let mut s = server(dir.path());
        let a = ask(
            &mut s,
            request(1, "initialize", json!({ "protocolVersion": asked })),
        )
        .unwrap();
        assert_eq!(a["result"]["protocolVersion"], asked);
    }
    for odd in [
        json!({ "protocolVersion": "2099-01-01" }),
        json!({}),
        Value::Null,
    ] {
        let mut s = server(dir.path());
        let a = ask(&mut s, request(1, "initialize", odd)).unwrap();
        assert_eq!(a["result"]["protocolVersion"], PROTOCOL_VERSIONS[0]);
    }
    let mut s = server(dir.path());
    let a = ask(
        &mut s,
        request(
            1,
            "initialize",
            json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": { "name": "test", "version": "1" },
            }),
        ),
    )
    .unwrap();
    assert_eq!(a["jsonrpc"], "2.0");
    assert_eq!(a["id"], 1);
    let r = &a["result"];
    assert_eq!(r["serverInfo"]["name"], "hopsense");
    assert_eq!(r["serverInfo"]["version"], AGENT_VERSION);
    assert!(r["serverInfo"]["title"].is_string());
    assert_eq!(
        r["capabilities"],
        json!({ "tools": { "listChanged": false } })
    );
    // What the agent itself sends is said, not only what the tools do: an
    // assistant answered "no" to "does HopSense send my data anywhere?"
    // from "they change nothing and send nothing anywhere" (2026-10-06).
    let said = r["instructions"].as_str().unwrap();
    for words in [
        "send nothing anywhere, except `run_speed_check`",
        "uploads a summary of each minute",
        "not necessarily the provider",
        "keeps its number in every answer",
    ] {
        assert!(said.contains(words), "{words}: {said}");
    }
}

#[test]
fn a_notification_is_never_answered() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = server(dir.path());
    for method in [
        "notifications/initialized",
        "notifications/cancelled",
        "notifications/progress",
        "something/unknown",
    ] {
        let note = json!({ "jsonrpc": "2.0", "method": method, "params": { "requestId": 3 } });
        assert_eq!(ask(&mut s, note), None, "{method}");
    }
    // Nor is an answer from the client, to a request this server never sent.
    assert_eq!(
        ask(&mut s, json!({ "jsonrpc": "2.0", "id": 9, "result": {} })),
        None
    );
    // A blank line is not a message.
    assert_eq!(s.handle_line(b"   \r"), None);
}

#[test]
fn ping_answers_with_an_empty_result_and_the_id_it_was_given() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = server(dir.path());
    let a = ask(
        &mut s,
        json!({ "jsonrpc": "2.0", "id": "abc", "method": "ping" }),
    )
    .unwrap();
    assert_eq!(a, json!({ "jsonrpc": "2.0", "id": "abc", "result": {} }));
}

#[test]
fn tools_list_names_every_tool_with_a_schema_and_says_which_only_read() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = server(dir.path());
    let a = ask(&mut s, request(2, "tools/list", json!({}))).unwrap();
    let tools = a["result"]["tools"].as_array().unwrap();
    let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(names, NAMES);
    for t in tools {
        let reads = READ_ONLY.contains(&t["name"].as_str().unwrap());
        assert!(t["description"].as_str().unwrap().len() > 100, "{t}");
        assert_eq!(t["inputSchema"]["type"], "object");
        assert_eq!(t["annotations"]["readOnlyHint"], reads, "{t}");
        assert_eq!(t["annotations"]["destructiveHint"], false);
        assert_eq!(t["annotations"]["idempotentHint"], reads, "{t}");
        // A check reaches the speed service: a client asks the person first.
        assert_eq!(t["annotations"]["openWorldHint"], !reads, "{t}");
        assert!(t["title"].is_string());
    }
    assert_eq!(
        NAMES
            .iter()
            .filter(|n| !READ_ONLY.contains(n))
            .collect::<Vec<_>>(),
        [&"run_speed_check"],
        "one tool acts"
    );
    // An older client gets neither field its revision did not have.
    for (version, title, annotations) in [("2025-03-26", false, true), ("2024-11-05", false, false)]
    {
        let mut s = server(dir.path());
        ask(
            &mut s,
            request(1, "initialize", json!({ "protocolVersion": version })),
        );
        let a = ask(&mut s, request(2, "tools/list", json!({}))).unwrap();
        for t in a["result"]["tools"].as_array().unwrap() {
            assert_eq!(t.get("title").is_some(), title, "{version}");
            assert_eq!(t.get("annotations").is_some(), annotations, "{version}");
        }
    }
}

#[test]
fn an_unknown_method_is_method_not_found() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = server(dir.path());
    for method in [
        "resources/list",
        "prompts/list",
        "logging/setLevel",
        "tools/delete",
    ] {
        let a = ask(&mut s, request(3, method, json!({})));
        assert_eq!(error_code(&a), -32601, "{method}");
        assert_eq!(a.as_ref().unwrap()["id"], 3);
    }
    // A long name is not repeated in full.
    let long = "x".repeat(10_000);
    let a = ask(&mut s, request(4, &long, json!({}))).unwrap();
    assert!(a.to_string().len() < 500, "{}", a.to_string().len());
}

#[test]
fn malformed_input_is_a_parse_error_and_a_wrong_shape_an_invalid_request() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = server(dir.path());
    let parse = s.handle_line(b"{\"jsonrpc\": \"2.0\", \"id\": 1, \"method\": ");
    assert_eq!(error_code(&parse), -32700);
    assert_eq!(parse.unwrap()["id"], Value::Null);
    assert_eq!(error_code(&s.handle_line(b"\xff\xfe")), -32700);
    for (message, id) in [
        (json!(42), Value::Null),
        (json!("ping"), Value::Null),
        (
            json!({ "jsonrpc": "1.0", "id": 1, "method": "ping" }),
            json!(1),
        ),
        (json!({ "id": 1, "method": "ping" }), json!(1)),
        (json!({ "jsonrpc": "2.0", "id": 1 }), json!(1)),
        (json!({ "jsonrpc": "2.0", "id": 1, "method": 5 }), json!(1)),
        (
            json!({ "jsonrpc": "2.0", "id": { "x": 1 }, "method": "ping" }),
            Value::Null,
        ),
        (
            json!({ "jsonrpc": "2.0", "id": null, "method": "ping" }),
            Value::Null,
        ),
        (json!([]), Value::Null),
    ] {
        let a = ask(&mut s, message.clone());
        assert_eq!(error_code(&a), -32600, "{message}");
        assert_eq!(a.unwrap()["id"], id, "{message}");
    }
    // Params that are not an object are the method's to refuse.
    let a = ask(&mut s, request(5, "ping", json!([1, 2])));
    assert_eq!(error_code(&a), -32602);
    // A batch: each request answered, the notification not, in order.
    let batch = json!([
        { "jsonrpc": "2.0", "id": 1, "method": "ping" },
        { "jsonrpc": "2.0", "method": "notifications/initialized" },
        { "jsonrpc": "2.0", "id": 2, "method": "nope" },
    ]);
    let a = ask(&mut s, batch).unwrap();
    let answers = a.as_array().unwrap();
    assert_eq!(answers.len(), 2);
    assert_eq!(answers[0]["id"], 1);
    assert_eq!(answers[1]["error"]["code"], -32601);
    let notes_only = json!([{ "jsonrpc": "2.0", "method": "notifications/initialized" }]);
    assert_eq!(ask(&mut s, notes_only), None);
}

#[test]
fn tools_call_needs_a_known_name_and_an_object_of_arguments() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = server(dir.path());
    let no_name = ask(&mut s, request(1, "tools/call", json!({ "arguments": {} })));
    assert_eq!(error_code(&no_name), -32602);
    let odd_args = ask(
        &mut s,
        request(
            1,
            "tools/call",
            json!({ "name": "status", "arguments": [1] }),
        ),
    );
    assert_eq!(error_code(&odd_args), -32602);
    let unknown = ask(
        &mut s,
        request(1, "tools/call", json!({ "name": "delete_history" })),
    );
    assert_eq!(error_code(&unknown), -32602);
    let message = unknown.unwrap()["error"]["message"]
        .as_str()
        .unwrap()
        .to_string();
    for name in NAMES {
        assert!(message.contains(name), "{message}");
    }
    // Arguments may be left out altogether.
    let a = ask(
        &mut s,
        request(1, "tools/call", json!({ "name": "status" })),
    )
    .unwrap();
    assert_eq!(a["result"]["isError"], false);
}

/// A tool that cannot answer says why, as a result the model reads and
/// can act on: never a protocol error, never an empty answer.
#[test]
fn a_tools_own_failure_is_a_result_marked_as_an_error_with_a_sentence() {
    let dir = tempfile::tempdir().unwrap();
    state(dir.path(), Some(2.0));
    let mut s = server(dir.path());
    for (tool, args, says) in [
        ("history", json!({ "span": "yesterday" }), "Cannot read"),
        ("history", json!({ "span": 24 }), "must be a string"),
        (
            "history",
            json!({ "from": "2026-10-05T20:00", "to": "2026-10-05T19:00" }),
            "must come before",
        ),
        (
            "history",
            json!({ "span": "1h", "from": "2026-10-05T18:00", "to": "2026-10-05T20:00" }),
            "not with both",
        ),
        ("history", json!({ "to": "2026-09-01T00:00" }), "seven days"),
        // Wholly ahead of now: cut to now, it would run backwards.
        (
            "history",
            json!({ "to": "2026-10-07T00:00", "span": "1h" }),
            "ahead of now",
        ),
        (
            "events",
            json!({ "from": "2026-10-06T09:00", "span": "2h" }),
            "ahead of now",
        ),
        (
            "speed_checks",
            json!({ "from": "2026-10-06T09:00" }),
            "must come before",
        ),
        ("history", json!({ "bucket": "7m" }), "1m, 5m, 10m"),
        (
            "events",
            json!({ "kinds": ["outage", "earthquake"] }),
            "outage, disruption",
        ),
        ("events", json!({ "kinds": 3 }), "a list of kinds"),
        ("report", json!({ "hours": 2 }), "1, 6 or 24"),
        (
            "report",
            json!({ "include_figures": "yes" }),
            "true or false",
        ),
        ("status", json!({ "verbose": true }), "takes no arguments"),
        ("speed_checks", json!({ "limit": 5 }), "from, span, to"),
    ] {
        let (error, text) = call(&mut s, tool, args.clone());
        assert!(error, "{tool} {args} was answered: {text}");
        assert!(text.contains(says), "{tool} {args}: {text}");
    }
}

#[test]
fn serve_answers_each_line_in_turn_and_stops_when_the_input_ends() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = server(dir.path());
    let mut input = String::new();
    for message in [
        request(1, "initialize", json!({ "protocolVersion": "2025-06-18" })),
        json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
        request(2, "tools/list", json!({})),
    ] {
        input.push_str(&message.to_string());
        input.push('\n');
    }
    // A line longer than the server reads is dropped, and said to be.
    input.push('"');
    input.push_str(&"x".repeat(MAX_LINE_BYTES));
    input.push_str("\"\r\n");
    // The last line needs no newline after it.
    input.push_str(&request(3, "ping", json!({})).to_string());
    let mut output = Vec::new();
    s.serve(&mut Cursor::new(input.into_bytes()), &mut output)
        .expect("served to the end");
    let text = String::from_utf8(output).unwrap();
    assert!(text.ends_with('\n'));
    let lines: Vec<Value> = text
        .lines()
        .map(|l| serde_json::from_str(l).expect("each line is one message"))
        .collect();
    assert_eq!(lines.len(), 4, "{text:.400}");
    assert_eq!(lines[0]["id"], 1);
    assert_eq!(lines[1]["id"], 2);
    assert_eq!(lines[2]["error"]["code"], -32700);
    assert_eq!(lines[3], json!({ "jsonrpc": "2.0", "id": 3, "result": {} }));
    // No input at all is a clean end.
    let mut output = Vec::new();
    s.serve(&mut Cursor::new(Vec::new()), &mut output).unwrap();
    assert!(output.is_empty());
}

/// A writer that remembers how much had been written at each flush.
#[derive(Default)]
struct Recorder {
    bytes: Vec<u8>,
    flushed_at: Vec<usize>,
}

impl std::io::Write for Recorder {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.bytes.extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.flushed_at.push(self.bytes.len());
        Ok(())
    }
}

/// A client sends a request and waits for its answer before the next, so
/// an answer held in a buffer is a client that hangs: every answer is
/// flushed as soon as its line is written.
#[test]
fn every_answer_is_flushed_the_moment_its_line_ends() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = server(dir.path());
    let input: String = [
        request(1, "initialize", json!({})),
        request(2, "ping", json!({})),
        json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
        request(3, "tools/list", json!({})),
    ]
    .iter()
    .map(|m| format!("{m}\n"))
    .collect();
    let mut out = Recorder::default();
    s.serve(&mut Cursor::new(input.into_bytes()), &mut out)
        .unwrap();
    let line_ends: Vec<usize> = out
        .bytes
        .iter()
        .enumerate()
        .filter(|(_, b)| **b == b'\n')
        .map(|(i, _)| i + 1)
        .collect();
    assert_eq!(line_ends.len(), 3);
    assert_eq!(out.flushed_at, line_ends);
}

// ---------------------------------------------------------------- tools

#[test]
fn status_says_what_the_tray_says_with_the_legs_the_apps_and_the_service() {
    let dir = tempfile::tempdir().unwrap();
    state(dir.path(), Some(2.0));
    let mut s = server(dir.path());
    let a = answer(&mut s, "status", json!({}));
    assert_eq!(a["as_of"], "2026-10-05T21:26:16+05:30");
    assert!(a["reading"].as_str().unwrap().starts_with("Live:"), "{a}");
    assert_eq!(a["headline"], "Your connection is fine \u{b7} 91");
    assert_eq!(a["index"], 91);
    assert_eq!(a["band"], "excellent");
    assert_eq!(a["pillars"].as_array().unwrap().len(), 3);
    assert_eq!(
        a["tray"],
        json!([
            "Your connection is fine",
            "Wi-Fi 2.4 ms",
            "Past router 4.1 ms"
        ]),
        "the sparkline is a picture, not words"
    );
    let legs: Vec<&str> = a["legs_last_30s"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l["leg"].as_str().unwrap())
        .collect();
    assert_eq!(legs, ["router", "past_router", "internet"]);
    assert_eq!(a["legs_last_30s"][0]["p50_ms"], 2.4);
    assert_eq!(a["legs_last_30s"][2]["loss_pct"], 1.0);
    assert_eq!(a["link"]["band"], "5 GHz");
    assert_eq!(a["link"]["signal"], "good");
    let now: Vec<&str> = a["now"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l.as_str().unwrap())
        .collect();
    assert!(
        now.iter().any(|l| l.contains("most of the line")),
        "{now:?}"
    );
    assert!(now.iter().any(|l| l.contains("9.9.9")), "{now:?}");
    // Every profile is answered or says why it is not.
    let apps = &a["apps_last_hour"];
    let count = |key: &str| apps[key].as_array().map_or(0, Vec::len);
    assert_eq!(
        count("answered") + count("not_answered"),
        hopsense_core::apps::spec().profiles.len()
    );
    // The newest check ran through the VPN, and says so.
    assert_eq!(a["last_speed_check"]["at"], "2026-10-05T21:15:00+05:30");
    assert_eq!(a["last_speed_check"]["through_vpn"], true);
    assert_eq!(a["last_speed_check"]["down_mbps"], 50.0);
    assert_eq!(a["last_speed_check"]["normal_down_mbps"], 300.0);
    assert_eq!(a["recent_notices"], json!(["Your speed is low"]));
    let service = a["service"].as_str().unwrap();
    assert!(service.starts_with("Reports to Example ISP's"), "{service}");
    assert!(service.contains("30 s ago"), "{service}");
    // Where it is enrolled, never said to be who provides the network: an
    // assistant gave the service's name as the provider past the router.
    assert!(
        service.contains("not necessarily who provides the network it is on"),
        "{service}"
    );
    // The network it is on, as every other answer names it.
    assert_eq!(a["network"]["id"], "n2");
    assert_eq!(a["network"]["current"], true);
    assert_eq!(a["network"]["link"], "wifi");
    // The per-app verdicts say what they read.
    let reads = a["apps_last_hour"]["reads"].as_str().unwrap();
    assert!(
        reads.starts_with("2026-10-05T20:26:00+05:30 to 2026-10-05T21:26:00+05:30"),
        "{reads}"
    );
    assert!(
        reads.contains("The index's Speed reads the last 3 hours"),
        "{reads}"
    );
    assert_eq!(a["versions"]["this_program"], AGENT_VERSION);
    // A device id and a dashboard link are keys, not facts about the line.
    let text = a.to_string();
    for secret in [
        "d_SECRET",
        "sink.example",
        "0123456789abcdef",
        "192.168.1.1",
    ] {
        assert!(!text.contains(secret), "{secret} reached the answer");
    }
}

/// A computer the sink removed (2026-10-09) measures on its own like any
/// unenrolled one; asked why nothing uploads, the answer says what the
/// panel says first.
#[test]
fn status_says_why_a_computer_the_sink_removed_uploads_nothing() {
    let dir = tempfile::tempdir().unwrap();
    state(dir.path(), None);
    let mut l = live(NOW - 2.0);
    l["upload"]["enrolled"] = json!(false);
    l["tray"]["enrolled"] = json!(false);
    l["upload"]["removed"] = json!({"at": LAST, "reason": "silent", "service": "Example ISP"});
    std::fs::write(
        dir.path().join("live.json"),
        serde_json::to_vec(&l).unwrap(),
    )
    .unwrap();
    let mut s = server(dir.path());
    let a = answer(&mut s, "status", json!({}));
    assert_eq!(
        a["service"],
        "Removed from Example ISP after a long time without contact. Connect it again with a \
         new code. Measures on its own: nothing is uploaded, and the history stays on this \
         computer."
    );
    // Unenrolled with nothing removed: as before.
    l["upload"]["removed"] = Value::Null;
    std::fs::write(
        dir.path().join("live.json"),
        serde_json::to_vec(&l).unwrap(),
    )
    .unwrap();
    let a = answer(&mut s, "status", json!({}));
    assert_eq!(
        a["service"],
        "Measures on its own: nothing is uploaded, and the history stays on this computer."
    );
}

/// Which DNS server fails, as the panel's (i) says it (2026-11-04): the
/// assistant is asked about this computer, so the public servers that
/// answer are among the facts.
#[test]
fn status_says_whose_dns_server_fails_and_which_public_ones_answer() {
    let dir = tempfile::tempdir().unwrap();
    state(dir.path(), Some(2.0));
    let mut l = live(NOW - 1.0);
    l["tray"]["lookups_failing_since"] = json!(NOW - 300.0);
    l["tray"]["lookups_cause"] = json!({
        "cause": "silent",
        "whose": "vpn",
        "resolver": "10.10.8.1",
        "public": ["1.1.1.1", "8.8.8.8"],
        "tunnel": "utun4\u{7}",
        "at": NOW - 30.0
    });
    std::fs::write(
        dir.path().join("live.json"),
        serde_json::to_vec(&l).unwrap(),
    )
    .unwrap();
    let mut s = server(dir.path());
    let a = answer(&mut s, "status", json!({}));
    let now: Vec<&str> = a["now"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l.as_str().unwrap())
        .collect();
    assert!(
        now.contains(
            &"Your VPN's DNS server isn't answering: most websites won't open (10.10.8.1)."
        ),
        "{now:?}"
    );
    assert!(
        now.contains(&"Public DNS answers from this computer: 1.1.1.1, 8.8.8.8."),
        "{now:?}"
    );
    assert!(
        now.contains(&"10.10.8.1 is reached through the VPN (utun4)."),
        "{now:?}"
    );
}

#[test]
fn status_says_a_stale_a_missing_and_an_unreadable_snapshot_in_words() {
    let dir = tempfile::tempdir().unwrap();
    state(dir.path(), Some(3600.0));
    let mut s = server(dir.path());
    let stale = answer(&mut s, "status", json!({}));
    let reading = stale["reading"].as_str().unwrap();
    assert!(
        reading.starts_with("Stale:") && reading.contains("1 h ago"),
        "{reading}"
    );
    assert_eq!(
        stale["index"],
        Value::Null,
        "an old index is not the line now"
    );
    assert_eq!(stale["legs_last_30s"], Value::Null);
    assert_eq!(
        stale["now"].as_array().map(Vec::len),
        Some(1),
        "only the update"
    );
    let service = stale["service"].as_str().unwrap();
    assert!(
        service.starts_with("Enrolled with Example ISP's"),
        "{service}"
    );

    std::fs::remove_file(dir.path().join("live.json")).unwrap();
    let missing = answer(&mut s, "status", json!({}));
    assert!(
        missing["reading"]
            .as_str()
            .unwrap()
            .starts_with("No live reading"),
        "{missing}"
    );

    std::fs::write(dir.path().join("live.json"), b"{ half").unwrap();
    let broken = answer(&mut s, "status", json!({}));
    assert!(
        broken["reading"]
            .as_str()
            .unwrap()
            .contains("not valid JSON"),
        "{broken}"
    );
}

#[test]
fn history_buckets_the_minutes_and_says_the_stretch_nobody_measured() {
    let dir = tempfile::tempdir().unwrap();
    state(dir.path(), Some(2.0));
    let mut s = server(dir.path());
    let a = answer(&mut s, "history", json!({ "span": "3h" }));
    assert_eq!(a["bucket"], "1m");
    assert_eq!(a["from"], "2026-10-05T18:26:16+05:30");
    let columns = a["columns"].as_array().unwrap();
    let rows = a["rows"].as_array().unwrap();
    assert!(
        rows.iter()
            .all(|r| r.as_array().unwrap().len() == columns.len())
    );
    assert_eq!(
        rows.len() as u64,
        a["coverage"]["measured_minutes"].as_u64().unwrap()
    );
    // The nap is a gap, and nothing in it is a row.
    let gaps = a["coverage"]["gaps"].as_array().unwrap();
    assert_eq!(gaps.len(), 1, "{gaps:?}");
    assert_eq!(gaps[0]["from"], "2026-10-05T19:25:00+05:30");
    assert_eq!(gaps[0]["lasted"], "40 min");
    let col = |name: &str| columns.iter().position(|c| c == name).unwrap();
    let first = &rows[0];
    assert_eq!(first[col("router_p50_ms")], 3.0);
    assert_eq!(first[col("router_p95_ms")], 6.0);
    assert_eq!(first[col("past_router_p50_ms")], 12.0);
    assert_eq!(first[col("internet_p95_ms")], 22.0);
    // 75 MB down in the minute's sixty seconds is ten megabits a second.
    assert_eq!(first[col("own_down_mbps")], 10.0);
    // Numbered by when the history first saw each: the café came first.
    assert_eq!(first[col("network")], "n2");

    // Hourly over the day: each row says how many minutes it holds, and
    // the café is its own network.
    let day = answer(&mut s, "history", json!({ "span": "24h", "bucket": "1h" }));
    let rows = day["rows"].as_array().unwrap();
    let held: u64 = rows.iter().map(|r| r[1].as_u64().unwrap()).sum();
    assert_eq!(held, day["coverage"]["measured_minutes"].as_u64().unwrap());
    let nets = day["networks"].as_array().unwrap();
    assert_eq!(nets.len(), 2);
    assert_eq!(
        (nets[0]["id"].as_str(), nets[0]["current"].as_bool()),
        (Some("n2"), Some(true))
    );
    assert_eq!(nets[1]["id"], "n1");
    assert_eq!(nets[1]["kind"], "a router with a public address");
    // From a day ago to the café, and the nap.
    assert_eq!(day["coverage"]["not_measured"], "21 h 28 min");
}

#[test]
fn a_bucket_too_fine_for_the_period_is_made_coarser_and_said() {
    let dir = tempfile::tempdir().unwrap();
    state(dir.path(), Some(2.0));
    let mut s = server(dir.path());
    let a = answer(&mut s, "history", json!({ "span": "7d", "bucket": "1m" }));
    assert_eq!(a["bucket"], "1h");
    assert!(a["notes"][0].as_str().unwrap().contains("180 rows"), "{a}");
    // Further back than the agent keeps is cut where it keeps, and said.
    let a = answer(&mut s, "history", json!({ "span": "30d" }));
    assert_eq!(a["from"], "2026-09-28T21:26:16+05:30");
    assert!(
        a["notes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n.as_str().unwrap().contains("keeps seven days")),
        "{a}"
    );
}

#[test]
fn events_are_newest_first_on_this_computers_clock_and_filtered_by_kind() {
    let dir = tempfile::tempdir().unwrap();
    state(dir.path(), Some(2.0));
    let mut s = server(dir.path());
    let a = answer(&mut s, "events", json!({}));
    let events = a["events"].as_array().unwrap();
    let starts: Vec<&str> = events
        .iter()
        .map(|e| e["start"].as_str().unwrap())
        .collect();
    let mut sorted = starts.clone();
    sorted.sort_unstable_by(|x, y| y.cmp(x));
    assert_eq!(starts, sorted, "newest first");
    let of = |kind: &str| events.iter().find(|e| e["kind"] == kind).unwrap();
    // Still open while the agent runs: how long so far.
    let lookups = of("dns-failing");
    assert_eq!(lookups["open"], "still going");
    assert_eq!(lookups["lasted"], "3 min 16 s so far");
    assert_eq!(lookups["leg"], Value::Null);
    let outage = events
        .iter()
        .find(|e| e["kind"] == "outage" && e["leg"] == "to the router")
        .unwrap();
    assert_eq!(outage["lasted"], "1 min 40 s");
    assert_eq!(outage["detail"], "router unreachable");
    // An end nobody saw is never a duration.
    let swept = events
        .iter()
        .find(|e| e["kind"] == "outage" && e["leg"] == "past the router")
        .unwrap();
    assert_eq!(swept["lasted"], Value::Null);
    assert_eq!(swept["end"], Value::Null);
    assert!(swept["open"].as_str().unwrap().contains("not seen"));
    assert_eq!(
        of("roam")["lasted"],
        Value::Null,
        "an instant has no length"
    );
    assert_eq!(of("away")["lasted"], "40 min");
    assert_eq!(a["by_kind"]["outage"], 2);

    let only = answer(&mut s, "events", json!({ "kinds": ["outage", "away"] }));
    let kinds: Vec<&str> = only["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["kind"].as_str().unwrap())
        .collect();
    assert_eq!(kinds, ["away", "outage", "outage"]);
    // One kind on its own is what was meant.
    let one = answer(&mut s, "events", json!({ "kinds": "roam" }));
    assert_eq!(one["found"], 1);

    // With the agent stopped, an open event is not called ongoing.
    std::fs::remove_file(dir.path().join("live.json")).unwrap();
    let a = answer(&mut s, "events", json!({ "kinds": ["dns-failing"] }));
    assert_eq!(a["events"][0]["open"], "the agent stopped before it ended");
    assert_eq!(a["events"][0]["lasted"], Value::Null);
}

#[test]
fn events_past_the_cap_list_the_newest_and_count_them_all() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("history.db")).unwrap();
    for k in 0..150 {
        let ts = LAST - 60 * k;
        let id = store
            .open_event(
                ts,
                "rate-drop",
                "warn",
                "local",
                "Tx rate dropped to 144 Mbps",
            )
            .unwrap();
        store.close_event(id, ts + 20).unwrap();
    }
    drop(store);
    let mut s = server(dir.path());
    let a = answer(&mut s, "events", json!({}));
    assert_eq!(a["found"], 150);
    assert_eq!(a["by_kind"]["rate-drop"], 150);
    let events = a["events"].as_array().unwrap();
    assert_eq!(events.len(), 100);
    assert_eq!(
        events[0]["start"], "2026-10-05T21:25:00+05:30",
        "the newest"
    );
    assert!(
        a["notes"][0]
            .as_str()
            .unwrap()
            .contains("50 of 150 are not listed: 50 rate-drop."),
        "{a}"
    );
}

/// Past the cap, outages and disruptions are kept and rate drops left out
/// first: over a week, 148 rate drops pushed every outage out of the
/// newest 100 (2026-10-06).
#[test]
fn events_past_the_cap_keep_outages_and_leave_out_rate_drops_first() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("history.db")).unwrap();
    let closed = |ts: i64, kind: &str| {
        let id = store.open_event(ts, kind, "warn", "wan", "d").unwrap();
        store.close_event(id, ts + 30).unwrap();
    };
    // Three outages and a disruption at the start of the day, two roams,
    // failed lookups, probes gone quiet, then a rate drop every minute of
    // the last two hours.
    for k in 0..3 {
        closed(LAST - 20 * 3600 + 600 * k, "outage");
    }
    closed(LAST - 19 * 3600, "disruption");
    closed(LAST - 18 * 3600, "roam");
    closed(LAST - 17 * 3600, "roam");
    closed(LAST - 16 * 3600, "dns-failing");
    closed(LAST - 15 * 3600, "gateway-quiet");
    closed(LAST - 15 * 3600 + 600, "gateway-quiet");
    for k in 0..120 {
        closed(LAST - 60 * k, "rate-drop");
    }
    drop(store);
    let mut s = server(dir.path());
    let a = answer(&mut s, "events", json!({}));
    assert_eq!(a["found"], 129);
    let events = a["events"].as_array().unwrap();
    assert_eq!(events.len(), 100);
    let listed = |kind: &str| events.iter().filter(|e| e["kind"] == kind).count();
    assert_eq!(
        (
            listed("outage"),
            listed("disruption"),
            listed("dns-failing"),
            listed("roam")
        ),
        (3, 1, 1, 2)
    );
    // The last kinds, newest first: the rate drops of the last hours
    // before the quiet probes of the morning.
    assert_eq!((listed("rate-drop"), listed("gateway-quiet")), (93, 0));
    let starts: Vec<&str> = events
        .iter()
        .map(|e| e["start"].as_str().unwrap())
        .collect();
    let mut sorted = starts.clone();
    sorted.sort_unstable_by(|x, y| y.cmp(x));
    assert_eq!(starts, sorted, "listed newest first");
    assert_eq!(events[0]["start"], "2026-10-05T21:25:00+05:30");
    assert!(
        a["notes"][0]
            .as_str()
            .unwrap()
            .contains("29 of 129 are not listed: 2 gateway-quiet, 27 rate-drop."),
        "{a}"
    );
    assert_eq!(a["by_kind"]["rate-drop"], 120, "counted, listed or not");

    // Failed lookups come next, and never at an outage's expense: ranked
    // with them, a week's 76 pushed out three (2026-10-06).
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("history.db")).unwrap();
    for (k, kind) in std::iter::repeat_n("outage", 3)
        .chain(std::iter::repeat_n("dns-failing", 110))
        .enumerate()
    {
        let ts = LAST - 20 * 3600 + 600 * k as i64;
        let id = store.open_event(ts, kind, "warn", "", "d").unwrap();
        store.close_event(id, ts + 30).unwrap();
    }
    drop(store);
    let a = answer(&mut server(dir.path()), "events", json!({}));
    let events = a["events"].as_array().unwrap();
    let outages = events.iter().filter(|e| e["kind"] == "outage").count();
    assert_eq!((events.len(), outages), (100, 3), "{a}");
}

/// Each event names the network it happened on, from the minute it
/// started in; `networks` says what each id is. An answer per network
/// had to place each event by time against `history` rows (2026-10-06).
#[test]
fn each_event_names_the_network_it_happened_on() {
    let dir = tempfile::tempdir().unwrap();
    state(dir.path(), Some(2.0));
    let home_from = LAST - 3 * 3600;
    let store = Store::open(&dir.path().join("history.db")).unwrap();
    // At the café, two minutes before leaving it.
    let id = store
        .open_event(
            home_from - 150,
            "disassociate",
            "warn",
            "local",
            "Wi-Fi dropped",
        )
        .unwrap();
    store.close_event(id, home_from - 140).unwrap();
    // The move home, said in the first minute stamped with it.
    let id = store
        .open_event(
            home_from + 5,
            "network-change",
            "ok",
            "local",
            "joined Wi-Fi",
        )
        .unwrap();
    store.close_event(id, home_from + 6).unwrap();
    // Long before any minute: no network is said rather than guessed.
    let id = store
        .open_event(
            LAST - 20 * 3600,
            "outage",
            "critical",
            "wan",
            "nothing answered",
        )
        .unwrap();
    store.close_event(id, LAST - 20 * 3600 + 60).unwrap();
    drop(store);
    let mut s = server(dir.path());
    let a = answer(&mut s, "events", json!({}));
    let events = a["events"].as_array().unwrap();
    let on = |kind: &str| -> Vec<Value> {
        events
            .iter()
            .filter(|e| e["kind"] == kind)
            .map(|e| e["network"].clone())
            .collect()
    };
    assert_eq!(on("disassociate"), [json!("n1")], "the café");
    assert_eq!(on("network-change"), [json!("n2")], "the network moved to");
    assert_eq!(on("roam"), [json!("n2")]);
    assert_eq!(on("away"), [Value::Null], "nothing was measured");
    // In the middle of the computer's nap: no minute within five minutes.
    assert_eq!(on("disruption"), [Value::Null]);
    assert_eq!(on("outage"), [json!("n2"), json!("n2"), Value::Null]);
    let nets = a["networks"].as_array().unwrap();
    assert_eq!(nets[0]["id"], "n2");
    assert_eq!(nets[0]["current"], true);
    assert_eq!(nets[0]["kind"], "a router");
    assert_eq!(nets[1]["id"], "n1");
    assert_eq!(nets[1]["events"], 1);
    let on_home = events.iter().filter(|e| e["network"] == "n2").count();
    assert_eq!(nets[0]["events"], on_home);
}

#[test]
fn speed_checks_name_why_a_check_failed_and_read_the_typical_speed_as_speed_does() {
    let dir = tempfile::tempdir().unwrap();
    state(dir.path(), Some(2.0));
    let mut s = server(dir.path());
    let a = answer(&mut s, "speed_checks", json!({}));
    assert_eq!(
        (&a["total"], &a["passed"], &a["failed"]),
        (&json!(5), &json!(4), &json!(1))
    );
    let checks = a["checks"].as_array().unwrap();
    assert_eq!(checks[0]["through_vpn"], true, "the newest first");
    let failed = &checks[1];
    assert_eq!(failed["ok"], false);
    assert_eq!(failed["failure"], "down:http-429");
    assert_eq!(
        failed["why"],
        "refused by the test server: too many checks from this address"
    );
    // The lower middle of 280, 281 and 282, and never the tunnel's 50.
    assert_eq!(a["typical"]["down_mbps"], 281.0);
    assert_eq!(a["typical"]["checks"], 3);
    assert_eq!(a["networks"][0]["public_address"], "203.0.\u{2026}");
    assert_eq!(a["networks"][0]["current"], true);
}

#[test]
fn report_gives_the_summary_words_and_the_figures_only_when_asked() {
    let dir = tempfile::tempdir().unwrap();
    state(dir.path(), Some(2.0));
    let mut s = server(dir.path());
    let a = answer(&mut s, "report", json!({}));
    assert_eq!(a["hours"], 1);
    assert_eq!(a["to"], "2026-10-05T21:26:00+05:30");
    assert!(a["fault"].is_string());
    for key in ["customer", "headline"] {
        assert!(!a[key].as_str().unwrap().is_empty(), "{key}");
    }
    assert!(a["evidence"].is_array() && a["caveats"].is_array());
    assert_eq!(a["figures"], Value::Null);
    assert_eq!(a["networks"], Value::Null);
    assert_eq!(a["now"]["index"], 91);
    let full = answer(
        &mut s,
        "report",
        json!({ "hours": 6, "include_figures": true }),
    );
    assert_eq!(full["hours"], 6);
    assert!(full["figures"]["minutes"]["measured"].as_u64().unwrap() > 100);
    assert_eq!(full["networks"][0]["public_address"], "203.0.\u{2026}");
    // The provider's support desk reads a report about the hour, not about
    // this computer's keys and links.
    let text = full.to_string();
    assert!(!text.contains("d_SECRET") && !text.contains("sink.example"));
}

/// An answer that would pass its bound keeps the newest rows that fit and
/// says how many older ones it left out.
#[test]
fn an_answer_past_its_bound_keeps_the_newest_rows_and_says_what_it_left_out() {
    let dir = tempfile::tempdir().unwrap();
    state(dir.path(), Some(2.0));
    let mut s = server(dir.path()).with_max_chars(6_000);
    let (error, text) = call(&mut s, "history", json!({ "span": "3h" }));
    assert!(!error, "{text}");
    assert!(text.chars().count() <= 6_000, "{}", text.chars().count());
    let a: Value = serde_json::from_str(&text).unwrap();
    let rows = a["rows"].as_array().unwrap();
    assert!(!rows.is_empty() && rows.len() < 139, "{}", rows.len());
    assert_eq!(
        rows.last().unwrap()[0],
        "2026-10-05T21:25:00+05:30",
        "the newest kept"
    );
    assert!(a["left_out"].as_str().unwrap().contains("oldest"), "{a}");
    let (error, text) = call(&mut s, "events", json!({}));
    assert!(!error && text.chars().count() <= 6_000);
    // An answer with nothing to leave out is refused rather than cut.
    let mut tiny = server(dir.path()).with_max_chars(100);
    let (error, text) = call(&mut tiny, "status", json!({}));
    assert!(error && text.contains("longer than"), "{text}");
}

/// The fullest answers the tools give stay within the bound with no help.
#[test]
fn the_fullest_answers_fit_the_bound_unaided() {
    let dir = tempfile::tempdir().unwrap();
    state(dir.path(), Some(2.0));
    let mut s = server(dir.path());
    for (tool, args) in every_call() {
        let (error, text) = call(&mut s, tool, args.clone());
        assert!(!error, "{tool} {args}: {text}");
        assert!(text.chars().count() <= MAX_TEXT_CHARS, "{tool} {args}");
        let v: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(v.get("left_out"), None, "{tool} {args} needed cutting");
    }
}

// ---------------------------------------------------------------- gates

/// A folder this process may not write to, for as long as it is held.
#[cfg(unix)]
struct Unwritable<'a>(&'a Path);

#[cfg(unix)]
impl<'a> Unwritable<'a> {
    fn new(dir: &'a Path) -> Unwritable<'a> {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o500)).unwrap();
        Unwritable(dir)
    }
}

#[cfg(unix)]
impl Drop for Unwritable<'_> {
    fn drop(&mut self) {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(self.0, std::fs::Permissions::from_mode(0o700));
    }
}

/// The gate: whatever is asked, the state directory is byte for byte what
/// it was, and no file appears in it. On Unix the folder is also made
/// unwritable while the tools run, because a file made and removed within
/// one call (the log a read-write open of the history creates and takes
/// away again as it closes) leaves nothing a comparison afterwards sees:
/// with that open this test passed, and only failed once creating it
/// failed. A process running as root writes regardless, and there only
/// the comparison holds.
#[test]
fn no_tool_changes_a_byte_of_the_state_directory() {
    let dir = tempfile::tempdir().unwrap();
    state(dir.path(), Some(2.0));
    let before = files(dir.path());
    assert!(before.contains_key("history.db") && before.contains_key("live.json"));
    #[cfg(unix)]
    let _unwritable = Unwritable::new(dir.path());
    let mut s = server(dir.path());
    ask(
        &mut s,
        request(1, "initialize", json!({ "protocolVersion": "2025-06-18" })),
    );
    ask(&mut s, request(2, "tools/list", json!({})));
    for (tool, args) in every_call() {
        let (error, text) = call(&mut s, tool, args.clone());
        assert!(!error, "{tool} {args}: {text}");
        assert!(!text.contains("cannot be read"), "{tool} {args}: {text}");
        assert_eq!(
            files(dir.path()),
            before,
            "{tool} {args} changed the folder"
        );
    }
}

/// The same beside a running agent: its database and its log are not
/// written, no file appears or goes, and the reader still sees the
/// minutes the agent has not folded into the database yet. The log's
/// shared index (`-shm`) is the one file every reader writes, a read mark
/// that holds no data.
#[test]
fn beside_a_running_agent_no_tool_writes_its_history_or_its_log() {
    let dir = tempfile::tempdir().unwrap();
    state(dir.path(), Some(2.0));
    let agent = Store::open(&dir.path().join("history.db")).unwrap();
    agent.put_minute(&minute(LAST + 60)).unwrap();
    let before = files(dir.path());
    assert!(before.contains_key("history.db-wal") && before.contains_key("history.db-shm"));
    let mut s = Server::new(dir.path(), || Now {
        t: NOW + 60.0,
        tz_offset_s: TZ,
    });
    for (tool, args) in every_call() {
        call(&mut s, tool, args.clone());
        let after = files(dir.path());
        assert_eq!(
            after.keys().collect::<Vec<_>>(),
            before.keys().collect::<Vec<_>>(),
            "{tool} {args}"
        );
        for (name, bytes) in &before {
            if name != "history.db-shm" {
                assert_eq!(&after[name], bytes, "{tool} {args} wrote {name}");
            }
        }
    }
    let a = answer(&mut s, "history", json!({ "span": "10m" }));
    let rows = a["rows"].as_array().unwrap();
    assert_eq!(
        rows.last().unwrap()[0],
        "2026-10-05T21:26:00+05:30",
        "the minute still in the agent's log was read"
    );
    drop(agent);
}

/// A computer with no agent on it, or a folder named wrongly: every tool
/// answers that nothing was measured, and the folder is not made.
#[test]
fn a_state_directory_that_does_not_exist_is_not_created() {
    let dir = tempfile::tempdir().unwrap();
    let absent = dir.path().join("never-ran");
    let mut s = server(&absent);
    for (tool, args) in every_call() {
        let (error, text) = call(&mut s, tool, args.clone());
        assert!(!error, "{tool} {args}: {text}");
        assert!(!absent.exists(), "{tool} created the state directory");
    }
    let a = answer(&mut s, "status", json!({}));
    assert!(
        a["reading"]
            .as_str()
            .unwrap()
            .starts_with("No live reading")
    );
    assert!(a["service"].as_str().unwrap().starts_with("No service"));
    let h = answer(&mut s, "history", json!({}));
    assert_eq!(h["rows"], json!([]));
    assert_eq!(h["coverage"]["not_measured"], "24 h");
    assert_eq!(h["notes"][0], "Nothing was measured in this period.");
    assert!(std::fs::read_dir(dir.path()).unwrap().next().is_none());
}

/// A fresh install: the history is there and holds nothing yet. Every
/// tool answers that nothing was measured, and the folder is not touched.
#[test]
fn an_empty_history_answers_that_nothing_was_measured_yet() {
    let dir = tempfile::tempdir().unwrap();
    drop(Store::open(&dir.path().join("history.db")).unwrap());
    let before = files(dir.path());
    let mut s = server(dir.path());
    for (tool, args) in every_call() {
        let (error, text) = call(&mut s, tool, args.clone());
        assert!(!error, "{tool} {args}: {text}");
    }
    assert_eq!(files(dir.path()), before);
    assert_eq!(answer(&mut s, "events", json!({}))["found"], 0);
    let checks = answer(&mut s, "speed_checks", json!({}));
    assert_eq!(checks["total"], 0);
    assert_eq!(checks.get("typical"), None);
    let status = answer(&mut s, "status", json!({}));
    assert_eq!(status.get("last_speed_check"), None);
    assert_eq!(status["apps_last_hour"]["answered"], json!([]));
    assert_eq!(
        status["apps_last_hour"]["not_answered"]
            .as_array()
            .map(Vec::len),
        Some(hopsense_core::apps::spec().profiles.len())
    );
}

/// A stored public address comes back as its first two parts in every
/// answer that names a network, and whole in none.
#[test]
fn a_stored_public_address_comes_back_masked() {
    let dir = tempfile::tempdir().unwrap();
    state(dir.path(), Some(2.0));
    let mut s = server(dir.path());
    let day = answer(&mut s, "history", json!({ "span": "24h" }));
    let masked: Vec<&str> = day["networks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n["public_address"].as_str().unwrap())
        .collect();
    assert_eq!(masked, ["203.0.\u{2026}", "2001:db8:\u{2026}"]);
    for (tool, args) in every_call() {
        let (_, text) = call(&mut s, tool, args.clone());
        for whole in ["203.0.113.45", "2001:db8:5:6::7", "113.45"] {
            assert!(!text.contains(whole), "{tool} {args} gave {whole}");
        }
    }
    assert_eq!(mask_public("203.0.113.45"), "203.0.\u{2026}");
    assert_eq!(mask_public(" ::ffff:198.51.100.7 "), "198.51.\u{2026}");
    assert_eq!(mask_public("2001:db8::1"), "2001:db8:\u{2026}");
    assert_eq!(mask_public("::1"), "::\u{2026}");
    assert_eq!(mask_public("not an address"), "\u{2026}");
}

#[test]
fn the_tool_names_are_the_tools() {
    let listed: Vec<String> = tools::list(PROTOCOL_VERSIONS[0])
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(listed, NAMES);
}

// ---------------------------------------------------------------- 2026-10-06

/// A network has one id in every answer and for every period: numbered by
/// when the history first saw it. Each answer used to number its own
/// networks by its own counts, and one `n3` was a cable network in a
/// history answer and a Wi-Fi one in a speed-check answer (2026-10-06).
#[test]
fn the_same_network_has_the_same_id_in_every_answer_and_every_period() {
    let dir = tempfile::tempdir().unwrap();
    state(dir.path(), Some(2.0));
    let mut s = server(dir.path());
    let id_of = |nets: &Value, current: bool| -> String {
        nets.as_array()
            .unwrap()
            .iter()
            .find(|n| n["current"].as_bool().unwrap_or(false) == current)
            .map(|n| n["id"].as_str().unwrap().to_string())
            .unwrap()
    };
    for span in ["3h", "24h", "7d"] {
        let h = answer(&mut s, "history", json!({ "span": span }));
        assert_eq!(id_of(&h["networks"], true), "n2", "{span}");
    }
    let day = answer(&mut s, "history", json!({ "span": "24h" }));
    assert_eq!(id_of(&day["networks"], false), "n1", "the café, first seen");
    let home = day["networks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["id"] == "n2")
        .unwrap()
        .clone();
    assert_eq!(home["first_seen"], "2026-10-05T18:25:00+05:30");
    assert_eq!(home["last_seen"], "2026-10-05T21:25:00+05:30");
    let checks = answer(&mut s, "speed_checks", json!({}));
    assert_eq!(id_of(&checks["networks"], true), "n2");
    assert_eq!(checks["typical"]["network"], "n2");
    assert!(
        checks["checks"]
            .as_array()
            .unwrap()
            .iter()
            .all(|c| c["network"] == "n2")
    );
    let report = answer(
        &mut s,
        "report",
        json!({ "hours": 24, "include_figures": true }),
    );
    assert_eq!(report["reads_network"], "n2");
    assert_eq!(id_of(&report["networks"], true), "n2");
    assert_eq!(id_of(&report["networks"], false), "n1");
    assert_eq!(answer(&mut s, "status", json!({}))["network"]["id"], "n2");
    // A network first seen later takes the next number and moves no other.
    let store = Store::open(&dir.path().join("history.db")).unwrap();
    let mut office = minute(LAST + 60);
    office.network.as_mut().unwrap().fingerprint = "0ff1ce0ff1ce0ff1".into();
    store.put_minute(&office).unwrap();
    drop(store);
    let mut later = Server::new(dir.path(), || Now {
        t: NOW + 120.0,
        tz_offset_s: TZ,
    });
    let h = answer(&mut later, "history", json!({ "span": "24h" }));
    let ids: Vec<&str> = h["networks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        ids,
        ["n2", "n1", "n3"],
        "most minutes first, each its own id"
    );
}

fn ids_of(a: &Value) -> Vec<String> {
    a["networks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n["id"].as_str().unwrap().to_string())
        .collect()
}

/// A network keeps its id when the days before it are pruned. Numbered
/// from the days kept, the network a computer was on was `n1` at 13:14
/// and `n7` at 18:46 (2026-10-06).
#[test]
fn a_network_keeps_its_id_when_the_days_before_it_are_pruned() {
    let dir = tempfile::tempdir().unwrap();
    state(dir.path(), Some(2.0));
    let mut s = server(dir.path());
    let before = answer(&mut s, "history", json!({ "span": "24h" }));
    assert_eq!(ids_of(&before), ["n2", "n1"], "home, then the café");
    // The café's minutes leave the seven days kept: the agent's prune,
    // with the cut at the first minute at home.
    let store = Store::open(&dir.path().join("history.db")).unwrap();
    let home_from = LAST - 3 * 3600;
    store.prune(7, 7, (home_from + 7 * 86_400) as f64).unwrap();
    let mut office = minute(LAST + 60);
    office.network.as_mut().unwrap().fingerprint = "0ff1ce0ff1ce0ff1".into();
    store.put_minute(&office).unwrap();
    drop(store);
    let mut later = Server::new(dir.path(), || Now {
        t: NOW + 120.0,
        tz_offset_s: TZ,
    });
    let after = answer(&mut later, "history", json!({ "span": "24h" }));
    assert_eq!(
        ids_of(&after),
        ["n2", "n3"],
        "home is still n2, and the café's n1 is not given to the office"
    );
}

/// A history the agent has not upgraded yet (stopped since an update, so
/// only a read-only reader has opened it) still names its networks: in
/// the order they were first seen, as before the numbers were stored.
#[test]
fn a_history_from_before_the_numbers_still_names_its_networks() {
    let dir = tempfile::tempdir().unwrap();
    let v1 = Path::new(env!("CARGO_MANIFEST_DIR")).join("../core/tests/fixtures/store-v1.sqlite");
    std::fs::copy(&v1, dir.path().join("history.db")).unwrap();
    let before = files(dir.path());
    // The fixture's minutes: 2025-09-08, 02:55 and 02:56 UTC.
    let mut s = Server::new(dir.path(), || Now {
        t: 1_757_300_400.0,
        tz_offset_s: 0,
    });
    let a = answer(&mut s, "history", json!({ "span": "1h" }));
    assert_eq!(ids_of(&a), ["n1"], "{a}");
    assert_eq!(files(dir.path()), before, "read, never upgraded");
}

/// A history from before the minutes carried whether they were watched
/// (store v3, 2026-10-08), as an agent that has not restarted since its
/// update leaves it: the report, which reads Reliability, answers from the
/// rows themselves and the file is left as it was.
#[test]
fn a_history_from_before_the_watched_column_is_read_and_left_as_it_was() {
    let dir = tempfile::tempdir().unwrap();
    let v2 = Path::new(env!("CARGO_MANIFEST_DIR")).join("../core/tests/fixtures/store-v2.sqlite");
    std::fs::copy(&v2, dir.path().join("history.db")).unwrap();
    let before = files(dir.path());
    let mut s = Server::new(dir.path(), || Now {
        t: 1_757_300_400.0,
        tz_offset_s: 0,
    });
    let a = answer(&mut s, "history", json!({ "span": "1h" }));
    assert_eq!(ids_of(&a), ["n1"], "{a}");
    let r = answer(
        &mut s,
        "report",
        json!({ "hours": 1, "include_figures": true }),
    );
    assert_eq!(r["hours"], 1, "{r}");
    assert_eq!(files(dir.path()), before, "read, never upgraded");
}

/// `status` says how the Speed figure was taken and what it is judged
/// against. Without it two assistants called a figure "stale" that was the
/// lower of two checks by rule, and one took this network's normal for
/// another network's (2026-10-06).
#[test]
fn status_says_how_the_speed_figure_was_taken_and_what_it_is_judged_against() {
    let dir = tempfile::tempdir().unwrap();
    state(dir.path(), Some(2.0));
    // Older checks on the same network, so it has a normal of its own.
    let store = Store::open(&dir.path().join("history.db")).unwrap();
    for (days, down) in [(2, 100.0), (3, 200.0), (4, 300.0)] {
        store
            .put_test(&check(LAST - days * 86_400, Some(down), None, None))
            .unwrap();
    }
    drop(store);
    let mut s = server(dir.path());
    let speed = answer(&mut s, "status", json!({}))["speed"].clone();
    // The checks of the last three hours: 281 and 282 (280 is older than
    // three hours, the failed one and the tunnel's do not count). Of two,
    // the lower.
    assert_eq!(speed["down_mbps"], 281.0);
    assert_eq!(speed["counts_for_the_index"], true);
    assert_eq!(
        speed["taken_from"],
        json!([
            { "at": "2026-10-05T20:25:00+05:30", "down_mbps": 282.0, "up_mbps": 56.4 },
            { "at": "2026-10-05T19:25:00+05:30", "down_mbps": 281.0, "up_mbps": 56.2 },
        ])
    );
    let rule = speed["rule"].as_str().unwrap();
    for words in [
        "lower middle",
        "at most 3",
        "last 3 hours",
        "Of two it is the lower",
    ] {
        assert!(rule.contains(words), "{words}: {rule}");
    }
    // Its normal: the 90th percentile by nearest rank of its six passed
    // checks outside a VPN, 100 200 280 281 282 300, which is 282.
    assert_eq!(speed["usual_down_mbps"], 282.0);
    let usual = speed["usual"].as_str().unwrap();
    assert!(
        usual.contains("its 6 passed checks outside any VPN over the last 7 days"),
        "{usual}"
    );
    assert!(usual.contains("under 60% of it"), "{usual}");
}

/// `status` takes Speed by the agent's own rule: a check that says its
/// Wi-Fi band counts while the link is on that band again, whatever band
/// changes came in between, and lists the checks it took (2026-11-15).
#[test]
fn status_counts_the_checks_made_on_the_band_the_link_is_on_now() {
    let dir = tempfile::tempdir().unwrap();
    state(dir.path(), Some(2.0));
    let store = Store::open(&dir.path().join("history.db")).unwrap();
    for (ts, down) in [(LAST - 7200, 281.0), (LAST - 3600, 282.0)] {
        let banded = TestRecord {
            band_mhz: Some(5180),
            ..check(ts, Some(down), None, None)
        };
        store.put_test(&banded).unwrap();
    }
    // To 2.4 GHz and back within two minutes, after both checks.
    for (ts, detail) in [
        (LAST - 300, "Moved to 2.4 GHz from 5 GHz"),
        (LAST - 200, "Moved to 5 GHz from 2.4 GHz"),
    ] {
        store
            .open_event(ts, "band-change", "info", "local", detail)
            .unwrap();
    }
    drop(store);
    let mut s = server(dir.path());
    let speed = answer(&mut s, "status", json!({}))["speed"].clone();
    assert_eq!(speed["down_mbps"], 281.0, "{speed}");
    assert_eq!(speed["counts_for_the_index"], true);
    assert_eq!(speed["taken_from"].as_array().unwrap().len(), 2, "{speed}");
    let rule = speed["rule"].as_str().unwrap();
    assert!(
        rule.contains("on the Wi-Fi band this computer is on now"),
        "{rule}"
    );

    // Still on 2.4 GHz: neither 5 GHz check speaks for it.
    let mut l = live(NOW - 2.0);
    l["link"]["band_mhz"] = json!(2437);
    std::fs::write(
        dir.path().join("live.json"),
        serde_json::to_vec(&l).unwrap(),
    )
    .unwrap();
    let mut s = server(dir.path());
    let speed = answer(&mut s, "status", json!({}))["speed"].clone();
    assert_eq!(speed["counts_for_the_index"], false, "{speed}");
    assert!(
        speed["taken_from"].as_array().unwrap().is_empty(),
        "{speed}"
    );
}

/// Measured through a VPN, the figure is the tunnel's, taken from the
/// checks through that same tunnel, as the agent takes it.
#[test]
fn status_takes_the_speed_figure_through_the_vpn_the_newest_check_used() {
    let dir = tempfile::tempdir().unwrap();
    state(dir.path(), Some(2.0));
    let mut l = live(NOW - 2.0);
    l["content"]["score_at"] = json!(LAST - 600);
    std::fs::write(
        dir.path().join("live.json"),
        serde_json::to_vec(&l).unwrap(),
    )
    .unwrap();
    let mut s = server(dir.path());
    let speed = answer(&mut s, "status", json!({}))["speed"].clone();
    assert_eq!(speed["down_mbps"], 50.0);
    assert_eq!(
        speed["counts_for_the_index"], false,
        "one check: shown, not counted"
    );
    assert_eq!(speed["taken_from"].as_array().unwrap().len(), 1);
    assert!(
        speed["rule"]
            .as_str()
            .unwrap()
            .contains("through the same VPN")
    );
    assert_eq!(
        speed.get("usual_down_mbps"),
        None,
        "too few to set a normal"
    );
}

// ---------------------------------------------------------------- run a check

/// A state directory with a running agent whose newest check is ten
/// minutes old, and a server that waits `wait` for its check.
fn running(dir: &Path, wait: std::time::Duration) -> Server {
    state(dir, Some(2.0));
    server(dir).with_check_wait(wait)
}

/// The agent's side of the panel's request, played by a thread: it takes
/// the request file, then does `then` with the request's time.
fn agent_takes_the_request(
    dir: &Path,
    then: impl FnOnce(&Path, f64) + Send + 'static,
) -> std::thread::JoinHandle<()> {
    let dir = dir.to_path_buf();
    std::thread::spawn(move || {
        let path = dir.join("panel-request.json");
        let started = std::time::Instant::now();
        while !path.exists() {
            assert!(started.elapsed().as_secs() < 10, "no request came");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let request: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(request["kind"], "content-check");
        std::fs::remove_file(&path).unwrap();
        then(&dir, request["t"].as_f64().unwrap());
    })
}

fn rewrite_live(dir: &Path, content: Value) {
    let mut l = live(NOW - 1.0);
    l["content"] = content;
    std::fs::write(dir.join("live.json"), serde_json::to_vec(&l).unwrap()).unwrap();
}

/// Decided 2026-10-06: a speed check can be asked for through the MCP
/// server. The tool leaves the panel's own request, the
/// agent runs the check, and the answer is the check.
#[test]
fn run_speed_check_leaves_the_panels_request_and_gives_the_check() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = running(dir.path(), std::time::Duration::from_secs(8));
    let agent = agent_takes_the_request(dir.path(), |dir, t| {
        assert_eq!(t, NOW, "asked at the moment of the call");
        let store = Store::open(&dir.join("history.db")).unwrap();
        let mut c = check(t as i64 + 20, Some(123.4), None, None);
        c.asked = true;
        store.put_test(&c).unwrap();
        drop(store);
        rewrite_live(
            dir,
            json!({ "running": false, "outcome": { "asked": t, "at": t + 21.0, "result": "ok" } }),
        );
    });
    let a = answer(&mut s, "run_speed_check", json!({}));
    agent.join().unwrap();
    assert_eq!(a["result"], "measured", "{a}");
    assert_eq!(a["check"]["down_mbps"], 123.4);
    assert_eq!(a["check"]["asked_by_person"], true);
    assert_eq!(a["check"]["network"], "n2");
    assert!(
        a["said"]
            .as_str()
            .unwrap()
            .starts_with("Measured: 123.4 Mbps down"),
        "{a}"
    );
}

/// The agent took the request and is waiting for the Wi-Fi to settle: the
/// answer says so after the wait, rather than pretending a result.
#[test]
fn run_speed_check_says_what_the_check_is_waiting_for() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = running(dir.path(), std::time::Duration::from_millis(800));
    let agent = agent_takes_the_request(dir.path(), |dir, t| {
        rewrite_live(
            dir,
            json!({ "running": false, "asked": t, "waiting_for": "settling" }),
        );
    });
    let a = answer(&mut s, "run_speed_check", json!({}));
    agent.join().unwrap();
    assert_eq!(a["result"], "waiting", "{a}");
    assert!(a["said"].as_str().unwrap().contains("settle"), "{a}");
    assert_eq!(a.get("check"), None);
}

/// Nothing took the request: said, and the request is the one file the
/// tool left. The agent drops a request older than ten minutes itself.
#[test]
fn run_speed_check_that_nothing_takes_says_so_and_leaves_only_its_request() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = running(dir.path(), std::time::Duration::from_millis(300));
    let before = files(dir.path());
    let a = answer(&mut s, "run_speed_check", json!({}));
    assert_eq!(a["result"], "not-taken", "{a}");
    let mut after = files(dir.path());
    let request: Value =
        serde_json::from_slice(&after.remove("panel-request.json").expect("the request")).unwrap();
    assert_eq!(request, json!({ "kind": "content-check", "t": NOW }));
    assert_eq!(after, before, "nothing else was written");
}

/// Within two minutes of a check, that check is the answer: another this
/// soon adds little, costs tens of megabytes and meets the speed service's
/// limit per address. No request is left.
#[test]
fn run_speed_check_gives_a_check_that_just_ran_instead_of_another() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = running(dir.path(), std::time::Duration::from_secs(5));
    let store = Store::open(&dir.path().join("history.db")).unwrap();
    store
        .put_test(&check(NOW as i64 - 30, Some(200.0), None, None))
        .unwrap();
    drop(store);
    let before = files(dir.path());
    let a = answer(&mut s, "run_speed_check", json!({}));
    assert_eq!(a["result"], "recent", "{a}");
    assert_eq!(a["check"]["down_mbps"], 200.0);
    assert!(a["said"].as_str().unwrap().contains("30 s ago"), "{a}");
    assert_eq!(files(dir.path()), before, "no request was left");
}

/// A failure with no words of its own (a reset, an empty answer) has the
/// spec's fallback, which is the word "failed": the answer read "The
/// check failed: failed." and "It failed: failed.".
#[test]
fn a_failed_check_without_words_of_its_own_is_not_said_to_fail_twice() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = running(dir.path(), std::time::Duration::from_secs(5));
    let store = Store::open(&dir.path().join("history.db")).unwrap();
    store
        .put_test(&check(NOW as i64 - 30, None, Some("down:reset"), None))
        .unwrap();
    drop(store);
    let a = answer(&mut s, "run_speed_check", json!({}));
    assert_eq!(a["result"], "recent", "{a}");
    assert!(a["said"].as_str().unwrap().ends_with(" It failed."), "{a}");

    for (failure, said) in [
        ("down:reset", "The check failed."),
        ("down:timeout", "The check failed: timed out."),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let mut s = running(dir.path(), std::time::Duration::from_secs(8));
        let agent = agent_takes_the_request(dir.path(), move |dir, t| {
            let store = Store::open(&dir.join("history.db")).unwrap();
            let mut c = check(t as i64 + 20, None, Some(failure), None);
            c.asked = true;
            store.put_test(&c).unwrap();
            drop(store);
            rewrite_live(
                dir,
                json!({ "running": false,
                        "outcome": { "asked": t, "at": t + 21.0, "result": "failed" } }),
            );
        });
        let a = answer(&mut s, "run_speed_check", json!({}));
        agent.join().unwrap();
        assert_eq!(a["result"], "failed", "{a}");
        assert_eq!(a["said"], said, "{a}");
    }
}

/// No running agent, or measuring paused: nothing is asked of anyone.
#[test]
fn run_speed_check_needs_a_running_agent_that_is_measuring() {
    let dir = tempfile::tempdir().unwrap();
    state(dir.path(), Some(3600.0));
    let mut s = server(dir.path()).with_check_wait(std::time::Duration::from_millis(100));
    let (error, text) = call(&mut s, "run_speed_check", json!({}));
    assert!(error && text.contains("not running"), "{text}");
    let mut l = live(NOW - 2.0);
    l["paused"] = json!(true);
    std::fs::write(
        dir.path().join("live.json"),
        serde_json::to_vec(&l).unwrap(),
    )
    .unwrap();
    let (error, text) = call(&mut s, "run_speed_check", json!({}));
    assert!(error && text.contains("paused"), "{text}");
    assert!(!dir.path().join("panel-request.json").exists());
    let (error, text) = call(&mut s, "run_speed_check", json!({ "now": true }));
    assert!(error && text.contains("takes no arguments"), "{text}");
}

/// This computer refusing every probe to the internet while the router
/// answers (verdict.json 1.21.0): `status` says the internet is not
/// measured and why, in the system's words, where it says a refused router.
#[test]
fn status_says_the_internet_is_not_measured_while_this_computer_refuses_its_probes() {
    let dir = tempfile::tempdir().unwrap();
    state(dir.path(), Some(2.0));
    let mut l = live(NOW - 1.0);
    l["tray"]["internet_blocked"] = json!("Operation not permitted (os error 1)");
    l["tray"]["index"] = Value::Null;
    std::fs::write(
        dir.path().join("live.json"),
        serde_json::to_vec(&l).unwrap(),
    )
    .unwrap();
    let mut s = server(dir.path());
    let a = answer(&mut s, "status", json!({}));
    let now: Vec<&str> = a["now"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l.as_str().unwrap())
        .collect();
    assert!(
        now.contains(
            &"This computer refuses the probes to the internet, so the internet is not \
              measured: Operation not permitted (os error 1)."
        ),
        "{now:?}"
    );
    // Without it, nothing is said.
    l["tray"]["internet_blocked"] = Value::Null;
    std::fs::write(
        dir.path().join("live.json"),
        serde_json::to_vec(&l).unwrap(),
    )
    .unwrap();
    let a = answer(&mut s, "status", json!({}));
    assert!(
        a["now"]
            .as_array()
            .unwrap()
            .iter()
            .all(|l| !l.as_str().unwrap().contains("to the internet, so")),
        "{a}"
    );
}

/// A row withdrawn because its sends were refused while the agent ran says
/// so in its detail, and the answer gives it no end and no length, as for
/// a row swept after a stop: every withdrawn form ends with one tail, and
/// the answer reads the tail, not one sentence.
#[test]
fn an_outage_withdrawn_while_the_agent_ran_has_no_length_and_keeps_its_reason() {
    let dir = tempfile::tempdir().unwrap();
    state(dir.path(), Some(2.0));
    let store = Store::open(&dir.path().join("history.db")).unwrap();
    let id = store
        .open_event(
            LAST - 1000,
            "outage",
            "critical",
            "local",
            "router unreachable",
        )
        .unwrap();
    let detail = format!("router unreachable{}", hopsense_core::leg::ENDED_REFUSED);
    store
        .close_event_with_detail(id, LAST - 980, &detail)
        .unwrap();
    drop(store);
    let mut s = server(dir.path());
    let a = answer(&mut s, "events", json!({ "kinds": ["outage"] }));
    let events = a["events"].as_array().unwrap();
    let withdrawn = events
        .iter()
        .find(|e| e["detail"] == detail.as_str())
        .expect("the withdrawn row");
    assert_eq!(withdrawn["lasted"], Value::Null, "{withdrawn}");
    assert_eq!(withdrawn["end"], Value::Null, "{withdrawn}");
    assert_eq!(withdrawn["open"], "its end was not seen");
    // The row swept after a stop, in the seam's words, reads the same.
    let swept = events
        .iter()
        .find(|e| e["leg"] == "past the router")
        .unwrap();
    assert_eq!(swept["lasted"], Value::Null);
    assert_eq!(swept["open"], "its end was not seen");
    // A row closed on a reply keeps its length.
    let seen = events
        .iter()
        .find(|e| e["detail"] == "router unreachable")
        .unwrap();
    assert_eq!(seen["lasted"], "1 min 40 s");
}

/// A route gone off Wi-Fi is asked for by its kind and listed with its
/// length, or, closed at a seam, with no length and its end not seen; it is
/// never an outage and never counted as one.
#[test]
fn a_lost_route_is_listed_as_its_own_kind_and_never_as_an_outage() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("history.db")).unwrap();
    let detail = crate::daemon::NO_ROUTE_DETAIL;
    let id = store
        .open_event(LAST - 3600, "no-route", "warn", "", detail)
        .unwrap();
    store.close_event(id, LAST - 3000).unwrap();
    let id = store
        .open_event(LAST - 1800, "no-route", "warn", "", detail)
        .unwrap();
    let unseen = format!("{detail}{}", hopsense_core::leg::ENDED_UNKNOWN);
    store
        .close_event_with_detail(id, LAST - 1700, &unseen)
        .unwrap();
    drop(store);
    let mut s = server(dir.path());
    let a = answer(&mut s, "events", json!({ "kinds": ["no-route"] }));
    let events = a["events"].as_array().unwrap();
    assert_eq!(events.len(), 2, "{a}");
    assert_eq!(events[0]["lasted"], Value::Null, "{a}");
    assert!(events[0]["open"].as_str().unwrap().contains("not seen"));
    assert_eq!(events[1]["lasted"], "10 min", "{a}");
    assert_eq!(events[1]["leg"], Value::Null);
    assert_eq!(events[1]["detail"], detail);
    let all = answer(&mut s, "events", json!({}));
    assert_eq!(all["by_kind"]["outage"], Value::Null, "{all}");
}

/// Part of the internet not answering is said in `status` while it holds,
/// with since when, and naming no network; it is asked for by its kind,
/// listed with its length, and never an outage.
#[test]
fn part_of_the_internet_not_answering_is_said_and_listed_as_its_own_kind() {
    let dir = tempfile::tempdir().unwrap();
    state(dir.path(), Some(2.0));
    let mut l = live(NOW - 1.0);
    l["tray"]["part_unreachable_since"] = json!(NOW - 300.0);
    std::fs::write(
        dir.path().join("live.json"),
        serde_json::to_vec(&l).unwrap(),
    )
    .unwrap();
    let store = Store::open(&dir.path().join("history.db")).unwrap();
    let detail = crate::tray::verdict::spec().part.event.clone();
    let id = store
        .open_event(LAST - 3600, "part-unreachable", "warn", "", &detail)
        .unwrap();
    store.close_event(id, LAST - 3000).unwrap();
    drop(store);
    let mut s = server(dir.path());
    let a = answer(&mut s, "status", json!({}));
    let now: Vec<&str> = a["now"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l.as_str().unwrap())
        .collect();
    let said: Vec<&&str> = now
        .iter()
        .filter(|l| l.starts_with("Part of the internet isn't answering, since "))
        .collect();
    assert_eq!(said.len(), 1, "{now:?}");
    for word in ["Cloudflare", "Google", "1.1.1.1"] {
        assert!(!said[0].contains(word), "{}", said[0]);
    }
    let a = answer(&mut s, "events", json!({ "kinds": ["part-unreachable"] }));
    let events = a["events"].as_array().unwrap();
    assert_eq!(events.len(), 1, "{a}");
    assert_eq!(events[0]["lasted"], "10 min", "{a}");
    assert_eq!(events[0]["leg"], Value::Null);
    assert_eq!(events[0]["detail"], detail.as_str());
    // Counted as itself, beside the store's two outages and not among them.
    let all = answer(&mut s, "events", json!({}));
    assert_eq!(all["by_kind"]["part-unreachable"], 1, "{all}");
    assert_eq!(all["by_kind"]["outage"], 2, "{all}");
}
