//! A bucket of minute rows folded into one row: the fold behind
//! `hopsense-agent query`'s rows, the assistant's `history`, the hours the
//! history keeps for a year, and the details window's seven days. One
//! function, so a document, an assistant and the window are given the
//! same figures for the same minutes (`design/local-interface.md`,
//! *Hours kept for a year*).
//!
//! Each leg's p50 is the median of the minutes' medians and its p95 the
//! mean of their 95th percentiles (`reportfile::leg_latency`), loss the
//! mean of their losses in percent, jitter the median of theirs. An hourly
//! p95 is therefore a mean of p95s, never the hour's worst sample, and is
//! named so wherever it is shown. A minute with no row is not in the
//! bucket and nothing is filled in for it.
//!
//! The index over a bucket (2026-12-26) is the median of the indices its
//! minutes were scored at as each closed, with how many were
//! ([`index_of`]): a minute the agent withheld the index for is not in it.

use serde::{Deserialize, Serialize};

use crate::minute::MinuteRow;
use crate::reportfile::{self, LegLatency};
use crate::round::{median, round_half_even, round_to_int};
use crate::score;
use crate::series::Stats;

/// The seconds in an hour row.
pub const HOUR_S: i64 = 3600;

/// How long the history keeps its hours: a year, and a little more so a
/// year ago today is still whole (`Store::prune`).
pub const KEEP_HOURS_DAYS: i64 = 370;

/// A bucket's figures, before any is rounded for a document.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Figures {
    pub minutes: usize,
    pub local: Option<LegLatency>,
    pub local_loss_pct: Option<f64>,
    pub local_jitter_ms: Option<f64>,
    /// The leg past the router (`MinuteRow::far_leg`).
    pub wan: Option<LegLatency>,
    pub wan_loss_pct: Option<f64>,
    /// With an edge instrument in the bucket: router to edge, edge on.
    pub isp: Option<LegLatency>,
    pub beyond: Option<LegLatency>,
    pub internet: Option<LegLatency>,
    pub internet_loss_pct: Option<f64>,
    pub internet_jitter_ms: Option<f64>,
    /// This computer's own traffic: the bytes over the seconds the minutes
    /// observed, not a mean of their means.
    pub own_down_mbps: Option<f64>,
    pub own_up_mbps: Option<f64>,
}

/// The median of what was measured; `None` with nothing.
pub fn median_of(values: impl Iterator<Item = Option<f64>>) -> Option<f64> {
    let mut v: Vec<f64> = values.flatten().filter(|x| x.is_finite()).collect();
    if v.is_empty() {
        return None;
    }
    v.sort_by(f64::total_cmp);
    Some(median(&v))
}

fn r1(v: f64) -> f64 {
    round_half_even(v, 1)
}

fn r2(v: Option<f64>) -> Option<f64> {
    v.filter(|x| x.is_finite()).map(|x| round_half_even(x, 2))
}

/// Fold a bucket's minutes. `has_edge` asks for the edge's split, which a
/// document gives only for a bucket that measured one.
pub fn figures(ms: &[&MinuteRow], has_edge: bool) -> Figures {
    let edge = |of: &dyn Fn(&MinuteRow, &Stats) -> Stats| {
        if !has_edge {
            return None;
        }
        reportfile::leg_latency(ms.iter().filter_map(|m| m.edge.as_ref().map(|e| of(m, e))))
    };
    let (mut rx, mut tx, mut seconds) = (0.0, 0.0, 0.0);
    for t in ms.iter().filter_map(|m| m.traffic.as_ref()) {
        if t.span_s > 0.0 {
            rx += t.rx_bytes as f64;
            tx += t.tx_bytes as f64;
            seconds += t.span_s;
        }
    }
    let mbps = |bytes: f64| (seconds > 0.0).then(|| r1(bytes * 8.0 / seconds / 1e6));
    let far: Vec<Stats> = ms.iter().map(|m| m.far_leg()).collect();
    Figures {
        minutes: ms.len(),
        local: reportfile::leg_latency(ms.iter().map(|m| m.local.clone())),
        local_loss_pct: reportfile::loss_pct(ms.iter().map(|m| m.local.loss)),
        local_jitter_ms: median_of(ms.iter().map(|m| m.local.jitter)),
        wan_loss_pct: reportfile::loss_pct(far.iter().map(|s| s.loss)),
        wan: reportfile::leg_latency(far.into_iter()),
        isp: edge(&|m, e| score::wan_from(e, &m.local)),
        beyond: edge(&|m, e| score::wan_from(&m.internet, e)),
        internet: reportfile::leg_latency(ms.iter().map(|m| m.internet.clone())),
        internet_loss_pct: reportfile::loss_pct(ms.iter().map(|m| m.internet.loss)),
        internet_jitter_ms: median_of(ms.iter().map(|m| m.internet.jitter)),
        own_down_mbps: mbps(rx),
        own_up_mbps: mbps(tx),
    }
}

