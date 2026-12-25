//! Golden vectors for the per-app verdicts, written by this test and read
//! by both runtimes.
//!
//! Unlike `spec/vectors/*.json` there is no reference implementation to
//! generate these from: per-app verdicts are the first thing this product
//! ships that the Linux reference does not have. So the Rust core is the
//! generator and the Go sink is the verifier, exactly as the wire
//! conformance fixtures work — one side writes what it computes, the other
//! must reproduce it, and CI runs both in verify mode so either side
//! drifting is red.
//!
//! Regenerate with `tools/gen-app-vectors.sh` and commit the result with the
//! change that needed it.
//!
//! The cases are hand-built rather than random: each one exists to pin a
//! rule, and its name says which.

use std::path::PathBuf;

use hopsense_core::apps::{self, MinuteFigures};
use serde_json::{Value, json};

fn vectors_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../spec/apps-vectors.json")
}

/// One minute of a window. `edge` picks the three-hop split (gateway, ISP,
/// beyond) over the two-hop one (gateway, everything past the router).
fn min_row(
    load: &str,
    p95: Option<f64>,
    loss: Option<f64>,
    near: f64,
    isp: f64,
    far: f64,
    edge: bool,
) -> MinuteFigures {
    MinuteFigures {
        load: load.into(),
        state: "ok".into(),
        internet_p95: p95,
        internet_loss: loss,
        local_p95: Some(near),
        isp_p95: edge.then_some(isp),
        beyond_p95: edge.then_some(far),
        wan_p95: (!edge).then_some(isp + far),
    }
}

/// `n` identical minutes whose three-hop split adds up to the round trip and
/// in which no single hop reaches the blame threshold: 25 % on the gateway
/// leg, 35 % on the ISP's, 40 % beyond it. A case that means to blame a hop
/// builds its own split with `min_row`.
fn flat(load: &str, n: usize, p95: f64, loss: f64) -> Vec<MinuteFigures> {
    (0..n)
        .map(|_| {
            min_row(
                load,
                Some(p95),
                Some(loss),
                0.25 * p95,
                0.35 * p95,
                0.40 * p95,
                true,
            )
        })
        .collect()
}

struct Case {
    name: &'static str,
    rows: Vec<MinuteFigures>,
    down: Option<f64>,
    up: Option<f64>,
    scored: bool,
}

fn case(
    name: &'static str,
    rows: Vec<MinuteFigures>,
    down: Option<f64>,
    up: Option<f64>,
    scored: bool,
) -> Case {
    Case {
        name,
        rows,
        down,
        up,
        scored,
    }
}

