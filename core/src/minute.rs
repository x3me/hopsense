//! The minute row: one record per wall-clock minute, in the protocol's shape.
//! Built the way `Daemon.flush_minute` (0.2.26) builds the reference's row,
//! with the three legs kept raw (the sink derives the ISP share with
//! `score::wan_from`) and no scores — in this phase the sink scores.

use std::collections::BTreeMap;
use std::net::IpAddr;

use serde::{Deserialize, Serialize};

use crate::merged::merged_stats;
use crate::probe::dns_server::Whose;
use crate::score;
use crate::series::{Sample, Series, Stats};
use crate::wire::{Link, Network};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MinuteRow {
    #[serde(rename = "type")]
    pub kind: String,
    pub ts: i64,
    pub local: Stats,
    pub edge: Option<Stats>,
    pub internet: Stats,
    /// The leg past the router from the paired probe (`probe::pair`,
    /// `score::paired_leg`, 2026-09-26): present whenever that probe ran in
    /// the minute, its figures `None` when there were too few pairs, which
    /// tells the sink not to subtract `local` from `internet` instead.
    /// Absent from an agent without the paired probe (older, or a platform
    /// without it), where the sink subtracts as before. Additive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wan: Option<Stats>,
    /// The paired probe's pairs for the minute, every one of them: how many,
    /// and how many lost the router's echo and the anchor's (2026-10-14,
    /// `design/wifi-loss.md`). Two echoes sent in the same instant
    /// over the same link: a packet lost on the link is lost to the anchor
    /// too, so the smaller of the two losses is the link's at most
    /// (`score::local_loss`). Absent when the paired probe did not run or
    /// finished no pair in the minute. Additive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pairs: Option<PairCounts>,
    pub instruments: Vec<String>,
    /// Statistics of instruments that run beside the pool without being
    /// folded into `internet`, keyed by instrument key (the `quic` kind,
    /// since 2026-09-12). Additive: absent when there are none.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub observed: BTreeMap<String, ObservedStats>,
    pub lag_icmp: Option<f64>,
    pub lag_idle: Option<f64>,
    pub lag_loaded: Option<f64>,
    /// Observed recovery bound in milliseconds over the five-minute load
    /// window. Settled is an upper bound; unsettled is an observed lower
    /// bound. Neither is an exact queue-emptying duration. Older rows without
    /// `drain_source` predate this method and must not be shown as corrected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drain_ms: Option<f64>,
    /// True for an upper bound on observed recovery, false for a lower
    /// bound on observed elevated latency. Travels with `drain_ms`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drain_settled: Option<bool>,
    /// Seated instrument that supplied the observed bound or unresolved
    /// recovery. Its presence distinguishes the corrected method from legacy
    /// durations, which cannot be repaired from stored aggregates.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drain_source: Option<String>,
    /// Recovery happened between observations; no duration is published.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drain_unresolved: Option<bool>,
    /// Approximately three-second snapshots, captured once per minute.
    /// These are not full-minute averages and cannot determine minute load.
    pub rx_bps: Option<f64>,
    pub tx_bps: Option<f64>,
    /// Packets a second over the same window as the byte rates, with the
    /// same reset rule: absent, never a spike, after a counter reset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rx_pps: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tx_pps: Option<f64>,
    /// The whole minute's traffic (added 2026-09-12): bytes and packets
    /// between the first and last tick, the mean over the seconds observed,
    /// the busiest three-second window. Absent when less than half the
    /// minute was observed on one run of the counters; never the snapshot
    /// above promoted to a mean. See `crate::traffic`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub traffic: Option<crate::traffic::MinuteTraffic>,
    pub load: String,
    pub link: Link,
    /// `None` when no gateway is known: the row still uploads, with the
    /// local leg empty and no network to name.
    pub network: Option<Network>,
    pub metered: bool,
    /// The device's UTC offset at flush time, seconds east (IST 19800), so
    /// a page can show the device's own clock. Optional on the wire; older
    /// sinks ignore it; absent when the platform could not say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tz_offset_s: Option<i32>,
    /// The tunnel the scored probes' routes leave through, when they do
    /// (`crate::vpn`, 2026-09-13). Additive: absent otherwise. A minute that
    /// carries it is never attributed to the ISP.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vpn: Option<crate::wire::Vpn>,
    /// Probes this machine could not send at the minute's end, by leg
    /// (`crate::wire::BlockedProbe`, 2026-09-18). Additive: absent when
    /// nothing is refused.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blocked: Vec<crate::wire::BlockedProbe>,
    /// This network was answering the probes while a fetch of the trace
    /// page could not prove the real internet answered, as the minute
    /// closed: a sign-in page standing in for the internet
    /// (`design/sign-in-pages.md`, 2026-09-19). Additive: absent
    /// otherwise. A sink withholds the index and Reliability for such a
    /// minute; the figures are the sign-in page's.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub captive: bool,
    /// The leg of a confirmed outage still open as the minute closes:
    /// `local`, `wan` or `tunnel`, the event legs. Additive: absent
    /// otherwise.
    ///
    /// An outage reaches the wire only once it has an end, because the
    /// sink has no reaper and an open one from a device that never returns
    /// would read as ongoing for ever. So while an outage was open the sink
    /// could not know of it, and scored the dead minutes as a working line
    /// — Lag 1500, Responsiveness 0, an index about 8 — while the agent
    /// withheld. An on-prem sink inside the ISP stays reachable exactly when
    /// everything past the ISP is down (2026-09-23). This says it per
    /// minute instead, which needs no open interval anywhere: a sink
    /// withholds such a minute as it would one inside an outage event.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outage: Option<String>,
}

