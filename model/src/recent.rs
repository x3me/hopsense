//! The last half hour at five-second resolution, for the panel's live chart
//! (`recent.json`), port of the reference's `Daemon.flush_recent`.
//!
//! The minute rows are what the page, the score and the history keep; this is
//! what a person watching the window sees move. Each point is a five-second
//! bucket of the probe streams the loop already holds:
//!
//! - `local`: the mean of the router's replies in the bucket.
//! - `total`: each seated internet instrument's mean, then the mean of those,
//!   so a seat that probes twice as often does not count twice.
//! - `wan`: the leg past the router. From the paired probe when it runs,
//!   the median of the bucket's per-pair differences
//!   ([`score::paired_point_ms`], `design/paired-legs.md`); else
//!   the pair of means subtracted ([`score::wan_point_ms`]). Either way
//!   withheld when the router answered slower than the internet behind it.
//! - `loss`: every probe lost in the bucket over every probe sent, router and
//!   internet pooled. `None` means nothing was sent, which is a gap; a loss
//!   with no `total` means probes went out and nothing came back, which is
//!   down. The two stay distinguishable.
//! - `vpn`: a tunnel carried the internet side for some of the bucket, by the
//!   point's own time, never by whether a VPN is up now.
//! - `isp` and `beyond`: only where an ISP edge instrument is seated, the
//!   router to the edge and the edge to the internet, each with `wan`'s
//!   rule, as `score::edge_legs` splits the live figures. HopSense's own
//!   (2026-09-18, for the path's sparklines): the reference has no edge.
//!   The edge's probes are not in `loss`, which stays the reference's.
//! - `local_loss` and `total_loss` (2026-09-19): each leg's own loss over
//!   its own sends, absent when that leg sent nothing. `loss` pools both,
//!   so it cannot say which leg was silent: a router probe this machine
//!   refuses while the internet answers reads `local: None, loss: 0`, and
//!   the path's sparkline drew that as an outage of the router's. A leg
//!   that sent nothing is a gap on its line, never down. Always written,
//!   `null` when that leg sent nothing, as Nexthop 0.2.59 writes them: a
//!   reader tells a file that predates the fields (key missing, fall back
//!   to the pooled `loss`) from a silent leg (key null) by the key alone.
//!
//! - `sig` (2026-09-28): the Wi-Fi signal in dBm, the last one-second
//!   reading in the bucket, as Nexthop's recent points keep it; absent when
//!   there was none (no Wi-Fi, or the link gone). The panel draws it under
//!   the Wi-Fi leg's sparkline.
//!   Attached after the fold ([`attach_signal`]), from the link watch's
//!   readings, which are not probe samples.
//!
//! - `rx` and `tx` (2026-12-25): this computer's traffic in the
//!   bucket, bytes a second, the bucket's own mean from the interface's
//!   counters; absent across a seam. Attached after the fold too
//!   ([`attach_traffic`]).
//!
//! Local only: the file sits beside `live.json` and is never uploaded.

use serde::{Deserialize, Serialize};

use crate::round::round_half_even;
use crate::score;
use crate::series::Sample;