fn cases() -> Vec<Case> {
    let mut out = Vec::new();

    out.push(case(
        "empty window says nothing at all",
        vec![],
        None,
        None,
        false,
    ));

    out.push(case(
        "quiet fibre, no content check: browsing answers, the rest cannot",
        flat("idle", 12, 11.0, 0.0),
        None,
        None,
        false,
    ));

    out.push(case(
        "busy fibre with a fast line: every profile answers and all are good",
        flat("loaded", 20, 18.0, 0.0),
        Some(240.0),
        Some(60.0),
        true,
    ));

    let mut both = flat("idle", 12, 9.0, 0.0);
    both.extend(flat("mixed", 12, 26.0, 0.002));
    out.push(case(
        "a household with quiet and mixed minutes fills both bases",
        both,
        Some(95.0),
        Some(40.0),
        true,
    ));

    out.push(case(
        "our own speed check's minutes are neither quiet nor busy",
        {
            let mut r = flat("check", 12, 380.0, 0.0);
            r.extend(flat("mixed", 4, 30.0, 0.0));
            r.extend(flat("idle", 12, 10.0, 0.0));
            r
        },
        Some(140.0),
        Some(40.0),
        true,
    ));

    out.push(case(
        "bufferbloat: the line is fine at rest and hopeless when busy",
        {
            let mut r = flat("idle", 12, 12.0, 0.0);
            r.extend(flat("loaded", 12, 420.0, 0.0));
            r
        },
        Some(140.0),
        Some(40.0),
        true,
    ));

    out.push(case(
        "120 ms when busy: a call still holds where a fast game does not",
        flat("loaded", 15, 120.0, 0.0),
        None,
        None,
        false,
    ));

    out.push(case(
        "lossy Wi-Fi: loss decides, not latency, and blames no hop",
        flat("loaded", 15, 22.0, 0.04),
        Some(300.0),
        Some(100.0),
        true,
    ));

    out.push(case(
        "nine busy minutes is under the coverage floor and answers nothing",
        flat("loaded", 9, 900.0, 0.5),
        Some(300.0),
        None,
        true,
    ));

    out.push(case(
        "ten busy minutes is exactly the coverage floor and does answer",
        flat("loaded", 10, 900.0, 0.5),
        Some(300.0),
        None,
        true,
    ));

    out.push(case(
        "a speed figure the index may not use may not set a verdict either",
        flat("loaded", 15, 20.0, 0.0),
        Some(300.0),
        Some(80.0),
        false,
    ));

    out.push(case(
        "three megabits cannot carry one HD stream",
        flat("loaded", 15, 20.0, 0.0),
        Some(3.0),
        Some(3.0),
        true,
    ));

    out.push(case(
        "fifteen megabits streams, but not on two screens",
        flat("loaded", 15, 20.0, 0.0),
        Some(15.0),
        Some(10.0),
        true,
    ));

    out.push(case(
        "twenty-five megabits is exactly the streaming ok anchor",
        flat("loaded", 15, 20.0, 0.0),
        Some(25.0),
        Some(10.0),
        true,
    ));

    out.push(case(
        "every minute is an outage, so no basis has anything in it",
        flat("loaded", 20, 12.0, 0.0)
            .into_iter()
            .map(|mut r| {
                r.state = "wan-down".into();
                r
            })
            .collect(),
        Some(300.0),
        None,
        true,
    ));

    out.push(case(
        "half the busy minutes lost everything: loss counts them, latency does not",
        {
            let mut r = flat("loaded", 12, 14.0, 0.0);
            r.extend((0..12).map(|_| MinuteFigures {
                load: "loaded".into(),
                state: "ok".into(),
                internet_p95: None,
                internet_loss: Some(1.0),
                ..MinuteFigures::default()
            }));
            r
        },
        None,
        None,
        false,
    ));

    out.push(case(
        "the gateway leg owns the round trip and the verdict names it",
        (0..15)
            .map(|_| min_row("loaded", Some(380.0), Some(0.0), 300.0, 30.0, 50.0, true))
            .collect(),
        None,
        None,
        false,
    ));

    out.push(case(
        "the ISP leg owns the round trip and the verdict names it",
        (0..15)
            .map(|_| min_row("loaded", Some(360.0), Some(0.0), 40.0, 260.0, 60.0, true))
            .collect(),
        None,
        None,
        false,
    ));

    out.push(case(
        "everything past the ISP owns the round trip and the verdict names it",
        (0..15)
            .map(|_| min_row("loaded", Some(340.0), Some(0.0), 40.0, 50.0, 250.0, true))
            .collect(),
        None,
        None,
        false,
    ));

    out.push(case(
        "a 45/45/10 split singles nothing out and blames nobody",
        (0..15)
            .map(|_| min_row("loaded", Some(400.0), Some(0.0), 180.0, 180.0, 40.0, true))
            .collect(),
        None,
        None,
        false,
    ));

    out.push(case(
        "with no ISP-edge instrument the split is two hops and can still blame",
        (0..15)
            .map(|_| min_row("loaded", Some(340.0), Some(0.0), 40.0, 150.0, 150.0, false))
            .collect(),
        None,
        None,
        false,
    ));

    out.push(case(
        "a window that changed shape never averages two hops into three",
        {
            let mut r: Vec<MinuteFigures> = (0..12)
                .map(|_| min_row("loaded", Some(300.0), Some(0.0), 200.0, 40.0, 60.0, true))
                .collect();
            r.extend(
                (0..6).map(|_| min_row("loaded", Some(300.0), Some(0.0), 2.0, 149.0, 149.0, false)),
            );
            r
        },
        None,
        None,
        false,
    ));

    out.push(case(
        "when a mixed window is mostly two-hop minutes the two-hop split wins",
        {
            let mut r: Vec<MinuteFigures> = (0..2)
                .map(|_| min_row("loaded", Some(300.0), Some(0.0), 200.0, 40.0, 60.0, true))
                .collect();
            r.extend(
                (0..10)
                    .map(|_| min_row("loaded", Some(300.0), Some(0.0), 5.0, 147.5, 147.5, false)),
            );
            r
        },
        None,
        None,
        false,
    ));

    out.push(case(
        "when a mixed window ties between three-hop and two-hop minutes three-hop wins",
        {
            let mut r: Vec<MinuteFigures> = (0..6)
                .map(|_| min_row("loaded", Some(300.0), Some(0.0), 200.0, 40.0, 60.0, true))
                .collect();
            r.extend(
                (0..6).map(|_| min_row("loaded", Some(300.0), Some(0.0), 5.0, 147.5, 147.5, false)),
            );
            r
        },
        None,
        None,
        false,
    ));

    out.push(case(
        "exactly on the call latency ok anchor is good, not at risk",
        flat("loaded", 12, 60.0, 0.0),
        None,
        None,
        false,
    ));

    out.push(case(
        "exactly on the call latency fail anchor is bad, not at risk",
        flat("loaded", 12, 400.0, 0.0),
        None,
        None,
        false,
    ));

    out.push(case(
        "a hair past the ok anchor is at risk, not good",
        flat("loaded", 12, 61.0, 0.0),
        None,
        None,
        false,
    ));

    out.push(case(
        "far enough past the ok anchor to drop out of good",
        flat("loaded", 12, 65.0, 0.0),
        None,
        None,
        false,
    ));

    // apps.json 1.2.0: the level is decided on the unrounded headroom, and
    // no evidence line reads equal to an anchor it says it passed.
    out.push(case(
        "59.6 ms quotes as 60 ms and is within the call's 60 ms",
        flat("loaded", 12, 59.6, 0.0),
        None,
        None,
        false,
    ));

    out.push(case(
        "60.4 ms is past the call's 60 ms and quotes as 60.4 ms, not 60",
        flat("loaded", 12, 60.4, 0.0),
        None,
        None,
        false,
    ));

    out.push(case(
        "60.6 ms is past the call's 60 ms and quotes as 61 ms",
        flat("loaded", 12, 60.6, 0.0),
        None,
        None,
        false,
    ));

    out.push(case(
        "61.69 ms, the last figure the rounded headroom called good, is at risk",
        flat("loaded", 12, 61.69, 0.0),
        None,
        None,
        false,
    ));

    out.push(case(
        "61.7 ms, where the rounded headroom first fell to 0.99, is at risk too",
        flat("loaded", 12, 61.7, 0.0),
        None,
        None,
        false,
    ));

    out.push(case(
        "399.6 ms is short of the call's 400 ms and quotes as 399.6 ms, not 400",
        flat("loaded", 12, 399.6, 0.0),
        None,
        None,
        false,
    ));

    out.push(case(
        "24.6 Mbps is under the streaming 25 Mbps and quotes as 24.6, not 25",
        flat("loaded", 15, 20.0, 0.0),
        Some(24.6),
        Some(10.0),
        true,
    ));

    out.push(case(
        "24.95 Mbps, good while the headroom was rounded first, is at risk",
        flat("loaded", 15, 20.0, 0.0),
        Some(24.95),
        Some(10.0),
        true,
    ));

    out.push(case(
        "25.4 Mbps quotes as 25 Mbps and is at least the streaming 25 Mbps",
        flat("loaded", 15, 20.0, 0.0),
        Some(25.4),
        Some(10.0),
        true,
    ));

    out.push(case(
        "a busy basis in which nothing ever came back has a loss but no latency",
        (0..14)
            .map(|_| MinuteFigures {
                load: "loaded".into(),
                state: "ok".into(),
                internet_p95: None,
                internet_loss: Some(1.0),
                ..MinuteFigures::default()
            })
            .collect(),
        Some(200.0),
        None,
        true,
    ));

    out.push(case(
        "fractional means exercise the rounding both runtimes must share",
        {
            let mut r = flat("mixed", 7, 137.31, 0.0071);
            r.extend(flat("mixed", 6, 88.47, 0.0134));
            r
        },
        Some(31.7),
        Some(9.4),
        true,
    ));

    out.push(case(
        "loss and latency both bad: the worse dimension decides",
        flat("loaded", 12, 500.0, 0.09),
        None,
        None,
        false,
    ));

    out.push(case(
        "a quiet line with heavy loss fails browsing on loss",
        flat("idle", 12, 30.0, 0.07),
        None,
        None,
        false,
    ));

    out
}

