//! One JSON entry point over the model: `call(function, input)` takes a
//! function by the name its golden-vector file gives it (`score.index`) and
//! its input as a vector case holds it, and answers what the case's
//! `expected` holds. The core's golden-vector test and the WebAssembly build
//! both go through here, so a browser runs the code the vectors pin
//! (`design/web-check.md`).
//!
//! The input is an object whose keys are the function's parameters, named as
//! the vector files name them. Every key a function reads must be present:
//! a misspelt key is an error, never a quiet `None` that withholds a score.
//! `null` stands for the reference's `None` where the function takes an
//! `Option`; for a stats dict it is the empty window every consumer reads as
//! no samples, and for `score.scored_now` it is no state. A missing or
//! mistyped key, an input the function cannot take (a percentile of an
//! empty list), or a name not listed here, answers `{"error": "<what>"}`;
//! nothing in the input can panic (`core/tests/json_fuzz.rs`).
//!
//! Two more names answer about the entry point itself: `spec.version`, the
//! behaviour spec these functions implement, and `functions`, every model
//! function `call` answers.
//!
//! The web check's rows (`check.plan`, `check.peak_sizes`, `check.failure`,
//! `check.session`; `check.rs`) follow the same rules, and add one: an
//! object nested inside an input (a stream, a round) ignores keys the model
//! does not read, so a page may hand over more than it uses. A session the
//! rules cannot read (a round trip below zero, a stream that ended before
//! it started) is an error, not a figure.

use serde::Deserialize;
use serde_json::{Value, json};

use crate::series::{self, Sample, Series, Stats};
use crate::{bench, check, leg, load, merged, score};

/// The behaviour spec, for its version.
const BEHAVIOR_SPEC: &str = include_str!("../../spec/behavior-spec.json");

/// A model function behind its JSON input and answer.
type Arm = fn(&Value) -> Result<Value, String>;