/// A leg over a row, to a hundredth: `spec/local-v1.md`'s `p50_ms`,
/// `p95_ms`, `loss_pct`, `jitter_ms`; `null` for what was not measured.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RowLeg {
    pub p50_ms: Option<f64>,
    pub p95_ms: Option<f64>,
    pub loss_pct: Option<f64>,
    pub jitter_ms: Option<f64>,
}

fn row_leg(l: Option<LegLatency>, loss: Option<f64>, jitter: Option<f64>) -> RowLeg {
    RowLeg {
        p50_ms: r2(l.and_then(|l| l.p50)),
        p95_ms: r2(l.and_then(|l| l.p95)),
        loss_pct: r2(loss),
        jitter_ms: r2(jitter),
    }
}

/// One bucket as a document's row and as the history keeps an hour: the
/// figures rounded as `spec/local-v1.md` serves them, so a row read back
/// from the hours is the row the minutes would have given.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct HourRow {
    /// The bucket's start, unix seconds: an hour on this computer's clock
    /// as it was when the hour was folded.
    pub t: i64,
    /// Minutes measured in it.
    pub minutes: usize,
    pub local: RowLeg,
    pub wan: RowLeg,
    pub internet: RowLeg,
    #[serde(default)]
    pub isp: Option<RowLeg>,
    #[serde(default)]
    pub beyond: Option<RowLeg>,
    #[serde(default)]
    pub own_down_mbps: Option<f64>,
    #[serde(default)]
    pub own_up_mbps: Option<f64>,
    #[serde(default)]
    pub vpn_minutes: usize,
    #[serde(default)]
    pub captive_minutes: usize,
    #[serde(default)]
    pub outage_minutes: usize,
    /// Every probe lost over every probe sent, router and internet pooled,
    /// in percent: the details window's chart marks loss by it, as it does
    /// a minute's. `null` when nothing was sent.
    #[serde(default)]
    pub probe_loss_pct: Option<f64>,
    /// The median of the indices its minutes were scored at, rounded half
    /// to even, and how many of its minutes had one (2026-12-26). `null`
    /// and `0` with none, and from an hour folded before the history kept
    /// a minute's index.
    #[serde(default)]
    pub index: Option<i64>,
    #[serde(default)]
    pub index_minutes: usize,
}

impl HourRow {
    /// Most of its minutes went through a tunnel.
    pub fn vpn(&self) -> bool {
        self.vpn_minutes * 2 > self.minutes
    }

    /// The row with the index over the indices its minutes were scored at
    /// ([`index_of`]).
    pub fn scored(mut self, indices: impl Iterator<Item = Option<i64>>) -> HourRow {
        (self.index, self.index_minutes) = index_of(indices);
        self
    }
}

/// The index over a bucket: the median of the indices its minutes were
/// scored at as each closed, rounded half to even, and how many there
/// were. A minute the agent withheld the index for (a leg down, a sign-in
/// page, the probes refused) has none, is not counted, and nothing is
/// filled in for it, so a bucket with none has no index: never a zero.
///
/// The median rather than the mean: one minute of a dropout scored 20
/// moves an hour of 90s by a point at most, as the hour's p50s do, and an
/// hour the line was bad for most of reads bad. The minutes withheld say
/// what the median leaves out: `index_minutes` beside `minutes`, and the
/// row's `outage_minutes`.
pub fn index_of(indices: impl Iterator<Item = Option<i64>>) -> (Option<i64>, usize) {
    let mut v: Vec<f64> = indices.flatten().map(|i| i as f64).collect();
    if v.is_empty() {
        return (None, 0);
    }
    v.sort_by(f64::total_cmp);
    (Some(round_to_int(median(&v))), v.len())
}

