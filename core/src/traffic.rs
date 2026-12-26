//! The minute's traffic, accumulated from the interface counters at every
//! tick rather than sampled once at its end.
//!
//! `rx_bps` and `tx_bps` on the minute row are a three-second window read
//! at flush time: the last three seconds of the minute, published under a
//! name that sounds like the minute (see `a-timer-is-not-a-measurement`,
//! 2026-09-10). They stay, unchanged, for compatibility. What this module
//! adds beside them is the minute itself: the bytes and packets the
//! interface counted between the first and the last tick of the minute,
//! the mean rate those make over the seconds actually observed, and the
//! busiest three-second window inside the minute. A line may be drawn
//! through the means, because the seconds between two of them were watched;
//! the peak is a mark, because it is one window and not a series.
//!
//! The counters are cumulative, so a gap in ticks costs nothing to the
//! totals or the mean: the bytes moved while the loop did not run are still
//! in the counter when it runs again, and `span_s` says how long the
//! interval between the first and the last tick was. What a gap does cost
//! is the peak, which needs a three-second window with a tick at both ends.
//!
//! What a minute is *not* given a figure for:
//!
//! * a counter that went backwards (the interface bounced, a driver reset
//!   the statistics, a wrap): everything before the step is discarded and
//!   the accumulation starts again at that sample, so the minute is published
//!   only if enough of it lies after the step;
//! * a different interface (the route changed) or a return from an absence:
//!   the daemon resets the accumulator, because the counters before and the
//!   counters after belong to different runs;
//! * a minute observed for less than [`MIN_SPAN_S`].
//!
//! Absent means nobody watched enough of the minute to say; it is never a
//! zero, and it is never the three-second snapshot promoted to a mean.

use serde::{Deserialize, Serialize};

use crate::platform::Counters;

/// The busiest window reported as the minute's peak: the same three seconds
/// the live snapshot uses, so a peak here and a snapshot there are the same
/// kind of number.
pub const PEAK_WINDOW_S: f64 = 3.0;

/// A pair of ticks has to span at least this much of the window to count
/// as one: two ticks half a second apart are an instantaneous rate, not a
/// three-second one, and calling the larger of those the minute's peak
/// would make every minute's peak a burst nobody could see.
pub const PEAK_MIN_SPAN_S: f64 = 2.5;

/// The least of a minute that has to be observed before a mean is
/// published as the minute's. Half of it, which is [`crate::away::AWAY_AFTER_S`]:
/// a loop that stopped for less than that was never away in any sense the
/// row records, so a minute watched for thirty seconds or more is as much
/// of a minute as the rest of the row already claims; a mean over less
/// would be presented as the minute's when it was a fraction of it.
pub const MIN_SPAN_S: f64 = 30.0;

/// A minute holds 120 ticks at 2 Hz; a loop that ticks faster than that
/// keeps its first sample (the totals need it) and thins the rest.
const MAX_SAMPLES: usize = 256;

/// One minute of traffic on the measured interface, both directions.
///
/// Rates are bytes and packets *per second*, like `rx_bps`. Bytes and
/// packets are the totals between the first and the last tick of the
/// minute; `span_s` is that interval, never assumed to be sixty.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct MinuteTraffic {
    /// Seconds between the first and the last counter reading of the minute.
    pub span_s: f64,
    pub rx_bytes: u64,
    pub tx_bytes: u64,
    pub rx_packets: u64,
    pub tx_packets: u64,
    /// Bytes per second over `span_s`.
    pub rx_mean_bps: f64,
    pub tx_mean_bps: f64,
    /// The busiest [`PEAK_WINDOW_S`] window in the minute, bytes per
    /// second; absent when no window had a tick at both ends.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rx_peak_bps: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tx_peak_bps: Option<f64>,
    pub rx_mean_pps: f64,
    pub tx_mean_pps: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rx_peak_pps: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tx_peak_pps: Option<f64>,
}

/// Counter readings for the minute in progress.
#[derive(Debug, Default)]
pub struct TrafficAccumulator {
    samples: Vec<(f64, Counters)>,
}