/// Every model function `call` answers, by its vector file's name.
const FUNCTIONS: &[(&str, Arm)] = &[
    ("series.nearest_rank", |i| {
        let ordered: Vec<f64> = decode(i, "ordered")?;
        if ordered.is_empty() {
            // `nearest_rank` panics on one: a percentile of nothing.
            return Err("ordered: expected a non-empty list".into());
        }
        Ok(json!(series::nearest_rank(&ordered, num(i, "p")?)))
    }),
    ("series.stats", |i| {
        Ok(json!(Series::stats(&decode::<Vec<Sample>>(i, "samples")?)))
    }),
    ("series.split_by_load", |i| {
        let (idle, loaded) = Series::split_by_load(&decode::<Vec<Sample>>(i, "samples")?);
        Ok(json!([idle, loaded]))
    }),
    ("merged.merged_stats", |i| {
        let lists: Vec<Vec<Sample>> = decode(i, "sample_lists")?;
        Ok(json!(merged::merged_stats(&lists)))
    }),
    ("bench.penalty", |i| {
        let st = match field(i, "stats")? {
            Value::Null => None,
            _ => Some(stats(i, "stats")?),
        };
        Ok(json!(bench::penalty(st.as_ref())))
    }),
    ("score.loss_cost_ms", |i| {
        Ok(json!(score::loss_cost_ms(num(i, "p75_ms")?)))
    }),
    ("score.lag_ms", |i| {
        Ok(json!(score::lag_ms(&stats(i, "stats")?)))
    }),
    ("score.lag_band", |i| {
        Ok(json!(score::lag_band(&stats(i, "stats")?)))
    }),
    ("score.measured_lag", |i| {
        Ok(json!(score::measured_lag(&stats(i, "stats")?)))
    }),
    ("score.responsiveness", |i| {
        Ok(json!(score::responsiveness(opt_num(i, "lag")?)))
    }),
    ("score.reliability", |i| {
        Ok(json!(score::reliability(
            num(i, "outage_fraction")?,
            int(i, "disruptions")?,
            num(i, "disruption_fraction")?,
            opt_num(i, "window_s")?,
        )))
    }),
    ("score.speed_absolute", |i| {
        Ok(json!(score::speed_absolute(
            opt_num(i, "down_mbps")?,
            opt_num(i, "up_mbps")?,
        )))
    }),
    ("score.speed_scored", |i| {
        Ok(json!(score::speed_scored(
            opt_num(i, "down_mbps")?,
            int(i, "samples")?,
            opt_num(i, "peak_down")?,
        )))
    }),
    ("score.degradation_penalty", |i| {
        Ok(json!(score::degradation_penalty(
            opt_num(i, "down_mbps")?,
            opt_num(i, "baseline_down")?,
        )))
    }),
    ("score.speed", |i| {
        Ok(json!(score::speed(
            opt_num(i, "down_mbps")?,
            opt_num(i, "up_mbps")?,
            num(i, "plan_down")?,
            num(i, "plan_up")?,
            opt_num(i, "baseline_down")?,
        )))
    }),
    ("score.index", |i| {
        Ok(json!(score::index(
            opt_num(i, "resp")?,
            opt_num(i, "rel")?,
            opt_num(i, "spd")?,
        )))
    }),
    ("score.scored_now", |i| {
        let state = match field(i, "state")? {
            Value::Null => "",
            Value::String(s) => s.as_str(),
            _ => return Err("state: expected a string or null".into()),
        };
        Ok(json!(score::scored_now(state)))
    }),
    ("score.band", |i| {
        Ok(json!(score::band(opt_num(i, "score")?)))
    }),
    ("score.wan_from", |i| {
        Ok(json!(score::wan_from(
            &stats(i, "total")?,
            &stats(i, "local")?
        )))
    }),
    ("score.drain_after_load", |i| {
        Ok(json!(score::drain_after_load(
            &decode::<Vec<Sample>>(i, "samples")?,
            opt_num(i, "baseline_ms")?,
        )))
    }),
    ("score.pressure", |i| {
        Ok(json!(score::pressure(
            opt_num(i, "socket_queue_ms")?,
            opt_num(i, "loaded_ms")?,
            opt_num(i, "idle_ms")?,
        )))
    }),
    ("daemon.check_ready", |i| {
        Ok(json!(load::check_ready(
            num(i, "now")?,
            opt_num(i, "assoc_since")?,
            opt_num(i, "rate_low_since")?,
            opt_num(i, "waiting_since")?,
            num(i, "settle_s")?,
            num(i, "max_defer_s")?,
        )))
    }),
    ("daemon.bufferbloat", |i| {
        let lists: Vec<Vec<Sample>> = decode(i, "sample_lists")?;
        Ok(json!(load::bufferbloat(&lists)))
    }),
    ("leg.leg_state", |i| {
        Ok(json!(leg::leg_state(
            &decode::<Vec<Sample>>(i, "samples")?,
            num(i, "now")?
        )))
    }),
    ("check.plan", |_| Ok(check::plan())),
    ("check.peak_sizes", |i| {
        let direction = match field(i, "direction")?.as_str() {
            Some("down") => check::Direction::Down,
            Some("up") => check::Direction::Up,
            _ => return Err("direction: expected \"down\" or \"up\"".into()),
        };
        let estimate = num(i, "estimate_mbps")?;
        if estimate < 0.0 {
            return Err("estimate_mbps: expected a number at or above zero".into());
        }
        Ok(json!(check::peak_sizes(direction, estimate)))
    }),
    ("check.failure", |i| {
        let failure = field(i, "failure")?
            .as_str()
            .ok_or("failure: expected a string")?;
        Ok(json!({ "words": check::failure_words(failure) }))
    }),
    ("check.session", |i| {
        let input = check::SessionInput {
            samples: decode(i, "samples")?,
            refused: decode(i, "refused")?,
            watched_s: num(i, "watched_s")?,
            down: opt(i, "down")?,
            up: opt(i, "up")?,
            failure: opt(i, "failure")?,
        };
        if let Some(why) = input.invalid() {
            return Err(why);
        }
        Ok(json!(check::session(&input)?))
    }),
];

