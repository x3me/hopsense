//! Port of `nexthopd/probes.py` — the rolling sample window and its
//! statistics. The probes themselves live in `hopsense_core::probe`.

use std::collections::VecDeque;

use serde::{Deserialize, Serialize};

use crate::round::{fmean, median, round_half_even};

/// One probe result: when, how long the round trip took (`None` = nothing
/// came back), and whether the link was carrying traffic at the time.
///
/// On the wire (and in the golden vectors) a sample is the reference's tuple
/// `[t, rtt_ms_or_null, loaded]`; a two-element sample reads as idle.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sample {
    pub t: f64,
    pub rtt: Option<f64>,
    pub loaded: bool,
}

impl Serialize for Sample {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        (self.t, self.rtt, self.loaded).serialize(s)
    }
}

impl<'de> Deserialize<'de> for Sample {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let raw: Vec<serde_json::Value> = Vec::deserialize(d)?;
        if raw.len() < 2 {
            return Err(serde::de::Error::custom(
                "a sample has at least two elements",
            ));
        }
        let t = raw[0]
            .as_f64()
            .ok_or_else(|| serde::de::Error::custom("sample t"))?;
        let rtt = if raw[1].is_null() {
            None
        } else {
            Some(
                raw[1]
                    .as_f64()
                    .ok_or_else(|| serde::de::Error::custom("sample rtt"))?,
            )
        };
        let loaded = raw
            .get(2)
            .map(|v| {
                v.as_bool()
                    .ok_or_else(|| serde::de::Error::custom("sample loaded"))
            })
            .transpose()?
            .unwrap_or(false);
        Ok(Sample { t, rtt, loaded })
    }
}

impl Sample {
    pub fn new(t: f64, rtt: Option<f64>, loaded: bool) -> Self {
        Sample { t, rtt, loaded }
    }
}

/// Latency percentiles, jitter and loss over a set of samples.
/// Port of the dict `Series.stats` returns; `None` is the reference's `None`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Stats {
    /// Accepts the reference's looser JSON (`null`, or a float) as well.
    #[serde(default, deserialize_with = "de_count")]
    pub count: usize,
    #[serde(default)]
    pub loss: Option<f64>,
    #[serde(default)]
    pub p50: Option<f64>,
    #[serde(default)]
    pub p75: Option<f64>,
    #[serde(default)]
    pub p95: Option<f64>,
    #[serde(default)]
    pub jitter: Option<f64>,
    #[serde(default)]
    pub last: Option<f64>,
    #[serde(default)]
    pub max: Option<f64>,
}

fn de_count<'de, D: serde::Deserializer<'de>>(d: D) -> Result<usize, D::Error> {
    let v: Option<serde_json::Value> = Option::deserialize(d)?;
    Ok(match v {
        Some(serde_json::Value::Number(n)) => n
            .as_u64()
            .or_else(|| n.as_f64().map(|f| f.max(0.0) as u64))
            .unwrap_or(0) as usize,
        _ => 0,
    })
}

impl Stats {
    pub fn empty() -> Stats {
        Stats::default()
    }
}

/// Port of `probes.nearest_rank`: nearest-rank percentile of a NON-EMPTY
/// sorted slice. `round` here is Python's, half to even.
pub fn nearest_rank(ordered: &[f64], p: f64) -> f64 {
    let n = ordered.len();
    debug_assert!(n > 0);
    let idx = round_half_even(p * (n as f64 - 1.0), 0) as i64;
    let i = idx.clamp(0, n as i64 - 1) as usize;
    ordered[i]
}

/// A pending probe older than `interval * 2.5 + 1.0` is a loss (the
/// behaviour spec's `PENDING_GRACE_RULE`): the agent's probes charge one
/// when its grace runs out, and the web check reads an answer later than
/// this as lost.
pub fn pending_grace_s(interval_s: f64) -> f64 {
    interval_s * 2.5 + 1.0
}

/// How far past `now` a sample may be stamped and still be read by
/// [`Series::since`].
pub const SINCE_FUTURE_S: f64 = 1.0;

/// Port of `probes.Series`: a rolling window of samples for one target.
/// Single-owner; the daemon wraps it in a mutex when probe threads write it.
#[derive(Debug)]
pub struct Series {
    pub window_s: f64,
    samples: VecDeque<Sample>,
}