/// How far back the file reaches: the probe series' own window.
pub const RECENT_WINDOW_S: f64 = 1800.0;
/// One point per this many seconds: 360 points for the half hour.
pub const RECENT_BUCKET_S: f64 = 5.0;
/// How often the agent rewrites the file while the details window is open.
pub const RECENT_EVERY_S: f64 = 5.0;
/// How often otherwise. The window is the file's reader; a report file
/// (`reportfile`) reads it too, and takes a half hour of five-second points
/// at most a minute old. Rewritten every five seconds whatever was open, it
/// was two thirds of what the agent wrote to disk, 0.6 GB a day
/// (2026-10-14).
pub const RECENT_UNWATCHED_EVERY_S: f64 = 60.0;
/// The file the details window rewrites with the time at each refresh, so
/// the agent knows someone is looking. The window refreshes every two
/// seconds, and its process exits when it is dismissed.
pub const PANEL_OPEN_FILE: &str = "panel-open";
/// A mark newer than this means the window is open.
pub const PANEL_OPEN_FRESH_S: f64 = 10.0;
/// The marks `hopsense-agent stream` keeps while it runs, one for each
/// file it reads (spec/local-v1.md, 2026-12-25): the time, as the window's
/// is, rewritten well inside [`PANEL_OPEN_FRESH_S`] and removed when the
/// stream ends. `reader-live` has `live.json` written every two seconds
/// and `reader-recent` this file every five, each on its own, so a bar
/// that reads only `live.json` does not have this file rewritten twelve
/// times as often. Apart from the window's mark, so a stream that ends
/// never takes the window's away.
pub const READER_LIVE_FILE: &str = "reader-live";
pub const READER_RECENT_FILE: &str = "reader-recent";
/// The mark of a reader of the programs using the network (the `apps`
/// and `sockets` modules, `design/apps.md`): the details window's Apps
/// view, or a stream of the `apps` key. While it is fresh the agent reads
/// the system's table every 3 s rather than every 30, and writes
/// `live.json` every two seconds, as `reader-live` has it. Its own mark,
/// so a bar that streams `live` all day does not have the table read
/// every three seconds for a view nobody opened.
pub const READER_APPS_FILE: &str = "reader-apps";
/// How long after a bucket ends before it is published. A lost probe is
/// charged under its send time once its grace runs out
/// (`probe::pending_grace_s`: 2.25 s at the default 0.5 s interval), so a
/// bucket that has only just ended can still gain a loss. Published after
/// this, a bucket has everything it will ever have and never changes.
pub const RECENT_SETTLE_S: f64 = 3.0;
/// The file format's version.
pub const RECENT_VERSION: u32 = 1;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RecentPoint {
    /// The bucket's start, wall-clock seconds.
    pub t: f64,
    pub local: Option<f64>,
    pub total: Option<f64>,
    pub wan: Option<f64>,
    pub loss: Option<f64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub vpn: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub isp: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub beyond: Option<f64>,
    #[serde(default)]
    pub local_loss: Option<f64>,
    #[serde(default)]
    pub total_loss: Option<f64>,
    /// The Wi-Fi signal, dBm: the bucket's last reading ([`attach_signal`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sig: Option<i32>,
    /// This computer's traffic on the measured interface in the bucket,
    /// bytes a second down and up, whole: the bucket's own mean from the
    /// interface counters (`core::traffic::BucketTraffic`), absent across a
    /// seam or with no counters. Written `rx` and `tx`, Nexthop's names:
    /// every point of a busy half hour carries them, and the long names
    /// were a quarter of what they add to the file.
    #[serde(default, rename = "rx", skip_serializing_if = "Option::is_none")]
    pub rx_bps: Option<u64>,
    #[serde(default, rename = "tx", skip_serializing_if = "Option::is_none")]
    pub tx_bps: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RecentFile {
    pub v: u32,
    /// When the file was written.
    pub t: f64,
    pub bucket_s: f64,
    pub points: Vec<RecentPoint>,
}

/// Fold the router stream, each seated internet instrument's stream, each
/// ISP edge instrument's stream (none when there is no edge, or a tunnel
/// carries it) and the VPN intervals (`(from, to)`, wall-clock) into the
/// last half hour's points.
pub fn fold(
    now: f64,
    local: &[Sample],
    seated: &[Vec<Sample>],
    edge: &[Vec<Sample>],
    vpn: &[(f64, f64)],
) -> RecentFile {
    fold_paired(now, local, seated, edge, vpn, None)
}

/// [`fold`], with the paired probe's series when it runs (`probe::pair`,
/// `design/paired-legs.md`): each point's `wan` is then the median
/// of that point's per-pair differences ([`score::paired_point_ms`]), and
/// too few pairs is a gap, never the subtraction. Without it, `wan` is
/// subtracted as before. `local` and `total` are the same either way.
pub fn fold_paired(
    now: f64,
    local: &[Sample],
    seated: &[Vec<Sample>],
    edge: &[Vec<Sample>],
    vpn: &[(f64, f64)],
    pairs: Option<&[Sample]>,
) -> RecentFile {
    let buckets = (RECENT_WINDOW_S / RECENT_BUCKET_S) as usize;
    // Buckets sit on the clock, on whole multiples of RECENT_BUCKET_S, and
    // only settled ones are published. They used to be counted back from
    // `now`, so each rewrite cut them a few milliseconds away from the last
    // and a sample near an edge moved to its neighbour: a point already on
    // screen changed value, and past the router a withheld inversion could
    // open or close a gap in a line that should have been history
    // (2026-09-23, seen on a live panel). On fixed edges a published point
    // is final; only new ones arrive.
    let end = ((now - RECENT_SETTLE_S) / RECENT_BUCKET_S).floor() * RECENT_BUCKET_S;
    let start = end - RECENT_WINDOW_S;
    let slot = |t: f64| -> Option<usize> {
        if t < start {
            return None;
        }
        let b = ((t - start) / RECENT_BUCKET_S).floor() as usize;
        (b < buckets).then_some(b)
    };
    // Flat per-bucket accumulators keep IEEE-754 addition in exact input order
    // (byte-identical to collecting per-bucket `Vec`s) while avoiding thousands
    // of small heap allocations per rewrite (2026-12-05).
    #[derive(Clone, Copy, Default)]
    struct BucketAcc {
        sum: f64,
        ok: usize,
        total: usize,
    }
    impl BucketAcc {
        fn push(&mut self, rtt: Option<f64>) {
            self.total += 1;
            if let Some(v) = rtt {
                self.sum += v;
                self.ok += 1;
            }
        }
        fn mean(self) -> Option<f64> {
            (self.ok > 0).then_some(self.sum / self.ok as f64)
        }
    }

    let mut lb = vec![BucketAcc::default(); buckets];
    for s in local {
        if let Some(b) = slot(s.t) {
            lb[b].push(s.rtt);
        }
    }
    // Paired diffs need a slice per bucket for the median: two-pass flat pack.
    let pair_buf: Option<(Vec<usize>, Vec<f64>)> = pairs.map(|p| {
        let mut counts = vec![0usize; buckets];
        let mut total_ok = 0usize;
        for s in p {
            if s.rtt.is_some() {
                if let Some(b) = slot(s.t) {
                    counts[b] += 1;
                    total_ok += 1;
                }
            }
        }
        let mut offsets = Vec::with_capacity(buckets + 1);
        let mut acc = 0usize;
        for c in &counts {
            offsets.push(acc);
            acc += *c;
        }
        offsets.push(acc);
        let mut vals = vec![0.0f64; total_ok];
        let mut cursor = offsets[..buckets].to_vec();
        for s in p {
            if let Some(v) = s.rtt {
                if let Some(b) = slot(s.t) {
                    vals[cursor[b]] = v;
                    cursor[b] += 1;
                }
            }
        }
        (offsets, vals)
    });
    let mut tbs = vec![BucketAcc::default(); seated.len() * buckets];
    for (i, series) in seated.iter().enumerate() {
        let row = &mut tbs[i * buckets..(i + 1) * buckets];
        for s in series {
            if let Some(b) = slot(s.t) {
                row[b].push(s.rtt);
            }
        }
    }
    let mut ebs = vec![BucketAcc::default(); edge.len() * buckets];
    for (i, series) in edge.iter().enumerate() {
        let row = &mut ebs[i * buckets..(i + 1) * buckets];
        for s in series {
            if let Some(b) = slot(s.t) {
                row[b].push(s.rtt);
            }
        }
    }

    let points = (0..buckets)
        .map(|b| {
            let l = lb[b];
            let (mut means_sum, mut means_n, mut sent, mut lost) = (0.0f64, 0usize, 0usize, 0usize);
            for i in 0..seated.len() {
                let a = tbs[i * buckets + b];
                sent += a.total;
                lost += a.total - a.ok;
                if let Some(m) = a.mean() {
                    means_sum += m;
                    means_n += 1;
                }
            }
            let from = start + b as f64 * RECENT_BUCKET_S;
            let local_ms = l.mean().map(|v| round_half_even(v, 2));
            let total_ms = (means_n > 0).then(|| round_half_even(means_sum / means_n as f64, 2));
            // The edge the same way as the internet: each instrument's
            // mean, then the mean of those.
            let (mut edge_sum, mut edge_n) = (0.0f64, 0usize);
            for i in 0..edge.len() {
                if let Some(m) = ebs[i * buckets + b].mean() {
                    edge_sum += m;
                    edge_n += 1;
                }
            }
            let edge_ms = (edge_n > 0).then(|| round_half_even(edge_sum / edge_n as f64, 2));
            let all = l.total + sent;
            RecentPoint {
                t: round_half_even(from, 1),
                local: local_ms,
                total: total_ms,
                wan: match &pair_buf {
                    Some((offsets, vals)) => score::paired_point_ms(
                        &vals[offsets[b]..offsets[b + 1]],
                        score::PAIRED_MIN_POINT,
                    ),
                    None => score::wan_point_ms(total_ms, local_ms),
                },
                loss: (all > 0)
                    .then(|| round_half_even((l.total - l.ok + lost) as f64 / all as f64, 3)),
                vpn: vpn
                    .iter()
                    .any(|&(a, z)| a < from + RECENT_BUCKET_S && z > from),
                isp: score::wan_point_ms(edge_ms, local_ms),
                beyond: score::wan_point_ms(total_ms, edge_ms),
                local_loss: (l.total > 0)
                    .then(|| round_half_even((l.total - l.ok) as f64 / l.total as f64, 3)),
                total_loss: (sent > 0).then(|| round_half_even(lost as f64 / sent as f64, 3)),
                sig: None,
                rx_bps: None,
                tx_bps: None,
            }
        })
        .collect();
    RecentFile {
        v: RECENT_VERSION,
        t: now,
        bucket_s: RECENT_BUCKET_S,
        points,
    }
}

/// Put this computer's traffic on each point: `rate(from, width)` is the
/// bucket's bytes a second down and up, or `None` (`core::traffic`).
pub fn attach_traffic(file: &mut RecentFile, rate: impl Fn(f64, f64) -> Option<(f64, f64)>) {
    let width = file.bucket_s;
    for p in &mut file.points {
        let r = rate(p.t, width);
        p.rx_bps = r.map(|(down, _)| down.round().max(0.0) as u64);
        p.tx_bps = r.map(|(_, up)| up.round().max(0.0) as u64);
    }
}

/// Put the Wi-Fi signal on each point: the last reading, `(t, dBm)`, taken
/// in the point's bucket, Nexthop's rule for its `sig`. A bucket with no
/// reading keeps none: a gap, never a guess from its neighbours. The
/// readings are in time order, as the link watch takes them.
pub fn attach_signal(file: &mut RecentFile, readings: &[(f64, i32)]) {
    let width = file.bucket_s;
    let non_overlapping_sorted =
        width > 0.0 && file.points.windows(2).all(|w| w[0].t + width <= w[1].t);
    if !non_overlapping_sorted {
        for p in &mut file.points {
            p.sig = readings
                .iter()
                .rev()
                .find(|&&(t, _)| t >= p.t && t < p.t + width)
                .map(|&(_, dbm)| dbm);
        }
        return;
    }
    for p in &mut file.points {
        p.sig = None;
    }
    let Some((first, last)) = file.points.first().zip(file.points.last()) else {
        return;
    };
    let p0 = first.t;
    let last_end = last.t + width;
    // Forward scan overwrites with the last matching reading in slice order,
    // matching `readings.iter().rev().find(...)` in O(points + readings) time
    // even when readings are unsorted or duplicated (2026-12-05).
    for &(t, dbm) in readings {
        if !(t >= p0 && t < last_end) {
            continue;
        }
        let guess = ((t - p0) / width).floor() as usize;
        let idx = if guess < file.points.len()
            && t >= file.points[guess].t
            && t < file.points[guess].t + width
        {
            Some(guess)
        } else {
            let i = file.points.partition_point(|p| p.t <= t);
            (i > 0 && t < file.points[i - 1].t + width).then_some(i - 1)
        };
        if let Some(i) = idx {
            file.points[i].sig = Some(dbm);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The last reading in each bucket, none where there was none, and
    /// nothing from outside the half hour; the file stays what it was for
    /// a machine with no Wi-Fi, and a file written before `sig` reads back.
    #[test]
    fn the_signal_is_each_buckets_last_reading_and_a_gap_where_there_was_none() {
        let mut f = fold(NOW, &[], &[], &[], &[]);
        let last = f.points[359].t;
        attach_signal(
            &mut f,
            &[
                (last - 300.0 - 1.0, -30),
                (last - 5.0, -42),
                (last - 5.0 + 1.0, -44),
                (last + 1.0, -70),
                (last + 3.0, -74),
                (last + 5.0, -90),
            ],
        );
        assert_eq!(f.points[358].sig, Some(-44), "the bucket's last reading");
        assert_eq!(f.points[359].sig, Some(-74));
        assert_eq!(f.points[357].sig, None, "no reading, no value");
        assert!(
            f.points.iter().filter(|p| p.sig.is_some()).count() == 3,
            "a reading outside every bucket lands nowhere"
        );
        let json = serde_json::to_string(&f.points[357]).unwrap();
        assert!(!json.contains("sig"), "absent when none: {json}");
        let json = serde_json::to_string(&f.points[359]).unwrap();
        assert!(json.contains("\"sig\":-74"), "{json}");
        let old: RecentPoint =
            serde_json::from_str(r#"{"t":1.0,"local":2.0,"total":9.0,"wan":7.0,"loss":0.0}"#)
                .unwrap();
        assert_eq!(old.sig, None, "a file from before the field");
    }

    fn s(t: f64, rtt: Option<f64>) -> Sample {
        Sample {
            t,
            rtt,
            loaded: false,
        }
    }

    const NOW: f64 = 10_000.0;

    fn at(file: &RecentFile, t: f64) -> &RecentPoint {
        file.points
            .iter()
            .find(|p| p.t <= t && t < p.t + RECENT_BUCKET_S)
            .unwrap()
    }

    #[test]
    fn half_an_hour_of_settled_five_second_points_on_the_clock() {
        let f = fold(NOW, &[], &[], &[], &[]);
        assert_eq!(f.points.len(), 360);
        // The last bucket that ended RECENT_SETTLE_S ago, on a clock edge:
        // at 10 000.0 that is the one ending 9 995, starting 9 990.
        assert_eq!(f.points[359].t, 9_990.0);
        assert_eq!(f.points[0].t, 9_990.0 - 359.0 * 5.0);
        assert!(f.points.iter().all(|p| p.t % RECENT_BUCKET_S == 0.0));
        assert_eq!(f.bucket_s, 5.0);
        // Nothing sent anywhere: gaps, not zeros and not losses.
        assert!(
            f.points
                .iter()
                .all(|p| p.local.is_none() && p.total.is_none() && p.loss.is_none())
        );
    }

    #[test]
    fn a_seat_that_probes_twice_as_often_does_not_count_twice() {
        let t = NOW - 60.0;
        let local = [s(t, Some(2.0)), s(t + 2.5, Some(4.0))];
        // Four ICMP replies at 10 ms and one TCP handshake at 20 ms.
        let icmp = vec![
            s(t, Some(10.0)),
            s(t + 1.0, Some(10.0)),
            s(t + 2.0, Some(10.0)),
            s(t + 3.0, Some(10.0)),
        ];
        let tcp = vec![s(t + 1.0, Some(20.0))];
        let f = fold(NOW, &local, &[icmp, tcp], &[], &[]);
        let p = at(&f, t);
        assert_eq!(p.local, Some(3.0));
        assert_eq!(
            p.total,
            Some(15.0),
            "mean of the two seats' means, not of five samples"
        );
        assert_eq!(p.wan, Some(12.0));
        assert_eq!(p.loss, Some(0.0));
    }

    #[test]
    fn loss_is_pooled_and_a_bucket_where_nothing_answered_is_down_not_a_gap() {
        let t = NOW - 30.0;
        let local = [s(t, Some(2.0)), s(t + 1.0, None)];
        let tcp = vec![s(t, None), s(t + 1.0, Some(9.0)), s(t + 2.0, None)];
        let f = fold(NOW, &local, &[tcp], &[], &[]);
        let p = at(&f, t);
        assert_eq!(p.loss, Some(0.6), "three of five probes lost");
        let dead = fold(NOW, &[s(t, None)], &[vec![s(t, None)]], &[], &[]);
        let d = at(&dead, t);
        assert_eq!((d.total, d.loss), (None, Some(1.0)), "sent and lost: down");
        assert_eq!(at(&dead, t - 60.0).loss, None, "nothing sent: a gap");
    }

    #[test]
    fn an_inverted_pair_withholds_the_leg_past_the_router() {
        let t = NOW - 10.0;
        let f = fold(
            NOW,
            &[s(t, Some(30.0))],
            &[vec![s(t, Some(12.0))]],
            &[],
            &[],
        );
        let p = at(&f, t);
        assert_eq!((p.local, p.total, p.wan), (Some(30.0), Some(12.0), None));
    }

    #[test]
    fn each_point_says_whether_a_tunnel_carried_it_by_its_own_time() {
        let t = NOW - 600.0;
        let f = fold(NOW, &[], &[], &[], &[(t, t + 12.0)]);
        assert!(at(&f, t).vpn);
        assert!(at(&f, t + 10.0).vpn, "partly carried counts");
        assert!(!at(&f, t + 15.0).vpn);
        assert!(
            !at(&f, t - 5.0).vpn,
            "a span that starts at the bucket's end is not in it"
        );
        let json = serde_json::to_string(at(&f, t - 5.0)).unwrap();
        assert!(!json.contains("vpn"), "absent rather than false: {json}");
    }

    #[test]
    fn samples_outside_the_half_hour_are_not_drawn() {
        let f = fold(
            NOW,
            &[
                s(NOW - 1810.0, Some(1.0)),
                // Not yet settled: a loss could still be charged into it.
                s(NOW - 1.0, Some(1.0)),
                s(NOW + 1.0, Some(1.0)),
            ],
            &[],
            &[],
            &[],
        );
        assert!(f.points.iter().all(|p| p.local.is_none()));
    }

    /// A published point never changes. The file is rewritten every few
    /// seconds, at whatever instant the tick lands; buckets counted back
    /// from that instant moved a sample near an edge into its neighbour, so
    /// a point already on screen changed value and a gap could open or
    /// close in history (2026-09-23).
    #[test]
    fn a_point_once_published_is_the_same_in_every_later_rewrite() {
        // Replies every half second at an offset that straddles edges, and
        // a router reply slower than the internet's now and then, so some
        // points past the router are withheld inversions.
        let local: Vec<Sample> = (0..600)
            .map(|i| {
                s(
                    9_700.13 + i as f64 * 0.5,
                    Some(if i % 7 == 0 { 30.0 } else { 3.0 }),
                )
            })
            .collect();
        let internet: Vec<Sample> = (0..600)
            .map(|i| s(9_700.37 + i as f64 * 0.5, Some(12.0 + (i % 5) as f64)))
            .collect();
        let a = fold(NOW, &local, std::slice::from_ref(&internet), &[], &[]);
        for later in [10_000.4, 10_003.1, 10_005.37, 10_011.9] {
            let b = fold(later, &local, std::slice::from_ref(&internet), &[], &[]);
            // The same points must exist to be compared. Counted back from
            // `now`, two rewrites a fraction of a second apart never put a
            // point at the same instant, and a comparison by time would pass
            // by comparing nothing.
            let mut compared = 0;
            for p in &a.points {
                if let Some(q) = b.points.iter().find(|q| q.t == p.t) {
                    assert_eq!(
                        p, q,
                        "the point at {} changed when rewritten at {later}",
                        p.t
                    );
                    compared += 1;
                }
            }
            assert!(
                compared >= 355,
                "only {compared} points shared with the rewrite at {later}"
            );
        }
    }

    /// Past an ISP edge the point carries the two legs `edge_legs` splits
    /// the live figures into, each by `wan`'s rule, and the edge's probes
    /// do not move the reference's loss.
    #[test]
    fn an_edge_splits_the_leg_past_the_router_into_two() {
        let t = NOW - 20.0;
        let local = [s(t, Some(2.0))];
        let seated = [vec![s(t, Some(20.0))]];
        let edge = [
            vec![s(t, Some(6.0)), s(t + 1.0, None)],
            vec![s(t, Some(8.0))],
        ];
        let f = fold(NOW, &local, &seated, &edge, &[]);
        let p = at(&f, t);
        assert_eq!((p.isp, p.beyond), (Some(5.0), Some(13.0)));
        assert_eq!(p.wan, Some(18.0));
        assert_eq!(
            p.loss,
            Some(0.0),
            "the edge's lost probe is not the reference's loss"
        );

        let slow_edge = fold(NOW, &local, &seated, &[vec![s(t, Some(30.0))]], &[]);
        assert_eq!(
            (at(&slow_edge, t).isp, at(&slow_edge, t).beyond),
            (Some(28.0), None),
            "an edge slower than the internet behind it withholds the leg past it"
        );

        let none = fold(NOW, &local, &seated, &[], &[]);
        let json = serde_json::to_string(at(&none, t)).unwrap();
        assert!(
            !json.contains("isp") && !json.contains("beyond"),
            "absent without an edge: {json}"
        );
    }

    /// A router probe this machine refuses sends nothing while the
    /// internet answers: the pooled loss reads 0 and `local` is absent,
    /// which a line per leg would draw as the router's outage. Each leg's
    /// own loss says which leg was silent.
    #[test]
    fn each_leg_carries_its_own_loss_so_a_silent_leg_is_a_gap_not_an_outage() {
        let t = NOW - 40.0;
        let internet = [vec![s(t, Some(9.0)), s(t + 1.0, None)]];
        let refused = fold(NOW, &[], &internet, &[], &[]);
        let p = at(&refused, t);
        assert_eq!((p.local, p.loss), (None, Some(0.5)));
        assert_eq!(p.local_loss, None, "nothing sent to the router: a gap");
        assert_eq!(p.total_loss, Some(0.5));
        let quiet = fold(
            NOW,
            &[s(t, None), s(t + 1.0, Some(2.0))],
            &internet,
            &[],
            &[],
        );
        assert_eq!(at(&quiet, t).local_loss, Some(0.5), "sent and half lost");
        // Written as null, never omitted: a reader tells an older file
        // (no key) from a silent leg (null) by the key alone.
        let json = serde_json::to_string(at(&refused, t)).unwrap();
        assert!(json.contains("\"local_loss\":null"), "{json}");
        assert!(json.contains("\"total_loss\":0.5"), "{json}");
    }
}

#[cfg(test)]
mod paired_tests {
    use super::*;

    /// The paired probe's differences decide `wan`; the means do not
    /// (2026-09-26). A bucket where the router's mean ran above the
    /// internet's is withheld by subtraction, and kept by pairing.
    #[test]
    fn with_the_paired_probe_a_point_is_its_pairs_median() {
        let now = 1_000.0;
        let t = |i: usize| 900.0 + i as f64 * 0.5;
        // One bucket, [900, 905): a ragged Wi-Fi, the router's mean above
        // the internet's because they were probed at different instants.
        let local: Vec<Sample> = (0..10)
            .map(|i| Sample::new(t(i), Some(if i % 2 == 0 { 120.0 } else { 5.0 }), false))
            .collect();
        let internet: Vec<Sample> = (0..10)
            .map(|i| {
                Sample::new(
                    t(i) + 0.25,
                    Some(if i % 2 == 0 { 9.0 } else { 60.0 }),
                    false,
                )
            })
            .collect();
        let pairs: Vec<Sample> = (0..10)
            .map(|i| Sample::new(t(i), Some(4.0 + (i % 3) as f64 * 0.5), false))
            .collect();
        let at = |f: &RecentFile| f.points.iter().find(|p| p.t == 900.0).cloned().unwrap();
        let sub = at(&fold(
            now,
            &local,
            std::slice::from_ref(&internet),
            &[],
            &[],
        ));
        assert_eq!(sub.wan, None, "subtracted: inverted, withheld");
        let paired = at(&fold_paired(
            now,
            &local,
            std::slice::from_ref(&internet),
            &[],
            &[],
            Some(&pairs),
        ));
        assert_eq!(paired.wan, Some(4.5));
        assert_eq!(
            (paired.local, paired.total),
            (sub.local, sub.total),
            "the legs themselves unchanged"
        );
        // Too few pairs in a bucket is a gap, not the subtraction.
        let few = &pairs[..3];
        let thin = at(&fold_paired(now, &local, &[internet], &[], &[], Some(few)));
        assert_eq!(thin.wan, None);
    }

    /// Reference implementation of `fold_paired` + `attach_signal` (the
    /// original per-bucket `Vec` + reverse scan) used to assert byte-for-byte
    /// identical JSON output across randomized windows.
    fn fold_naive(
        now: f64,
        local: &[Sample],
        seated: &[Vec<Sample>],
        edge: &[Vec<Sample>],
        vpn: &[(f64, f64)],
        pairs: Option<&[Sample]>,
        readings: &[(f64, i32)],
    ) -> RecentFile {
        let buckets = (RECENT_WINDOW_S / RECENT_BUCKET_S) as usize;
        let end = ((now - RECENT_SETTLE_S) / RECENT_BUCKET_S).floor() * RECENT_BUCKET_S;
        let start = end - RECENT_WINDOW_S;
        let slot = |t: f64| -> Option<usize> {
            if t < start {
                return None;
            }
            let b = ((t - start) / RECENT_BUCKET_S).floor() as usize;
            (b < buckets).then_some(b)
        };
        let fold_one = |samples: &[Sample]| -> Vec<Vec<Option<f64>>> {
            let mut out = vec![Vec::new(); buckets];
            for s in samples {
                if let Some(b) = slot(s.t) {
                    out[b].push(s.rtt);
                }
            }
            out
        };
        let lb = fold_one(local);
        let pb: Option<Vec<Vec<f64>>> = pairs.map(|p| {
            fold_one(p)
                .into_iter()
                .map(|b| b.into_iter().flatten().collect())
                .collect()
        });
        let tbs: Vec<Vec<Vec<Option<f64>>>> = seated.iter().map(|s| fold_one(s)).collect();
        let ebs: Vec<Vec<Vec<Option<f64>>>> = edge.iter().map(|s| fold_one(s)).collect();
        let mean = |v: &[f64]| (!v.is_empty()).then(|| v.iter().sum::<f64>() / v.len() as f64);
        let points = (0..buckets)
            .map(|b| {
                let l = &lb[b];
                let lr: Vec<f64> = l.iter().flatten().copied().collect();
                let (mut means, mut sent, mut lost) = (Vec::new(), 0usize, 0usize);
                for tb in &tbs {
                    let t = &tb[b];
                    let tr: Vec<f64> = t.iter().flatten().copied().collect();
                    sent += t.len();
                    lost += t.len() - tr.len();
                    if let Some(m) = mean(&tr) {
                        means.push(m);
                    }
                }
                let from = start + b as f64 * RECENT_BUCKET_S;
                let local_ms = mean(&lr).map(|v| round_half_even(v, 2));
                let total_ms = mean(&means).map(|v| round_half_even(v, 2));
                let edge_means: Vec<f64> = ebs
                    .iter()
                    .filter_map(|eb| mean(&eb[b].iter().flatten().copied().collect::<Vec<_>>()))
                    .collect();
                let edge_ms = mean(&edge_means).map(|v| round_half_even(v, 2));
                let all = l.len() + sent;
                let pt_t = round_half_even(from, 1);
                let sig = readings
                    .iter()
                    .rev()
                    .find(|&&(t, _)| t >= pt_t && t < pt_t + RECENT_BUCKET_S)
                    .map(|&(_, dbm)| dbm);
                RecentPoint {
                    t: pt_t,
                    local: local_ms,
                    total: total_ms,
                    wan: match &pb {
                        Some(pb) => score::paired_point_ms(&pb[b], score::PAIRED_MIN_POINT),
                        None => score::wan_point_ms(total_ms, local_ms),
                    },
                    loss: (all > 0).then(|| {
                        round_half_even((l.len() - lr.len() + lost) as f64 / all as f64, 3)
                    }),
                    vpn: vpn
                        .iter()
                        .any(|&(a, z)| a < from + RECENT_BUCKET_S && z > from),
                    isp: score::wan_point_ms(edge_ms, local_ms),
                    beyond: score::wan_point_ms(total_ms, edge_ms),
                    local_loss: (!l.is_empty())
                        .then(|| round_half_even((l.len() - lr.len()) as f64 / l.len() as f64, 3)),
                    total_loss: (sent > 0).then(|| round_half_even(lost as f64 / sent as f64, 3)),
                    sig,
                    rx_bps: None,
                    tx_bps: None,
                }
            })
            .collect();
        RecentFile {
            v: RECENT_VERSION,
            t: now,
            bucket_s: RECENT_BUCKET_S,
            points,
        }
    }

    #[test]
    fn flat_fold_and_attach_signal_are_byte_identical_to_naive() {
        fn next(seed: &mut u64) -> u64 {
            *seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            *seed
        }
        fn gen_series(seed: &mut u64, start: f64, max_len: u64) -> Vec<Sample> {
            let count = (next(seed) % max_len) as usize;
            (0..count)
                .map(|_| {
                    let t = start + (next(seed) % 184_000) as f64 * 0.01;
                    let rtt = if next(seed) % 6 == 0 {
                        None
                    } else {
                        Some((next(seed) % 40_000) as f64 * 0.007)
                    };
                    Sample::new(t, rtt, next(seed) % 2 == 0)
                })
                .collect()
        }
        let mut seed = 0x51a7_9f23_c0de_1234u64;
        for case in 0..40 {
            let now = 1_700_000_000.0 + (next(&mut seed) % 10_000) as f64 * 0.13;
            let start = now - RECENT_WINDOW_S - 20.0;
            let local = gen_series(&mut seed, start, 400);
            let n_seated = (next(&mut seed) % 4) as usize;
            let seated: Vec<Vec<Sample>> = (0..n_seated)
                .map(|_| gen_series(&mut seed, start, 400))
                .collect();
            let n_edge = (next(&mut seed) % 3) as usize;
            let edge: Vec<Vec<Sample>> = (0..n_edge)
                .map(|_| gen_series(&mut seed, start, 300))
                .collect();
            let pairs = (case % 2 == 0).then(|| gen_series(&mut seed, start, 500));
            let n_vpn = (next(&mut seed) % 4) as usize;
            let vpn: Vec<(f64, f64)> = (0..n_vpn)
                .map(|_| {
                    let a = start + (next(&mut seed) % 1800) as f64;
                    (a, a + (next(&mut seed) % 300) as f64)
                })
                .collect();
            let n_sig = (next(&mut seed) % 500) as usize;
            let mut readings: Vec<(f64, i32)> = (0..n_sig)
                .map(|_| {
                    let t = start + (next(&mut seed) % 184_000) as f64 * 0.01;
                    let dbm = -90 + (next(&mut seed) % 60) as i32;
                    (t, dbm)
                })
                .collect();
            // Include exact boundary and NaN readings on odd cases.
            if case % 2 == 1 {
                readings.push((f64::NAN, -50));
                let end = ((now - RECENT_SETTLE_S) / RECENT_BUCKET_S).floor() * RECENT_BUCKET_S;
                readings.push((end - RECENT_BUCKET_S, -61));
                readings.push((end - RECENT_BUCKET_S, -62));
                readings.push((end, -63));
            }
            let want = fold_naive(
                now,
                &local,
                &seated,
                &edge,
                &vpn,
                pairs.as_deref(),
                &readings,
            );
            let mut got = fold_paired(now, &local, &seated, &edge, &vpn, pairs.as_deref());
            attach_signal(&mut got, &readings);
            assert_eq!(
                serde_json::to_vec(&got).unwrap(),
                serde_json::to_vec(&want).unwrap(),
                "mismatch on seed case {case}"
            );
        }
    }
}
