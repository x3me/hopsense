//! The web check's session rules (`hopsense_model::check`) over any input a
//! page could send, through the JSON entry point the WebAssembly build
//! exports: never a panic (a trap in the browser), and on every session
//! the rules can read, the invariants a figure wrong in direction would
//! break (an invariant test for every derived number, a fuzz target for
//! every parser). The generic fuzz
//! (`json_fuzz.rs`) shapes its inputs from the vectors' first case and so
//! rarely builds a session that decodes; these are built in the session's
//! own shape, with hostile numbers mixed in.

use hopsense_core::probe::tcp::RETRANSMIT_MARGIN_MS;
use hopsense_model::json::call;
use proptest::prelude::*;
use proptest::test_runner::{Config, TestRunner};
use serde_json::{Map, Value, json};

const TARGETS: [&str; 5] = [
    "cloudflare-1111",
    "cloudflare-1001",
    "google-dns",
    "cloudflare-trace",
    "elsewhere",
];

/// The check's own words, from the spec.
fn check_words() -> Value {
    let v: Value = serde_json::from_str(include_str!("../../spec/verdict.json")).unwrap();
    v["check"].clone()
}

fn plan() -> Value {
    call("check.plan", &json!({}))
}

#[test]
fn the_checks_retransmit_margin_is_the_agents_tcp_margin() {
    assert_eq!(
        plan()["sampler"]["retransmit_margin_s"].as_f64(),
        Some(RETRANSMIT_MARGIN_MS / 1000.0)
    );
}

fn rtt() -> BoxedStrategy<Value> {
    prop_oneof![
        3 => (0.5..80.0f64).prop_map(Value::from),
        2 => (80.0..2600.0f64).prop_map(Value::from),
        2 => Just(Value::Null),
        1 => prop::sample::select(vec![0.0, 900.0, 2250.0, 2250.5, 1e9, f64::MAX])
            .prop_map(Value::from),
    ]
    .boxed()
}

/// One target's samples: mostly every half second, sometimes with a jump
/// (a seam) or a time from anywhere.
fn samples() -> BoxedStrategy<Value> {
    prop::collection::vec(
        (
            prop_oneof![8 => 0.4..0.6f64, 1 => 5.0..30.0f64, 1 => -1e6..1e6f64],
            rtt(),
            any::<bool>(),
        ),
        0..60,
    )
    .prop_map(|steps| {
        let mut t = 0.0;
        Value::Array(
            steps
                .into_iter()
                .map(|(dt, rtt, loaded)| {
                    t += dt;
                    json!([t, rtt, loaded])
                })
                .collect(),
        )
    })
    .boxed()
}

fn stream() -> BoxedStrategy<Value> {
    (
        prop_oneof![4 => 0u64..50_000_000, 1 => Just(0u64), 1 => any::<u64>()],
        prop_oneof![8 => 0.0..100.0f64, 1 => -1e12..1e12f64],
        prop_oneof![8 => 0.0..20.0f64, 1 => 0.0..1e12f64],
        prop_oneof![5 => Just(true), 1 => Just(false)],
    )
        .prop_map(|(bytes, start, secs, ok)| {
            json!({"bytes": bytes, "start_s": start, "end_s": start + secs, "ok": ok, "status": 200})
        })
        .boxed()
}