/// A minute's pairs: counts, so a window's loss is summed exactly rather
/// than averaged from per-minute shares.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairCounts {
    pub count: usize,
    pub router_lost: usize,
    pub anchor_lost: usize,
}

impl PairCounts {
    /// From the pairs the router answered (`written`: the anchor's
    /// difference, or `None` for its loss) and those it did not (`silent`:
    /// the anchor's round trip or `None`). `None` with no pair at all.
    pub fn of(written: &[Sample], silent: &[Sample]) -> Option<PairCounts> {
        let count = written.len() + silent.len();
        let lost = |s: &[Sample]| s.iter().filter(|x| x.rtt.is_none()).count();
        (count > 0).then(|| PairCounts {
            count,
            router_lost: silent.len(),
            anchor_lost: lost(written) + lost(silent),
        })
    }
}

/// One observed instrument's minute on the wire: its own `series.stats`
/// and, for a kind timed in phases (`http`, 2026-09-13), each phase's
/// statistic by name — `connect`, `tls`, `wait`. The phases are the
/// completed requests' durations; losses are counted in the entry itself.
/// `phases` is additive and absent for every other kind.
///
/// A DNS instrument's entry (`dns`, `dns-common`) also says whom its
/// samples asked, beside its flat statistic (2026-12-10,
/// `design/dns.md`), when the probe configuration's
/// `dns_server` lets it: `whose` server it was, `changed` when the minute's
/// samples went to more than one server or the configured list changed
/// within it, and with `dns_server` `address` the server's address
/// (`resolver`; for `dns` the first configured server, which the system
/// resolver asks first, never "the one that answered"). Each additive and
/// absent otherwise; `changed` absent when false.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ObservedStats {
    #[serde(flatten)]
    pub stats: Stats,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub phases: BTreeMap<String, Stats>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub whose: Option<Whose>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub changed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolver: Option<IpAddr>,
}

/// What a DNS instrument's minute says of the server it asked, as the loop
/// judged it at the flush ([`crate::probe::dns_server`]).
#[derive(Clone, Debug, PartialEq)]
pub struct ServerSaid {
    pub whose: Whose,
    pub changed: bool,
    /// Only where the configuration says `address`.
    pub resolver: Option<IpAddr>,
}

