//! Golden vectors for Reliability on the network the machine is on,
//! written by this test and read by both runtimes.
//!
//! design/reliability-per-network.md: the window is a day of time
//! watched on one network, found by walking back through its minutes, and
//! every minute spent elsewhere is a gap for it. The ported functions that
//! follow (`unwatched_of`, `outage_stats_of`, `score::reliability`) are
//! pinned by the reference's own vectors; these pin the choosing of the
//! window and the chain through to the figure and its caption, which the
//! reference has no counterpart for. The Rust core writes what it computes
//! and the Go sink must reproduce it, as for Speed.
//!
//! Regenerate with `tools/gen-reliability-vectors.sh` and commit the result
//! with the change that needed it.

use std::path::PathBuf;

use hopsense_core::score;
use hopsense_core::store::{outage_stats_of, reliability_window, unwatched_of};
use serde_json::{Value, json};

fn vectors_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../spec/reliability-vectors.json")
}

const H: i64 = 3600;
const DAY: i64 = 86_400;
/// `now` for every case, far enough from zero that a week fits behind it.
const NOW: i64 = 100 * DAY;

/// A run of minute rows on one network: `[from, to)` every 60 s.
type Run = (i64, i64, Option<&'static str>);
/// An outage or disruption: `(ts, ended_ts, kind)`.
type Event = (i64, Option<i64>, &'static str);

struct Case {
    name: &'static str,
    runs: Vec<Run>,
    events: Vec<Event>,
    here: Option<&'static str>,
}

fn run(from: i64, to: i64, network: &'static str) -> Run {
    (NOW + from, NOW + to, Some(network))
}

fn ev(from: i64, to: i64, kind: &'static str) -> Event {
    (NOW + from, Some(NOW + to), kind)
}

fn cases() -> Vec<Case> {
    vec![
        Case {
            name: "one network all day is the day itself",
            runs: vec![run(-30 * H, 0, "home")],
            events: vec![ev(-5 * H, -5 * H + 1800, "outage")],
            here: Some("home"),
        },
        Case {
            name: "an outage on another network is not charged to this one",
            runs: vec![run(-30 * H, -3 * H, "home"), run(-3 * H, 0, "office")],
            events: vec![ev(-6 * H, -5 * H, "outage")],
            here: Some("office"),
        },
        Case {
            name: "back on a network its own day is there at once",
            runs: vec![
                run(-40 * H, -10 * H, "home"),
                run(-10 * H, -600, "office"),
                run(-600, 0, "home"),
            ],
            events: vec![
                ev(-20 * H, -20 * H + 1800, "outage"),
                ev(-4 * H, -4 * H + 3, "disruption"),
            ],
            here: Some("home"),
        },
        Case {
            name: "a night asleep does not thin the day: the window reaches past it",
            runs: vec![run(-50 * H, -16 * H, "home"), run(-2 * H, 0, "home")],
            events: vec![ev(-40 * H, -40 * H + 3, "disruption")],
            here: Some("home"),
        },
        Case {
            name: "a new network's first twenty minutes are withheld and count their blip",
            runs: vec![run(-30 * H, -1200, "home"), run(-1200, 0, "cafe")],
            events: vec![
                ev(-25 * H, -25 * H + 3, "disruption"),
                ev(-600, -597, "disruption"),
            ],
            here: Some("cafe"),
        },
        Case {
            name: "a new network with nothing seen says so",
            runs: vec![run(-30 * H, -720, "home"), run(-720, 0, "cafe")],
            events: vec![ev(-2 * H, -2 * H + 60, "outage")],
            here: Some("cafe"),
        },
        Case {
            name: "three dropouts in a network's first hour are counted as three",
            runs: vec![run(-2400, 0, "cafe")],
            events: vec![
                ev(-2000, -1997, "disruption"),
                ev(-1500, -1440, "outage"),
                ev(-900, -898, "disruption"),
            ],
            here: Some("cafe"),
        },
        Case {
            name: "less than a day of a network in a week is the whole week",
            runs: vec![
                run(-6 * DAY, -6 * DAY + 3 * H, "office"),
                run(-3 * DAY, -3 * DAY + 2 * H, "office"),
                run(-3 * DAY + 2 * H, -2 * H, "home"),
                run(-2 * H, 0, "office"),
            ],
            events: vec![ev(-6 * DAY + H, -6 * DAY + H + 600, "outage")],
            here: Some("office"),
        },
        Case {
            name: "nothing older than a week is read",
            runs: vec![
                run(-9 * DAY, -8 * DAY, "office"),
                run(-H - 1200, 0, "office"),
            ],
            events: vec![ev(-9 * DAY + H, -9 * DAY + 2 * H, "outage")],
            here: Some("office"),
        },
        Case {
            name: "an event is charged only where it overlapped this network's minutes",
            runs: vec![run(-30 * H, -2 * H, "home"), run(-2 * H, 0, "office")],
            events: vec![ev(-2 * H - 600, -2 * H + 600, "outage")],
            here: Some("office"),
        },
        Case {
            name: "minutes with no network are a network of their own",
            runs: vec![(NOW - 30 * H, NOW - 2 * H, None), run(-2 * H, 0, "home")],
            events: vec![ev(-10 * H, -10 * H + 600, "outage")],
            here: None,
        },
        Case {
            name: "an outage still open is charged to now",
            runs: vec![run(-30 * H, 0, "home")],
            events: vec![(NOW - 1800, None, "outage")],
            here: Some("home"),
        },
    ]
}

fn rows_of(runs: &[Run]) -> Vec<(i64, Option<String>)> {
    let mut rows: Vec<(i64, Option<String>)> = runs
        .iter()
        .flat_map(|&(from, to, network)| {
            (from..to)
                .step_by(60)
                .map(move |ts| (ts, network.map(str::to_string)))
        })
        .collect();
    rows.sort_by_key(|r| r.0);
    rows
}

fn built() -> Value {
    let now = NOW as f64;
    let cases: Vec<Value> = cases()
        .into_iter()
        .map(|c| {
            let rows = rows_of(&c.runs);
            // What the store's query selects: the look-back and a minute.
            let lo = (now - hopsense_core::store::RELIABILITY_LOOKBACK_S) as i64 - 60;
            let rows: Vec<_> = rows
                .into_iter()
                .filter(|(ts, _)| *ts >= lo && *ts <= NOW)
                .collect();
            let window = reliability_window(&rows, c.here, now);
            let gaps = unwatched_of(&window.minute_ts, window.seconds, now);
            let watched = window.seconds - gaps.iter().map(|&(a, b)| b - a).sum::<f64>();
            let stats = outage_stats_of(
                c.events.iter().map(|&(ts, end, kind)| (ts, end, kind.to_string())),
                window.seconds,
                now,
                &gaps,
            );
            let rel = score::reliability(
                stats.outage_fraction,
                stats.disruptions,
                stats.disruption_fraction,
                Some(watched),
            );
            let words = score::watched_words(
                watched,
                score::RELIABILITY_WINDOW_S,
                stats.outages + stats.disruptions,
            );
            json!({
                "name": c.name,
                "now": NOW,
                "here": c.here,
                "runs": c.runs.iter().map(|&(from, to, n)| json!([from, to, n])).collect::<Vec<_>>(),
                "events": c.events.iter().map(|&(ts, end, kind)| json!([ts, end, kind])).collect::<Vec<_>>(),
                "expect": {
                    "seconds": window.seconds,
                    "minutes": window.minute_ts.len(),
                    "watched_s": watched,
                    "outages": stats.outages,
                    "disruptions": stats.disruptions,
                    "outage_fraction": stats.outage_fraction,
                    "disruption_fraction": stats.disruption_fraction,
                    "score": rel,
                    "words": words,
                },
            })
        })
        .collect();
    json!({
        "version": hopsense_core::SPEC_VERSION,
        "note": "Reliability on the network the machine is on (design/reliability-per-network.md). \
                 `runs` are [from, to, network]: a minute row every 60 s in [from, to). Rows in \
                 [now - 7 d - 60, now] are read. Written by probe/core/tests/reliability_vectors.rs; \
                 verified by the Go sink. Regenerate with tools/gen-reliability-vectors.sh.",
        "cases": cases,
    })
}

#[test]
fn reliability_vectors_match() {
    let built = built();
    let path = vectors_path();
    if std::env::var("HOPSENSE_WRITE_RELIABILITY_VECTORS").is_ok() {
        let mut out = serde_json::to_string_pretty(&built).unwrap();
        out.push('\n');
        std::fs::write(&path, out).unwrap();
        return;
    }
    let on_disk: Value =
        serde_json::from_str(&std::fs::read_to_string(&path).expect("reliability-vectors.json"))
            .unwrap();
    assert_eq!(
        on_disk, built,
        "the vectors and this implementation disagree; \
         regenerate with tools/gen-reliability-vectors.sh and say why a figure moved"
    );
}