fn session() -> BoxedStrategy<Value> {
    (
        prop::collection::btree_map(prop::sample::select(TARGETS.to_vec()), samples(), 0..5),
        prop::collection::btree_map(
            prop::sample::select(TARGETS.to_vec()),
            prop_oneof![9 => 0u64..200, 1 => any::<u64>()],
            0..5,
        ),
        prop_oneof![8 => 0.0..4000.0f64, 1 => 0.0..1e9f64],
        prop_oneof![
            1 => Just(Value::Null),
            3 => prop::collection::vec(stream(), 0..6).prop_map(|s| json!({"streams": s})),
        ],
        prop_oneof![
            1 => Just(Value::Null),
            3 => prop::collection::vec(prop::collection::vec(stream(), 0..3), 0..5)
                .prop_map(|r| json!({"rounds": r})),
        ],
        prop_oneof![
            2 => Just(Value::Null),
            1 => prop::sample::select(vec!["down:http-429", "up:timeout", "down:reset", "nonsense"])
                .prop_map(Value::from),
            1 => "[a-z:-]{0,12}".prop_map(Value::from),
        ],
        // One thing in ten sessions the rules cannot read, so most of them
        // reach the rules and the rest are proven to answer an error.
        0u8..30,
    )
        .prop_map(|(samples, refused, watched_s, down, up, failure, poison)| {
            let samples: Map<String, Value> = samples
                .into_iter()
                .map(|(k, v)| (k.to_string(), v))
                .collect();
            let refused: Map<String, Value> = refused
                .into_iter()
                .map(|(k, v)| (k.to_string(), json!(v)))
                .collect();
            let mut input = json!({
                "samples": samples, "refused": refused, "watched_s": watched_s,
                "down": down, "up": up, "failure": failure,
            });
            match poison {
                0 => {
                    if let Some(list) = input["samples"]
                        .as_object_mut()
                        .and_then(|m| m.values_mut().next())
                    {
                        if let Some(first) = list.as_array_mut().and_then(|l| l.first_mut()) {
                            first[1] = json!(-1.0);
                        }
                    }
                }
                1 => input["watched_s"] = json!(-1.0),
                2 => {
                    input["down"] = json!({"streams": [
                        {"bytes": 1, "start_s": 5.0, "end_s": 4.0, "ok": true}
                    ]})
                }
                _ => {}
            }
            input
        })
        .boxed()
}