/// An observed instrument's samples for the minute.
#[derive(Clone, Debug, PartialEq)]
pub struct ObservedSamples {
    pub key: String,
    pub samples: Vec<Sample>,
    /// `(phase, samples)` for a kind timed in phases, empty otherwise.
    pub phases: Vec<(&'static str, Vec<Sample>)>,
    /// Whom a DNS instrument's samples asked, when the row may say it.
    pub server: Option<ServerSaid>,
}

impl ObservedSamples {
    pub fn plain(key: &str, samples: Vec<Sample>) -> ObservedSamples {
        ObservedSamples {
            key: key.into(),
            samples,
            phases: Vec::new(),
            server: None,
        }
    }
    pub fn stats(&self) -> ObservedStats {
        ObservedStats {
            stats: Series::stats(&self.samples),
            phases: self
                .phases
                .iter()
                .map(|(name, s)| (name.to_string(), Series::stats(s)))
                .collect(),
            whose: self.server.as_ref().map(|s| s.whose),
            changed: self.server.as_ref().is_some_and(|s| s.changed),
            resolver: self.server.as_ref().and_then(|s| s.resolver),
        }
    }
}

/// Everything a minute row is built from.
pub struct MinuteInputs<'a> {
    pub now: f64,
    /// The gateway leg's samples for the minute.
    pub local: &'a [Sample],
    /// The paired probe's samples for the minute (`probe::pair`), when it
    /// runs: the far leg is then these differences, not a subtraction
    /// (`design/paired-legs.md`).
    pub pairs: Option<&'a [Sample]>,
    /// The paired probe's pairs whose router did not answer, with the
    /// anchor's round trip or none, when it runs.
    pub pairs_silent: Option<&'a [Sample]>,
    /// When this agent's own speed checks were moving bytes, each from its
    /// start to the end of the traffic window after it: a minute with an
    /// internet sample inside one is [`LOAD_CHECK`].
    pub own_checks: &'a [(f64, f64)],
    /// One sample list per edge instrument (empty when the leg is not measured).
    pub edge: &'a [Vec<Sample>],
    /// One sample list per SEATED internet instrument, for the minute.
    pub internet: &'a [Vec<Sample>],
    /// One sample list per seated internet instrument over the bufferbloat
    /// window (five minutes), for the idle/loaded split.
    pub internet_bloat_window: &'a [Vec<Sample>],
    /// The ICMP anchor's own samples for the minute (audit column).
    pub icmp_anchor: &'a [Sample],
    pub instruments: Vec<String>,
    /// One sample list per observed instrument, by key. Folded with the
    /// same `Series::stats` as every leg, into `observed`, and nowhere else.
    pub observed: &'a [ObservedSamples],
    pub rates: (Option<f64>, Option<f64>),
    pub packet_rates: (Option<f64>, Option<f64>),
    /// The closed minute's traffic, if enough of it was observed.
    pub traffic: Option<crate::traffic::MinuteTraffic>,
    pub link: Link,
    pub network: Option<Network>,
    pub metered: bool,
    pub tz_offset_s: Option<i32>,
    pub vpn: Option<crate::wire::Vpn>,
    /// Probes being refused as the minute closes.
    pub blocked: Vec<crate::wire::BlockedProbe>,
    /// A sign-in page confirmed as the minute closes.
    pub captive: bool,
    /// The leg of a confirmed outage open as the minute closes.
    pub outage: Option<String>,
}

impl MinuteInputs<'_> {
    /// Whether any leg has at least one sample in the minute. A window with
    /// nothing in it — the first tick after start, or right after a probe
    /// rebuild — is not a minute of measurement and must not become a row:
    /// every leg would read null and the sink would count an empty minute
    /// as coverage. A minute with samples on one leg only is still a row.
    pub fn any_samples(&self) -> bool {
        !self.local.is_empty()
            || self.internet.iter().any(|l| !l.is_empty())
            || self.edge.iter().any(|l| !l.is_empty())
    }
}

/// The load tag of a minute in which this agent's own speed check ran
/// (decided 2026-10-14: our own speed check is kept out of busy). Its traffic
/// is ours, not the household's, and it fills the line: on this laptop a
/// third of a week's busy minutes were beside a check, and the video-call and
/// gaming verdicts read only busy minutes. Neither quiet nor busy, since its
/// tail is our own queue: called idle, it would hand that queue to browsing's
/// quiet basis instead.
pub const LOAD_CHECK: &str = "check";

/// Whether any of the minute's internet samples landed while this agent's
/// own check was moving bytes.
fn ran_own_check(samples: &[Sample], own_checks: &[(f64, f64)]) -> bool {
    samples.iter().any(|s| {
        own_checks
            .iter()
            .any(|&(from, to)| s.t >= from && s.t <= to)
    })
}

/// `idle`, `loaded` or `mixed` from the load tags of the minute's samples.
///
/// A minute carries traffic only with at least
/// [`load::MIN_LOAD_SPLIT_SAMPLES`] loaded samples, the floor "congested"
/// already judges by. One loaded sample among 119 idle ones made the minute
/// "mixed", which the per-app verdicts count as busy: a quiet minute at
/// 12 ms flattered calls and gaming, and left browsing's quiet basis
/// (scoring-review 27, 2026-09-23). Fewer loaded samples than the floor is
/// an idle minute.
pub fn load_tag(samples: &[Sample]) -> &'static str {
    let loaded = samples.iter().filter(|s| s.loaded).count();
    if samples.is_empty()
        || loaded < crate::load::MIN_LOAD_SPLIT_SAMPLES.min(samples.len())
        || loaded == 0
    {
        "idle"
    } else if loaded == samples.len() {
        "loaded"
    } else {
        "mixed"
    }
}

