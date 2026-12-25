//! Golden vectors for the web check (`design/web-check.md`),
//! written by this test and read by two runners: this test in verify mode,
//! and `probe/wasm/tests/vectors.mjs`, which answers every case through the
//! model compiled to WebAssembly. One file per function under
//! `spec/check-vectors/`, in the vector files' shape
//! (`{function, cases: [{name, input, expected}], tolerance}`).
//!
//! As with the per-app verdicts there is no reference implementation to
//! generate these from: the Rust model writes what it computes and the
//! WebAssembly build must reproduce it. The cases are hand-built, each
//! named for the rule it pins. Regenerate with `tools/gen-check-vectors.sh`
//! and commit the files with the change that needed them.

use std::path::PathBuf;

use hopsense_model::json::call;
use serde_json::{Value, json};

/// Numbers are the model's own on both sides; the room is for the last
/// place of a float printed and parsed back.
const TOLERANCE: f64 = 1e-9;

const A: &str = "cloudflare-1111";
const B: &str = "cloudflare-1001";
const C: &str = "google-dns";
const D: &str = "cloudflare-trace";

fn dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../spec/check-vectors")
}

// ------------------------------------------------------------- the inputs

/// `n` samples from `t0`, every half second, each answered in `rtt` (or
/// lost) and tagged `loaded`.
fn run(t0: f64, n: usize, rtt: Option<f64>, loaded: bool) -> Vec<Value> {
    (0..n)
        .map(|i| json!([t0 + i as f64 * 0.5, rtt, loaded]))
        .collect()
}

/// `n` samples from `t0` alternating between two round trips, so the
/// stream has a jitter.
fn wobble(t0: f64, n: usize, a: f64, b: f64, loaded: bool) -> Vec<Value> {
    (0..n)
        .map(|i| json!([t0 + i as f64 * 0.5, if i % 2 == 0 { a } else { b }, loaded]))
        .collect()
}

/// Every `every`-th sample of a list lost.
fn lose_every(mut list: Vec<Value>, every: usize) -> Vec<Value> {
    for (i, s) in list.iter_mut().enumerate() {
        if i % every == every - 1 {
            s[1] = Value::Null;
        }
    }
    list
}

fn cat(parts: &[Vec<Value>]) -> Vec<Value> {
    parts.concat()
}

fn stream(bytes: u64, start_s: f64, end_s: f64, ok: bool) -> Value {
    json!({"bytes": bytes, "start_s": start_s, "end_s": end_s, "ok": ok})
}

/// Four streams of `bytes` each from 20 s for `secs`, the first `dead`
/// of them failed.
fn download(bytes: u64, secs: f64, dead: usize) -> Value {
    json!({"streams": (0..4)
        .map(|i| stream(bytes, 20.0, 20.0 + secs, i >= dead))
        .collect::<Vec<_>>()})
}

/// One round of two 2 MB uploads per rate, from 30 s, each over the
/// window that gives the rate.
fn upload(rates: &[f64]) -> Value {
    json!({"rounds": rates
        .iter()
        .enumerate()
        .map(|(i, r)| {
            let t0 = 30.0 + i as f64 * 2.0;
            let secs = 4_000_000.0 * 8.0 / 1e6 / r;
            vec![
                stream(2_000_000, t0, t0 + secs, true),
                stream(2_000_000, t0, t0 + secs, true),
            ]
        })
        .collect::<Vec<_>>()})
}

