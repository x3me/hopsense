//! The paired far leg against a real capture (2026-09-26,
//! `design/paired-legs.md`): three minutes on a Wi-Fi whose router
//! round trip had a 229 ms p95, one echo to the router and one to 1.1.1.1
//! sent back to back five times a second. `[t, router_ms, internet_ms]`.

use hopsense_core::score::{self, PAIRED_MIN_POINT, PAIRED_MIN_WINDOW};
use hopsense_core::series::{Sample, Series};

fn capture() -> Vec<(f64, Option<f64>, Option<f64>)> {
    let raw: Vec<(f64, Option<f64>, Option<f64>)> =
        serde_json::from_str(include_str!("data/paired-bad-wifi.json")).unwrap();
    assert!(raw.len() > 700);
    raw
}

/// What the paired probe writes for each round (`probe::pair::sample`).
fn written(raw: &[(f64, Option<f64>, Option<f64>)]) -> Vec<Sample> {
    raw.iter()
        .filter_map(|&(t, r, a)| match (r, a) {
            (Some(r), Some(a)) => Some(Sample::new(t, Some(a - r), false)),
            (Some(_), None) => Some(Sample::new(t, None, false)),
            _ => None,
        })
        .collect()
}

#[test]
fn through_a_bad_wifi_every_five_second_point_is_the_line() {
    let raw = capture();
    let t0 = raw[0].0;
    let mut points = Vec::new();
    let mut subtracted = Vec::new();
    let mut i = 0;
    while i + 25 <= raw.len() {
        let w = &raw[i..i + 25];
        let diffs: Vec<f64> = written(w).iter().filter_map(|s| s.rtt).collect();
        points.push(score::paired_point_ms(&diffs, PAIRED_MIN_POINT));
        // Today's rule at the agent's density: two probes a second per leg,
        // never the same instant, means subtracted.
        let mean = |v: Vec<f64>| v.iter().sum::<f64>() / v.len() as f64;
        let r = mean(
            w.iter()
                .enumerate()
                .filter(|(j, _)| j % 5 == 0 || j % 5 == 2)
                .filter_map(|(_, x)| x.1)
                .collect(),
        );
        let a = mean(
            w.iter()
                .enumerate()
                .filter(|(j, _)| j % 5 == 1 || j % 5 == 3)
                .filter_map(|(_, x)| x.2)
                .collect(),
        );
        subtracted.push(score::wan_point_ms(Some(a), Some(r)));
        i += 25;
    }
    let _ = t0;
    let withheld = |v: &[Option<f64>]| v.iter().filter(|p| p.is_none()).count();
    assert_eq!(withheld(&points), 0, "no gap: {points:?}");
    for p in points.iter().flatten() {
        assert!(
            (1.5..=8.0).contains(p),
            "a point outside the line's band: {p}"
        );
    }
    // The present rule on the same packets: gaps, and figures far off.
    assert!(withheld(&subtracted) >= 5, "{subtracted:?}");
    assert!(
        subtracted.iter().flatten().any(|v| *v > 30.0),
        "{subtracted:?}"
    );
}

#[test]
fn over_the_live_window_and_a_minute_the_leg_is_steady() {
    let raw = capture();
    let all = written(&raw);
    for chunk in all.chunks(60) {
        if chunk.len() < 60 {
            continue;
        }
        let leg = score::paired_leg(chunk, PAIRED_MIN_WINDOW);
        let p50 = leg.p50.expect("a window of pairs has a median");
        assert!((2.0..=7.0).contains(&p50), "{leg:?}");
        assert!(
            leg.p75 >= leg.p50 && leg.p95 >= leg.p75 && leg.max >= leg.p95,
            "{leg:?}"
        );
        assert_eq!(leg.count, chunk.len());
    }
}

#[test]
fn the_rules_on_the_statistic() {
    let s = |rtt: Option<f64>| Sample::new(0.0, rtt, false);
    // Too few pairs: unknown, never a subtraction.
    let few: Vec<Sample> = (0..9).map(|_| s(Some(4.0))).collect();
    let leg = score::paired_leg(&few, PAIRED_MIN_WINDOW);
    assert_eq!((leg.count, leg.p50, leg.loss), (9, None, None));
    // A router answering pings slower than it forwards: withheld, loss stands.
    let slow: Vec<Sample> = (0..20)
        .map(|i| s(if i < 2 { None } else { Some(-6.0) }))
        .collect();
    let leg = score::paired_leg(&slow, PAIRED_MIN_WINDOW);
    assert_eq!(leg.p50, None);
    assert!((leg.loss.unwrap() - 0.1).abs() < 1e-9);
    // A few negative pairs among good ones decide nothing: floored, kept.
    let mixed: Vec<Sample> = (0..20)
        .map(|i| s(Some(if i % 5 == 0 { -2.0 } else { 4.0 })))
        .collect();
    let leg = score::paired_leg(&mixed, PAIRED_MIN_WINDOW);
    assert_eq!(leg.p50, Some(4.0));
    assert!(leg.max.unwrap() >= leg.p95.unwrap());
    // Losses past the router with the router answering.
    let lossy: Vec<Sample> = (0..20)
        .map(|i| s(if i % 4 == 0 { None } else { Some(5.0) }))
        .collect();
    let leg = score::paired_leg(&lossy, PAIRED_MIN_WINDOW);
    assert_eq!(leg.loss, Some(0.25));
    assert_eq!(leg.p50, Some(5.0));
    // A point: too few, inverted, floored.
    assert_eq!(score::paired_point_ms(&[4.0; 4], PAIRED_MIN_POINT), None);
    assert_eq!(score::paired_point_ms(&[-3.0; 8], PAIRED_MIN_POINT), None);
    assert_eq!(
        score::paired_point_ms(&[-0.5, -0.5, -0.4, -0.2, -0.3], PAIRED_MIN_POINT),
        Some(0.0)
    );
    let _ = Series::stats(&few);
}