fn monotone(a: Counters, b: Counters) -> bool {
    b.rx_bytes >= a.rx_bytes
        && b.tx_bytes >= a.tx_bytes
        && b.rx_packets >= a.rx_packets
        && b.tx_packets >= a.tx_packets
}

impl TrafficAccumulator {
    /// One tick's reading. A reading that steps backwards in time or in any
    /// counter starts the accumulation over at itself.
    pub fn sample(&mut self, now: f64, c: Counters) {
        if let Some(&(t, last)) = self.samples.last() {
            if now < t || !monotone(last, c) {
                self.samples.clear();
            }
        }
        self.samples.push((now, c));
        if self.samples.len() > MAX_SAMPLES {
            // Keep the first (the totals are measured from it) and thin
            // the oldest of the rest; the peak loses resolution, the mean
            // loses nothing.
            self.samples.remove(1);
        }
    }

    /// Forget everything: the interface changed or the machine was away,
    /// and the readings on either side are not one run.
    pub fn reset(&mut self) {
        self.samples.clear();
    }

    /// The seconds observed so far, for a caller that wants to know before
    /// closing the minute.
    pub fn span_s(&self) -> f64 {
        match (self.samples.first(), self.samples.last()) {
            (Some(&(t0, _)), Some(&(t1, _))) => t1 - t0,
            _ => 0.0,
        }
    }

    /// Close the minute: its figure if enough of it was observed, else
    /// nothing. The last reading is carried over as the first of the next
    /// minute so consecutive minutes tile the counters without a gap or an
    /// overlap.
    pub fn take_minute(&mut self) -> Option<MinuteTraffic> {
        let out = summarise(&self.samples);
        if let Some(last) = self.samples.last().copied() {
            self.samples = vec![last];
        }
        out
    }
}

/// The traffic of each of `recent.json`'s five-second points (2026-12-25),
/// from the same counter readings the minute's accumulation takes: the
/// first reading in each bucket is kept, and a point's rate is the bytes
/// between its first reading and the next bucket's over the seconds
/// between them. So a point is the bucket's own mean, about five seconds
/// observed, never the three-second snapshot (`rx_bps` on the minute row)
/// and never a minute spread over its points.
///
/// No figure across a seam: a counter that steps backwards, a new
/// interface or a return from an absence ([`Self::reset`]) starts a new
/// run, and a point whose two readings belong to different runs, or are
/// further apart than two buckets (ticks missed), has none.
#[derive(Debug, Default)]
pub struct BucketTraffic {
    /// The first reading in each bucket, oldest first, and its run.
    edges: std::collections::VecDeque<(f64, Counters, u32)>,
    run: u32,
    last: Option<(f64, Counters)>,
}

impl BucketTraffic {
    /// The longest history kept: the half hour and two buckets more.
    const KEEP_S: f64 = crate::recent::RECENT_WINDOW_S + 2.0 * crate::recent::RECENT_BUCKET_S;

    /// One tick's reading.
    pub fn sample(&mut self, now: f64, c: Counters) {
        let w = crate::recent::RECENT_BUCKET_S;
        if let Some((t, last)) = self.last {
            if now < t || !monotone(last, c) {
                self.run = self.run.wrapping_add(1);
            }
        }
        self.last = Some((now, c));
        let bucket = (now / w).floor();
        let new_bucket = self
            .edges
            .back()
            .is_none_or(|&(t, _, run)| (t / w).floor() != bucket || run != self.run);
        if new_bucket {
            self.edges.push_back((now, c, self.run));
        }
        while self
            .edges
            .front()
            .is_some_and(|&(t, _, _)| t < now - Self::KEEP_S)
        {
            self.edges.pop_front();
        }
    }

    /// The readings before and after this belong to different runs.
    pub fn reset(&mut self) {
        self.run = self.run.wrapping_add(1);
        self.last = None;
    }