struct Session {
    samples: Vec<(&'static str, Vec<Value>)>,
    refused: Vec<(&'static str, u64)>,
    watched_s: f64,
    down: Value,
    up: Value,
    failure: Value,
}

impl Session {
    fn of(samples: Vec<(&'static str, Vec<Value>)>) -> Session {
        Session {
            samples,
            refused: vec![],
            watched_s: 45.0,
            down: Value::Null,
            up: Value::Null,
            failure: Value::Null,
        }
    }

    fn input(&self) -> Value {
        json!({
            "samples": self.samples.iter().map(|(t, l)| (t.to_string(), json!(l))).collect::<serde_json::Map<_, _>>(),
            "refused": self.refused.iter().map(|(t, n)| (t.to_string(), json!(n))).collect::<serde_json::Map<_, _>>(),
            "watched_s": self.watched_s,
            "down": self.down,
            "up": self.up,
            "failure": self.failure,
        })
    }
}

/// A healthy line's twenty seconds before the speed test, on three
/// targets: the idle window and then some.
fn quiet(n: usize) -> Vec<(&'static str, Vec<Value>)> {
    vec![
        (A, wobble(0.0, n, 11.0, 13.0, false)),
        (B, wobble(0.1, n, 13.0, 15.0, false)),
        (C, wobble(0.2, n, 17.0, 19.0, false)),
    ]
}

/// The same three targets, then `n` samples each while the speed test
/// runs, `rise` ms slower.
fn busy(n: usize, rise: f64) -> Vec<(&'static str, Vec<Value>)> {
    vec![
        (
            A,
            cat(&[
                wobble(0.0, 20, 11.0, 13.0, false),
                wobble(20.0, n, 11.0 + rise, 13.0 + rise, true),
            ]),
        ),
        (
            B,
            cat(&[
                wobble(0.1, 20, 13.0, 15.0, false),
                wobble(20.1, n, 13.0 + rise, 15.0 + rise, true),
            ]),
        ),
        (
            C,
            cat(&[
                wobble(0.2, 20, 17.0, 19.0, false),
                wobble(20.2, n, 17.0 + rise, 19.0 + rise, true),
            ]),
        ),
    ]
}

fn sessions() -> Vec<(&'static str, Session)> {
    let mut out = Vec::new();

    out.push((
        "a clean line: three targets, a fast download and upload, fine",
        Session {
            down: download(25_000_000, 2.0, 0),
            up: upload(&[95.0, 101.0, 98.0]),
            ..Session::of(busy(16, 4.0))
        },
    ));
    out.push((
        "a busy line: the round trip rises while the speed test runs",
        Session {
            down: download(25_000_000, 2.0, 0),
            up: upload(&[18.0, 21.0, 20.0]),
            ..Session::of(busy(16, 180.0))
        },
    ));
    out.push((
        "a lossy line: one probe in ten lost, so calls and gaming fail on loss",
        Session {
            down: download(12_500_000, 2.0, 0),
            up: upload(&[30.0, 30.0, 30.0]),
            ..Session::of(
                busy(20, 10.0)
                    .into_iter()
                    .map(|(t, l)| (t, lose_every(l, 10)))
                    .collect(),
            )
        },
    ));
    out.push((
        "a slow download: Speed is the lowest pillar, and says its figure",
        Session {
            down: download(400_000, 2.0, 0),
            up: upload(&[20.0, 21.0, 19.0]),
            ..Session::of(busy(16, 30.0))
        },
    ));
    out.push((
        "a slow upload under a fast download: the upload is what is low",
        Session {
            down: download(12_500_000, 2.0, 0),
            up: upload(&[2.0, 2.1, 1.9]),
            ..Session::of(quiet(30))
        },
    ));
    out.push((
        "a slow round trip: degraded, no hop named",
        Session {
            down: download(25_000_000, 2.0, 0),
            ..Session::of(vec![
                (A, wobble(0.0, 30, 290.0, 330.0, false)),
                (B, wobble(0.1, 30, 300.0, 340.0, false)),
            ])
        },
    ));
    out.push((
        "thin bases: nine busy samples withhold calls and gaming",
        Session {
            down: download(25_000_000, 2.0, 0),
            ..Session::of(vec![(
                A,
                cat(&[
                    run(0.0, 20, Some(12.0), false),
                    run(20.0, 9, Some(30.0), true),
                ]),
            )])
        },
    ));
    out.push((
        "ten busy samples decide calls and gaming",
        Session {
            down: download(25_000_000, 2.0, 0),
            ..Session::of(vec![(
                A,
                cat(&[
                    run(0.0, 20, Some(12.0), false),
                    run(20.0, 10, Some(30.0), true),
                ]),
            )])
        },
    ));
    out.push((
        "all lost: nothing answered, the browser can't reach the internet",
        Session::of(vec![
            (A, run(0.0, 8, None, false)),
            (B, run(0.1, 8, None, false)),
        ]),
    ));
    out.push((
        "a target refused entirely: the internet leg from the rest",
        Session {
            refused: vec![(D, 30)],
            down: download(25_000_000, 2.0, 0),
            ..Session::of(quiet(30))
        },
    ));
    out.push((
        "refusals are neither loss nor answers: nine answered is still measuring",
        Session {
            refused: vec![(A, 12), (D, 40)],
            ..Session::of(vec![(B, run(0.0, 9, Some(14.0), false))])
        },
    ));
    out.push((
        "refused-only probes and a crossed download: blocked, not measuring",
        Session {
            refused: vec![(A, 20), (B, 20), (C, 20), (D, 20)],
            down: download(25_000_000, 2.0, 0),
            ..Session::of(vec![])
        },
    ));
    out.push((
        "lost-only probes and a crossed download: blocked too",
        Session {
            down: download(25_000_000, 2.0, 0),
            ..Session::of(vec![
                (A, run(0.0, 8, None, false)),
                (B, run(0.1, 8, None, false)),
            ])
        },
    ));
    out.push((
        "refused-only with no transfer figure at all: unreachable",
        Session {
            refused: vec![(A, 12)],
            ..Session::of(vec![])
        },
    ));
    out.push((
        "nine refused and a crossed download: still measuring, under the floor",
        Session {
            refused: vec![(A, 9)],
            down: download(25_000_000, 2.0, 0),
            ..Session::of(vec![])
        },
    ));
    out.push((
        "an idle answer a retransmit late is lost, a loaded one is the queue",
        Session::of(vec![(
            A,
            cat(&[
                run(0.0, 20, Some(20.0), false),
                vec![json!([10.0, 1220.0, false])],
                run(10.5, 11, Some(900.0), true),
                vec![json!([16.0, 1220.0, true])],
            ]),
        )]),
    ));
    out.push((
        "with no baseline a slow idle answer is unclassified: neither latency nor loss, but an answer",
        Session::of(vec![
            (
                A,
                cat(&[
                    run(0.0, 6, Some(20.0), false),
                    vec![json!([3.0, 1500.0, false])],
                ]),
            ),
            (
                B,
                cat(&[
                    run(0.1, 9, None, false),
                    vec![json!([4.6, 1200.0, false])],
                ]),
            ),
        ]),
    ));
    out.push((
        "an answer past the lost-after bound is lost",
        Session::of(vec![(
            A,
            cat(&[
                run(0.0, 12, Some(300.0), true),
                vec![json!([6.0, 2251.0, true]), json!([6.5, 2250.0, true])],
            ]),
        )]),
    ));
    out.push((
        "a loaded median under the idle one is no bufferbloat, never a gain",
        Session::of(vec![(
            A,
            cat(&[
                run(0.0, 20, Some(12.0), false),
                run(10.0, 20, Some(11.9), true),
            ]),
        )]),
    ));
    out.push((
        "a loaded median far under the idle one is not a split: withheld",
        Session::of(vec![(
            A,
            cat(&[
                run(0.0, 20, Some(40.0), false),
                run(10.0, 20, Some(10.0), true),
            ]),
        )]),
    ));
    out.push((
        "a busy basis where nothing came back: no delay to judge",
        Session::of(vec![(
            A,
            cat(&[run(0.0, 20, Some(12.0), false), run(10.0, 12, None, true)]),
        )]),
    ));
    out.push((
        "a dropout of two seconds, said in the app's first-hour words",
        Session::of(vec![
            (
                A,
                cat(&[
                    run(0.0, 20, Some(12.0), false),
                    run(10.0, 4, None, false),
                    run(12.0, 60, Some(12.0), false),
                ]),
            ),
            (
                B,
                cat(&[
                    run(0.25, 20, Some(14.0), false),
                    run(10.25, 4, None, false),
                    run(12.25, 60, Some(14.0), false),
                ]),
            ),
        ]),
    ));
    out.push((
        "a second's silence is noise, and one lost probe never an event",
        Session::of(vec![(
            A,
            cat(&[
                run(0.0, 20, Some(12.0), false),
                run(10.0, 2, None, false),
                run(11.0, 10, Some(12.0), false),
                run(16.0, 1, None, false),
                run(16.5, 10, Some(12.0), false),
            ]),
        )]),
    ));
    out.push((
        "a seam: a frozen page is not watched and joins no runs",
        Session {
            watched_s: 120.0,
            ..Session::of(vec![(
                A,
                cat(&[
                    run(0.0, 20, Some(12.0), false),
                    run(10.0, 1, None, false),
                    run(70.0, 1, None, false),
                    run(70.5, 60, Some(12.0), false),
                ]),
            )])
        },
    ));
    out.push((
        "a run felt before a seam counts, and one open at the end",
        Session {
            watched_s: 200.0,
            ..Session::of(vec![(
                A,
                cat(&[
                    run(0.0, 20, Some(12.0), false),
                    run(10.0, 4, None, false),
                    run(31.5, 100, Some(12.0), false),
                    run(81.5, 4, None, false),
                ]),
            )])
        },
    ));
    out.push((
        "a failed download: refused by the quota, worded, no figure",
        Session {
            down: download(25_000_000, 2.0, 4),
            up: upload(&[40.0, 42.0, 41.0]),
            failure: json!("down:http-429"),
            ..Session::of(quiet(30))
        },
    ));
    out.push((
        "two of four streams crossed: the download still has its figure",
        Session {
            down: download(25_000_000, 2.0, 2),
            failure: json!("down:other"),
            ..Session::of(quiet(30))
        },
    ));
    out.push((
        "two upload rounds before one failed: no upload figure",
        Session {
            down: download(25_000_000, 2.0, 0),
            up: {
                let mut up = upload(&[40.0, 42.0, 41.0]);
                up["rounds"][2][1]["ok"] = json!(false);
                up
            },
            failure: json!("up:timeout"),
            ..Session::of(quiet(30))
        },
    ));
    out.push((
        "nothing sampled yet: measuring, no score",
        Session {
            watched_s: 0.0,
            ..Session::of(vec![])
        },
    ));
    out.push((
        "under ten answers: still measuring",
        Session::of(vec![(A, run(0.0, 9, Some(12.0), false))]),
    ));
    out.push((
        "a round trip under ten ms is said to a tenth",
        Session::of(vec![(A, run(0.0, 20, Some(8.44), false))]),
    ));
    out
}

// ------------------------------------------------------------ the files

fn cases(function: &str) -> Vec<(String, Value)> {
    match function {
        "check.session" => sessions()
            .into_iter()
            .map(|(name, s)| (name.to_string(), s.input()))
            .collect(),
        "check.peak_sizes" => [
            (
                "100 Mbps down: ten seconds over four streams",
                "down",
                100.0,
            ),
            (
                "30 Mbps up: a third of ten seconds over two uploads",
                "up",
                30.0,
            ),
            ("a slow estimate down: the floor", "down", 0.1),
            ("a slow estimate up: the floor", "up", 0.1),
            ("nothing measured: the floor", "down", 0.0),
            (
                "a very fast estimate down: the budget's share",
                "down",
                10_000.0,
            ),
            (
                "a very fast estimate up: the budget's share",
                "up",
                10_000.0,
            ),
        ]
        .into_iter()
        .map(|(name, direction, mbps)| {
            (
                name.to_string(),
                json!({"direction": direction, "estimate_mbps": mbps}),
            )
        })
        .collect(),
        "check.failure" => [
            ("the endpoint's quota: its own words", "down:http-429"),
            (
                "a status without its own words: any status's",
                "down:http-503",
            ),
            ("an upload that timed out", "up:timeout"),
            ("a name that did not resolve", "down:lookup"),
            ("a connection that did not open", "up:connect"),
            ("a word without its own words: other's", "down:reset"),
            ("a fetch the browser gave up on: other", "down:other"),
            ("not a failure: no words", "timeout"),
        ]
        .into_iter()
        .map(|(name, failure)| (name.to_string(), json!({"failure": failure})))
        .collect(),
        "check.plan" => vec![("the plan".to_string(), json!({}))],
        other => panic!("no cases for {other}"),
    }
}

const FUNCTIONS: [&str; 4] = [
    "check.plan",
    "check.peak_sizes",
    "check.failure",
    "check.session",
];

fn document(function: &str) -> Value {
    let cases: Vec<Value> = cases(function)
        .into_iter()
        .map(|(name, input)| {
            let expected = call(function, &input);
            assert!(
                expected.get("error").is_none(),
                "{function} / {name}: {expected}"
            );
            json!({"name": name, "input": input, "expected": expected})
        })
        .collect();
    json!({
        "function": function,
        "generated_by": "probe/model/tests/check_vectors.rs via tools/gen-check-vectors.sh",
        "note": "The web check's rules for one session (design/web-check.md). Written \
                 by the Rust model and verified by it, and through the WebAssembly build by \
                 probe/wasm/tests/vectors.mjs, which answers every case through the module's \
                 one JSON entry point. Hand-built cases, each named for the rule it pins.",
        "tolerance": TOLERANCE,
        "cases": cases,
    })
}

/// Why `got` is not `exp`, or `None` when it is: numbers within the
/// tolerance, `null` only equal to `null`, objects over the union of keys.
fn differ(exp: &Value, got: &Value, path: &str) -> Option<String> {
    match (exp, got) {
        (Value::Number(a), Value::Number(b)) => {
            let (a, b) = (a.as_f64()?, b.as_f64()?);
            ((a - b).abs() > TOLERANCE).then(|| format!("{path}: expected {a}, got {b}"))
        }
        (Value::Array(a), Value::Array(b)) => {
            if a.len() != b.len() {
                return Some(format!(
                    "{path}: expected {} entries, got {}",
                    a.len(),
                    b.len()
                ));
            }
            a.iter()
                .zip(b)
                .enumerate()
                .find_map(|(i, (x, y))| differ(x, y, &format!("{path}[{i}]")))
        }
        (Value::Object(a), Value::Object(b)) => {
            for (k, x) in a {
                let Some(y) = b.get(k) else {
                    return Some(format!("{path}.{k}: missing"));
                };
                if let Some(why) = differ(x, y, &format!("{path}.{k}")) {
                    return Some(why);
                }
            }
            b.keys()
                .find(|k| !a.contains_key(*k))
                .map(|k| format!("{path}.{k}: extra key"))
        }
        _ => (exp != got).then(|| format!("{path}: expected {exp}, got {got}")),
    }
}

#[test]
fn check_vectors() {
    let write = std::env::var("HOPSENSE_WRITE_CHECK_VECTORS").is_ok();
    for function in FUNCTIONS {
        let path = dir().join(format!("{function}.json"));
        let doc = document(function);
        if write {
            std::fs::create_dir_all(dir()).expect("spec/check-vectors");
            let text = serde_json::to_string_pretty(&doc).expect("serialise") + "\n";
            std::fs::write(&path, text).expect("write vectors");
            eprintln!(
                "wrote {} ({} cases)",
                path.display(),
                doc["cases"].as_array().unwrap().len()
            );
            continue;
        }
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("{}: {e} — run tools/gen-check-vectors.sh", path.display()));
        let on_disk: Value = serde_json::from_str(&text).expect("vectors parse");
        assert_eq!(on_disk["function"], function, "{}", path.display());
        let (want, got) = (
            on_disk["cases"].as_array().expect("cases"),
            doc["cases"].as_array().unwrap(),
        );
        assert_eq!(
            want.len(),
            got.len(),
            "{function}: the file holds {} cases and this test builds {}; regenerate",
            want.len(),
            got.len()
        );
        for (w, g) in want.iter().zip(got) {
            let name = w["name"].as_str().unwrap_or("?");
            assert_eq!(w["name"], g["name"], "{function}: case order changed");
            for key in ["input", "expected"] {
                if let Some(why) = differ(&w[key], &g[key], key) {
                    panic!("{function} / {name}: {why}; regenerate if the change is meant");
                }
            }
        }
    }
}

/// Coverage, not correctness: a rule with no case is a rule nobody tests.
#[test]
fn every_headline_level_and_blank_a_session_can_reach_has_a_case() {
    let answers: Vec<Value> = sessions()
        .iter()
        .map(|(_, s)| call("check.session", &s.input()))
        .collect();
    let words: Value =
        serde_json::from_str(include_str!("../../spec/verdict.json")).expect("verdict.json");
    let check = &words["check"];
    let headlines: Vec<&str> = answers
        .iter()
        .filter_map(|a| a["headline"].as_str())
        .collect();
    for key in ["measuring", "unreachable", "blocked", "degraded", "healthy"] {
        let sentence = check[key].as_str().unwrap();
        assert!(
            headlines.contains(&sentence),
            "no case says {key}: {headlines:?}"
        );
    }
    let speed_low = check["speed_low"]
        .as_str()
        .unwrap()
        .replace("{down} Mbps", "");
    assert!(
        headlines.iter().any(|h| h.starts_with(&speed_low)),
        "no case says the speed is low"
    );
    for case in [
        "measuring",
        "unreachable",
        "blocked",
        "healthy",
        "speed_low",
        "speed_low_upload",
        "degraded",
    ] {
        assert!(
            answers.iter().any(|a| a["case"] == case),
            "no case is {case}"
        );
    }
    let verdicts: Vec<&Value> = answers
        .iter()
        .flat_map(|a| a["verdicts"].as_array().unwrap())
        .collect();
    for level in ["good", "at-risk", "bad"] {
        assert!(
            verdicts
                .iter()
                .any(|v| v["level"] == level && v["sentence"].is_string()),
            "no case reaches {level} with its sentence"
        );
    }
    assert!(
        verdicts
            .iter()
            .any(|v| v["level"].is_null() && v["sentence"].is_null()),
        "no case withholds a verdict with no sentence"
    );
    for blank in [
        "no busy samples in this check yet",
        "only 9 busy samples in this check, 10 needed",
        "nothing came back on the busy samples in this check, so there is no delay to judge",
        "no download figure from this check yet",
    ] {
        assert!(
            verdicts.iter().any(|v| v["withheld_text"] == blank),
            "no case withholds with {blank:?}"
        );
    }
    let some = |key: &str| answers.iter().any(|a| !a[key].is_null());
    let none = |key: &str| answers.iter().any(|a| a[key].is_null());
    for key in [
        "bufferbloat_ms",
        "down_mbps",
        "up_mbps",
        "failure_words",
        "idle",
        "loaded",
    ] {
        assert!(
            some(key) && none(key),
            "{key} is never both set and withheld"
        );
    }
    assert!(answers.iter().any(|a| a["dropouts"].as_u64() > Some(0)));
    assert!(answers.iter().any(|a| a["bufferbloat_ms"] == 0.0));
}
