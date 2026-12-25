//! Invariant (property) tests: the wrong-direction class. A derived figure
//! must never come out backwards, out of order, negative, or invented from
//! an unknown, whatever the input stream looks like.

use hopsense_core::away;
use hopsense_core::merged::merged_stats;
use hopsense_core::round::round_half_even;
use hopsense_core::score;
use hopsense_core::series::{Sample, Series, Stats};
use proptest::prelude::*;

fn rtt() -> impl Strategy<Value = Option<f64>> {
    prop_oneof![
        3 => (0.0f64..5000.0).prop_map(Some),
        1 => Just(None),
    ]
}

/// A sample stream with strictly increasing timestamps.
fn stream() -> impl Strategy<Value = Vec<Sample>> {
    prop::collection::vec((0.01f64..2.0, rtt(), any::<bool>()), 0..200).prop_map(|v| {
        let mut t = 1000.0;
        v.into_iter()
            .map(|(dt, r, l)| {
                t += dt;
                Sample::new(t, r, l)
            })
            .collect()
    })
}

fn opt(range: std::ops::Range<f64>) -> impl Strategy<Value = Option<f64>> {
    prop_oneof![4 => range.prop_map(Some), 1 => Just(None)]
}

/// Any stats dict at all, ordered or not, with holes.
fn stats() -> impl Strategy<Value = Stats> {
    (
        0usize..500,
        opt(0.0..1.0),
        opt(0.0..1000.0),
        opt(0.0..1000.0),
        opt(0.0..1000.0),
        opt(0.0..100.0),
        opt(0.0..1000.0),
        opt(0.0..1000.0),
    )
        .prop_map(|(count, loss, p50, p75, p95, jitter, last, max)| Stats {
            count,
            loss,
            p50,
            p75,
            p95,
            jitter,
            last,
            max,
        })
}

