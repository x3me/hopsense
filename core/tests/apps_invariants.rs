//! Invariant (property) tests for the per-app verdicts.
//!
//! The verdict is the first thing this product publishes that the reference
//! implementation does not have, so there is no golden reference to catch a
//! rule that came out backwards. These properties are that safety net: they
//! say what must be true of EVERY window, not what is true of one.

use hopsense_core::apps::{self, Basis, BasisFigures, Leg, Level, Measured, Metric, MinuteFigures};
use hopsense_core::round::round_half_even;
use proptest::prelude::*;

fn opt(range: std::ops::Range<f64>) -> impl Strategy<Value = Option<f64>> {
    prop_oneof![4 => range.prop_map(Some), 1 => Just(None)]
}

fn figures() -> impl Strategy<Value = BasisFigures> {
    (
        0usize..80,
        opt(0.0..2000.0),
        opt(0.0..100.0),
        opt(0.0..500.0),
        opt(0.0..500.0),
        opt(0.0..500.0),
    )
        .prop_map(
            |(minutes, latency_p95_ms, loss_pct, near_p95, isp_p95, beyond_p95)| BasisFigures {
                minutes,
                latency_p95_ms,
                loss_pct,
                near_p95,
                isp_p95,
                beyond_p95,
            },
        )
}

fn measured() -> impl Strategy<Value = Measured> {
    (
        figures(),
        figures(),
        figures(),
        opt(0.0..1200.0),
        opt(0.0..1200.0),
        any::<bool>(),
    )
        .prop_map(
            |(quiet, busy, any_, down_mbps, up_mbps, speed_scored)| Measured {
                quiet,
                busy,
                any: any_,
                down_mbps,
                up_mbps,
                speed_scored,
            },
        )
}

fn basis_of(m: &Measured, b: Basis) -> &BasisFigures {
    match b {
        Basis::Quiet => &m.quiet,
        Basis::Busy => &m.busy,
        Basis::Any => &m.any,
    }
}

fn level_rank(l: Level) -> u8 {
    match l {
        Level::Bad => 0,
        Level::AtRisk => 1,
        Level::Good => 2,
    }
}

/// Move a measured value one step toward its `ok` anchor, i.e. strictly
/// better for the application, whichever direction the pair runs in.
fn improve(v: f64, ok: f64, fail: f64, step: f64) -> f64 {
    if ok < fail { v - step } else { v + step }
}

fn set_metric(m: &mut Measured, metric: Metric, basis: Basis, v: f64) {
    let f = match basis {
        Basis::Quiet => &mut m.quiet,
        Basis::Busy => &mut m.busy,
        Basis::Any => &mut m.any,
    };
    match metric {
        Metric::LatencyP95Ms => f.latency_p95_ms = Some(v),
        Metric::LossPct => f.loss_pct = Some(v),
        Metric::DownMbps => m.down_mbps = Some(v),
        Metric::UpMbps => m.up_mbps = Some(v),
    }
}

fn get_metric(m: &Measured, metric: Metric, basis: Basis) -> Option<f64> {
    let f = basis_of(m, basis);
    match metric {
        Metric::LatencyP95Ms => f.latency_p95_ms,
        Metric::LossPct => f.loss_pct,
        Metric::DownMbps => m.down_mbps,
        Metric::UpMbps => m.up_mbps,
    }
}