fn run(c: &Case) -> (Value, Value, Value) {
    let measured = apps::measure(&c.rows, c.down, c.up, c.scored);
    let verdicts = apps::verdicts(&measured);
    let withheld = apps::withheld(&measured);
    (
        serde_json::to_value(&measured).expect("measured"),
        serde_json::to_value(&verdicts).expect("verdicts"),
        serde_json::to_value(&withheld).expect("withheld"),
    )
}

/// The words beside a case's verdicts and withholdings: one `because` per
/// entry of `expected`, one `withheld_text` per entry of `withheld`, in the
/// same order, so a reader can zip them by index without a lookup. Recomputes
/// from the case's own input rather than reusing `run`'s `Value`s — the
/// measure is cheap and pure, and keeping this independent of `run`'s shape
/// means a change to one cannot silently desync the other.
fn sentences_for(c: &Case) -> Value {
    let measured = apps::measure(&c.rows, c.down, c.up, c.scored);
    let spec = apps::spec();
    let because: Vec<String> = apps::verdicts(&measured)
        .iter()
        .map(apps::because)
        .collect();
    let withheld_text: Vec<String> = apps::withheld(&measured)
        .iter()
        .map(|w| apps::withheld_text(w, spec.coverage.min_basis_minutes, apps::BasisUnit::Minutes))
        .collect();
    json!({ "because": because, "withheld_text": withheld_text })
}