impl MinuteRow {
    /// Port of the statistics half of `Daemon.flush_minute`.
    pub fn build(inp: MinuteInputs<'_>) -> MinuteRow {
        let local = Series::stats(inp.local);
        let internet = merged_stats(inp.internet);
        let edge = if inp.edge.is_empty() {
            None
        } else {
            Some(merged_stats(inp.edge))
        };
        let icmp_stats = Series::stats(inp.icmp_anchor);
        let lag_icmp = if icmp_stats.count > 0 {
            score::lag_ms(&icmp_stats)
        } else {
            None
        };
        let bloat = crate::load::bufferbloat(inp.internet_bloat_window);
        let drain_source = bloat
            .drain
            .source
            .and_then(|i| inp.instruments.get(i))
            .cloned();
        let identified = drain_source.is_some();
        let all_internet: Vec<Sample> = inp.internet.iter().flatten().copied().collect();
        MinuteRow {
            kind: "minute".into(),
            ts: (inp.now as i64).div_euclid(60) * 60,
            local,
            edge,
            internet,
            wan: inp
                .pairs
                .map(|p| score::paired_leg(p, score::PAIRED_MIN_WINDOW)),
            pairs: inp
                .pairs
                .and_then(|w| PairCounts::of(w, inp.pairs_silent.unwrap_or_default())),
            instruments: inp.instruments,
            observed: inp
                .observed
                .iter()
                .map(|o| (o.key.clone(), o.stats()))
                .collect(),
            lag_icmp,
            lag_idle: bloat.idle,
            lag_loaded: bloat.loaded,
            // The pair travels together: `drain_after_load` sets both or
            // neither, and a `settled` without a time would say a queue
            // recovered without saying when.
            drain_ms: if identified { bloat.drain.ms } else { None },
            drain_settled: if identified {
                bloat.drain.ms.and(bloat.drain.settled)
            } else {
                None
            },
            drain_source,
            drain_unresolved: (identified && bloat.drain.unresolved).then_some(true),
            rx_bps: inp.rates.0,
            tx_bps: inp.rates.1,
            rx_pps: inp.packet_rates.0,
            tx_pps: inp.packet_rates.1,
            traffic: inp.traffic,
            load: if ran_own_check(&all_internet, inp.own_checks) {
                LOAD_CHECK
            } else {
                load_tag(&all_internet)
            }
            .into(),
            link: inp.link,
            network: inp.network,
            metered: inp.metered,
            tz_offset_s: inp.tz_offset_s,
            vpn: inp.vpn,
            blocked: inp
                .blocked
                .into_iter()
                .take(crate::wire::MAX_BLOCKED)
                .collect(),
            captive: inp.captive,
            outage: inp.outage.clone(),
        }
    }

    /// The leg past the router this row speaks for: the paired probe's
    /// (`wan`) when it ran, else `internet` minus `local` subtracted, as
    /// every row before 2026-09-26 and every agent without the probe.
    pub fn far_leg(&self) -> Stats {
        self.wan
            .clone()
            .unwrap_or_else(|| score::wan_from(&self.internet, &self.local))
    }

    /// What this row says about the near leg's loss (`score::local_loss`).
    pub fn loss_minute(&self) -> score::LossMinute {
        score::LossMinute {
            ts: self.ts,
            network: self.network.as_ref().map(|n| n.fingerprint.clone()),
            pairs: self.pairs.map(|p| (p.count, p.router_lost, p.anchor_lost)),
        }
    }