impl Default for Series {
    fn default() -> Self {
        Series::new(1830.0)
    }
}

impl Series {
    pub fn new(window_s: f64) -> Series {
        Series {
            window_s,
            samples: VecDeque::new(),
        }
    }

    /// Port of `Series.add`: record one result, tagged with the load state
    /// the link was in when it landed, and drop what fell out of the window.
    ///
    /// Kept in time order, which the reference gets by construction and
    /// this agent did not: a lost probe is charged when its timeout expires
    /// and stamped with its send time, so it arrived behind replies sent
    /// after it. Everything that reads the series in order took the wrong
    /// sample for the last one, and the drain read "over 3699 ms" where the
    /// ordered series says "over 1000 ms" (scoring-review 26, 2026-09-23).
    /// A late sample is inserted where its time belongs; it is near the
    /// back, so the walk is short.
    pub fn add(&mut self, t: f64, rtt: Option<f64>, loaded: bool) {
        let sample = Sample::new(t, rtt, loaded);
        let at = self
            .samples
            .iter()
            .rposition(|s| s.t <= t)
            .map_or(0, |i| i + 1);
        self.samples.insert(at, sample);
        // Cut from the sample's own time, as the reference does: after a
        // wall clock set back, the new samples are the older-looking ones,
        // and cutting from the newest would drop everything after the step.
        let cutoff = t - self.window_s;
        while let Some(front) = self.samples.front() {
            if front.t < cutoff {
                self.samples.pop_front();
            } else {
                break;
            }
        }
    }

    /// Port of `Series.since`, with the clock passed in, and an upper bound
    /// the reference does not have: nothing stamped more than
    /// [`SINCE_FUTURE_S`] after `now`.
    ///
    /// A wall clock set backwards leaves every sample taken before it in the
    /// future of every read after it, and without the bound those samples
    /// sat in each leg window and minute for as long as the step
    /// (`design/unwatched-time.md`). The daemon also clears the
    /// series at a step; this is the belt to that brace. The tolerance
    /// covers a probe thread stamping a sample a moment after the loop read
    /// its clock.
    pub fn since(&self, seconds: f64, now: f64) -> Vec<Sample> {
        let cutoff = now - seconds;
        let ceiling = now + SINCE_FUTURE_S;
        self.samples
            .iter()
            .filter(|s| s.t >= cutoff && s.t <= ceiling)
            .copied()
            .collect()
    }

    pub fn all(&self) -> Vec<Sample> {
        self.samples.iter().copied().collect()
    }