fn document() -> Value {
    let spec = apps::spec();
    let cases: Vec<Value> = cases()
        .iter()
        .map(|c| {
            let (measured, expected, withheld) = run(c);
            json!({
                "name": c.name,
                "input": {
                    "rows": c.rows,
                    "down_mbps": c.down,
                    "up_mbps": c.up,
                    "speed_scored": c.scored,
                },
                "measured": measured,
                "expected": expected,
                "withheld": withheld,
                "sentences": sentences_for(c),
            })
        })
        .collect();
    json!({
        "function": "apps.verdicts",
        "apps_version": spec.version,
        "spec_version": hopsense_core::SPEC_VERSION,
        "generated_by": "probe/core/tests/apps_vectors.rs via tools/gen-app-vectors.sh",
        "note": "Written by the Rust core, verified by the Rust core and by the Go sink. \
                 `measured` pins the aggregation over a window of minutes, `expected` pins the \
                 verdicts read off it, and `withheld` pins the profiles that could not be \
                 answered and why. The two lists partition the profile table: every profile is \
                 in exactly one of them, so a verdict that starts appearing where a blank \
                 belonged fails both files at once. `sentences` pins apps.json's `words`: one \
                 `because` per entry of `expected` and one `withheld_text` per entry of \
                 `withheld`, in the same order, holding the sink's own wording (api/apps.go) \
                 equal to the Rust core's.",
        "tolerance": 1e-9,
        "cases": cases,
    })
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
                    "{path}: expected {} entries, got {}",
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
                let y = b.get(k).ok_or_else(|| format!("{path}.{k}: missing"))?;
                compare(x, y, tol, &format!("{path}.{k}"))?;
            }
            for k in b.keys() {
                if !a.contains_key(k) {
                    return Err(format!("{path}.{k}: extra key"));
                }
            }
            Ok(())
        }
        _ => Err(format!("{path}: expected {exp}, got {got}")),
    }
}

