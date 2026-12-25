//! The golden vectors: every file under `spec/vectors/` is run against the
//! port and compared per the rules in `spec/README.md`. An unknown function
//! name fails the run, so coverage is enforced rather than hoped for.

use std::collections::HashMap;
use std::path::PathBuf;

use hopsense_core::bench::{Bench, Kind};
use hopsense_core::leg::{Call, LOCAL, LegArbiter, LegState, LegWatch, RecordingSink, WAN};
use hopsense_core::series::Stats;
use hopsense_core::store;
use serde_json::{Value, json};

fn vectors_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../spec/vectors")
}

/// One file per function the spec pins, and every one of them is answered
/// here: the run must find at least this many. A function added to the
/// spec only raises the count.
const MIN_VECTOR_FILES: usize = 29;

fn f(v: &Value, key: &str) -> Option<f64> {
    v.get(key).and_then(|x| x.as_f64())
}

fn compare(exp: &Value, got: &Value, tol: f64, path: &str) -> Result<(), String> {
    match (exp, got) {
        (Value::Null, Value::Null) => Ok(()),
        (Value::Number(a), Value::Number(b)) => {
            let (a, b) = (a.as_f64().unwrap(), b.as_f64().unwrap());
            if (a - b).abs() <= tol {
                Ok(())
            } else {
                Err(format!("{path}: expected {a}, got {b}"))
            }
        }
        (Value::Bool(a), Value::Bool(b)) if a == b => Ok(()),
        (Value::String(a), Value::String(b)) if a == b => Ok(()),
        (Value::Array(a), Value::Array(b)) => {
            if a.len() != b.len() {
                return Err(format!(
                    "{path}: expected {} elements, got {}",
                    a.len(),
                    b.len()
                ));
            }
            for (i, (x, y)) in a.iter().zip(b).enumerate() {
                compare(x, y, tol, &format!("{path}[{i}]"))?;
            }
            Ok(())
        }
        (Value::Object(a), Value::Object(b)) => {
            for (k, x) in a {
                let y = b
                    .get(k)
                    .ok_or_else(|| format!("{path}.{k}: missing in port output"))?;
                compare(x, y, tol, &format!("{path}.{k}"))?;
            }
            for k in b.keys() {
                if !a.contains_key(k) {
                    return Err(format!("{path}.{k}: extra key in port output"));
                }
            }
            Ok(())
        }
        _ => Err(format!("{path}: expected {exp}, got {got}")),
    }
}

/// One pure function call. Every name but the two store vectors, which
/// need core's `Store`, goes through the model's own JSON entry point, the
/// one the WebAssembly build exports, so these vectors pin what a browser
/// runs too. A name it does not know, or an input it cannot read, fails the
/// run.
fn call(function: &str, input: &Value) -> Value {
    match function {
        // Spec 1.2.0: what Reliability may charge. The rows are selected
        // with the store query's own bounds (`Store::unwatched`, whose SQL is
        // tested in store.rs) and the rule applied to them.
        "store.unwatched" => {
            let (seconds, now) = (f(input, "seconds").unwrap(), f(input, "now").unwrap());
            let mut rows: Vec<i64> = serde_json::from_value(input["minute_ts"].clone()).unwrap();
            rows.retain(|&ts| ts >= ((now - seconds) as i64) - 60 && ts <= now as i64);
            rows.sort_unstable();
            let gaps = store::unwatched_of(&rows, seconds, now);
            json!(gaps.iter().map(|&(a, b)| json!([a, b])).collect::<Vec<_>>())
        }
        // Driven through a real in-memory store, as the reference drives its
        // own, so the event query is tested along with the rule.
        "store.outage_stats" => {
            let st = store::Store::open_in_memory().unwrap();
            let events: Vec<(i64, Option<i64>, String)> =
                serde_json::from_value(input["events"].clone()).unwrap();
            for (ts, ended, kind) in &events {
                let id = st.open_event(*ts, kind, "warn", "wan", "vector").unwrap();
                if let Some(e) = ended {
                    st.close_event(id, *e).unwrap();
                }
            }
            let gaps: Vec<(f64, f64)> = serde_json::from_value(input["unwatched"].clone()).unwrap();
            let o = st
                .outage_stats(
                    f(input, "seconds").unwrap(),
                    f(input, "now").unwrap(),
                    &gaps,
                )
                .unwrap();
            json!([o.outage_fraction, o.disruptions, o.disruption_fraction])
        }
        other => {
            let got = hopsense_model::json::call(other, input);
            if let Some(e) = got.get("error") {
                panic!("the model cannot answer vector function {other}: {e}");
            }
            got
        }
    }
}

