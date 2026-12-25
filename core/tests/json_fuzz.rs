//! The model's JSON entry point over arbitrary inputs: every function it
//! lists answers anything a page could send with a value or an
//! `{"error": "<what>"}`, and never panics, which in the WebAssembly build
//! would be a trap. Inputs are shaped like each function's own vector cases
//! (`spec/vectors/`, `spec/check-vectors/`) so they reach the model, with
//! extreme numbers, empty lists, nulls, keys left out and values of the
//! wrong kind mixed in; and some are a real case with one key's value
//! replaced, because an input as deep as a check's session almost never
//! decodes when every field is drawn at random. Each function must answer
//! enough of them with a value (`MIN_ANSWERED`), so a decoder that refused
//! everything fails here rather than passing as "never panicked".

use std::collections::HashMap;

use hopsense_model::json::call;
use proptest::prelude::*;
use proptest::test_runner::{Config, TestRunner};
use serde_json::{Map, Value, json};

/// One function's vector cases: every case's input, and every string a
/// key takes across them (`"down"` and `"up"`, a failure's reason), which a
/// random string would almost never spell.
struct Template {
    name: String,
    cases: Vec<Map<String, Value>>,
    words: HashMap<String, Vec<String>>,
}

/// Each function `call` lists, found by the file's `function` in the two
/// directories the WebAssembly harness reads.
fn templates() -> Vec<Template> {
    let spec = concat!(env!("CARGO_MANIFEST_DIR"), "/../spec");
    let mut found: HashMap<String, Vec<Map<String, Value>>> = HashMap::new();
    for dir in ["vectors", "check-vectors"] {
        let Ok(entries) = std::fs::read_dir(format!("{spec}/{dir}")) else {
            continue;
        };
        for path in entries.flatten().map(|e| e.path()) {
            if path.extension().is_none_or(|x| x != "json") {
                continue;
            }
            let doc: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap())
                .unwrap_or_else(|e| panic!("{}: {e}", path.display()));
            // A stateful machine's cases have steps, not an input.
            let Some(function) = doc["function"].as_str() else {
                continue;
            };
            let inputs: Vec<Map<String, Value>> = doc["cases"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|c| c["input"].as_object().cloned())
                .collect();
            if !inputs.is_empty() {
                found
                    .entry(function.to_string())
                    .or_default()
                    .extend(inputs);
            }
        }
    }
    let names: Vec<String> = serde_json::from_value(call("functions", &json!({}))).unwrap();
    assert!(!names.is_empty());
    names
        .into_iter()
        .map(|name| {
            let cases = found.remove(&name).unwrap_or_else(|| {
                panic!(
                    "{name}: no vector file under spec/vectors or spec/check-vectors; \
                     the fuzz shapes its inputs from one"
                )
            });
            let mut words: HashMap<String, Vec<String>> = HashMap::new();
            for (key, value) in cases.iter().flatten() {
                if let Some(word) = value.as_str() {
                    let seen = words.entry(key.clone()).or_default();
                    if !seen.iter().any(|w| w == word) {
                        seen.push(word.to_string());
                    }
                }
            }
            Template { name, cases, words }
        })
        .collect()
}

fn number() -> BoxedStrategy<Value> {
    prop_oneof![
        any::<i64>().prop_map(Value::from),
        any::<f64>()
            .prop_filter("JSON has no NaN or infinity", |x| x.is_finite())
            .prop_map(Value::from),
        (-2000.0..2000.0f64).prop_map(Value::from),
        prop::sample::select(vec![0.0, -1.0, 1e308, -1e308, 5e-324, 0.5, 100.0])
            .prop_map(Value::from),
    ]
    .boxed()
}

fn maybe_number() -> BoxedStrategy<Value> {
    prop_oneof![3 => number(), 1 => Just(Value::Null)].boxed()
}

fn sample() -> BoxedStrategy<Value> {
    (number(), maybe_number(), any::<bool>())
        .prop_map(|(t, rtt, loaded)| json!([t, rtt, loaded]))
        .boxed()
}

fn samples() -> BoxedStrategy<Value> {
    prop::collection::vec(sample(), 0..12)
        .prop_map(Value::Array)
        .boxed()
}