#[test]
fn app_vectors() {
    let path = vectors_path();
    let doc = document();
    if std::env::var("HOPSENSE_WRITE_APP_VECTORS").is_ok() {
        let text = serde_json::to_string_pretty(&doc).expect("serialise") + "\n";
        std::fs::write(&path, text).expect("write vectors");
        eprintln!(
            "wrote {} ({} cases)",
            path.display(),
            doc["cases"].as_array().unwrap().len()
        );
        return;
    }
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("{}: {e} — run tools/gen-app-vectors.sh", path.display()));
    let on_disk: Value = serde_json::from_str(&text).expect("vectors parse");
    let tol = on_disk["tolerance"].as_f64().unwrap_or(1e-9);
    assert_eq!(
        on_disk["apps_version"].as_str(),
        Some(apps::spec().version.as_str()),
        "the vectors were generated against a different spec/apps.json version"
    );
    let want = on_disk["cases"].as_array().expect("cases").clone();
    let got = doc["cases"].as_array().unwrap().clone();
    assert_eq!(
        want.len(),
        got.len(),
        "the vector file holds {} cases and this test builds {} — regenerate",
        want.len(),
        got.len()
    );
    for (w, g) in want.iter().zip(&got) {
        let name = w["name"].as_str().unwrap_or("?");
        assert_eq!(w["name"], g["name"], "case order changed");
        compare(
            &w["measured"],
            &g["measured"],
            tol,
            &format!("{name}.measured"),
        )
        .expect("measured");
        compare(
            &w["expected"],
            &g["expected"],
            tol,
            &format!("{name}.expected"),
        )
        .expect("expected");
        compare(
            &w["withheld"],
            &g["withheld"],
            tol,
            &format!("{name}.withheld"),
        )
        .expect("withheld");
        compare(
            &w["sentences"],
            &g["sentences"],
            tol,
            &format!("{name}.sentences"),
        )
        .expect("sentences");
    }
}

/// Coverage, not correctness: a rule with no case is a rule nobody tests.
#[test]
fn every_profile_level_leg_and_reason_appears_in_the_vectors() {
    let mut levels: Vec<String> = Vec::new();
    let mut profiles: Vec<String> = Vec::new();
    let mut blamed: Vec<String> = Vec::new();
    let mut reasons: Vec<String> = Vec::new();
    for c in cases() {
        let m = apps::measure(&c.rows, c.down, c.up, c.scored);
        for v in apps::verdicts(&m) {
            if !levels.iter().any(|l| l == v.level.as_str()) {
                levels.push(v.level.as_str().into());
            }
            if !profiles.contains(&v.profile) {
                profiles.push(v.profile.clone());
            }
            if let Some(b) = v.blame {
                if !blamed.iter().any(|l| l == b.as_str()) {
                    blamed.push(b.as_str().into());
                }
            }
        }
        for w in apps::withheld(&m) {
            if !reasons.iter().any(|r| r == w.reason.as_str()) {
                reasons.push(w.reason.as_str().into());
            }
        }
    }
    for p in &apps::spec().profiles {
        assert!(
            profiles.contains(&p.id),
            "no vector case reaches profile {}",
            p.id
        );
    }
    for l in ["good", "at-risk", "bad"] {
        assert!(
            levels.iter().any(|x| x == l),
            "no vector case reaches level {l}"
        );
    }
    for l in ["local", "isp", "beyond"] {
        assert!(
            blamed.iter().any(|x| x == l),
            "no vector case blames the {l} leg"
        );
    }
    for r in [
        "thin-basis",
        "no-measurement",
        "no-content-check",
        "speed-not-scored",
    ] {
        assert!(
            reasons.iter().any(|x| x == r),
            "no vector case withholds for {r}"
        );
    }
}

/// The two lists are a partition: every profile in the table is either
/// answered or withheld with a reason, never both and never neither. A
/// profile that vanished from a page with no explanation would look like a
/// fault rather than like an honest blank.
#[test]
fn every_profile_is_either_answered_or_withheld_with_a_reason() {
    for c in cases() {
        let m = apps::measure(&c.rows, c.down, c.up, c.scored);
        let answered: Vec<String> = apps::verdicts(&m).into_iter().map(|v| v.profile).collect();
        let blank: Vec<String> = apps::withheld(&m).into_iter().map(|w| w.profile).collect();
        for p in &apps::spec().profiles {
            let a = answered.contains(&p.id);
            let b = blank.contains(&p.id);
            assert!(
                a || b,
                "{}: {} is neither answered nor withheld",
                c.name,
                p.id
            );
            assert!(
                !(a && b),
                "{}: {} is both answered and withheld",
                c.name,
                p.id
            );
        }
    }
}