    /// The samples in time order, borrowed: for a reader that walks the
    /// newest few under the lock, once a second, where [`Series::since`]
    /// would copy the window to read a count.
    pub fn iter(&self) -> impl DoubleEndedIterator<Item = &Sample> + '_ {
        self.samples.iter()
    }

    /// Forget every sample. Used when the agent returns from an absence:
    /// what was measured before a hole in the record says nothing about the
    /// window after it, and leaving it in would let a stale reply stand
    /// beside a fresh loss in the same statistic.
    pub fn clear(&mut self) {
        self.samples.clear();
    }

    /// Whether a probe sent after `t` has been answered. The samples are in
    /// time order, so the walk stops at the first one sent at `t` or before.
    ///
    /// The daemon asks it of everything past the router while the router
    /// probe is refused: something past the router answering is what tells
    /// a machine refusing its router alone (macOS's Local Network denial)
    /// from a machine with no network at all (design/blocked-and-no-network.md).
    /// Strictly after: a reply to a probe sent in the same instant as the
    /// first refusal says nothing about the time since.
    pub fn replied_after(&self, t: f64) -> bool {
        self.samples
            .iter()
            .rev()
            .take_while(|s| s.t > t)
            .any(|s| s.rtt.is_some())
    }

    pub fn len(&self) -> usize {
        self.samples.len()
    }

    pub fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }

    /// Port of `Series.split_by_load`: `(idle, loaded)`.
    pub fn split_by_load(samples: &[Sample]) -> (Vec<Sample>, Vec<Sample>) {
        let idle = samples.iter().filter(|s| !s.loaded).copied().collect();
        let loaded = samples.iter().filter(|s| s.loaded).copied().collect();
        (idle, loaded)
    }

    /// Port of `Series.stats` (0.2.26).
    ///
    /// Jitter is RFC 3550 IPDV — mean absolute difference between
    /// consecutive replies in arrival order — not standard deviation.
    pub fn stats(samples: &[Sample]) -> Stats {
        let total = samples.len();
        if total == 0 {
            return Stats::empty();
        }
        // Drop non-finite RTTs so a corrupt sample never panics the sort or
        // poisons percentiles and jitter; matches Go's StatsOf (2026-12-05).
        let rtts: Vec<f64> = samples
            .iter()
            .filter_map(|s| s.rtt.filter(|v| v.is_finite()))
            .collect();
        let lost = total - rtts.len();
        let loss = lost as f64 / total as f64;
        if rtts.is_empty() {
            return Stats {
                count: total,
                loss: Some(loss),
                ..Stats::default()
            };
        }
        let mut ordered = rtts.clone();
        ordered.sort_by(f64::total_cmp);
        let deltas: Vec<f64> = rtts.windows(2).map(|w| (w[1] - w[0]).abs()).collect();
        let last = samples
            .iter()
            .rev()
            .find_map(|s| s.rtt.filter(|v| v.is_finite()));
        Stats {
            count: total,
            loss: Some(loss),
            p50: Some(round_half_even(median(&ordered), 2)),
            p75: Some(round_half_even(nearest_rank(&ordered, 0.75), 2)),
            p95: Some(round_half_even(nearest_rank(&ordered, 0.95), 2)),
            max: Some(round_half_even(*ordered.last().unwrap(), 2)),
            jitter: Some(if deltas.is_empty() {
                0.0
            } else {
                round_half_even(fmean(&deltas), 2)
            }),
            last: last.map(|v| round_half_even(v, 2)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A lost probe charged after later replies lands in its place, and a
    /// drain read over the series is the ordered one's (scoring-review 26).
    #[test]
    fn a_late_sample_is_kept_in_time_order() {
        let mut series = Series::new(60.0);
        series.add(1.0, Some(10.0), false);
        series.add(2.0, Some(11.0), false);
        series.add(3.0, Some(12.0), false);
        series.add(1.5, None, false); // lost, charged at its timeout
        let ts: Vec<f64> = series.all().iter().map(|s| s.t).collect();
        assert_eq!(ts, vec![1.0, 1.5, 2.0, 3.0]);
        // An equal time goes after the one already there.
        series.add(2.0, Some(9.0), false);
        let at2: Vec<Option<f64>> = series
            .all()
            .iter()
            .filter(|s| s.t == 2.0)
            .map(|s| s.rtt)
            .collect();
        assert_eq!(at2, vec![Some(11.0), Some(9.0)]);
    }

    /// The drain's lower bound from the finding. Load ends at 10.0; the
    /// replies after it stay high at 10.5 and 11.5. A probe sent at 7.8,
    /// during the load, is charged lost when its timeout expires, just
    /// after the last loaded reply. Appended there, it became the first
    /// sample after the load and the bound ran from 7.8: "over 3699 ms".
    /// In time order the bound runs from 10.5: "over 1000 ms".
    #[test]
    fn a_late_lost_probe_does_not_stretch_the_drain() {
        let mut series = Series::new(60.0);
        for i in 0..14 {
            series.add(i as f64 * 0.5, Some(10.0), false);
        }
        series.add(9.5, Some(300.0), true);
        series.add(10.0, Some(300.0), true);
        series.add(7.8, None, false);
        series.add(10.5, Some(200.0), false);
        series.add(11.5, Some(150.0), false);
        let d = crate::score::drain_after_load(&series.all(), Some(10.0));
        assert_eq!(d.settled, Some(false), "{d:?}");
        assert_eq!(d.ms, Some(1000.0), "{d:?}");
    }

    fn s(t: f64, rtt: Option<f64>) -> Sample {
        Sample::new(t, rtt, false)
    }

    #[test]
    fn stats_basic() {
        let samples = [
            s(0.0, Some(10.0)),
            s(0.5, Some(40.0)),
            s(1.0, None),
            s(1.5, Some(10.0)),
        ];
        let st = Series::stats(&samples);
        assert_eq!(st.count, 4);
        assert_eq!(st.loss, Some(0.25));
        assert_eq!(st.p50, Some(10.0));
        assert_eq!(st.p95, Some(40.0));
        assert_eq!(st.jitter, Some(30.0));
        assert_eq!(st.last, Some(10.0));
        assert_eq!(st.max, Some(40.0));
    }

    #[test]
    fn stats_all_lost_and_empty() {
        assert_eq!(Series::stats(&[]), Stats::empty());
        let st = Series::stats(&[s(0.0, None), s(0.5, None)]);
        assert_eq!(st.count, 2);
        assert_eq!(st.loss, Some(1.0));
        assert_eq!(st.p50, None);
    }

    /// Only a reply to a probe sent after `t` counts: a reply to one sent
    /// at `t` or before says nothing about what happened since, and a loss
    /// after `t` is not a reply.
    #[test]
    fn replied_after_counts_only_replies_to_probes_sent_after() {
        let mut s = Series::new(1830.0);
        s.add(100.0, Some(4.0), false);
        s.add(101.0, None, false);
        assert!(s.replied_after(99.0));
        assert!(
            !s.replied_after(100.0),
            "sent in the same instant is not after"
        );
        assert!(!s.replied_after(100.5), "a loss is not a reply");
        assert!(!s.replied_after(102.0), "nothing sent since");
        s.add(103.0, Some(5.0), false);
        assert!(s.replied_after(102.0));
        assert!(
            !Series::new(1830.0).replied_after(0.0),
            "an empty series has no reply"
        );
    }

    #[test]
    fn a_probe_is_lost_two_and_a_half_intervals_and_a_second_after_it_was_sent() {
        assert_eq!(pending_grace_s(0.5), 2.25);
        assert_eq!(pending_grace_s(1.0), 3.5);
    }

    #[test]
    fn window_drops_old() {
        let mut ser = Series::new(10.0);
        ser.add(0.0, Some(1.0), false);
        ser.add(20.0, Some(1.0), false);
        assert_eq!(ser.len(), 1);
        assert_eq!(ser.since(5.0, 20.0).len(), 1);
        assert_eq!(ser.since(5.0, 30.0).len(), 0);
    }

    #[test]
    fn nearest_rank_rounds_half_even() {
        let v: Vec<f64> = (0..5).map(|i| i as f64).collect();
        // p*(n-1) = 0.5*4 = 2 exactly; 0.75*4 = 3; 0.125*4 = 0.5 -> 0 (half even)
        assert_eq!(nearest_rank(&v, 0.5), 2.0);
        assert_eq!(nearest_rank(&v, 0.75), 3.0);
        assert_eq!(nearest_rank(&v, 0.125), 0.0);
        assert_eq!(nearest_rank(&v, 0.375), 2.0); // 1.5 -> 2
    }
    #[test]
    fn a_sample_from_the_future_of_a_backward_clock_step_is_not_read() {
        let mut s = Series::new(1830.0);
        s.add(10_000.0, Some(5.0), false); // before an hour's step back
        s.add(6_400.5, None, false); // after it
        let got = s.since(12.0, 6_401.0);
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(got[0].t, 6_400.5);
        // A sample stamped a moment after the loop read its clock is read.
        s.add(6_401.3, Some(4.0), false);
        assert_eq!(s.since(12.0, 6_401.0).len(), 2);
    }

    #[test]
    fn non_finite_rtts_do_not_panic_or_poison_stats() {
        let samples = vec![
            Sample::new(1.0, Some(10.0), false),
            Sample::new(2.0, Some(f64::NAN), false),
            Sample::new(3.0, Some(f64::INFINITY), false),
            Sample::new(4.0, Some(20.0), false),
        ];
        let st = Series::stats(&samples);
        assert_eq!(st.count, 4);
        assert_eq!(st.loss, Some(0.5));
        assert_eq!(st.p50, Some(15.0));
        assert_eq!(st.max, Some(20.0));
        assert_eq!(st.last, Some(20.0));

        let only_nan = vec![Sample::new(1.0, Some(f64::NAN), false)];
        let st_nan = Series::stats(&only_nan);
        assert_eq!(st_nan.p50, None);
        assert_eq!(st_nan.loss, Some(1.0));
    }
}