fn le(a: Option<f64>, b: Option<f64>) -> bool {
    match (a, b) {
        (Some(x), Some(y)) => x <= y,
        _ => true,
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    #[test]
    fn stats_are_ordered_bounded_and_honest(samples in stream()) {
        let st = Series::stats(&samples);
        prop_assert_eq!(st.count, samples.len());
        let replies = samples.iter().filter(|s| s.rtt.is_some()).count();
        if samples.is_empty() {
            prop_assert_eq!(st.loss, None);
        } else {
            let loss = st.loss.unwrap();
            prop_assert!((0.0..=1.0).contains(&loss));
            prop_assert!((loss - (samples.len() - replies) as f64 / samples.len() as f64).abs() < 1e-12);
        }
        // None iff nothing replied — never a zero standing in for "unknown".
        prop_assert_eq!(st.p50.is_none(), replies == 0);
        prop_assert_eq!(st.p75.is_none(), replies == 0);
        prop_assert_eq!(st.p95.is_none(), replies == 0);
        prop_assert_eq!(st.max.is_none(), replies == 0);
        prop_assert_eq!(st.last.is_none(), replies == 0);
        prop_assert_eq!(st.jitter.is_none(), replies == 0);
        prop_assert!(le(st.p50, st.p75) && le(st.p75, st.p95) && le(st.p95, st.max));
        if let Some(j) = st.jitter { prop_assert!(j >= 0.0); }
        if let Some(m) = st.max {
            let true_max = samples.iter().filter_map(|s| s.rtt).fold(0.0, f64::max);
            prop_assert!((m - round_half_even(true_max, 2)).abs() < 1e-9);
        }
    }

    #[test]
    fn merged_stats_of_one_list_is_series_stats(samples in stream()) {
        prop_assert_eq!(merged_stats(std::slice::from_ref(&samples)), Series::stats(&samples));
        prop_assert_eq!(merged_stats(&[samples.clone(), vec![]]), Series::stats(&samples));
    }

    #[test]
    fn merged_stats_stays_ordered(a in stream(), b in stream(), c in stream()) {
        let st = merged_stats(&[a.clone(), b.clone(), c.clone()]);
        prop_assert_eq!(st.count, a.len() + b.len() + c.len());
        prop_assert!(le(st.p50, st.p75) && le(st.p75, st.p95) && le(st.p95, st.max));
        if let Some(l) = st.loss { prop_assert!((0.0..=1.0).contains(&l)); }
        if let Some(j) = st.jitter { prop_assert!(j >= 0.0); }
    }

    #[test]
    fn wan_from_never_invents_and_never_clamps_to_perfect(total in stats(), local in stats()) {
        check_subtraction(&total, &local)?;
    }

    #[test]
    fn edge_legs_obey_the_same_rules(total in stats(), edge in stats(), local in stats()) {
        let legs = score::edge_legs(&total, &edge, &local);
        prop_assert_eq!(&legs.isp, &score::wan_from(&edge, &local));
        prop_assert_eq!(&legs.beyond, &score::wan_from(&total, &edge));
        check_subtraction(&edge, &local)?;
        check_subtraction(&total, &edge)?;
    }

    #[test]
    fn lag_is_monotone_in_p75_jitter_and_loss(
        p75 in 0.0f64..2000.0, jitter in 0.0f64..200.0, loss in 0.0f64..1.0, d in 0.0f64..100.0, dl in 0.0f64..0.5
    ) {
        let base = Stats { count: 10, loss: Some(loss), p75: Some(p75), jitter: Some(jitter), ..Stats::default() };
        let l0 = score::lag_ms(&base).unwrap();
        prop_assert!(l0 >= 0.0);
        let more_p75 = Stats { p75: Some(p75 + d), ..base.clone() };
        prop_assert!(score::lag_ms(&more_p75).unwrap() >= l0);
        let more_jitter = Stats { jitter: Some(jitter + d), ..base.clone() };
        prop_assert!(score::lag_ms(&more_jitter).unwrap() >= l0);
        let more_loss = Stats { loss: Some(f64::min(1.0, loss + dl)), ..base.clone() };
        prop_assert!(score::lag_ms(&more_loss).unwrap() >= l0);
    }

    #[test]
    fn responsiveness_is_monotone_non_increasing_in_lag(lag in 0.0f64..3000.0, d in 0.0f64..500.0) {
        let a = score::responsiveness(Some(lag));
        let b = score::responsiveness(Some(lag + d));
        prop_assert!((0.0..=100.0).contains(&a));
        prop_assert!(b <= a);
    }

    #[test]
    fn index_sits_between_its_parts_and_is_the_worst_alone(
        resp in opt(0.0..100.0), rel in opt(0.0..100.0), spd in opt(0.0..100.0)
    ) {
        let parts: Vec<f64> = [resp, rel, spd].into_iter().flatten().collect();
        let idx = score::index(resp, rel, spd);
        prop_assert_eq!(idx.is_none(), parts.is_empty());
        if let Some(i) = idx {
            let lo = parts.iter().cloned().fold(f64::INFINITY, f64::min);
            let hi = parts.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
            prop_assert!(i as f64 >= lo.floor() - 0.5, "{i} below min {lo}");
            prop_assert!(i as f64 <= hi.ceil() + 0.5, "{i} above max {hi}");
            if parts.len() == 1 {
                prop_assert_eq!(i, hopsense_core::round::round_to_int(parts[0]));
            }
            // Weakest link: the index never exceeds the worst part by more
            // than the nudge the others may add.
            prop_assert!(i as f64 <= lo + (1.0 - score::INDEX_WORST_WEIGHT) * 100.0 + 0.5);
        }
    }

    #[test]
    fn round_half_even_is_idempotent_and_close(x in -1.0e6f64..1.0e6, n in 0usize..4) {
        let r = round_half_even(x, n);
        prop_assert_eq!(round_half_even(r, n), r);
        let unit = 10f64.powi(-(n as i32));
        prop_assert!((r - x).abs() <= 0.5 * unit + 1e-9 * x.abs() + 1e-12, "{x} -> {r} at {n}");
    }
}

/// The subtraction rules `wan_from` must obey for any pair of inputs.
fn check_subtraction(total: &Stats, local: &Stats) -> Result<(), TestCaseError> {
    let w = score::wan_from(total, local);
    prop_assert_eq!(w.count, total.count);
    let pairs = [
        (total.p50, local.p50, w.p50),
        (total.p75, local.p75, w.p75),
        (total.p95, local.p95, w.p95),
        (total.max, local.max, w.max),
    ];
    for (t, l, out) in pairs {
        if let Some(v) = out {
            prop_assert!(v >= 0.0);
        }
        match (t, l) {
            (Some(t), Some(l)) if l > t + score::WAN_INVERSION_TOLERANCE_MS => {
                // An inverted local is withheld — never a 0.0 that reads as
                // a perfect ISP leg.
                prop_assert_eq!(out, None, "inverted local must withhold, got {:?}", out);
            }
            (Some(_), Some(_)) => prop_assert!(out.is_some()),
            _ => prop_assert_eq!(out, None, "an unknown side must stay unknown"),
        }
    }
    // Monotone across the order statistics that were derived.
    prop_assert!(le(w.p50, w.p75) && le(w.p75, w.p95) && le(w.p95, w.max));
    for v in [w.jitter, w.loss, w.last].into_iter().flatten() {
        prop_assert!(v >= 0.0);
    }
    if total.jitter.is_none() {
        prop_assert_eq!(w.jitter, None);
    }
    if total.loss.is_none() {
        prop_assert_eq!(w.loss, None);
    }
    if total.last.is_none() {
        prop_assert_eq!(w.last, None);
    }
    Ok(())
}

// ------------------------------------------------------------- absences
//
// The away machinery derives one number — an interval — and states one
// gate. Both have a wrong direction, and both are cheap to get wrong:
// an interval that ends before it began, and a suppression window that
// either never closes (a real outage silently lost) or closes early (a
// laptop waking up charged to its provider).

proptest! {
    #[test]
    fn an_absence_never_ends_before_it_began(
        beat in 1_000.0f64..2_000_000_000.0,
        gasp_offset in -5000.0f64..5000.0,
        gap in 0.0f64..100_000.0,
        announced in any::<bool>(),
    ) {
        let departed = announced.then_some(away::Departed {
            at: beat + gasp_offset,
            why: away::Departure::Sleep,
        });
        let mut w = away::AwayWatch::new(Some(beat), departed);
        if let Some(r) = w.alive(beat + gap) {
            prop_assert!(r.from <= r.to, "{r:?}");
            prop_assert!(r.seconds() >= 0.0, "{r:?}");
            let rec = r.record();
            prop_assert!(
                rec.ended_ts.unwrap() > rec.ts,
                "a closed absence is at least a second long: {rec:?}"
            );
            prop_assert!(away::REASONS.contains(&r.reason()));
        }
    }

    #[test]
    fn a_return_always_suppresses_exactly_its_window(
        beat in 1_000.0f64..2_000_000_000.0,
        gap in (away::RESUME_AFTER_S + 0.001)..100_000.0,
        peek in 0.0f64..(away::WAKE_SUPPRESS_S * 3.0),
    ) {
        let mut w = away::AwayWatch::new(Some(beat), None);
        let back = beat + gap;
        w.alive(back);
        prop_assert_eq!(
            w.suppressed(back + peek),
            peek < away::WAKE_SUPPRESS_S,
            "the window must close exactly once, at {} s",
            away::WAKE_SUPPRESS_S
        );
        // And no arbiter may read a sample from inside it, whatever the
        // stream looks like: an outage dated into the window would undo
        // the window.
        prop_assert!(w.event_floor() >= back);
    }

    #[test]
    fn an_ordinary_tick_is_never_an_absence(
        beat in 1_000.0f64..2_000_000_000.0,
        dt in 0.0f64..away::RESUME_AFTER_S,
    ) {
        let mut w = away::AwayWatch::new(Some(beat), None);
        prop_assert_eq!(w.alive(beat + dt), None);
        prop_assert!(!w.suppressed(beat + dt));
    }
}