    /// The reference's `lag` column: Lag over the internet leg.
    pub fn lag(&self) -> Option<f64> {
        if self.internet.count == 0 {
            return None;
        }
        score::lag_ms(&self.internet)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::NetworkKind;

    /// Every pair's two outcomes (2026-10-14, design/wifi-loss.md):
    /// the written pairs say whether the anchor answered beside a router
    /// that did, the silent ones whether it answered beside one that did not.
    #[test]
    fn the_pairs_count_every_pair_and_both_losses() {
        let s = |rtt: Option<f64>| Sample {
            t: 1.0,
            rtt,
            loaded: false,
        };
        let written = [s(Some(4.0)), s(None), s(Some(5.0))];
        let silent = [s(Some(9.0)), s(None)];
        assert_eq!(
            PairCounts::of(&written, &silent),
            Some(PairCounts {
                count: 5,
                router_lost: 2,
                anchor_lost: 2
            })
        );
        assert_eq!(PairCounts::of(&[], &[]), None, "no pair is no reading");
    }

    /// One loaded sample does not make a busy minute; the floor does
    /// (scoring-review 27). A short minute that is all loaded is loaded.
    #[test]
    fn a_minute_needs_the_floor_of_loaded_samples_to_carry_traffic() {
        let with = |n: usize, loaded: usize| -> Vec<Sample> {
            (0..n)
                .map(|i| Sample::new(i as f64, Some(12.0), i < loaded))
                .collect()
        };
        assert_eq!(load_tag(&with(120, 1)), "idle", "one in 120");
        assert_eq!(load_tag(&with(120, 9)), "idle", "under the floor");
        assert_eq!(load_tag(&with(120, 10)), "mixed", "at the floor");
        assert_eq!(load_tag(&with(120, 120)), "loaded");
        assert_eq!(load_tag(&with(4, 4)), "loaded", "all of a short minute");
        assert_eq!(
            load_tag(&with(4, 3)),
            "idle",
            "most of a short minute is under the floor"
        );
        assert_eq!(load_tag(&[]), "idle");
    }

    #[test]
    fn a_minute_says_which_probes_this_machine_refused_and_only_then() {
        let local: [Sample; 0] = [];
        let internet = vec![vec![Sample::new(100.0, Some(8.0), false)]];
        let mk = |blocked: Vec<crate::wire::BlockedProbe>| {
            MinuteRow::build(MinuteInputs {
                now: 120.0,
                pairs: None,
                pairs_silent: None,
                own_checks: &[],
                local: &local,
                edge: &[],
                internet: &internet,
                internet_bloat_window: &internet,
                icmp_anchor: &[],
                instruments: vec!["icmp-anchor".into()],
                observed: &[],
                rates: (None, None),
                packet_rates: (None, None),
                traffic: None,
                link: Link::other(),
                network: None,
                metered: false,
                tz_offset_s: None,
                vpn: None,
                blocked,
                captive: false,
                outage: None,
            })
        };
        let quiet = serde_json::to_value(mk(Vec::new())).unwrap();
        assert!(
            quiet.get("blocked").is_none(),
            "absent, not an empty list: {quiet}"
        );
        let one = crate::wire::BlockedProbe {
            leg: "local".into(),
            instrument: "local".into(),
            reason: "No route to host (os error 65)".into(),
            since: 60,
        };
        let row = serde_json::to_value(mk(vec![one.clone(); 40])).unwrap();
        let list = row["blocked"].as_array().unwrap();
        assert_eq!(list.len(), crate::wire::MAX_BLOCKED, "bounded");
        assert_eq!(list[0]["leg"], "local");
        assert_eq!(row["local"]["count"], 0, "no samples, not a loss");
        let back: MinuteRow = serde_json::from_value(row).unwrap();
        assert_eq!(back.blocked[0], one);
    }

    #[test]
    fn empty_window_is_not_a_minute() {
        let link = Link::other();
        let network = Some(Network {
            fingerprint: "abc".into(),
            kind: NetworkKind::Private,
            gateway: None,
            public: None,
        });
        let empty = MinuteInputs {
            observed: &[],
            now: 1067.0,
            pairs: None,
            pairs_silent: None,
            own_checks: &[],
            local: &[],
            edge: &[],
            internet: &[vec![], vec![]],
            internet_bloat_window: &[],
            icmp_anchor: &[],
            instruments: vec![],
            rates: (None, None),
            packet_rates: (None, None),
            traffic: None,
            link: link.clone(),
            network: network.clone(),
            metered: false,
            tz_offset_s: None,
            vpn: None,
            blocked: Vec::new(),
            captive: false,
            outage: None,
        };
        assert!(!empty.any_samples());
        // One leg with one sample is a minute of measurement.
        let one = [Sample::new(1000.0, Some(2.0), false)];
        let local_only = MinuteInputs {
            observed: &[],
            local: &one,
            ..empty
        };
        assert!(local_only.any_samples());
        let edge_lists = vec![vec![Sample::new(1000.0, None, false)]];
        let edge_only = MinuteInputs {
            observed: &[],
            pairs: None,
            pairs_silent: None,
            own_checks: &[],
            local: &[],
            edge: &edge_lists,
            internet: &[vec![], vec![]],
            internet_bloat_window: &[],
            icmp_anchor: &[],
            instruments: vec![],
            rates: (None, None),
            packet_rates: (None, None),
            traffic: None,
            link,
            network,
            metered: false,
            tz_offset_s: None,
            vpn: None,
            now: 1067.0,
            blocked: Vec::new(),
            captive: false,
            outage: None,
        };
        assert!(edge_only.any_samples(), "a lost sample is still a sample");
    }

    #[test]
    fn builds_a_row() {
        let local: Vec<Sample> = (0..120)
            .map(|i| Sample::new(1000.0 + i as f64 * 0.5, Some(2.0), false))
            .collect();
        let icmp: Vec<Sample> = (0..120)
            .map(|i| Sample::new(1000.0 + i as f64 * 0.5, Some(9.0), i > 60))
            .collect();
        let tcp: Vec<Sample> = (0..60)
            .map(|i| Sample::new(1000.0 + i as f64, Some(11.0), i > 30))
            .collect();
        let row = MinuteRow::build(MinuteInputs {
            observed: &[],
            now: 1067.0,
            pairs: None,
            pairs_silent: None,
            own_checks: &[],
            local: &local,
            edge: &[],
            internet: &[icmp.clone(), tcp.clone()],
            internet_bloat_window: &[icmp.clone(), tcp.clone()],
            icmp_anchor: &icmp,
            instruments: vec!["icmp-anchor".into(), "tcp-anchor".into()],
            rates: (Some(1000.0), Some(200.0)),
            packet_rates: (Some(2.0), Some(1.0)),
            traffic: None,
            link: Link::other(),
            network: Some(Network {
                fingerprint: "abc".into(),
                kind: NetworkKind::Private,
                gateway: None,
                public: None,
            }),
            metered: false,
            tz_offset_s: Some(19800),
            vpn: None,
            blocked: Vec::new(),
            captive: false,
            outage: None,
        });
        assert_eq!(row.ts, 1020);
        assert_eq!(row.local.p50, Some(2.0));
        assert_eq!(row.edge, None);
        assert_eq!(row.lag_icmp, Some(9.0));
        assert_eq!(row.load, "mixed");
        assert_eq!(row.internet.count, 180);
        assert!(row.lag().is_some());
        let json = serde_json::to_string(&row).unwrap();
        assert!(json.starts_with("{\"type\":\"minute\""));
        assert!(
            json.ends_with("\"metered\":false,\"tz_offset_s\":19800}"),
            "{json}"
        );
    }

    /// The drain was computed inside `bufferbloat` from the first row this
    /// agent ever built and then dropped on the floor: `lag_idle` and
    /// `lag_loaded` went on the wire and the time the queue took to empty
    /// did not, so nothing downstream could show it.
    #[test]
    fn a_row_carries_the_drain_its_bufferbloat_window_measured() {
        // Twenty loaded samples at 60 ms, then idle ones that fall back to
        // the 10 ms baseline two seconds later.
        let mut samples: Vec<Sample> = (0..20)
            .map(|i| Sample::new(1000.0 + i as f64, Some(10.0), false))
            .collect();
        samples.extend((20..40).map(|i| Sample::new(1000.0 + i as f64, Some(60.0), true)));
        samples.push(Sample::new(1041.0, Some(60.0), false));
        samples.push(Sample::new(1042.0, Some(10.0), false));
        fn inputs<'a>(minute: &'a [Vec<Sample>], window: &'a [Vec<Sample>]) -> MinuteInputs<'a> {
            MinuteInputs {
                observed: &[],
                now: 1067.0,
                pairs: None,
                pairs_silent: None,
                own_checks: &[],
                local: &[],
                edge: &[],
                internet: minute,
                internet_bloat_window: window,
                icmp_anchor: &[],
                instruments: vec!["icmp-anchor".into()],
                rates: (None, None),
                packet_rates: (None, None),
                traffic: None,
                link: Link::other(),
                network: None,
                metered: false,
                tz_offset_s: None,
                vpn: None,
                blocked: Vec::new(),
                captive: false,
                outage: None,
            }
        }
        let minute = vec![samples.clone()];
        let window = vec![samples.clone()];
        let row = MinuteRow::build(inputs(&minute, &window));
        let bloat = crate::load::bufferbloat(&window);
        assert_eq!(
            (row.drain_ms, row.drain_settled),
            (bloat.drain.ms, bloat.drain.settled),
            "the row must publish the drain its own window computed"
        );
        assert_eq!(row.drain_ms, Some(3000.0), "1042 - 1039 seconds");
        assert_eq!(row.drain_settled, Some(true));
        assert_eq!(row.drain_source.as_deref(), Some("icmp-anchor"));
        assert_eq!(row.drain_unresolved, None);
        // And it goes on the wire beside the depth it belongs to.
        let json = serde_json::to_string(&row).unwrap();
        assert!(json.contains("\"drain_ms\":3000.0"), "{json}");
        assert!(json.contains("\"drain_settled\":true"), "{json}");

        // A window with no burst has nothing to drain. Both fields are then
        // absent from the wire rather than zero, and one without the other
        // is never emitted.
        let idle: Vec<Sample> = (0..40)
            .map(|i| Sample::new(1000.0 + i as f64, Some(10.0), false))
            .collect();
        let quiet = vec![idle];
        let row = MinuteRow::build(inputs(&minute, &quiet));
        assert_eq!(row.drain_ms, None);
        assert_eq!(row.drain_settled, None);
        assert_eq!(row.drain_source, None);
        assert_eq!(row.drain_unresolved, None);
        let json = serde_json::to_string(&row).unwrap();
        assert!(
            !json.contains("drain"),
            "a minute with no load named one: {json}"
        );
    }

    /// The wire pair is written by one expression, so a `settled` can never
    /// travel without the time that dates it.
    #[test]
    fn a_settled_flag_never_travels_without_its_time() {
        for (ms, settled) in [
            (None, None),
            (None, Some(true)),
            (None, Some(false)),
            (Some(1400.0), Some(true)),
            (Some(1400.0), Some(false)),
        ] {
            let bloat = crate::load::Bloat {
                drain: crate::score::Drain {
                    ms,
                    settled,
                    ..Default::default()
                },
                ..Default::default()
            };
            let published = (bloat.drain.ms, bloat.drain.ms.and(bloat.drain.settled));
            assert_eq!(
                published.0.is_some(),
                published.1.is_some(),
                "half a drain reached the wire from {ms:?}/{settled:?}"
            );
        }
    }

    #[test]
    fn tz_offset_is_optional_on_the_wire() {
        // Absent when unknown, so an older sink sees the row it knows; and
        // a row without it still parses (older agents).
        let mut row: MinuteRow = serde_json::from_str(
            r#"{"type":"minute","ts":60,"local":{"count":0},"edge":null,"internet":{"count":0},
                "instruments":[],"lag_icmp":null,"lag_idle":null,"lag_loaded":null,"rx_bps":null,
                "tx_bps":null,"load":"idle","link":{"kind":"other"},"network":null,"metered":false}"#,
        )
        .unwrap();
        assert_eq!(row.tz_offset_s, None);
        assert!(!serde_json::to_string(&row).unwrap().contains("tz_offset_s"));
        row.tz_offset_s = Some(-18000);
        assert!(
            serde_json::to_string(&row)
                .unwrap()
                .contains("\"tz_offset_s\":-18000")
        );
    }