/// The stateful machines, one instance per case.
enum Machine {
    Bench(Bench),
    Watch(LegWatch),
    // Boxed: the arbiter carries its wording, and is several times the
    // size of the other two.
    Arbiter(Box<LegArbiter>, RecordingSink),
}

fn init(function: &str, init: &Value) -> Machine {
    match function {
        "bench.evaluate" => {
            let pool: Vec<(String, String, String)> =
                serde_json::from_value(init["pool"].clone()).unwrap();
            let pool: Vec<(String, Kind, String)> = pool
                .into_iter()
                .map(|(k, kind, t)| {
                    (
                        k,
                        if kind == "icmp" {
                            Kind::Icmp
                        } else {
                            Kind::Tcp
                        },
                        t,
                    )
                })
                .collect();
            Machine::Bench(Bench::new(&pool))
        }
        "leg.leg_watch" => Machine::Watch(LegWatch::new()),
        "leg.arbiter" => {
            let leg = init["leg"].as_str().unwrap_or("wan");
            Machine::Arbiter(
                Box::new(LegArbiter::new(if leg == "local" { LOCAL } else { WAN })),
                RecordingSink::default(),
            )
        }
        other => panic!("no stateful dispatch for {other}"),
    }
}

fn call_json(c: &Call) -> Value {
    match c {
        Call::OpenEvent {
            id,
            ts,
            kind,
            severity,
            leg,
            detail,
        } => {
            json!({"fn": "open_event", "args": [ts, kind, severity, leg, detail], "returns": id})
        }
        Call::CloseEvent { event_id, ended_ts } => {
            json!({"fn": "close_event", "args": [event_id, ended_ts]})
        }
        // Not reachable from any vector: `withdraw` is the agent's own rule
        // for a hole in the loop and the reference implementation has no
        // equivalent, so no generated case can produce one. It is rendered
        // anyway so that a case which one day does produces a diff and not
        // a panic.
        Call::WithdrawEvent {
            event_id,
            ended_ts,
            detail,
        } => json!({"fn": "withdraw_event", "args": [event_id, ended_ts, detail]}),
        Call::Notify {
            summary,
            body,
            urgent,
        } => json!({"fn": "notify", "args": [summary, body, urgent]}),
    }
}

fn step(m: &mut Machine, input: &Value) -> Value {
    match m {
        Machine::Bench(b) => {
            let now = f(input, "now").unwrap();
            let mut changes = if input.get("op").and_then(|o| o.as_str()) == Some("seat") {
                // `_seat` driven directly: the vectors set up flapping and
                // quarantine this way before evaluating.
                let key = input["key"].as_str().unwrap();
                let active = input["active"].as_bool().unwrap();
                b.seat_key(key, now, active).into_iter().collect::<Vec<_>>()
            } else {
                // A null entry is an instrument with nothing to judge, which
                // `penalty` reads exactly like a missing one.
                let raw: HashMap<String, Option<Stats>> =
                    serde_json::from_value(input["stats_by_key"].clone()).unwrap();
                let stats_by_key: HashMap<String, Stats> = raw
                    .into_iter()
                    .filter_map(|(k, v)| v.map(|s| (k, s)))
                    .collect();
                b.evaluate(now, &stats_by_key)
            };
            changes.sort();
            let pending: HashMap<&str, u32> = b
                .instruments
                .iter()
                .map(|i| (i.key.as_str(), i.pending_wins))
                .collect();
            let until: HashMap<&str, f64> = b
                .instruments
                .iter()
                .map(|i| (i.key.as_str(), i.quarantined_until))
                .collect();
            json!({
                "actives": b.active_keys(),
                "changes": changes,
                "pending_wins": pending,
                "quarantined": b.quarantined_keys(now),
                "quarantined_until": until,
            })
        }
        Machine::Watch(w) => {
            let state: LegState = serde_json::from_value(input["state"].clone()).unwrap();
            let mv = w.sample(&state, f(input, "now").unwrap());
            json!({
                "move": mv,
                "down_since": w.down_since,
                "run_since": w.run_since,
                "lost": w.lost,
                "blip": w.blip.map(|(a, b)| json!([a, b])),
            })
        }
        Machine::Arbiter(a, sink) => {
            let now = f(input, "now").unwrap();
            let beyond_ok = input
                .get("beyond_ok")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            match input["op"].as_str().unwrap() {
                "down" => a.down(now, beyond_ok, f(input, "since"), sink),
                "tick" => a.tick(now, beyond_ok, sink),
                "up" => a.up(now, sink),
                other => panic!("unknown arbiter op {other}"),
            }
            let calls: Vec<Value> = std::mem::take(&mut sink.calls)
                .iter()
                .map(call_json)
                .collect();
            json!({
                "calls": calls,
                "event_id": a.event_id,
                "kind": a.kind,
                "notified": a.notified,
                "notify_at": a.notify_at,
                "real_outage": a.real_outage(),
            })
        }
    }
}