/// A bucket's row, starting at `t`.
pub fn row(t: i64, ms: &[&MinuteRow]) -> HourRow {
    let has_edge = ms.iter().any(|m| m.edge.is_some());
    let f = figures(ms, has_edge);
    let count = |pick: &dyn Fn(&MinuteRow) -> bool| ms.iter().filter(|m| pick(m)).count();
    let lost = |s: &Stats| s.loss.filter(|l| l.is_finite()).unwrap_or(0.0) * s.count as f64;
    let sent: usize = ms.iter().map(|m| m.local.count + m.internet.count).sum();
    let lost: f64 = ms.iter().map(|m| lost(&m.local) + lost(&m.internet)).sum();
    HourRow {
        t,
        minutes: f.minutes,
        local: row_leg(f.local, f.local_loss_pct, f.local_jitter_ms),
        wan: row_leg(f.wan, f.wan_loss_pct, None),
        internet: row_leg(f.internet, f.internet_loss_pct, f.internet_jitter_ms),
        isp: has_edge.then(|| row_leg(f.isp, None, None)),
        beyond: has_edge.then(|| row_leg(f.beyond, None, None)),
        own_down_mbps: f.own_down_mbps,
        own_up_mbps: f.own_up_mbps,
        vpn_minutes: count(&|m| m.vpn.is_some()),
        captive_minutes: count(&|m| m.captive),
        outage_minutes: count(&|m| m.outage.is_some()),
        probe_loss_pct: (sent > 0).then(|| round_half_even(lost / sent as f64 * 100.0, 2)),
        index: None,
        index_minutes: 0,
    }
}

/// The start of the hour `ts` is in, on a clock `tz_offset_s` east of UTC.
pub fn hour_start(ts: i64, tz_offset_s: i64) -> i64 {
    ts - (ts + tz_offset_s).rem_euclid(HOUR_S)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn minute(ts: i64, local: f64, internet: f64) -> MinuteRow {
        let stats = |p50: f64| {
            serde_json::json!({
                "count": 120, "p50": p50, "p95": p50 * 2.0, "loss": 0.01, "jitter": 1.0
            })
        };
        serde_json::from_value(serde_json::json!({
            "type": "minute", "ts": ts, "local": stats(local), "internet": stats(internet),
            "instruments": [], "load": "idle", "link": {"kind": "wifi"}, "metered": false,
        }))
        .unwrap()
    }

    /// An hour on a clock half an hour east of UTC starts on the half hour.
    #[test]
    fn hours_start_on_the_computers_clock() {
        assert_eq!(hour_start(7_260, 0), 7_200);
        assert_eq!(hour_start(7_260, 1_800), 5_400);
        assert_eq!(hour_start(-10, 0), -3_600);
    }

    /// The row's figures are the fold's, rounded as the document serves
    /// them; pooled loss counts every probe.
    #[test]
    fn a_row_is_the_fold_rounded() {
        let ms = [
            minute(0, 2.0, 20.0),
            minute(60, 4.0, 30.0),
            minute(120, 3.0, 25.0),
        ];
        let refs: Vec<&MinuteRow> = ms.iter().collect();
        let r = row(0, &refs);
        assert_eq!(r.minutes, 3);
        assert_eq!(r.local.p50_ms, Some(3.0));
        assert_eq!(r.local.p95_ms, Some(6.0));
        assert_eq!(r.internet.p50_ms, Some(25.0));
        assert_eq!(r.local.loss_pct, Some(1.0));
        assert_eq!(r.probe_loss_pct, Some(1.0));
        assert!(r.isp.is_none());
        assert!(!r.vpn());
    }

    /// The index over a bucket is the median of its scored minutes, half
    /// to even, beside how many; a minute withheld is not a zero.
    #[test]
    fn an_hours_index_is_the_median_of_its_scored_minutes() {
        assert_eq!(
            index_of([Some(90), None, Some(70), Some(88)].into_iter()),
            (Some(88), 3)
        );
        assert_eq!(
            index_of([Some(87), Some(88)].into_iter()),
            (Some(88), 2),
            "87.5"
        );
        assert_eq!(
            index_of([Some(86), Some(87)].into_iter()),
            (Some(86), 2),
            "86.5"
        );
        assert_eq!(index_of([None, None].into_iter()), (None, 0));
        assert_eq!(index_of(std::iter::empty()), (None, 0));
        let r = row(0, &[]).scored([Some(60)].into_iter());
        assert_eq!((r.index, r.index_minutes), (Some(60), 1));
        // An hour kept before the index was is read with none.
        let old: HourRow = serde_json::from_value(serde_json::json!({
            "t": 0, "minutes": 60, "local": {}, "wan": {}, "internet": {}
        }))
        .unwrap();
        assert_eq!((old.index, old.index_minutes), (None, 0));
    }

    /// Nothing sent is no loss figure, never a zero.
    #[test]
    fn an_empty_bucket_has_no_figures() {
        let r = row(0, &[]);
        assert_eq!(r.minutes, 0);
        assert_eq!(r.local, RowLeg::default());
        assert_eq!(r.probe_loss_pct, None);
    }
}