    /// The point starting at `from`, `width` seconds wide: bytes a second
    /// down and up, or `None`.
    pub fn rate(&self, from: f64, width: f64) -> Option<(f64, f64)> {
        let first_at = |t: f64| {
            let i = self.edges.partition_point(|&(et, _, _)| et < t);
            self.edges.get(i).copied()
        };
        let (ta, a, ra) = first_at(from).filter(|&(t, _, _)| t < from + width)?;
        let (tb, b, rb) = first_at(from + width).filter(|&(t, _, _)| t < from + 2.0 * width)?;
        let dt = tb - ta;
        if ra != rb || !monotone(a, b) || !(dt >= width / 2.0 && dt <= 2.0 * width) {
            return None;
        }
        Some((
            (b.rx_bytes - a.rx_bytes) as f64 / dt,
            (b.tx_bytes - a.tx_bytes) as f64 / dt,
        ))
    }
}

/// The figure for a run of monotone readings, or `None` when the run is
/// shorter than [`MIN_SPAN_S`].
pub fn summarise(samples: &[(f64, Counters)]) -> Option<MinuteTraffic> {
    let (&(t0, a), &(t1, b)) = (samples.first()?, samples.last()?);
    let span = t1 - t0;
    if span < MIN_SPAN_S || !span.is_finite() {
        return None;
    }
    debug_assert!(monotone(a, b), "the accumulator only holds monotone runs");
    let per = |now: u64, before: u64| now.saturating_sub(before) as f64 / span;
    let (rx_peak_bps, tx_peak_bps, rx_peak_pps, tx_peak_pps) = peaks(samples);
    Some(MinuteTraffic {
        span_s: span,
        rx_bytes: b.rx_bytes.saturating_sub(a.rx_bytes),
        tx_bytes: b.tx_bytes.saturating_sub(a.tx_bytes),
        rx_packets: b.rx_packets.saturating_sub(a.rx_packets),
        tx_packets: b.tx_packets.saturating_sub(a.tx_packets),
        rx_mean_bps: per(b.rx_bytes, a.rx_bytes),
        tx_mean_bps: per(b.tx_bytes, a.tx_bytes),
        rx_peak_bps,
        tx_peak_bps,
        rx_mean_pps: per(b.rx_packets, a.rx_packets),
        tx_mean_pps: per(b.tx_packets, a.tx_packets),
        rx_peak_pps,
        tx_peak_pps,
    })
}

