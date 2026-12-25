//! Port of the load-related pieces of `nexthopd/daemon.py`: the idle/loaded
//! split (`Daemon.bufferbloat`, `Daemon._drain`) and `check_ready`.

use serde::{Deserialize, Serialize};

use crate::merged::merged_stats;
use crate::round::round_half_even;
use crate::score::{self, Drain};
use crate::series::{Sample, Series, Stats};

/// Probes needed on each side of the idle/loaded split before their ratio
/// is reported.
pub const MIN_LOAD_SPLIT_SAMPLES: usize = 10;
/// Queueing can only ADD delay: a loaded/idle ratio below this says the
/// split itself is untrustworthy, so it is withheld.
pub const MIN_PLAUSIBLE_INFLATION: f64 = 0.95;
/// Below this the RADIO's negotiated rate cannot be read for what it is:
/// Wi-Fi power save makes an idle link look busy under a lower floor, so a
/// rate drop seen under it is the power saving and not the channel.
///
/// A property of the radio, and the only thing this constant was ever
/// about — its comment has said so since it was ported. What it must NOT
/// be is a congestion threshold; see [`busy_floor_bps`].
pub const TRAFFIC_FLOOR_BPS: f64 = 25_000.0;

/// The floor above which a link is carrying enough to have a queue worth
/// measuring, when nothing is known about the line's capacity.
///
/// `TRAFFIC_FLOOR_BPS` was doing this job too, and it is the wrong number
/// for it by three orders of magnitude: 25 kB/s is 0.05 % of a 400 Mbps
/// line, so almost every minute with any traffic at all was tagged
/// "loaded". Across 1,716 of our own minutes carrying both figures,
/// `lag_loaded` was FASTER than `lag_idle` in 913 of them — 53.2 %, a coin
/// flip, which is what two buckets holding the same thing look like. That
/// is why `MIN_PLAUSIBLE_INFLATION` has been withholding the ratio for
/// months and why the drain has never once been measurable.
pub const BUSY_FLOOR_BPS: f64 = 125_000.0;

/// …and as a fraction of the line's own measured capacity, which is the
/// part that actually scales. A fixed rate cannot serve a 10 Mbps line and
/// a gigabit one at once.
pub const BUSY_FLOOR_FRACTION: f64 = 0.10;

/// What counts as "carrying traffic" on this line, in bytes per second.
///
/// The larger of [`BUSY_FLOOR_BPS`] and a tenth of the measured capacity.
/// The capacity is the same figure the Speed score is judged against, so
/// nothing new has to be invented or measured for this.
///
/// `None` — no content check has run on this network yet — falls back to
/// the fixed floor rather than to zero: not knowing the capacity is not a
/// reason to call every packet a load.
pub fn busy_floor_bps(capacity_down_mbps: Option<f64>) -> f64 {
    let from_capacity = capacity_down_mbps
        .filter(|m| *m > 0.0)
        .map(|mbps| mbps * 1_000_000.0 / 8.0 * BUSY_FLOOR_FRACTION)
        .unwrap_or(0.0);
    f64::max(BUSY_FLOOR_BPS, from_capacity)
}
/// A content check measures the line, and a link that has just associated
/// is not the line yet.
pub const CHECK_SETTLE_S: f64 = 60.0;
/// But a slow link must still be measured eventually.
pub const CHECK_DEFER_MAX_S: f64 = 600.0;
/// How recently a peak test must have run to contradict the everyday basis.
pub const PEAK_FRESH_S: f64 = 3600.0;
/// Bufferbloat window, seconds.
pub const BUFFERBLOAT_WINDOW_S: f64 = 300.0;

/// Port of `daemon.check_ready` (0.2.17): is the link in a fit state to be
/// measured?
pub fn check_ready(
    now: f64,
    assoc_since: Option<f64>,
    rate_low_since: Option<f64>,
    waiting_since: Option<f64>,
    settle_s: f64,
    max_defer_s: f64,
) -> bool {
    if let Some(w) = waiting_since {
        if now - w >= max_defer_s {
            return true;
        }
    }
    if let Some(a) = assoc_since {
        if now - a < settle_s {
            return false;
        }
    }
    rate_low_since.is_none()
}