proptest! {
    /// Every published verdict is internally consistent: it names a real
    /// profile, a dimension that profile declares, the anchors of that
    /// dimension, and a headroom that is the minimum over the profile's
    /// dimensions — never a mean, never a different dimension's.
    #[test]
    fn a_verdict_reports_the_weakest_dimension_and_nothing_else(m in measured()) {
        let spec = apps::spec();
        for v in apps::verdicts(&m) {
            let p = spec.profiles.iter().find(|p| p.id == v.profile).expect("a real profile");
            let d = p.dimensions.iter()
                .find(|d| d.metric == v.metric && d.basis == v.basis)
                .expect("a dimension the profile declares");
            prop_assert_eq!(d.ok, v.ok);
            prop_assert_eq!(d.fail, v.fail);
            prop_assert!(v.headroom.is_finite());
            prop_assert!(v.measured.is_finite());
            prop_assert_eq!(v.sentence.as_str(), p.sentences.get(v.level));
            prop_assert_eq!(v.minutes, basis_of(&m, v.basis).minutes);
            prop_assert!(v.minutes >= spec.coverage.min_basis_minutes);
            // The weakest dimension, computed independently of the code path:
            // chosen and classified unrounded, reported rounded.
            let mut worst = f64::INFINITY;
            for dim in &p.dimensions {
                let value = get_metric(&m, dim.metric, dim.basis).expect("every dimension measured");
                let h = apps::headroom(dim.ok, dim.fail, value).expect("headroom");
                worst = worst.min(h);
            }
            prop_assert_eq!(v.headroom, round_half_even(worst, spec.headroom.decimals));
            prop_assert_eq!(v.level, apps::level_of(spec, worst));
        }
    }

    /// The wrong-direction case, stated as a property: a strictly better
    /// measurement never produces a worse verdict. Held for every dimension
    /// of every profile, in both anchor directions.
    #[test]
    fn a_better_measurement_never_produces_a_worse_verdict(m in measured(), step in 0.01f64..400.0) {
        let spec = apps::spec();
        let before = apps::verdicts(&m);
        for p in &spec.profiles {
            for d in &p.dimensions {
                let Some(v) = get_metric(&m, d.metric, d.basis) else { continue };
                let mut better = m.clone();
                set_metric(&mut better, d.metric, d.basis, improve(v, d.ok, d.fail, step));
                let after = apps::verdicts(&better);
                let (was, now) = (
                    before.iter().find(|x| x.profile == p.id),
                    after.iter().find(|x| x.profile == p.id),
                );
                match (was, now) {
                    // Improving one dimension can never withhold a verdict
                    // that was published, and can never lower its level.
                    (Some(was), Some(now)) => {
                        prop_assert!(level_rank(now.level) >= level_rank(was.level),
                            "{}: {:?} -> {:?} after improving {:?}", p.id, was.level, now.level, d.metric);
                        prop_assert!(now.headroom >= was.headroom - 1e-9);
                    }
                    (Some(_), None) => prop_assert!(false, "{}: improving a figure withheld the verdict", p.id),
                    _ => {}
                }
            }
        }
    }

    /// Withhold, never invent: take any one dimension's input away and the
    /// profile that reads it publishes nothing at all — not a verdict from
    /// the dimensions that remain.
    #[test]
    fn a_profile_with_a_missing_input_yields_nothing(m in measured()) {
        let spec = apps::spec();
        for p in &spec.profiles {
            for d in &p.dimensions {
                let mut blind = m.clone();
                match (d.metric, d.basis) {
                    (Metric::LatencyP95Ms, b) => match b {
                        Basis::Quiet => blind.quiet.latency_p95_ms = None,
                        Basis::Busy => blind.busy.latency_p95_ms = None,
                        Basis::Any => blind.any.latency_p95_ms = None,
                    },
                    (Metric::LossPct, b) => match b {
                        Basis::Quiet => blind.quiet.loss_pct = None,
                        Basis::Busy => blind.busy.loss_pct = None,
                        Basis::Any => blind.any.loss_pct = None,
                    },
                    (Metric::DownMbps, _) => blind.down_mbps = None,
                    (Metric::UpMbps, _) => blind.up_mbps = None,
                }
                prop_assert!(
                    !apps::verdicts(&blind).iter().any(|v| v.profile == p.id),
                    "{} answered without its {:?}", p.id, d.metric
                );
            }
        }
    }

    /// A basis under the coverage floor answers nothing that reads it, and
    /// the floor is checked before any figure is looked at.
    #[test]
    fn a_thin_basis_answers_nothing_that_reads_it(m in measured()) {
        let spec = apps::spec();
        for v in apps::verdicts(&m) {
            prop_assert!(basis_of(&m, v.basis).minutes >= spec.coverage.min_basis_minutes);
        }
    }

    /// A verdict never contradicts the leg it blames: blame only ever
    /// appears on a verdict that is not good, only on the latency
    /// dimension, and only when that leg genuinely owns the round trip and
    /// is the only one that does.
    #[test]
    fn a_verdict_never_contradicts_the_leg_it_blames(m in measured()) {
        let spec = apps::spec();
        for v in apps::verdicts(&m) {
            let Some(leg) = v.blame else { continue };
            prop_assert_ne!(v.level, Level::Good, "a working application blamed a hop");
            prop_assert_eq!(v.metric, spec.blame.metric, "blame on a dimension that cannot be apportioned");
            let f = basis_of(&m, v.basis);
            let near = f.near_p95.expect("blame needs the gateway leg");
            let beyond = f.beyond_p95.expect("blame needs the far leg");
            let isp = f.isp_p95.unwrap_or(0.0);
            let total = near + isp + beyond;
            prop_assert!(total > 0.0);
            let share = |x: f64| x / total;
            let named = match leg { Leg::Local => near, Leg::Isp => isp, Leg::Beyond => beyond };
            prop_assert!(share(named) >= spec.blame.min_share_of_total,
                "blamed a leg holding {:.3} of the round trip", share(named));
            let over = [near, isp, beyond].iter().filter(|x| share(**x) >= spec.blame.min_share_of_total).count();
            prop_assert_eq!(over, 1, "blamed one hop when the split named more than one");
        }
    }
}

