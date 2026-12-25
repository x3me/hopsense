//! Seams: the passes of the loop between which nobody was watching, or
//! between which the wall clock was set rather than time passing.
//!
//! Every outage row is a claim about a stretch of time, and it is only worth
//! what was watched across that stretch (`design/unwatched-time.md`: a seam
//! in the loop invalidates the events, not only the series). Before
//! 2026-09-13 the agent recognised a seam only on the wall clock and only
//! once it was long enough to be an absence (`away`), so a pending run of
//! losses survived a 5–30 s freeze, a pause and a probe rebuild, and a clock
//! step looked like a sleep (`design/unwatched-time.md`).
//!
//! Two clocks, compared on every pass: the wall clock the samples are
//! stamped with, and [`crate::awake`], which counts through suspend and never
//! steps. More than [`crate::leg::UNWATCHED_AFTER_S`] on the awake clock is a
//! gap; the two disagreeing by more than [`CLOCK_STEP_S`] is a step. Pure,
//! so both are tested without a clock.

use crate::leg::UNWATCHED_AFTER_S;

/// The wall clock and the awake clock may disagree across one pass by this
/// much before the wall clock is taken to have been set. NTP slews by at most
/// half a millisecond a second; two seconds between two half-second passes is
/// a step, never drift. Windows' tick is 10–16 ms, far inside it.
pub const CLOCK_STEP_S: f64 = 2.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Seam {
    /// Nobody watched for `unwatched_s` (awake clock). `watched_until` is
    /// the wall time of the last pass before it.
    Gap {
        watched_until: f64,
        unwatched_s: f64,
    },
    /// The wall clock moved `step_s` more (or less) than time did.
    /// `watched_until` is the last pass before it, on the old wall clock —
    /// the clock every sample and row up to it was stamped with.
    Step { watched_until: f64, step_s: f64 },
}

impl Seam {
    pub fn watched_until(&self) -> f64 {
        match *self {
            Seam::Gap { watched_until, .. } | Seam::Step { watched_until, .. } => watched_until,
        }
    }
}

/// The previous pass, on both clocks.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SeamWatch {
    prev: Option<(f64, f64)>,
}

impl SeamWatch {
    pub fn new() -> SeamWatch {
        SeamWatch::default()
    }

    /// Called once per pass with both clocks. The first pass is never a
    /// seam: there is nothing before it to have missed.
    pub fn pass(&mut self, wall: f64, awake: f64) -> Option<Seam> {
        let out = self.prev.and_then(|(prev_wall, prev_awake)| {
            let awake_gap = awake - prev_awake;
            if awake_gap > UNWATCHED_AFTER_S {
                return Some(Seam::Gap {
                    watched_until: prev_wall,
                    unwatched_s: awake_gap,
                });
            }
            let step = (wall - prev_wall) - awake_gap;
            if step.abs() > CLOCK_STEP_S {
                return Some(Seam::Step {
                    watched_until: prev_wall,
                    step_s: step,
                });
            }
            None
        });
        self.prev = Some((wall, awake));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_ordinary_pass_is_no_seam_and_the_first_never_is() {
        let mut w = SeamWatch::new();
        assert_eq!(w.pass(1000.0, 5.0), None);
        for i in 1..20 {
            let t = i as f64 * 0.5;
            assert_eq!(w.pass(1000.0 + t, 5.0 + t), None);
        }
    }

    #[test]
    fn a_gap_is_measured_on_the_awake_clock_and_ends_at_the_last_pass() {
        let mut w = SeamWatch::new();
        w.pass(1000.0, 5.0);
        // Exactly the threshold is still watched, as the reference's `>`.
        assert_eq!(
            w.pass(1000.0 + UNWATCHED_AFTER_S, 5.0 + UNWATCHED_AFTER_S),
            None
        );
        let t = 1000.0 + UNWATCHED_AFTER_S;
        match w.pass(t + 12.0, 5.0 + UNWATCHED_AFTER_S + 12.0) {
            Some(Seam::Gap {
                watched_until,
                unwatched_s,
            }) => {
                assert_eq!(watched_until, t);
                assert_eq!(unwatched_s, 12.0);
            }
            other => panic!("a 12 s hole: {other:?}"),
        }
    }

    #[test]
    fn a_wall_clock_step_is_a_step_not_a_gap_in_either_direction() {
        let mut w = SeamWatch::new();
        w.pass(1000.0, 5.0);
        // NTP steps the clock an hour forward while half a second passes.
        match w.pass(4600.5, 5.5) {
            Some(Seam::Step {
                step_s,
                watched_until,
            }) => {
                assert_eq!(step_s, 3600.0);
                assert_eq!(watched_until, 1000.0);
            }
            other => panic!("forward: {other:?}"),
        }
        // …and back again.
        match w.pass(1001.0, 6.0) {
            Some(Seam::Step { step_s, .. }) => assert_eq!(step_s, -3600.0),
            other => panic!("backward: {other:?}"),
        }
        // A box with no RTC booting at 1970 and NTP fixing it.
        let mut w = SeamWatch::new();
        w.pass(12.0, 12.0);
        assert!(matches!(
            w.pass(1_789_000_000.0, 12.5),
            Some(Seam::Step { .. })
        ));
    }

    #[test]
    fn a_suspend_moves_both_clocks_and_is_a_gap() {
        let mut w = SeamWatch::new();
        w.pass(1000.0, 5.0);
        // Ten hours asleep: wall and awake both jump.
        assert!(matches!(
            w.pass(37000.0, 36005.0),
            Some(Seam::Gap { watched_until, .. }) if watched_until == 1000.0
        ));
    }

    #[test]
    fn slew_and_tick_jitter_are_neither() {
        let mut w = SeamWatch::new();
        w.pass(1000.0, 5.0);
        assert_eq!(w.pass(1000.51, 5.5), None);
        assert_eq!(w.pass(1001.0, 6.0), None);
        assert_eq!(
            w.pass(1002.9, 7.0),
            None,
            "1.9 s of disagreement is under the step"
        );
    }
}
