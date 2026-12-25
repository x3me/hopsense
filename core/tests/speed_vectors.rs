//! Golden vectors for Speed as it is taken from a line's own history,
//! written by this test and read by both runtimes.
//!
//! These exist because of 2026-09-22. The agent and the sink each carried
//! their own copy of the selection, the agent's passed no baseline into
//! `score::speed`, and the two published 59 and 32 for the same minute and
//! the same three checks. The behaviour spec had asked for that baseline
//! all along; golden vectors pinned `score::speed` itself and could not
//! see the inputs either side chose to hand it.
//!
//! So the rule is now one function, `score::speed_from_history`, and this
//! file pins it: the Rust core writes what it computes and the Go sink
//! must reproduce it, the way the per-app vectors already work.
//!
//! Regenerate with `tools/gen-speed-vectors.sh` and commit the result with
//! the change that needed it. A moved figure is a change to what the
//! product tells a subscriber about their line.

use std::path::PathBuf;

use hopsense_core::score::{self, SpeedCheck};
use serde_json::{Value, json};

fn vectors_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../spec/speed-vectors.json")
}

const HOUR: f64 = 3600.0;
const DAY: f64 = 86_400.0;

fn check(ts: f64, down: f64, up: f64) -> SpeedCheck {
    SpeedCheck {
        ts,
        down_mbps: down,
        up_mbps: Some(up),
        band_mhz: None,
    }
}

/// A check that carries the Wi-Fi band it ran on (2026-11-15).
fn on(band_mhz: u32, ts: f64, down: f64, up: f64) -> SpeedCheck {
    SpeedCheck {
        band_mhz: Some(band_mhz),
        ..check(ts, down, up)
    }
}

/// `now` for every case, far enough from zero that a thirty-day window
/// fits behind it.
const NOW: f64 = 100.0 * DAY;