/// What `Daemon.bufferbloat` returns.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Bloat {
    pub idle: Option<f64>,
    pub loaded: Option<f64>,
    pub inflation: Option<f64>,
    pub loaded_samples: usize,
    pub idle_samples: usize,
    pub loaded_p50: Option<f64>,
    pub loaded_p95: Option<f64>,
    pub idle_p50: Option<f64>,
    pub drain: Drain,
}

/// The idle/loaded split: each instrument's samples split by load on their
/// own (`Series::split_by_load`), and each half's merged stats, every
/// instrument counting once. What [`bufferbloat`] reads, and the halves the
/// web check shows.
pub struct Split {
    /// Per instrument, in the order given: (idle, loaded).
    pub lists: Vec<(Vec<Sample>, Vec<Sample>)>,
    pub idle: Stats,
    pub loaded: Stats,
}

pub fn split(lists: &[Vec<Sample>]) -> Split {
    let lists: Vec<(Vec<Sample>, Vec<Sample>)> =
        lists.iter().map(|l| Series::split_by_load(l)).collect();
    let idle_lists: Vec<Vec<Sample>> = lists.iter().map(|s| s.0.clone()).collect();
    let loaded_lists: Vec<Vec<Sample>> = lists.iter().map(|s| s.1.clone()).collect();
    Split {
        idle: merged_stats(&idle_lists),
        loaded: merged_stats(&loaded_lists),
        lists,
    }
}

/// Port of `Daemon.bufferbloat` (0.2.26) over the seated instruments' sample
/// lists: Lag while idle vs while carrying traffic, the ratio withheld
/// below the sample floor and below the plausibility floor.
pub fn bufferbloat(lists: &[Vec<Sample>]) -> Bloat {
    let Split {
        lists: splits,
        idle: idle_st,
        loaded: loaded_st,
    } = split(lists);
    let (n_idle, n_loaded) = (idle_st.count, loaded_st.count);
    // measured_lag, not lag_ms (spec 1.2.1): a half in which every probe
    // was lost has no latency, and the 1500 anchor published as `loaded` or
    // `idle` became a 187x "inflation", a congested verdict through
    // `pressure`, and a `lag_idle` of 1500 on the wire.
    let idle_lag = score::measured_lag(&idle_st);
    let loaded_lag = score::measured_lag(&loaded_st);
    let mut inflation = None;
    // Python: `if idle_lag and loaded_lag and idle_lag > 0 …` — 0.0 is falsy.
    if let (Some(i), Some(l)) = (idle_lag, loaded_lag) {
        if i != 0.0
            && l != 0.0
            && i > 0.0
            && n_idle >= MIN_LOAD_SPLIT_SAMPLES
            && n_loaded >= MIN_LOAD_SPLIT_SAMPLES
        {
            let ratio = l / i;
            if ratio >= MIN_PLAUSIBLE_INFLATION {
                inflation = Some(round_half_even(f64::max(1.0, ratio), 2));
            }
        }
    }
    Bloat {
        idle: idle_lag,
        loaded: loaded_lag,
        inflation,
        loaded_samples: n_loaded,
        idle_samples: n_idle,
        loaded_p50: loaded_st.p50,
        loaded_p95: loaded_st.p95,
        idle_p50: idle_st.p50,
        drain: drain(lists, &splits),
    }
}