/// Answer `function` on `input`, or `{"error": "<what>"}`.
pub fn call(function: &str, input: &Value) -> Value {
    let answer = match function {
        "spec.version" => spec_version().map(Value::String),
        "functions" => Ok(json!(
            FUNCTIONS.iter().map(|(name, _)| *name).collect::<Vec<_>>()
        )),
        name => match FUNCTIONS.iter().find(|(n, _)| *n == name) {
            Some((_, arm)) => arm(input).map_err(|e| format!("{name}: {e}")),
            None => Err(format!("unknown function {name}")),
        },
    };
    answer.unwrap_or_else(|e| json!({ "error": e }))
}

pub(crate) fn spec_version() -> Result<String, String> {
    #[derive(Deserialize)]
    struct Head {
        spec_version: String,
    }
    serde_json::from_str::<Head>(BEHAVIOR_SPEC)
        .map(|h| h.spec_version)
        .map_err(|e| format!("behavior-spec.json: {e}"))
}

/// The value at `key`, which must be present.
fn field<'a>(input: &'a Value, key: &str) -> Result<&'a Value, String> {
    input.get(key).ok_or_else(|| format!("missing field {key}"))
}

/// A number.
fn num(input: &Value, key: &str) -> Result<f64, String> {
    field(input, key)?
        .as_f64()
        .ok_or_else(|| format!("{key}: expected a number"))
}

/// A number, or `null` for `None`.
fn opt_num(input: &Value, key: &str) -> Result<Option<f64>, String> {
    match field(input, key)? {
        Value::Null => Ok(None),
        v => v
            .as_f64()
            .map(Some)
            .ok_or_else(|| format!("{key}: expected a number or null")),
    }
}

/// A whole number.
fn int(input: &Value, key: &str) -> Result<i64, String> {
    field(input, key)?
        .as_i64()
        .ok_or_else(|| format!("{key}: expected an integer"))
}

/// Anything with a serde shape: a sample list, a list of them, a number list.
fn decode<'a, T: Deserialize<'a>>(input: &'a Value, key: &str) -> Result<T, String> {
    T::deserialize(field(input, key)?).map_err(|e| format!("{key}: {e}"))
}

/// Anything with a serde shape, or `null` for `None`; the key must still be
/// present. (A serde `Option` field reads a missing key as `None`, which is
/// the silent withholding the rule above forbids.)
fn opt<'a, T: Deserialize<'a>>(input: &'a Value, key: &str) -> Result<Option<T>, String> {
    match field(input, key)? {
        Value::Null => Ok(None),
        _ => decode(input, key).map(Some),
    }
}