/// The keys of a series' stats, the one object most functions take.
const STATS_KEYS: [&str; 8] = [
    "count", "loss", "p50", "p75", "p95", "max", "jitter", "last",
];

fn stats_dict() -> BoxedStrategy<Value> {
    prop::collection::btree_map(
        prop::sample::select(STATS_KEYS.to_vec()),
        maybe_number(),
        0..9,
    )
    .prop_map(|m| Value::Object(m.into_iter().map(|(k, v)| (k.to_string(), v)).collect()))
    .boxed()
}

/// Any JSON value at all.
fn anything() -> BoxedStrategy<Value> {
    let leaf = prop_oneof![
        Just(Value::Null),
        any::<bool>().prop_map(Value::Bool),
        number(),
        "[a-z.-]{0,12}".prop_map(Value::String),
    ];
    leaf.prop_recursive(3, 32, 6, |inner| {
        prop_oneof![
            prop::collection::vec(inner.clone(), 0..6).prop_map(Value::Array),
            prop::collection::btree_map("[a-z_]{1,8}", inner, 0..5)
                .prop_map(|m| Value::Object(m.into_iter().collect())),
        ]
    })
    .boxed()
}

/// A value of the same kind as `template`, the way a page would build one;
/// a string is mostly one of `words`, the ones the key's cases use.
fn like(template: &Value, words: &[String]) -> BoxedStrategy<Value> {
    match template {
        Value::String(_) if !words.is_empty() => prop_oneof![
            3 => prop::sample::select(words.to_vec()).prop_map(Value::String),
            1 => like(template, &[]),
        ]
        .boxed(),
        // A key left null in the first case and spelled in others (a
        // session's `failure`).
        Value::Null if !words.is_empty() => prop_oneof![
            2 => prop::sample::select(words.to_vec()).prop_map(Value::String),
            1 => Just(Value::Null),
            1 => maybe_number(),
        ]
        .boxed(),
        Value::Null => maybe_number(),
        // A count, such as `disruptions` or `samples`.
        Value::Number(n) if !n.is_f64() => prop_oneof![
            6 => (-5i64..200).prop_map(Value::from),
            2 => any::<i64>().prop_map(Value::from),
            1 => number(),
            1 => Just(Value::Null),
        ]
        .boxed(),
        Value::Number(_) => prop_oneof![9 => number(), 1 => Just(Value::Null)].boxed(),
        Value::Bool(_) => any::<bool>().prop_map(Value::Bool).boxed(),
        Value::String(_) => prop_oneof![
            prop::sample::select(vec!["ok", "wan-down", "local-down", "tunnel-down", ""])
                .prop_map(|s| Value::String(s.to_string())),
            "[a-z-]{0,12}".prop_map(Value::String),
        ]
        .boxed(),
        // An empty map (a session's `refused`, counts by target).
        Value::Object(map) if map.is_empty() => prop_oneof![
            2 => Just(json!({})),
            2 => stats_dict(),
            1 => Just(Value::Null),
        ]
        .boxed(),
        // A structure of its own (a session's speed test, its samples by
        // target): the same keys, each like its own value.
        Value::Object(map) if !map.keys().all(|k| STATS_KEYS.contains(&k.as_str())) => {
            let fields: Vec<BoxedStrategy<Option<(String, Value)>>> = map
                .iter()
                .map(|(key, value)| {
                    let key = key.clone();
                    prop_oneof![
                        9 => like(value, &[]).prop_map(move |v| Some((key.clone(), v))),
                        1 => Just(None),
                    ]
                    .boxed()
                })
                .collect();
            prop_oneof![
                9 => fields.prop_map(|kvs| Value::Object(kvs.into_iter().flatten().collect())),
                1 => Just(Value::Null),
            ]
            .boxed()
        }
        Value::Object(_) => prop_oneof![4 => stats_dict(), 1 => Just(Value::Null)].boxed(),
        Value::Array(items) => match items.first() {
            // A list of structures (a speed test's streams), or of lists of
            // them (its rounds).
            Some(first @ Value::Object(_)) => prop::collection::vec(like(first, &[]), 0..6)
                .prop_map(Value::Array)
                .boxed(),
            Some(first @ Value::Array(inner)) if inner.first().is_some_and(Value::is_object) => {
                prop::collection::vec(like(first, &[]), 0..5)
                    .prop_map(Value::Array)
                    .boxed()
            }
            // A list of sample lists.
            Some(Value::Array(inner)) if inner.first().is_some_and(Value::is_array) => {
                prop::collection::vec(samples(), 0..5)
                    .prop_map(Value::Array)
                    .boxed()
            }
            // A sample list.
            Some(Value::Array(_)) => samples(),
            // A number list.
            Some(_) => prop_oneof![
                9 => prop::collection::vec(number(), 0..10).prop_map(Value::Array),
                1 => samples(),
            ]
            .boxed(),
            // A list whose element kind the case left open.
            None => prop_oneof![
                prop::collection::vec(number(), 0..10).prop_map(Value::Array),
                samples(),
                prop::collection::vec(samples(), 0..5).prop_map(Value::Array),
            ]
            .boxed(),
        },
    }
}