    /// The observed map is folded by the same statistic as every leg and
    /// touches nothing else: the internet leg, the Lag it feeds and the
    /// drain are byte-identical with and without an observed instrument.
    #[test]
    fn an_observed_instrument_never_moves_the_internet_leg() {
        let now = 1_000.0;
        let icmp = mk_samples(now, 120, 9.0);
        let tcp = mk_samples(now, 60, 12.0);
        let quic = mk_samples(now, 60, 90.0);
        fn inputs<'a>(
            minute: &'a [Vec<Sample>],
            icmp: &'a [Sample],
            observed: &'a [ObservedSamples],
        ) -> MinuteInputs<'a> {
            MinuteInputs {
                now: 1_000.0,
                pairs: None,
                pairs_silent: None,
                own_checks: &[],
                local: &[],
                edge: &[],
                internet: minute,
                internet_bloat_window: minute,
                icmp_anchor: icmp,
                instruments: vec!["icmp-anchor".into(), "tcp-anchor".into()],
                observed,
                rates: (None, None),
                packet_rates: (None, None),
                traffic: None,
                link: Link::other(),
                network: None,
                metered: false,
                tz_offset_s: None,
                vpn: None,
                blocked: Vec::new(),
                captive: false,
                outage: None,
            }
        }
        let minute = [icmp.clone(), tcp.clone()];
        let without = MinuteRow::build(inputs(&minute, &icmp, &[]));
        let with = MinuteRow::build(inputs(
            &minute,
            &icmp,
            &[ObservedSamples::plain("quic-google", quic.clone())],
        ));
        assert_eq!(
            serde_json::to_string(&without.internet).unwrap(),
            serde_json::to_string(&with.internet).unwrap(),
            "the internet leg must not change"
        );
        assert_eq!(without.lag(), with.lag());
        assert_eq!(without.drain_ms, with.drain_ms);
        assert_eq!(
            without.instruments, with.instruments,
            "the seated pair is unchanged"
        );
        assert!(without.observed.is_empty());
        let obs = with
            .observed
            .get("quic-google")
            .expect("the observed instrument's own statistic");
        assert_eq!(
            obs.stats,
            Series::stats(&quic),
            "folded by the leg's own statistic"
        );
        assert!(obs.phases.is_empty(), "a quic entry has no phases");
        assert_eq!(obs.stats.count, 60);
        // And the wire: absent when empty, a map when not.
        let j = serde_json::to_value(&without).unwrap();
        assert!(
            j.get("observed").is_none(),
            "absent, not an empty object: {j}"
        );
        let j = serde_json::to_value(&with).unwrap();
        assert!(j["observed"]["quic-google"]["p50"].is_number());
        assert!(
            j["observed"]["quic-google"].get("phases").is_none(),
            "no phases object on a kind without phases: {j}"
        );
    }

    /// An `http` entry carries its phases beside its own total, flat: the
    /// same fields an older sink already decodes, plus `phases`.
    #[test]
    fn an_http_entry_carries_its_phases_and_its_total_stays_flat() {
        let now = 1_000.0;
        let total = mk_samples(now, 1, 64.0);
        let o = ObservedSamples {
            key: "http-trace".into(),
            samples: total.clone(),
            phases: vec![
                ("connect", mk_samples(now, 1, 9.0)),
                ("tls", mk_samples(now, 1, 21.0)),
                ("wait", mk_samples(now, 1, 34.0)),
            ],
            server: None,
        };
        let st = o.stats();
        assert_eq!(st.stats, Series::stats(&total));
        assert_eq!(st.phases["tls"].p50, Some(21.0));
        let j = serde_json::to_value(&st).unwrap();
        assert_eq!(j["p50"], serde_json::json!(64.0), "the total is flat: {j}");
        assert_eq!(j["phases"]["connect"]["p50"], serde_json::json!(9.0));
        let back: ObservedStats = serde_json::from_value(j.clone()).unwrap();
        assert_eq!(back, st, "round-trips");
        let older: ObservedStats =
            serde_json::from_value(serde_json::json!({"count": 60, "loss": 0.0, "p50": 9.9, "p75": 10.6, "p95": 15.1, "max": 22.0, "jitter": 0.8, "last": 9.7}))
                .unwrap();
        assert!(
            older.phases.is_empty(),
            "a row from before phases still reads"
        );
        assert_eq!(
            (older.whose, older.changed, older.resolver),
            (None, false, None),
            "and says nothing of a server"
        );
        assert!(
            j.get("whose").is_none() && j.get("changed").is_none() && j.get("resolver").is_none(),
            "an http entry says nothing of a server: {j}"
        );
    }

    /// A DNS instrument's entry says whom it asked beside its flat figures
    /// (2026-12-10): `whose` always when said, `changed` only when true,
    /// the address only when the configuration let it be given.
    #[test]
    fn a_dns_entry_says_whose_server_it_asked_and_the_address_only_when_given() {
        let now = 1_000.0;
        let google = IpAddr::V4(std::net::Ipv4Addr::new(8, 8, 8, 8));
        let mut o = ObservedSamples::plain("dns-common", mk_samples(now, 6, 5.0));
        o.server = Some(ServerSaid {
            whose: Whose::Public,
            changed: true,
            resolver: Some(google),
        });
        let j = serde_json::to_value(o.stats()).unwrap();
        assert_eq!(j["whose"], serde_json::json!("public"));
        assert_eq!(j["changed"], serde_json::json!(true));
        assert_eq!(j["resolver"], serde_json::json!(google.to_string()));
        assert!(j["p50"].is_number(), "the figures stay flat: {j}");
        let back: ObservedStats = serde_json::from_value(j).unwrap();
        assert_eq!(back, o.stats(), "round-trips");
        // A hosted home's: no address, and an unchanged minute says no
        // `changed` at all.
        o.server = Some(ServerSaid {
            whose: Whose::Router,
            changed: false,
            resolver: None,
        });
        let j = serde_json::to_value(o.stats()).unwrap();
        assert_eq!(j["whose"], serde_json::json!("router"));
        assert!(j.get("changed").is_none(), "{j}");
        assert!(j.get("resolver").is_none(), "{j}");
        // Nothing said: the entry is as it was before.
        o.server = None;
        let j = serde_json::to_value(o.stats()).unwrap();
        assert!(j.get("whose").is_none(), "{j}");
    }

    fn mk_samples(now: f64, n: usize, rtt: f64) -> Vec<Sample> {
        (0..n)
            .map(|i| Sample {
                t: now - 60.0 + i as f64 * (60.0 / n as f64),
                rtt: Some(rtt + (i % 3) as f64),
                loaded: false,
            })
            .collect()
    }
}