/// A stats dict; `null` is the reference's `None`, which every consumer
/// reads as "no samples" (count 0).
fn stats(input: &Value, key: &str) -> Result<Stats, String> {
    match field(input, key)? {
        Value::Null => Ok(Stats::default()),
        _ => decode(input, key),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The vector rule (`spec/README.md`): numbers within `tol`, `null` only
    /// equal to `null`, everything else exactly.
    fn close(exp: &Value, got: &Value, tol: f64) -> bool {
        match (exp, got) {
            (Value::Number(a), Value::Number(b)) => match (a.as_f64(), b.as_f64()) {
                (Some(a), Some(b)) => (a - b).abs() <= tol,
                _ => false,
            },
            (Value::Array(a), Value::Array(b)) => {
                a.len() == b.len() && a.iter().zip(b).all(|(x, y)| close(x, y, tol))
            }
            (Value::Object(a), Value::Object(b)) => {
                a.len() == b.len()
                    && a.iter()
                        .all(|(k, x)| b.get(k).is_some_and(|y| close(x, y, tol)))
            }
            _ => exp == got,
        }
    }

    /// The first three cases of a vector file, answered through `call`.
    fn answers_its_first_cases(file: &str) {
        let doc: Value = serde_json::from_str(file).expect("a vector file");
        let function = doc["function"].as_str().expect("its function");
        let tol = doc["tolerance"].as_f64().expect("its tolerance");
        for case in &doc["cases"].as_array().expect("its cases")[..3] {
            let got = call(function, &case["input"]);
            assert!(
                close(&case["expected"], &got, tol),
                "{function} / {}: expected {}, got {got}",
                case["name"],
                case["expected"]
            );
        }
    }

    fn error_of(answer: &Value) -> &str {
        answer
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or_else(|| panic!("not an error: {answer}"))
    }

    #[test]
    fn score_index_answers_its_vectors() {
        answers_its_first_cases(include_str!("../../spec/vectors/score.index.json"));
    }

    #[test]
    fn series_stats_answers_its_vectors() {
        answers_its_first_cases(include_str!("../../spec/vectors/series.stats.json"));
    }

    #[test]
    fn an_unknown_function_is_an_error() {
        assert_eq!(
            call("score.nope", &json!({})),
            json!({"error": "unknown function score.nope"})
        );
    }

    #[test]
    fn a_missing_key_is_an_error_not_a_none() {
        // `spd` absent is not `spd: null`: a misspelt key must not withhold
        // a pillar from the index.
        let answer = call("score.index", &json!({"resp": 90.0, "rel": 100.0}));
        assert_eq!(error_of(&answer), "score.index: missing field spd");
    }

    #[test]
    fn a_mistyped_key_is_an_error() {
        let answer = call(
            "score.index",
            &json!({"resp": "90", "rel": null, "spd": null}),
        );
        assert_eq!(
            error_of(&answer),
            "score.index: resp: expected a number or null"
        );
        let answer = call("series.stats", &json!({"samples": [[0.0, "fast"]]}));
        assert!(
            error_of(&answer).starts_with("series.stats: samples: "),
            "{answer}"
        );
        // A numeric third element must not decode silently as idle.
        let answer = call("series.stats", &json!({"samples": [[0.0, 12.0, 1]]}));
        assert!(
            error_of(&answer).starts_with("series.stats: samples: "),
            "{answer}"
        );
        let answer = call(
            "score.reliability",
            &json!({"outage_fraction": 0.0, "disruptions": 1.5,
                    "disruption_fraction": 0.0, "window_s": null}),
        );
        assert_eq!(
            error_of(&answer),
            "score.reliability: disruptions: expected an integer"
        );
    }

    #[test]
    fn null_is_none_only_where_the_function_takes_one() {
        let answer = call("score.loss_cost_ms", &json!({"p75_ms": null}));
        assert_eq!(
            error_of(&answer),
            "score.loss_cost_ms: p75_ms: expected a number"
        );
        // A lag nobody measured is a lag the function scores.
        assert!(call("score.responsiveness", &json!({"lag": null})).is_number());
    }

    #[test]
    fn an_input_the_function_cannot_take_is_an_error() {
        // A percentile of nothing: `nearest_rank` reads a non-empty list.
        let answer = call("series.nearest_rank", &json!({"ordered": [], "p": 0.5}));
        assert_eq!(
            error_of(&answer),
            "series.nearest_rank: ordered: expected a non-empty list"
        );
    }

    #[test]
    fn an_input_that_is_not_an_object_is_an_error() {
        let answer = call("score.band", &json!([50.0]));
        assert_eq!(error_of(&answer), "score.band: missing field score");
    }

    /// The smallest session the check's rows take: every key present.
    fn a_session() -> Value {
        json!({
            "samples": {"cloudflare-1111": [[0.0, 12.0, false], [0.5, null, false]]},
            "refused": {"google-dns": 2},
            "watched_s": 1.0,
            "down": {"streams": [
                {"bytes": 1000000, "start_s": 1.0, "end_s": 2.0, "ok": true, "status": 200}
            ]},
            "up": null,
            "failure": null
        })
    }

    #[test]
    fn a_check_session_needs_every_key_and_null_where_there_is_none() {
        let answer = call("check.session", &a_session());
        assert!(answer.get("error").is_none(), "{answer}");
        assert_eq!(answer["down_mbps"], 8.0, "a stream's `status` is not read");
        assert_eq!(answer["internet"]["count"], 2);
        for key in ["samples", "refused", "watched_s", "down", "up", "failure"] {
            let mut input = a_session();
            input.as_object_mut().unwrap().remove(key);
            assert_eq!(
                error_of(&call("check.session", &input)),
                format!("check.session: missing field {key}"),
                "an absent `{key}` is not a null one"
            );
        }
        let mut input = a_session();
        input["down"]["streams"][0]
            .as_object_mut()
            .unwrap()
            .remove("ok");
        assert!(
            error_of(&call("check.session", &input)).starts_with("check.session: down: "),
            "a stream without `ok` is not one that crossed"
        );
    }

    #[test]
    fn a_session_the_rules_cannot_read_is_an_error() {
        for (key, value, why) in [
            (
                "samples",
                json!({"a": [[0.0, -1.0, false]]}),
                "samples: a: a round trip below zero",
            ),
            (
                "watched_s",
                json!(-1.0),
                "watched_s: expected a number at or above zero",
            ),
            (
                "down",
                json!({"streams": [{"bytes": 1, "start_s": 2.0, "end_s": 1.0, "ok": true}]}),
                "a stream that ended before it started",
            ),
        ] {
            let mut input = a_session();
            input[key] = value;
            assert_eq!(
                error_of(&call("check.session", &input)),
                format!("check.session: {why}")
            );
        }
    }

    #[test]
    fn peak_sizes_takes_a_direction_and_a_rate() {
        assert_eq!(
            call(
                "check.peak_sizes",
                &json!({"direction": "down", "estimate_mbps": 100.0})
            ),
            json!({"streams": 4, "rounds": 1, "stream_bytes": 31_250_000})
        );
        assert_eq!(
            error_of(&call(
                "check.peak_sizes",
                &json!({"direction": "sideways", "estimate_mbps": 100.0})
            )),
            "check.peak_sizes: direction: expected \"down\" or \"up\""
        );
        assert_eq!(
            error_of(&call(
                "check.peak_sizes",
                &json!({"direction": "up", "estimate_mbps": -1.0})
            )),
            "check.peak_sizes: estimate_mbps: expected a number at or above zero"
        );
    }

    #[test]
    fn a_failure_is_worded_or_answers_no_words() {
        assert_eq!(
            call("check.failure", &json!({"failure": "up:timeout"})),
            json!({"words": "last check timed out"})
        );
        assert_eq!(
            call("check.failure", &json!({"failure": "timeout"})),
            json!({"words": null})
        );
        assert_eq!(
            error_of(&call("check.failure", &json!({"failure": 429}))),
            "check.failure: failure: expected a string"
        );
    }

    #[test]
    fn the_plan_takes_nothing_and_carries_the_spec_version() {
        let plan = call("check.plan", &json!({}));
        assert_eq!(plan["spec_version"], call("spec.version", &json!({})));
        assert_eq!(plan["coverage"]["min_basis_samples"], 10);
    }

    #[test]
    fn spec_version_is_the_behaviour_specs() {
        let spec: Value = serde_json::from_str(BEHAVIOR_SPEC).unwrap();
        assert!(spec["spec_version"].is_string());
        assert_eq!(call("spec.version", &json!({})), spec["spec_version"]);
    }

    #[test]
    fn functions_lists_each_function_call_answers_once() {
        let listed = call("functions", &json!({}));
        let names: Vec<&str> = listed
            .as_array()
            .expect("a list")
            .iter()
            .map(|v| v.as_str().expect("a name"))
            .collect();
        assert!(!names.is_empty());
        let unique: std::collections::BTreeSet<&str> = names.iter().copied().collect();
        assert_eq!(unique.len(), names.len(), "a name listed twice: {names:?}");
        for name in names {
            assert!(!["spec.version", "functions"].contains(&name));
            // `{}` lacks the function's keys, which is an error, but not
            // that the function is unknown.
            assert_ne!(
                call(name, &json!({})),
                json!({"error": format!("unknown function {name}")})
            );
        }
    }
}