/// Each case exists to pin one rule, and its name says which.
/// One case: its name, the checks the median is taken from, the checks the
/// normal is taken from, and a fresh saturating test if the case has one.
type Case = (&'static str, Vec<SpeedCheck>, Vec<SpeedCheck>, Option<f64>);

/// Cases about which checks still describe the link (2026-09-23): the
/// same, plus when the link last changed under the network.
type LinkCase = (
    &'static str,
    Vec<SpeedCheck>,
    Vec<SpeedCheck>,
    Option<f64>,
    Option<f64>,
);

fn link_cases() -> Vec<LinkCase> {
    let steady: Vec<SpeedCheck> = (0..6)
        .map(|i| check(NOW - (i as f64 + 1.0) * HOUR, 190.0, 80.0))
        .collect();
    // A MacBook Air, 2026-09-23: an evening at 190 on 5 GHz, a night of
    // checks on 2.4 GHz, and a morning back on 5 GHz.
    let mut night = vec![
        check(NOW - 0.6 * HOUR, 4.0, 15.0),
        check(NOW - 1.7 * HOUR, 15.0, 30.0),
        check(NOW - 2.6 * HOUR, 21.0, 25.0),
    ];
    night.extend((0..6).map(|i| check(NOW - (8.0 + i as f64) * HOUR, 190.0, 90.0)));
    let mut morning = vec![check(NOW - 0.2 * HOUR, 195.0, 97.0)];
    morning.extend(night.iter().copied());
    let mut two_on_5 = vec![check(NOW - 0.1 * HOUR, 188.0, 95.0)];
    two_on_5.extend(morning.iter().copied());
    vec![
        (
            "checks older than three hours are not the line now",
            steady
                .iter()
                .map(|c| check(c.ts - 3.0 * HOUR, c.down_mbps, 80.0))
                .collect(),
            steady.clone(),
            None,
            None,
        ),
        (
            "a night of checks on the other band still counts until the band changes",
            night.clone(),
            night.clone(),
            None,
            None,
        ),
        (
            "after a band change one check is shown and cannot set the index",
            morning.clone(),
            morning.clone(),
            None,
            Some(NOW - 0.25 * HOUR),
        ),
        (
            "two checks on the new band set it",
            two_on_5.clone(),
            two_on_5,
            None,
            Some(NOW - 0.25 * HOUR),
        ),
        (
            "a band change with no check since withholds the figure, not the normal",
            steady.clone(),
            steady,
            None,
            Some(NOW - 0.5 * HOUR),
        ),
    ]
}

/// Cases about the band a check ran on (2026-11-15): the same as a link
/// case, plus the band the link is on now. A check that carries its band
/// counts on the same band whatever happened in between; one that does
/// not, or with no band now, falls under the newest band change as before.
type BandCase = (
    &'static str,
    Vec<SpeedCheck>,
    Vec<SpeedCheck>,
    Option<f64>,
    Option<f64>,
    Option<u32>,
);

fn band_cases() -> Vec<BandCase> {
    // Two checks on 5 GHz a quarter of an hour and an hour and a quarter
    // ago, and a normal of six more behind them.
    let mut on_5: Vec<SpeedCheck> = vec![
        on(5180, NOW - 0.25 * HOUR, 240.0, 90.0),
        on(5180, NOW - 1.25 * HOUR, 250.0, 95.0),
    ];
    on_5.extend((0..6).map(|i| check(NOW - (5.0 + i as f64) * HOUR, 260.0, 95.0)));
    // A check made during the excursion to 2.4 GHz, newest of all.
    let mut excursion = vec![on(2437, NOW - 0.05 * HOUR, 40.0, 20.0)];
    excursion.extend(on_5.iter().copied());
    vec![
        (
            "back on the band its checks were made on, they count again",
            on_5.clone(),
            on_5.clone(),
            None,
            // The mesh moved it to 2.4 GHz and back two minutes later.
            Some(NOW - 300.0),
            Some(5180),
        ),
        (
            "back through a disconnection the newest band change still names the other band",
            on_5.clone(),
            on_5.clone(),
            None,
            Some(NOW - 420.0),
            // Another channel on the same band.
            Some(5745),
        ),
        (
            "a link that moved to the other band and stayed counts none of the first's checks",
            on_5.clone(),
            on_5.clone(),
            None,
            Some(NOW - 0.1 * HOUR),
            Some(2412),
        ),
        (
            "a check made on the other band does not count back on the first",
            excursion.clone(),
            excursion,
            None,
            Some(NOW - 0.02 * HOUR),
            Some(5180),
        ),
        (
            "a check that does not say its band falls under the newest band change",
            vec![
                on(5180, NOW - 0.25 * HOUR, 240.0, 90.0),
                check(NOW - 1.25 * HOUR, 250.0, 95.0),
            ],
            on_5.clone(),
            None,
            Some(NOW - HOUR),
            Some(5180),
        ),
        (
            "with no band now every check falls under the newest band change",
            on_5.clone(),
            on_5.clone(),
            None,
            Some(NOW - HOUR),
            None,
        ),
        (
            "the bands part where a band change parts them",
            vec![
                on(5955, NOW - 0.1 * HOUR, 300.0, 100.0),
                on(4899, NOW - 0.2 * HOUR, 10.0, 5.0),
                on(4900, NOW - 0.3 * HOUR, 200.0, 80.0),
                on(5954, NOW - 0.4 * HOUR, 210.0, 85.0),
            ],
            on_5.clone(),
            None,
            None,
            Some(5180),
        ),
        (
            "on the same band a check older than three hours is still too old",
            vec![
                on(5180, NOW - 3.1 * HOUR, 240.0, 90.0),
                on(5180, NOW - 4.0 * HOUR, 250.0, 95.0),
            ],
            on_5,
            None,
            None,
            Some(5180),
        ),
    ]
}

fn cases() -> Vec<Case> {
    // A line being itself: six hourly checks around 190.
    let steady: Vec<SpeedCheck> = (0..6)
        .map(|i| check(NOW - (i as f64 + 1.0) * HOUR, 190.0, 80.0))
        .collect();

    // A MacBook Air: a night on 2.4 GHz, then the recovery check.
    let mut recovered = vec![
        check(NOW - 0.5 * HOUR, 132.4, 90.0),
        check(NOW - 1.5 * HOUR, 18.9, 23.8),
        check(NOW - 2.5 * HOUR, 6.6, 21.7),
    ];
    recovered.extend((0..6).map(|i| check(NOW - (4.0 + i as f64) * HOUR, 190.0, 80.0)));

    vec![
        ("nothing measured yet", vec![], vec![], None),
        (
            "one check is shown and cannot set the index",
            vec![check(NOW - HOUR, 310.0, 210.0)],
            vec![check(NOW - HOUR, 310.0, 210.0)],
            None,
        ),
        (
            "two checks can set it, and there is no normal yet",
            vec![
                check(NOW - HOUR, 310.0, 210.0),
                check(NOW - 2.0 * HOUR, 300.0, 200.0),
            ],
            vec![
                check(NOW - HOUR, 310.0, 210.0),
                check(NOW - 2.0 * HOUR, 300.0, 200.0),
            ],
            None,
        ),
        (
            "of two checks the lower is taken, never the better",
            vec![
                check(NOW - HOUR, 300.0, 200.0),
                check(NOW - 2.0 * HOUR, 20.0, 15.0),
            ],
            vec![
                check(NOW - HOUR, 300.0, 200.0),
                check(NOW - 2.0 * HOUR, 20.0, 15.0),
            ],
            None,
        ),
        ("a steady line", steady.clone(), steady.clone(), None),
        (
            "the median ignores a fourth check however good",
            vec![
                check(NOW - HOUR, 10.0, 10.0),
                check(NOW - 2.0 * HOUR, 12.0, 11.0),
                check(NOW - 3.0 * HOUR, 11.0, 12.0),
                check(NOW - 4.0 * HOUR, 900.0, 900.0),
            ],
            steady.clone(),
            None,
        ),
        (
            "a line at a tenth of its normal is charged for it",
            recovered.clone(),
            recovered.clone(),
            None,
        ),
        (
            "a normal older than the window is forgotten",
            vec![
                check(NOW - HOUR, 50.0, 20.0),
                check(NOW - 2.0 * HOUR, 50.0, 20.0),
            ],
            (0..6)
                .map(|i| {
                    check(
                        NOW - (score::BASELINE_DAYS + 1.0 + i as f64) * DAY,
                        900.0,
                        300.0,
                    )
                })
                .collect(),
            None,
        ),
        (
            "four checks are not a normal and five are",
            (0..4)
                .map(|i| check(NOW - (i as f64 + 1.0) * HOUR, 40.0, 20.0))
                .collect(),
            (0..4)
                .map(|i| check(NOW - (i as f64 + 1.0) * HOUR, 40.0, 20.0))
                .collect(),
            None,
        ),
        (
            "a fresh saturating test withdraws a figure it contradicts",
            steady.clone(),
            steady.clone(),
            Some(600.0),
        ),
        (
            "an upload missing from a check does not sink the median",
            vec![
                SpeedCheck {
                    ts: NOW - HOUR,
                    down_mbps: 200.0,
                    up_mbps: None,
                    band_mhz: None,
                },
                check(NOW - 2.0 * HOUR, 200.0, 80.0),
                check(NOW - 3.0 * HOUR, 200.0, 82.0),
            ],
            steady,
            None,
        ),
    ]
}

fn encode(pick: &score::SpeedPick) -> Value {
    json!({
        "down_mbps": pick.down_mbps,
        "up_mbps": pick.up_mbps,
        "baseline_down": pick.baseline_down,
        "samples": pick.samples,
        "scored": pick.scored,
        "score": pick.score,
    })
}

fn built() -> Value {
    let all = cases()
        .into_iter()
        .map(|(name, recent, window, peak)| (name, recent, window, peak, None, None))
        .chain(
            link_cases()
                .into_iter()
                .map(|(name, recent, window, peak, since)| {
                    (name, recent, window, peak, since, None)
                }),
        )
        .chain(band_cases());
    // A band is written only where a case has one, so every case from
    // before the band was carried reads exactly as it did.
    let cases: Vec<Value> = all
        .map(|(name, recent, window, peak, link_since, band_now)| {
            let pick = score::speed_from_history(&recent, &window, NOW, peak, link_since, band_now);
            let as_json = |cs: &[SpeedCheck]| -> Vec<Value> {
                cs.iter()
                    .map(|c| {
                        let mut v =
                            json!({"ts": c.ts, "down_mbps": c.down_mbps, "up_mbps": c.up_mbps});
                        if let Some(b) = c.band_mhz {
                            v["band_mhz"] = json!(b);
                        }
                        v
                    })
                    .collect()
            };
            let mut case = json!({
                "name": name,
                "now": NOW,
                "peak_down": peak,
                "link_since": link_since,
                "recent": as_json(&recent),
                "window": as_json(&window),
                "expect": encode(&pick),
            });
            if let Some(b) = band_now {
                case["band_now"] = json!(b);
            }
            case
        })
        .collect();
    json!({
        "version": hopsense_core::SPEC_VERSION,
        "note": "Speed from a line's own history. Written by probe/core/tests/speed_vectors.rs; \
                 verified by the Go sink. Regenerate with tools/gen-speed-vectors.sh.",
        "cases": cases,
    })
}

#[test]
fn speed_vectors_match() {
    let built = built();
    let path = vectors_path();
    if std::env::var("HOPSENSE_WRITE_SPEED_VECTORS").is_ok() {
        let mut out = serde_json::to_string_pretty(&built).unwrap();
        out.push('\n');
        std::fs::write(&path, out).unwrap();
        return;
    }
    let on_disk: Value =
        serde_json::from_str(&std::fs::read_to_string(&path).expect("speed-vectors.json")).unwrap();
    assert_eq!(
        on_disk, built,
        "the vectors and this implementation disagree; \
         regenerate with tools/gen-speed-vectors.sh and say why a figure moved"
    );
}

/// A check counts on the band a band change would not part it from: the
/// model's `wifi_band` is the agent's `wifi::band_of`, which decides a band
/// change, at every frequency a radio reports and past them.
#[test]
fn the_rules_bands_are_the_band_changes() {
    use hopsense_core::wifi::band_of;
    for f in (0..=8_000).chain([u32::MAX]) {
        for g in [2412, 2437, 4900, 5180, 5745, 5954, 5955, 6115, 7115] {
            assert_eq!(
                score::wifi_band(f) == score::wifi_band(g),
                band_of(f) == band_of(g),
                "{f} MHz and {g} MHz"
            );
        }
    }
}

/// The band cases say what their names claim, so a regenerated file that
/// quietly moved one is caught here before the sink is asked.
#[test]
fn the_band_cases_count_what_they_say() {
    let samples: Vec<(&str, i64)> = band_cases()
        .into_iter()
        .map(|(name, recent, window, peak, since, band)| {
            (
                name,
                score::speed_from_history(&recent, &window, NOW, peak, since, band).samples,
            )
        })
        .collect();
    assert_eq!(
        samples.iter().map(|s| s.1).collect::<Vec<_>>(),
        [2, 2, 0, 2, 1, 1, 2, 0],
        "{samples:?}"
    );
}