/// The busiest trailing window ending at each reading, the way the live
/// snapshot is taken: the oldest reading within the window's width, and
/// the rate between the two. Windows narrower than [`PEAK_MIN_SPAN_S`]
/// (a gap in ticks left only a reading or two inside the width) are not
/// three-second windows and do not compete.
fn peaks(samples: &[(f64, Counters)]) -> (Option<f64>, Option<f64>, Option<f64>, Option<f64>) {
    let mut best: [Option<f64>; 4] = [None; 4];
    let mut i = 0;
    for (j, &(tj, cj)) in samples.iter().enumerate() {
        // The same cutoff `Daemon::throughput` uses: the window plus a
        // quarter second of tolerance for a tick that lands a little late.
        let cutoff = tj - PEAK_WINDOW_S - 0.25;
        while i < j && samples[i].0 < cutoff {
            i += 1;
        }
        let (ti, ci) = samples[i];
        let dt = tj - ti;
        if i == j || dt < PEAK_MIN_SPAN_S {
            continue;
        }
        let rates = [
            (cj.rx_bytes - ci.rx_bytes) as f64 / dt,
            (cj.tx_bytes - ci.tx_bytes) as f64 / dt,
            (cj.rx_packets - ci.rx_packets) as f64 / dt,
            (cj.tx_packets - ci.tx_packets) as f64 / dt,
        ];
        for (slot, r) in best.iter_mut().zip(rates) {
            *slot = Some(slot.map_or(r, |b| b.max(r)));
        }
    }
    (best[0], best[1], best[2], best[3])
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_point_is_its_own_five_seconds_and_nothing_across_a_seam() {
        let at = |rx: u64, tx: u64| Counters {
            rx_bytes: rx,
            tx_bytes: tx,
            rx_packets: rx / 1000,
            tx_packets: tx / 1000,
        };
        let mut b = BucketTraffic::default();
        // Ticks at 2 Hz from t = 1000, 10 kB/s down and 1 kB/s up.
        for i in 0..40 {
            let t = 1000.0 + i as f64 * 0.5;
            b.sample(t, at(10_000 * i as u64 / 2, 1_000 * i as u64 / 2));
        }
        let (down, up) = b.rate(1000.0, 5.0).unwrap();
        assert!((down - 10_000.0).abs() < 1.0, "{down}");
        assert!((up - 1_000.0).abs() < 1.0, "{up}");
        assert_eq!(b.rate(1015.0, 5.0), None, "the next bucket has not begun");
        assert_eq!(b.rate(990.0, 5.0), None, "before the first reading");
        // A counter that goes backwards: no figure across it.
        b.sample(1020.2, at(5, 5));
        b.sample(1025.0, at(50_005, 5_005));
        b.sample(1030.0, at(100_005, 10_005));
        assert_eq!(b.rate(1015.0, 5.0), None, "the bucket holding the step");
        assert!(b.rate(1025.0, 5.0).is_some());
        // A reset (a new interface, an absence) is a seam too.
        b.reset();
        b.sample(1035.0, at(200_000, 20_000));
        assert_eq!(b.rate(1030.0, 5.0), None);
        // Missed ticks: two readings further apart than two buckets say
        // nothing about either.
        b.sample(1036.0, at(210_000, 21_000));
        b.sample(1052.0, at(370_000, 37_000));
        assert_eq!(b.rate(1035.0, 5.0), None);
        // The half hour is all that is kept.
        b.sample(1052.0 + 3600.0, at(400_000, 40_000));
        assert_eq!(b.edges.len(), 1);
    }

    use super::*;
    use proptest::prelude::*;

    fn c(rx: u64, tx: u64, rxp: u64, txp: u64) -> Counters {
        Counters {
            rx_bytes: rx,
            tx_bytes: tx,
            rx_packets: rxp,
            tx_packets: txp,
        }
    }

    /// A minute of ticks at 2 Hz with a steady rate, from `t0`.
    fn steady(acc: &mut TrafficAccumulator, t0: f64, ticks: usize, bps: u64, pps: u64) {
        let mut cur = c(1_000_000, 500_000, 10_000, 5_000);
        for k in 0..ticks {
            acc.sample(t0 + k as f64 * 0.5, cur);
            cur.rx_bytes += bps / 2;
            cur.tx_bytes += bps / 4;
            cur.rx_packets += pps / 2;
            cur.tx_packets += pps / 4;
        }
    }

    #[test]
    fn a_steady_minute_has_its_mean_equal_to_bytes_over_span_and_a_peak_beside_it() {
        let mut acc = TrafficAccumulator::default();
        steady(&mut acc, 100.0, 121, 2_000_000, 1_000);
        let m = acc.take_minute().expect("sixty seconds observed");
        assert!((m.span_s - 60.0).abs() < 1e-9);
        assert_eq!(m.rx_bytes, 120 * 1_000_000);
        assert!((m.rx_mean_bps - m.rx_bytes as f64 / m.span_s).abs() < 1e-6);
        assert!(
            (m.rx_mean_bps - 2_000_000.0).abs() < 1.0,
            "{}",
            m.rx_mean_bps
        );
        assert!((m.tx_mean_bps - 1_000_000.0).abs() < 1.0);
        assert!((m.rx_mean_pps - 1_000.0).abs() < 1e-6);
        // A steady rate's busiest window is the rate itself.
        assert!((m.rx_peak_bps.unwrap() - 2_000_000.0).abs() < 1.0);
        assert!((m.tx_peak_pps.unwrap() - 500.0).abs() < 1e-6);
    }

    #[test]
    fn the_peak_is_the_busiest_three_second_window_not_the_mean() {
        let mut acc = TrafficAccumulator::default();
        let mut cur = c(0, 0, 0, 0);
        for k in 0..121 {
            acc.sample(k as f64 * 0.5, cur);
            // Ten seconds of a burst in an otherwise idle minute: 100 kB a tick.
            if (40..60).contains(&k) {
                cur.rx_bytes += 100_000;
            }
        }
        let m = acc.take_minute().unwrap();
        assert_eq!(m.rx_bytes, 2_000_000);
        assert!((m.rx_mean_bps - 2_000_000.0 / 60.0).abs() < 1e-6);
        // 200 kB/s during the burst; the trailing 3 s window inside it sees that.
        assert!(
            (m.rx_peak_bps.unwrap() - 200_000.0).abs() < 1.0,
            "{:?}",
            m.rx_peak_bps
        );
        assert_eq!(
            m.tx_peak_bps,
            Some(0.0),
            "the other direction was idle, and idle is zero"
        );
    }

    #[test]
    fn the_last_reading_starts_the_next_minute_so_minutes_tile() {
        let mut acc = TrafficAccumulator::default();
        steady(&mut acc, 0.0, 121, 1_000_000, 100);
        let first = acc.take_minute().unwrap();
        // Continue from where the counters stand.
        let mut cur = c(
            1_000_000 + 60 * 1_000_000,
            500_000 + 60 * 500_000,
            10_000 + 6_000,
            5_000 + 3_000,
        );
        for k in 1..=120 {
            cur.rx_bytes += 500_000;
            acc.sample(60.0 + k as f64 * 0.5, cur);
        }
        let second = acc.take_minute().unwrap();
        assert!((second.span_s - 60.0).abs() < 1e-9, "{}", second.span_s);
        assert_eq!(
            first.rx_bytes + second.rx_bytes,
            120 * 1_000_000,
            "no byte counted twice or lost at the seam"
        );
    }

    #[test]
    fn a_counter_that_steps_backwards_discards_what_came_before() {
        let mut acc = TrafficAccumulator::default();
        // Twenty seconds, then the interface bounces and the counters restart low.
        steady(&mut acc, 0.0, 41, 1_000_000, 100);
        acc.sample(20.5, c(10, 10, 1, 1));
        assert!(acc.span_s() < 1.0, "the run restarted at the reset");
        // Only ten seconds after the reset: not a minute.
        for k in 1..=20 {
            acc.sample(20.5 + k as f64 * 0.5, c(10 + k * 1000, 10, 1, 1));
        }
        assert_eq!(
            acc.take_minute(),
            None,
            "less than half a minute observed since the reset"
        );
        // But a reset early in the minute still leaves a publishable one, measured from the reset.
        let mut acc = TrafficAccumulator::default();
        acc.sample(0.0, c(9_999_999, 9_999_999, 9_999, 9_999));
        acc.sample(0.5, c(0, 0, 0, 0));
        for k in 1..=100 {
            acc.sample(0.5 + k as f64 * 0.5, c(k * 1000, 0, k, 0));
        }
        let m = acc.take_minute().unwrap();
        assert_eq!(
            m.rx_bytes, 100_000,
            "counted from the reset, never from the pre-reset value"
        );
        assert!((m.span_s - 50.0).abs() < 1e-9);
    }

    #[test]
    fn a_partial_minute_is_withheld_below_the_floor_and_says_its_span_above_it() {
        let mut acc = TrafficAccumulator::default();
        steady(&mut acc, 0.0, 41, 1_000_000, 100); // 20 s
        assert_eq!(acc.take_minute(), None);
        let mut acc = TrafficAccumulator::default();
        steady(&mut acc, 0.0, 71, 1_000_000, 100); // 35 s
        let m = acc.take_minute().unwrap();
        assert!((m.span_s - 35.0).abs() < 1e-9);
        assert!(
            (m.rx_mean_bps - 1_000_000.0).abs() < 1.0,
            "the mean is over the span, not over sixty"
        );
    }

    #[test]
    fn a_gap_in_ticks_keeps_the_bytes_and_loses_only_the_peak_inside_it() {
        let mut acc = TrafficAccumulator::default();
        let mut cur = c(0, 0, 0, 0);
        // Ten seconds of ticks, a twenty-second stall while bytes kept
        // flowing, thirty more seconds of ticks.
        for k in 0..=20 {
            acc.sample(k as f64 * 0.5, cur);
            cur.rx_bytes += 50_000;
        }
        cur.rx_bytes += 4_000_000; // moved during the stall
        for k in 61..=120 {
            acc.sample(k as f64 * 0.5, cur);
            cur.rx_bytes += 50_000;
        }
        let m = acc.take_minute().unwrap();
        assert!((m.span_s - 60.0).abs() < 1e-9);
        // 21 ticks each followed by 50 kB, the stall's 4 MB, then 59 more
        // ticks' worth before the last reading.
        assert_eq!(m.rx_bytes, 21 * 50_000 + 4_000_000 + 59 * 50_000);
        // The stall's bytes are not a three-second window's: the window that
        // spans the stall is 20 s wide and is skipped, so the peak is the
        // ticked rate, 100 kB/s, not 4 MB over a window nobody ticked in.
        assert!(
            (m.rx_peak_bps.unwrap() - 100_000.0).abs() < 1.0,
            "{:?}",
            m.rx_peak_bps
        );
    }

    #[test]
    fn a_reset_forgets_everything_and_the_first_minute_after_needs_its_own_half() {
        let mut acc = TrafficAccumulator::default();
        steady(&mut acc, 0.0, 121, 1_000_000, 100);
        acc.reset();
        assert_eq!(acc.take_minute(), None);
        steady(&mut acc, 1000.0, 41, 1_000_000, 100);
        assert_eq!(
            acc.take_minute(),
            None,
            "twenty seconds after a return is not a minute"
        );
    }

    #[test]
    fn the_wire_shape_is_flat_numbers_with_absent_peaks_omitted() {
        let mut acc = TrafficAccumulator::default();
        // Ticks two seconds apart: no pair spans a three-second window, so no peak.
        let mut cur = c(0, 0, 0, 0);
        for k in 0..=30 {
            acc.sample(k as f64 * 2.0, cur);
            cur.rx_bytes += 1000;
        }
        let m = acc.take_minute().unwrap();
        assert_eq!(m.rx_peak_bps, None);
        let json = serde_json::to_string(&m).unwrap();
        assert!(json.contains("\"span_s\":60.0"), "{json}");
        assert!(json.contains("\"rx_bytes\":30000"), "{json}");
        assert!(!json.contains("peak"), "absent, not null: {json}");
        let back: MinuteTraffic = serde_json::from_str(&json).unwrap();
        assert_eq!(back, m);
    }

    proptest! {
        /// Whatever the counters do, a published minute is non-negative in
        /// every figure, its mean is its bytes over its span, and with
        /// dense ticks the peak is never below the mean.
        #[test]
        fn invariants_hold_for_any_dense_run(
            deltas in proptest::collection::vec((0u64..2_000_000, 0u64..2_000_000, 0u64..3_000, 0u64..3_000), 61..=121),
            reset_at in proptest::option::of(0usize..121),
        ) {
            let mut acc = TrafficAccumulator::default();
            let mut cur = c(1 << 40, 1 << 40, 1 << 30, 1 << 30);
            for (k, d) in deltas.iter().enumerate() {
                if reset_at == Some(k) {
                    cur = c(0, 0, 0, 0);
                }
                acc.sample(k as f64 * 0.5, cur);
                cur.rx_bytes += d.0;
                cur.tx_bytes += d.1;
                cur.rx_packets += d.2;
                cur.tx_packets += d.3;
            }
            if let Some(m) = acc.take_minute() {
                prop_assert!(m.span_s >= MIN_SPAN_S);
                prop_assert!(m.rx_mean_bps >= 0.0 && m.tx_mean_bps >= 0.0);
                prop_assert!((m.rx_mean_bps - m.rx_bytes as f64 / m.span_s).abs() < 1e-6);
                prop_assert!((m.tx_mean_bps - m.tx_bytes as f64 / m.span_s).abs() < 1e-6);
                prop_assert!(m.rx_bytes < 1u64 << 40, "never the pre-reset value");
                let peak = m.rx_peak_bps.expect("dense ticks always have a window");
                prop_assert!(peak + 1e-6 >= m.rx_mean_bps, "peak {peak} < mean {}", m.rx_mean_bps);
                let peak = m.tx_peak_bps.unwrap();
                prop_assert!(peak + 1e-6 >= m.tx_mean_bps);
            }
        }
    }
}