// ------------------------------------------------------- the aggregation

fn minute() -> impl Strategy<Value = MinuteFigures> {
    (
        // The three tags the agent sends, plus the empty one a row from
        // before the tag existed carries.
        prop_oneof![
            4 => Just("idle"),
            4 => Just("loaded"),
            4 => Just("mixed"),
            1 => Just(""),
        ],
        prop_oneof![9 => Just("ok"), 1 => Just("wan-down"), 1 => Just("local-down")],
        opt(0.0..3000.0),
        opt(0.0..1.0),
        opt(0.0..800.0),
        opt(0.0..800.0),
        opt(0.0..800.0),
        opt(0.0..800.0),
    )
        .prop_map(|(load, state, p95, loss, l, i, b, w)| MinuteFigures {
            load: load.into(),
            state: state.into(),
            internet_p95: p95,
            internet_loss: loss,
            local_p95: l,
            isp_p95: i,
            beyond_p95: b,
            wan_p95: w,
        })
}

proptest! {
    /// No minute is in both quiet and busy, and `any` is every counted
    /// minute. A minute counted twice would silently move a verdict.
    ///
    /// The two load bases do NOT have to add up to `any`: a row written
    /// before the load tag existed carries none, and an untagged minute
    /// belongs to no load state rather than being guessed into one. It
    /// still counts as coverage, which is all `any` is used for.
    #[test]
    fn a_minute_is_in_at_most_one_load_basis_and_an_untagged_one_is_in_neither(
        rows in prop::collection::vec(minute(), 0..120)
    ) {
        let m = apps::measure(&rows, None, None, false);
        let countable = rows.iter()
            .filter(|r| r.state == "ok" && r.internet_loss.is_some());
        let untagged = countable.clone().filter(|r| r.load.is_empty()).count();
        prop_assert_eq!(m.any.minutes, countable.count());
        prop_assert_eq!(m.quiet.minutes + m.busy.minutes + untagged, m.any.minutes);
    }

    /// A minute in which nothing came back can never flatter the loss, and
    /// can never invent a latency. This is the specific backwards result the
    /// aggregation could produce: dropping silent minutes entirely would
    /// make a dead line look clean.
    #[test]
    fn a_silent_minute_raises_loss_and_leaves_latency_alone(
        rows in prop::collection::vec(minute(), 1..60)
    ) {
        let base = apps::measure(&rows, None, None, false);
        let mut with_silence = rows.clone();
        with_silence.push(MinuteFigures {
            load: "loaded".into(),
            state: "ok".into(),
            internet_p95: None,
            internet_loss: Some(1.0),
            ..MinuteFigures::default()
        });
        let after = apps::measure(&with_silence, None, None, false);
        prop_assert_eq!(after.busy.minutes, base.busy.minutes + 1);
        prop_assert_eq!(after.busy.latency_p95_ms, base.busy.latency_p95_ms);
        if let (Some(a), Some(b)) = (after.busy.loss_pct, base.busy.loss_pct) {
            prop_assert!(a >= b - 1e-9, "a lost minute lowered the loss: {b} -> {a}");
        }
    }

    /// Every figure the aggregation publishes is inside the range of the
    /// minutes it was built from: a mean can never leave its own inputs.
    #[test]
    fn no_basis_figure_leaves_the_range_of_its_minutes(
        rows in prop::collection::vec(minute(), 0..120)
    ) {
        let m = apps::measure(&rows, None, None, false);
        let live: Vec<&MinuteFigures> = rows.iter()
            .filter(|r| r.state == "ok" && r.internet_loss.is_some())
            .collect();
        for (f, want) in [
            (&m.quiet, "idle"),
            (&m.busy, "busy"),
            (&m.any, "any"),
        ] {
            let mine: Vec<&&MinuteFigures> = live.iter().filter(|r| match want {
                "idle" => r.load == "idle",
                "busy" => r.load == "loaded" || r.load == "mixed",
                _ => true,
            }).collect();
            prop_assert_eq!(f.minutes, mine.len());
            if let Some(v) = f.latency_p95_ms {
                let vals: Vec<f64> = mine.iter().filter_map(|r| r.internet_p95).collect();
                prop_assert!(!vals.is_empty());
                let (lo, hi) = (vals.iter().cloned().fold(f64::INFINITY, f64::min),
                                vals.iter().cloned().fold(f64::NEG_INFINITY, f64::max));
                prop_assert!(v >= lo - 1e-9 && v <= hi + 1e-9);
            }
            if let Some(v) = f.loss_pct {
                prop_assert!((0.0..=100.0).contains(&v), "loss {v} outside 0..100");
            }
        }
    }
}