/// What must hold of every session the rules can read.
fn holds(input: &Value, s: &Value) -> Result<(), String> {
    let words = check_words();
    let num = |v: &Value| v.as_f64();
    let samples: Vec<&Value> = input["samples"]
        .as_object()
        .unwrap()
        .values()
        .flat_map(|l| l.as_array().unwrap())
        .collect();
    let profiles = hopsense_model::apps::spec().profiles.len();
    let min_basis_samples = plan()["coverage"]["min_basis_samples"].as_u64().unwrap() as usize;
    let margin_ms = plan()["sampler"]["retransmit_margin_s"].as_f64().unwrap() * 1000.0;
    let lost_after_ms =
        hopsense_model::series::pending_grace_s(plan()["sampler"]["interval_s"].as_f64().unwrap())
            * 1000.0;

    // Unclassified: on a target with fewer than `min_basis_samples` idle
    // answers inside the lost-after bound, an idle answer at or past the
    // margin cannot be judged, so it leaves the samples, neither latency
    // nor loss, as the agent's TCP instrument records an unknown handshake.
    let unclassified: usize = input["samples"]
        .as_object()
        .unwrap()
        .values()
        .map(|list| {
            let standing: Vec<f64> = list
                .as_array()
                .unwrap()
                .iter()
                .filter(|e| !e[2].as_bool().unwrap_or(false))
                .filter_map(|e| e[1].as_f64())
                .filter(|r| *r <= lost_after_ms)
                .collect();
            if standing.len() < min_basis_samples {
                standing.iter().filter(|r| **r >= margin_ms).count()
            } else {
                0
            }
        })
        .sum();

    // The score: an index exactly when the case is past the measuring
    // floor, which needs a round trip measured; banded by it. Every sample
    // is counted but the unclassified.
    let count = s["internet"]["count"].as_u64().ok_or("internet.count")?;
    if count as usize != samples.len() - unclassified {
        return Err(format!(
            "{count} samples counted of {}, {unclassified} unclassified",
            samples.len()
        ));
    }
    let case = s["case"].as_str().ok_or("case")?;
    let scoreless = matches!(case, "measuring" | "unreachable" | "blocked");
    match s["index"].as_i64() {
        Some(i) if (0..=100).contains(&i) && !scoreless => {}
        Some(i) => return Err(format!("index {i} beside {case}")),
        None if !scoreless => return Err(format!("no index beside {case}")),
        None => {}
    }
    if (s["band"] == "unknown") != s["index"].is_null() {
        return Err(format!("band {} for index {}", s["band"], s["index"]));
    }
    if s["responsiveness"].is_null() != (count == 0) {
        return Err("responsiveness without a round trip, or none with one".into());
    }
    if let Some(r) = num(&s["responsiveness"]) {
        if !(0.0..=100.0).contains(&r) {
            return Err(format!("responsiveness {r}"));
        }
    }
    if let Some(loss) = num(&s["internet"]["loss"]) {
        if !(0.0..=1.0).contains(&loss) {
            return Err(format!("loss {loss}"));
        }
    }
    // Never a gain under load, never a negative rate.
    for key in ["bufferbloat_ms", "down_mbps", "up_mbps", "lag_ms", "speed"] {
        if let Some(v) = num(&s[key]) {
            if v < 0.0 || !v.is_finite() {
                return Err(format!("{key} {v}"));
            }
        }
    }
    for half in ["idle", "loaded"] {
        if !s[half].is_null()
            && (s[half]["count"].as_u64().unwrap_or(0) as usize) < min_basis_samples
        {
            return Err(format!("{half} shown under {min_basis_samples} samples"));
        }
    }
    if s["route_line"].is_null() != s["internet"]["p50"].is_null() {
        return Err("a route line without a round trip, or none with one".into());
    }
    // The all-lost anchor scores Responsiveness and is never shown as Lag.
    if s["lag_ms"].is_null() != s["internet"]["p50"].is_null() {
        return Err("a lag shown without a reply, or none with one".into());
    }
    // Nothing sampled is nothing watched.
    if count == 0 && !s["reliability_words"].is_null() {
        return Err("a reliability line over nothing sampled".into());
    }
    // A dropout needs two lost probes: those lost as sent, and the answers
    // the rules read as lost. `lost` here is an upper bound on what
    // `timed()` would actually call lost, never a shortfall, so the
    // "dropouts ≤ lost/2" check below can only loosen, never tighten: a
    // session `timed()` scored correctly can never fail it. A sample
    // counts as possibly lost if its raw `rtt` is null, past the
    // lost-after bound (`timed()`'s own unconditional rule), or — for a
    // target with at least `min_basis_samples` idle answers — at or above
    // that target's *minimum* idle answer plus the retransmit margin.
    // `timed()`'s real rule compares against the target's idle *median*
    // (of the answers the lost-after bound left standing), which is never
    // below that set's minimum (`round::median` returns one sorted
    // element, or the mean of two, either way ≥ the first), and the
    // minimum over every raw idle answer is in turn ≤ the minimum over
    // that narrower, already-filtered set — so every answer the real rule
    // reclassifies already sits at or above this looser floor too. This
    // bound can only call a sample lost that `timed()` would not, never
    // the reverse. (`internet.loss` was the earlier, wrong way to recover
    // this count: it is `merged_stats`' mean of each target's own loss
    // fraction, which only matches a pooled lost/total when every target
    // carries the same number of samples.)
    let lost: u64 = input["samples"]
        .as_object()
        .unwrap()
        .values()
        .map(|list| {
            let list = list.as_array().unwrap();
            let idle = |e: &&Value| !e[2].as_bool().unwrap_or(false);
            let idle_rtts: Vec<f64> = list
                .iter()
                .filter(idle)
                .filter_map(|e| e[1].as_f64())
                .collect();
            let idle_enough = idle_rtts.len() >= min_basis_samples;
            let retransmit_floor =
                idle_rtts.iter().copied().fold(f64::INFINITY, f64::min) + margin_ms;
            list.iter()
                .filter(|e| match e[1].as_f64() {
                    None => true,
                    Some(r) => {
                        r > lost_after_ms || (idle_enough && idle(e) && r >= retransmit_floor)
                    }
                })
                .count() as u64
        })
        .sum();
    if s["dropouts"].as_u64().unwrap_or(u64::MAX) > lost / 2 {
        return Err(format!("{} dropouts from {lost} lost", s["dropouts"]));
    }
    // One entry per profile, each with one sentence.
    let verdicts = s["verdicts"].as_array().ok_or("verdicts")?;
    if verdicts.len() != profiles {
        return Err(format!(
            "{} verdicts for {profiles} profiles",
            verdicts.len()
        ));
    }
    for v in verdicts {
        if v["because"].is_null() == v["withheld_text"].is_null() {
            return Err(format!(
                "{}: one sentence, never both or neither",
                v["profile"]
            ));
        }
        if v["level"].is_null() != v["because"].is_null() {
            return Err(format!("{}: a level without its evidence", v["profile"]));
        }
        if v["level"].is_null() != v["sentence"].is_null() {
            return Err(format!("{}: a level without its sentence", v["profile"]));
        }
        if !v["level"].is_null()
            && (v["samples"].as_u64().unwrap_or(0) as usize) < min_basis_samples
        {
            return Err(format!(
                "{}: decided under {min_basis_samples} samples",
                v["profile"]
            ));
        }
    }
    // The headline is its case's own sentence.
    let headline = s["headline"].as_str().ok_or("headline")?;
    let said = match case {
        "measuring" | "unreachable" | "blocked" | "degraded" | "healthy" => words[case] == headline,
        "speed_low" => headline.starts_with("Your speed is low: "),
        "speed_low_upload" => headline.starts_with("Your upload is low: "),
        _ => false,
    };
    if !said {
        return Err(format!("headline {headline:?} for case {case}"));
    }
    // `blocked` and `unreachable` are exactly the rule: ten or more probes
    // made (samples plus refusals), nothing answered on the round trip (an
    // unclassified answer is an answer), split only by whether a transfer
    // crossed.
    let min = min_basis_samples as u64;
    let refused_total = input["refused"]
        .as_object()
        .map(|m| {
            m.values()
                .filter_map(Value::as_u64)
                .fold(0u64, u64::saturating_add)
        })
        .unwrap_or(0);
    let made = (samples.len() as u64).saturating_add(refused_total);
    let nothing_answered = s["internet"]["p50"].is_null() && unclassified == 0;
    let crossed = !s["down_mbps"].is_null() || !s["up_mbps"].is_null();
    let ten_made_none_answered = nothing_answered && made >= min;
    let want_unreachable = ten_made_none_answered && !crossed;
    let want_blocked = ten_made_none_answered && crossed;
    if (case == "unreachable") != want_unreachable {
        return Err(format!(
            "unreachable is {}, wanted {want_unreachable} (made {made}, crossed {crossed}, p50 {})",
            case == "unreachable",
            s["internet"]["p50"]
        ));
    }
    if (case == "blocked") != want_blocked {
        return Err(format!(
            "blocked is {}, wanted {want_blocked} (made {made}, crossed {crossed}, p50 {})",
            case == "blocked",
            s["internet"]["p50"]
        ));
    }
    Ok(())
}