/// Append the implicit `false` load flag to two-element samples.
fn normalise_samples(v: &mut Value) {
    if let Value::Array(items) = v {
        let is_sample = items.len() == 2
            && items[0].is_number()
            && (items[1].is_number() || items[1].is_null());
        if is_sample {
            items.push(Value::Bool(false));
            return;
        }
        for it in items {
            normalise_samples(it);
        }
    }
}

#[test]
fn golden_vectors() {
    let dir = vectors_dir();
    // The vectors live in this tree, beside the test. A directory that is
    // missing, unreadable or short of files is a failure, never a run with
    // nothing to check.
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("no vectors under {}: {e}", dir.display()))
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .collect();
    files.sort();
    assert!(
        files.len() >= MIN_VECTOR_FILES,
        "{} vector files under {}; the spec pins at least {MIN_VECTOR_FILES} functions",
        files.len(),
        dir.display()
    );
    let mut total = 0usize;
    let mut failures: Vec<String> = Vec::new();
    let mut per_file: Vec<String> = Vec::new();
    for file in &files {
        let before = total;
        let text = std::fs::read_to_string(file).unwrap();
        let doc: Value = serde_json::from_str(&text).unwrap();
        let function = doc["function"].as_str().unwrap().to_string();
        let tol = doc
            .get("tolerance")
            .and_then(|t| t.as_f64())
            .unwrap_or(1e-6);
        for case in doc["cases"].as_array().unwrap() {
            let name = case["name"].as_str().unwrap_or("?");
            if let Some(steps) = case.get("steps") {
                let mut m = init(&function, case.get("init").unwrap_or(&Value::Null));
                for (i, st) in steps.as_array().unwrap().iter().enumerate() {
                    total += 1;
                    let got = step(&mut m, &st["input"]);
                    if let Err(e) = compare(&st["expected"], &got, tol, "") {
                        failures.push(format!("{function} / {name} / step {i}: {e}\n   got {got}"));
                    }
                }
            } else {
                total += 1;
                let got = call(&function, &case["input"]);
                let mut expected = case["expected"].clone();
                if function == "series.split_by_load" {
                    // The reference passes tuples through unchanged, so a
                    // two-element sample stays two elements; the port always
                    // writes the load flag. Same meaning (idle), same test.
                    normalise_samples(&mut expected);
                }
                if let Err(e) = compare(&expected, &got, tol, "") {
                    failures.push(format!("{function} / {name}: {e}\n   got {got}"));
                }
            }
        }
        per_file.push(format!("  {function}: {}", total - before));
    }
    eprintln!(
        "golden vectors: {} files, {} cases/steps, {} failures\n{}",
        files.len(),
        total,
        failures.len(),
        per_file.join("\n")
    );
    if !failures.is_empty() {
        panic!(
            "{} vector failures:\n{}",
            failures.len(),
            failures.join("\n")
        );
    }
}