/// An input with the template's keys: mostly the right kind, sometimes
/// anything, sometimes left out.
fn input_like(template: &Template) -> BoxedStrategy<Value> {
    let fields: Vec<BoxedStrategy<Option<(String, Value)>>> = template.cases[0]
        .iter()
        .map(|(key, value)| {
            let (k1, k2) = (key.clone(), key.clone());
            let words = template.words.get(key).map_or(&[][..], Vec::as_slice);
            prop_oneof![
                18 => like(value, words).prop_map(move |v| Some((k1.clone(), v))),
                1 => anything().prop_map(move |v| Some((k2.clone(), v))),
                1 => Just(None),
            ]
            .boxed()
        })
        .collect();
    fields
        .prop_map(|kvs| Value::Object(kvs.into_iter().flatten().collect()))
        .boxed()
}

/// One of the function's own cases, as it is or with one key's value drawn
/// like it: close enough to a real input that a deep one still decodes.
fn near_a_case(template: &Template) -> BoxedStrategy<Value> {
    let words = template.words.clone();
    prop::sample::select(template.cases.clone())
        .prop_flat_map(move |case| {
            let keys: Vec<String> = case.keys().cloned().collect();
            if keys.is_empty() {
                return Just(Value::Object(case)).boxed();
            }
            let words = words.clone();
            prop::sample::select(keys)
                .prop_flat_map(move |key| {
                    let seen = words.get(&key).cloned().unwrap_or_default();
                    let (case, key2) = (case.clone(), key.clone());
                    prop_oneof![
                        1 => Just(None),
                        3 => like(&case[key.as_str()], &seen).prop_map(Some),
                    ]
                    .prop_map(move |value| {
                        let mut input = case.clone();
                        if let Some(value) = value {
                            input.insert(key2.clone(), value);
                        }
                        Value::Object(input)
                    })
                })
                .boxed()
        })
        .boxed()
}

/// How many of a function's 1000 inputs must come back with a value rather
/// than an error. The inputs are shaped like the function's own vector
/// cases so that they reach the model; a decoder that refused everything,
/// or a template that drifted from what the function takes, would answer
/// every one with an error and still never panic, which is all the loop
/// below asks of an answer.
const MIN_ANSWERED: usize = 100;

#[test]
fn every_function_answers_any_input_and_never_panics() {
    for template in templates() {
        let name = &template.name;
        let mut runner = TestRunner::new(Config {
            cases: 1000,
            failure_persistence: None,
            ..Config::default()
        });
        let answered = std::cell::Cell::new(0usize);
        let inputs = prop_oneof![
            2 => input_like(&template),
            1 => near_a_case(&template),
        ];
        let result = runner.run(&inputs, |input| {
            let answer = call(name, &input);
            if let Some(error) = answer.get("error") {
                prop_assert!(error.is_string(), "{answer}");
            } else {
                answered.set(answered.get() + 1);
            }
            Ok(())
        });
        if let Err(e) = result {
            panic!("{name}: {e}");
        }
        eprintln!("{name}: {} of 1000 answered", answered.get());
        assert!(
            answered.get() >= MIN_ANSWERED,
            "{name}: only {} of 1000 inputs reached the model (at least {MIN_ANSWERED} must)",
            answered.get()
        );
    }
}