#[test]
fn any_session_answers_and_keeps_its_figures_in_direction() {
    let mut runner = TestRunner::new(Config {
        cases: 3000,
        failure_persistence: None,
        ..Config::default()
    });
    let read = std::cell::Cell::new(0usize);
    let result = runner.run(&session(), |input| {
        let answer = call("check.session", &input);
        if let Some(error) = answer.get("error") {
            prop_assert!(error.is_string(), "{answer}");
            return Ok(());
        }
        read.set(read.get() + 1);
        if let Err(why) = holds(&input, &answer) {
            return Err(TestCaseError::fail(format!(
                "{why}\ninput {input}\nanswer {answer}"
            )));
        }
        Ok(())
    });
    if let Err(e) = result {
        panic!("{e}");
    }
    // Most generated sessions must reach the rules, or this tests nothing.
    let read = read.get();
    assert!(read > 1500, "only {read} of 3000 sessions were read");
}

#[test]
fn a_peak_stream_stays_between_the_floor_and_its_share_of_the_budget() {
    let peak = plan()["peak"].clone();
    let floor = peak["floor_bytes"].as_u64().unwrap();
    let mut runner = TestRunner::new(Config {
        cases: 2000,
        failure_persistence: None,
        ..Config::default()
    });
    let result = runner.run(
        &(
            prop::sample::select(vec!["down", "up"]),
            prop_oneof![0.0..2000.0f64, 0.0..f64::MAX],
            0.0..1.0f64,
        ),
        |(direction, mbps, more)| {
            let size = |mbps: f64| {
                call(
                    "check.peak_sizes",
                    &json!({"direction": direction, "estimate_mbps": mbps}),
                )
            };
            let a = size(mbps);
            let (streams, rounds) = (
                a["streams"].as_u64().unwrap(),
                a["rounds"].as_u64().unwrap(),
            );
            let budget = peak[format!("budget_{direction}_bytes")].as_u64().unwrap();
            let bytes = a["stream_bytes"].as_u64().unwrap();
            prop_assert!(bytes >= floor, "{a}");
            prop_assert!(bytes * streams * rounds <= budget, "{a}");
            // A faster line never asks for less.
            let b = size(f64::min(mbps * (1.0 + more), f64::MAX));
            prop_assert!(b["stream_bytes"].as_u64().unwrap() >= bytes, "{a} then {b}");
            Ok(())
        },
    );
    if let Err(e) = result {
        panic!("{e}");
    }
}