/// Each instrument uses its own idle floor. Settled readings are upper
/// bounds: keep the minimum. Censored readings are lower bounds: keep the
/// maximum only when no instrument observed recovery. A recovery we could
/// not resolve withholds the duration rather than promoting a slower probe.
fn drain(lists: &[Vec<Sample>], splits: &[(Vec<Sample>, Vec<Sample>)]) -> Drain {
    let mut upper = Drain::default();
    let mut lower = Drain::default();
    let mut unresolved = None;
    for (source, (samples, (idle, _))) in lists.iter().zip(splits).enumerate() {
        let base = if idle.is_empty() {
            None
        } else {
            Series::stats(idle).p50
        };
        let mut d = score::drain_after_load(samples, base);
        d.source = Some(source);
        if d.unresolved {
            unresolved.get_or_insert(d);
        }
        if let Some(ms) = d.ms {
            if d.settled == Some(true) {
                if upper.ms.is_none_or(|v| ms < v) {
                    upper = d;
                }
            } else if lower.ms.is_none_or(|v| ms > v) {
                lower = d;
            }
        }
    }
    unresolved.unwrap_or(if upper.ms.is_some() { upper } else { lower })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_busy_floor_scales_with_the_line_and_never_below_its_own_floor() {
        // A fixed rate cannot serve both ends of the range.
        assert_eq!(busy_floor_bps(Some(400.0)), 5_000_000.0, "400 Mbps");
        assert_eq!(busy_floor_bps(Some(1000.0)), 12_500_000.0, "a gigabit line");
        // A slow line keeps the fixed floor: a tenth of 5 Mbps is 62.5 kB/s,
        // which is back in the territory the old constant was wrong in.
        assert_eq!(busy_floor_bps(Some(5.0)), BUSY_FLOOR_BPS, "5 Mbps");
        // And not knowing is not a reason to call every packet a load.
        assert_eq!(busy_floor_bps(None), BUSY_FLOOR_BPS);
        assert_eq!(busy_floor_bps(Some(0.0)), BUSY_FLOOR_BPS);
        assert_eq!(busy_floor_bps(Some(-1.0)), BUSY_FLOOR_BPS);
    }

    #[test]
    fn the_radio_floor_is_not_the_congestion_floor() {
        // The whole defect in one assertion: one constant was answering two
        // questions three orders of magnitude apart.
        assert!(
            busy_floor_bps(None) > TRAFFIC_FLOOR_BPS * 4.0,
            "a congestion threshold must not be a power-save threshold"
        );
    }

    #[test]
    fn check_ready_rules() {
        assert!(check_ready(100.0, None, None, None, 60.0, 600.0));
        assert!(!check_ready(100.0, Some(70.0), None, None, 60.0, 600.0));
        assert!(check_ready(200.0, Some(70.0), None, None, 60.0, 600.0));
        assert!(!check_ready(200.0, None, Some(190.0), None, 60.0, 600.0));
        assert!(check_ready(
            1000.0,
            Some(990.0),
            Some(990.0),
            Some(100.0),
            60.0,
            600.0
        ));
    }

    #[test]
    fn inflation_withheld_when_backwards_or_thin() {
        let mut idle: Vec<Sample> = (0..20)
            .map(|i| Sample::new(i as f64, Some(10.0), false))
            .collect();
        let loaded: Vec<Sample> = (20..40)
            .map(|i| Sample::new(i as f64, Some(8.0), true))
            .collect();
        idle.extend(loaded);
        let b = bufferbloat(&[idle.clone()]);
        assert_eq!(b.inflation, None); // 0.8 < 0.95: withheld
        let mut idle2: Vec<Sample> = (0..20)
            .map(|i| Sample::new(i as f64, Some(10.0), false))
            .collect();
        idle2.extend((20..40).map(|i| Sample::new(i as f64, Some(30.0), true)));
        let b = bufferbloat(&[idle2]);
        assert_eq!(b.inflation, Some(3.0));
        assert_eq!(b.loaded_samples, 20);
        let thin: Vec<Sample> = (0..5)
            .map(|i| Sample::new(i as f64, Some(30.0), true))
            .collect();
        assert_eq!(bufferbloat(&[thin]).inflation, None);
    }
}
