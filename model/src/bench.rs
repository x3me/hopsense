//! Port of `nexthopd/instruments.py` — two best instruments for the internet
//! leg. Pure bookkeeping over injected stats: no probe, no clock of its own.

use std::collections::{HashMap, VecDeque};

use serde::{Deserialize, Serialize};

use crate::series::Stats;

/// `loss = 1.0` and nothing else to say.
pub const DEAD_PENALTY: f64 = 2000.0;

pub const ACTIVE_N: usize = 2;
/// Ranking window, seconds.
pub const WINDOW_S: f64 = 300.0;
/// Ordinary re-ranking cadence, seconds.
pub const RESELECT_EVERY_S: f64 = 300.0;
/// Below this a window judges nothing.
pub const MIN_SAMPLES: usize = 8;
/// A challenger must be 20 % better than the seat.
pub const MARGIN: f64 = 0.8;
pub const CONSECUTIVE_WINS: u32 = 2;
pub const FLAP_WINDOW_S: f64 = 3600.0;
pub const FLAP_LIMIT: usize = 3;
pub const QUARANTINE_S: f64 = 1800.0;
/// An active instrument at or past this penalty is not "worse", it is gone.
pub const DEAD_AT: f64 = DEAD_PENALTY * 0.95;

/// Port of `instruments.penalty` (0.2.26):
/// `penalty = 2000·loss + (p95 − p50) + 0.1·p50`; `None` = not enough to judge.
pub fn penalty(stats: Option<&Stats>) -> Option<f64> {
    let st = stats?;
    if st.count < MIN_SAMPLES {
        return None;
    }
    let loss = st.loss.unwrap_or(0.0);
    let Some(p50) = st.p50 else {
        return if loss > 0.0 {
            Some(DEAD_PENALTY * loss)
        } else {
            None
        };
    };
    let spread = st.p95.map(|p95| p95 - p50).unwrap_or(0.0);
    Some(DEAD_PENALTY * loss + spread + 0.1 * p50)
}

/// Port of `instruments.challenger_penalty` (spec 1.3.3, bench-noise-v1):
/// a standby's penalty as a challenger, its spread judged by what its few
/// samples can defend but never worse than the seat's own.
///
/// A standby probes at a tenth of a seat's rate, so it was judged on about 30
/// samples against a seat's 300, and a 30-sample p95 is noisy enough that a
/// standby looked 20 % better by chance twice in a row: every device swapped
/// its seated pair about twice an hour on a healthy line, and quarantine then
/// held a lossy seat in place (2026-09-24). While it has fewer samples than
/// the seat, its spread is (p95 − p50) + (max − p95), capped at the seat's
/// own spread: no win on a lucky tail, and a seat that slows down or grows a
/// fat tail still loses as soon as it did before. Loss and the median keep
/// their point estimates.
pub fn challenger_penalty(
    stats: Option<&Stats>,
    against: usize,
    seat: Option<&Stats>,
) -> Option<f64> {
    let p = penalty(stats)?;
    let st = stats?;
    if st.count >= against {
        return Some(p);
    }
    let (Some(seat), Some(p50), Some(p95), Some(max)) = (seat, st.p50, st.p95, st.max) else {
        return Some(p);
    };
    let (Some(s50), Some(s95)) = (seat.p50, seat.p95) else {
        return Some(p);
    };
    let own = p95 - p50;
    let bound = f64::max(
        own,
        f64::min(f64::max(0.0, s95 - s50), own + f64::max(0.0, max - p95)),
    );
    Some(p + (bound - own))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Icmp,
    Tcp,
    /// A QUIC handshake (`probe::quic`), observed beside the seated pair
    /// and never seated itself: its comparison with TCP closed on
    /// 2026-09-17 with TCP in the pool.
    Quic,
    /// A name lookup through the system resolver (`probe::dns`), a unique
    /// label under a zone the operator controls, so the figure is the
    /// resolver resolving rather than its cache. Observed only; it measures
    /// a service, not the internet leg (`design/dns.md`).
    Dns,
    /// A small HTTPS request on a fresh connection (`probe::http`): connect,
    /// TLS and first byte, the part of a page load before its content.
    /// Observed only (`design/dns.md`).
    Http,
    /// A common name asked of the system's own resolvers directly
    /// (`probe::dns_common`): the names browsing asks, one of ten in
    /// rotation, so the figure is the resolver's cache answering rather
    /// than its recursion. No target: the resolvers are read on the
    /// device. Observed only (`design/dns.md`).
    #[serde(rename = "dns-common")]
    DnsCommon,
}

impl Kind {
    /// Every kind this build knows, in wire order.
    pub const ALL: [Kind; 6] = [
        Kind::Icmp,
        Kind::Tcp,
        Kind::Quic,
        Kind::Dns,
        Kind::Http,
        Kind::DnsCommon,
    ];

    /// The name on the wire, the same string serde writes.
    pub fn wire_name(self) -> &'static str {
        match self {
            Kind::Icmp => "icmp",
            Kind::Tcp => "tcp",
            Kind::Quic => "quic",
            Kind::Dns => "dns",
            Kind::Http => "http",
            Kind::DnsCommon => "dns-common",
        }
    }

    /// Kinds that may only run observed: they measure something other than
    /// the internet leg's round trip, or have not earned a seat yet.
    pub fn observed_only(self) -> bool {
        matches!(self, Kind::Quic | Kind::Dns | Kind::Http | Kind::DnsCommon)
    }

    /// Kinds with no address to resolve, vet or connect to at rebuild. A
    /// `dns` zone is looked up afresh per sample; a `dns-common` instrument
    /// has no target at all, its targets being the system's resolvers.
    pub fn unaddressed(self) -> bool {
        matches!(self, Kind::Dns | Kind::DnsCommon)
    }

    /// The kind behind a wire name, `None` for one this build does not
    /// know. A sink may serve a newer kind than the agent (protocol-v1.md,
    /// `kind`); the configuration parser skips such an entry rather than
    /// failing the whole response.
    pub fn from_wire(name: &str) -> Option<Kind> {
        Kind::ALL.into_iter().find(|k| k.wire_name() == name)
    }
}

/// Port of `instruments.Instrument`.
#[derive(Clone, Debug)]
pub struct Instrument {
    pub key: String,
    pub kind: Kind,
    pub target: String,
    pub active: bool,
    /// Consecutive evaluations won as challenger.
    pub pending_wins: u32,
    /// Timestamps of seat changes, for flap tracking (maxlen 32).
    pub seat_changes: VecDeque<f64>,
    pub quarantined_until: f64,
}

impl Instrument {
    fn flapping(&self, now: f64, window_s: f64, limit: usize) -> bool {
        self.seat_changes
            .iter()
            .filter(|&&t| now - t <= window_s)
            .count()
            >= limit
    }
}

/// What `snapshot` reports per instrument.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct InstrumentView {
    pub key: String,
    pub kind: Kind,
    pub target: String,
    pub active: bool,
    pub quarantined: bool,
    pub p50: Option<f64>,
    pub p95: Option<f64>,
    pub jitter: Option<f64>,
    pub loss: Option<f64>,
    pub count: usize,
}

/// Port of `instruments.Bench`: holds the pool, decides who sits in the two
/// scored seats. Instruments are kept in pool order because the reference's
/// dict iteration order decides ties, and the vectors pin those ties.
#[derive(Clone, Debug)]
pub struct Bench {
    pub instruments: Vec<Instrument>,
    last_reselect: f64,
}

impl Bench {
    /// `pool`: ordered `(key, kind, target)`; the first two start active.
    pub fn new(pool: &[(String, Kind, String)]) -> Bench {
        let instruments = pool
            .iter()
            .enumerate()
            .map(|(i, (key, kind, target))| Instrument {
                key: key.clone(),
                kind: *kind,
                target: target.clone(),
                active: i < ACTIVE_N,
                pending_wins: 0,
                seat_changes: VecDeque::with_capacity(32),
                quarantined_until: 0.0,
            })
            .collect();
        Bench {
            instruments,
            last_reselect: 0.0,
        }
    }

    pub fn active_keys(&self) -> Vec<String> {
        self.instruments
            .iter()
            .filter(|i| i.active)
            .map(|i| i.key.clone())
            .collect()
    }

    fn healthy(pens: &HashMap<String, Option<f64>>, inst: &Instrument, now: f64) -> bool {
        match pens.get(&inst.key).copied().flatten() {
            Some(p) => p < DEAD_AT && now >= inst.quarantined_until,
            None => false,
        }
    }

    fn seat(&mut self, idx: usize, now: f64, active: bool) -> Option<(String, bool)> {
        let inst = &mut self.instruments[idx];
        if inst.active == active {
            return None;
        }
        inst.active = active;
        inst.pending_wins = 0;
        if inst.seat_changes.len() == 32 {
            inst.seat_changes.pop_front();
        }
        inst.seat_changes.push_back(now);
        if inst.flapping(now, FLAP_WINDOW_S, FLAP_LIMIT) {
            inst.quarantined_until = now + QUARANTINE_S;
        }
        Some((inst.key.clone(), active))
    }

    /// Port of `Bench._seat` by key: seat or bench one instrument, recording
    /// the change for flap tracking. Returns the change, or `None` when the
    /// instrument was already in that state.
    pub fn seat_key(&mut self, key: &str, now: f64, active: bool) -> Option<(String, bool)> {
        let idx = self.instruments.iter().position(|i| i.key == key)?;
        self.seat(idx, now, active)
    }

    /// Port of `Bench.evaluate` (0.2.26): one pass; returns `(key, now_active)`
    /// seat changes. Emergency replacement of a dead seat acts on any pass,
    /// ordinary re-ranking only every `RESELECT_EVERY_S`.
    pub fn evaluate(
        &mut self,
        now: f64,
        stats_by_key: &HashMap<String, Stats>,
    ) -> Vec<(String, bool)> {
        let pens: HashMap<String, Option<f64>> = self
            .instruments
            .iter()
            .map(|i| (i.key.clone(), penalty(stats_by_key.get(&i.key))))
            .collect();
        let mut changes = Vec::new();

        // A dead seat is replaced now. No hysteresis for corpses — but no
        // churn during a full outage either: promotion needs a healthy
        // standby, and when everything is dead the pair stands still.
        let active_idx: Vec<usize> = (0..self.instruments.len())
            .filter(|&i| self.instruments[i].active)
            .collect();
        for idx in active_idx {
            // `actives()` was computed up front in the reference; an
            // instrument benched earlier in this loop is still visited.
            let p = pens.get(&self.instruments[idx].key).copied().flatten();
            if let Some(p) = p {
                if p < DEAD_AT {
                    continue;
                }
            }
            let standbys: Vec<usize> = (0..self.instruments.len())
                .filter(|&i| {
                    !self.instruments[i].active && Self::healthy(&pens, &self.instruments[i], now)
                })
                .collect();
            if standbys.is_empty() {
                continue;
            }
            let best = first_min_by(&standbys, |&i| pens[&self.instruments[i].key].unwrap());
            if let Some(c) = self.seat(idx, now, false) {
                changes.push(c);
            }
            if let Some(c) = self.seat(best, now, true) {
                changes.push(c);
            }
        }

        if now - self.last_reselect < RESELECT_EVERY_S {
            return changes;
        }
        self.last_reselect = now;

        // Ordinary re-ranking, damped. The worst seat defends against the
        // best healthy challenger; a challenger that stops winning starts
        // over from zero.
        let actives: Vec<usize> = (0..self.instruments.len())
            .filter(|&i| self.instruments[i].active && pens[&self.instruments[i].key].is_some())
            .collect();
        let challengers: Vec<usize> = (0..self.instruments.len())
            .filter(|&i| {
                !self.instruments[i].active && Self::healthy(&pens, &self.instruments[i], now)
            })
            .collect();
        for i in 0..self.instruments.len() {
            if !self.instruments[i].active && !challengers.contains(&i) {
                self.instruments[i].pending_wins = 0;
            }
        }
        if actives.is_empty() || challengers.is_empty() {
            return changes;
        }
        let worst = first_max_by(&actives, |&i| pens[&self.instruments[i].key].unwrap());
        let seat = stats_by_key.get(&self.instruments[worst].key);
        let against = seat.map_or(0, |st| st.count);
        let cpens: HashMap<usize, f64> = challengers
            .iter()
            .map(|&i| {
                let p =
                    challenger_penalty(stats_by_key.get(&self.instruments[i].key), against, seat);
                (i, p.expect("a healthy challenger has a penalty"))
            })
            .collect();
        let best = first_min_by(&challengers, |i| cpens[i]);
        for &c in &challengers {
            if c != best {
                self.instruments[c].pending_wins = 0;
            }
        }
        let p_best = cpens[&best];
        let p_worst = pens[&self.instruments[worst].key].unwrap();
        // A quarantined seat has flapped and defends without the margin:
        // quarantine only ever blocked promotion, so a flapper that won its
        // seat kept it until a non-quarantined challenger beat it by 20 %,
        // and a lossy one stayed seated (spec 1.3.3).
        let margin = if now < self.instruments[worst].quarantined_until {
            1.0
        } else {
            MARGIN
        };
        if p_best < p_worst * margin {
            self.instruments[best].pending_wins += 1;
            if self.instruments[best].pending_wins >= CONSECUTIVE_WINS {
                if let Some(c) = self.seat(worst, now, false) {
                    changes.push(c);
                }
                if let Some(c) = self.seat(best, now, true) {
                    changes.push(c);
                }
            }
        } else {
            self.instruments[best].pending_wins = 0;
        }
        changes
    }

    /// Port of `Bench.snapshot`: who is in the pool, who holds a seat, and
    /// how each has been measuring.
    pub fn snapshot(&self, now: f64, stats_by_key: &HashMap<String, Stats>) -> Vec<InstrumentView> {
        self.instruments
            .iter()
            .map(|inst| {
                let st = stats_by_key.get(&inst.key).cloned().unwrap_or_default();
                InstrumentView {
                    key: inst.key.clone(),
                    kind: inst.kind,
                    target: inst.target.clone(),
                    active: inst.active,
                    quarantined: now < inst.quarantined_until,
                    p50: st.p50,
                    p95: st.p95,
                    jitter: st.jitter,
                    loss: st.loss,
                    count: st.count,
                }
            })
            .collect()
    }

    pub fn quarantined_keys(&self, now: f64) -> Vec<String> {
        self.instruments
            .iter()
            .filter(|i| now < i.quarantined_until)
            .map(|i| i.key.clone())
            .collect()
    }
}

/// Python's `min(iterable, key=…)`: the FIRST minimal element on ties.
fn first_min_by<F: Fn(&usize) -> f64>(items: &[usize], key: F) -> usize {
    let mut best = items[0];
    let mut best_k = key(&best);
    for &i in &items[1..] {
        let k = key(&i);
        if k < best_k {
            best = i;
            best_k = k;
        }
    }
    best
}

/// Python's `max(iterable, key=…)`: the FIRST maximal element on ties.
/// (Rust's `Iterator::max_by` returns the last, which would flip a tie.)
fn first_max_by<F: Fn(&usize) -> f64>(items: &[usize], key: F) -> usize {
    let mut best = items[0];
    let mut best_k = key(&best);
    for &i in &items[1..] {
        let k = key(&i);
        if k > best_k {
            best = i;
            best_k = k;
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pool() -> Vec<(String, Kind, String)> {
        vec![
            ("icmp-anchor".into(), Kind::Icmp, "1.1.1.1".into()),
            ("tcp-anchor".into(), Kind::Tcp, "1.1.1.1:443".into()),
            ("tcp-cf".into(), Kind::Tcp, "1.0.0.1:443".into()),
            ("tcp-google".into(), Kind::Tcp, "dns.google:443".into()),
        ]
    }

    fn st(p50: f64, p95: f64, loss: f64, count: usize) -> Stats {
        Stats {
            count,
            loss: Some(loss),
            p50: Some(p50),
            p75: Some(p50),
            p95: Some(p95),
            jitter: Some(0.0),
            last: Some(p50),
            max: Some(p95),
        }
    }

    #[test]
    fn penalty_shape() {
        assert_eq!(penalty(None), None);
        assert_eq!(penalty(Some(&st(10.0, 20.0, 0.0, 3))), None);
        assert_eq!(
            penalty(Some(&st(10.0, 20.0, 0.05, 20))),
            Some(2000.0 * 0.05 + 10.0 + 1.0)
        );
        let dead = Stats {
            count: 20,
            loss: Some(1.0),
            ..Stats::default()
        };
        assert_eq!(penalty(Some(&dead)), Some(2000.0));
    }

    #[test]
    fn dead_seat_replaced_immediately() {
        let mut b = Bench::new(&pool());
        let mut stats = HashMap::new();
        stats.insert(
            "icmp-anchor".into(),
            Stats {
                count: 20,
                loss: Some(1.0),
                ..Stats::default()
            },
        );
        stats.insert("tcp-anchor".into(), st(10.0, 12.0, 0.0, 20));
        stats.insert("tcp-cf".into(), st(11.0, 13.0, 0.0, 20));
        stats.insert("tcp-google".into(), st(30.0, 40.0, 0.0, 20));
        let changes = b.evaluate(10.0, &stats);
        assert_eq!(
            changes,
            vec![
                ("icmp-anchor".to_string(), false),
                ("tcp-cf".to_string(), true)
            ]
        );
        assert_eq!(b.active_keys(), vec!["tcp-anchor", "tcp-cf"]);
    }

    #[test]
    fn challenger_needs_two_wins() {
        let mut b = Bench::new(&pool());
        let mut stats = HashMap::new();
        stats.insert("icmp-anchor".into(), st(10.0, 12.0, 0.0, 20));
        stats.insert("tcp-anchor".into(), st(50.0, 90.0, 0.0, 20));
        stats.insert("tcp-cf".into(), st(5.0, 6.0, 0.0, 20));
        stats.insert("tcp-google".into(), st(30.0, 40.0, 0.0, 20));
        assert!(b.evaluate(1000.0, &stats).is_empty());
        assert!(b.evaluate(1100.0, &stats).is_empty()); // not reselect time
        let changes = b.evaluate(1400.0, &stats);
        assert_eq!(
            changes,
            vec![
                ("tcp-anchor".to_string(), false),
                ("tcp-cf".to_string(), true)
            ]
        );
    }
}

#[cfg(test)]
mod kind_tests {
    use super::Kind;

    #[test]
    fn every_kind_s_wire_name_is_the_name_serde_writes_and_reads() {
        // `from_wire` is what lets the parser tell an unknown kind from a
        // malformed entry, so it must agree with serde for every variant.
        for kind in Kind::ALL {
            let written = serde_json::to_string(&kind).unwrap();
            assert_eq!(written, format!("\"{}\"", kind.wire_name()));
            assert_eq!(Kind::from_wire(kind.wire_name()), Some(kind));
            assert_eq!(serde_json::from_str::<Kind>(&written).unwrap(), kind);
        }
        assert_eq!(Kind::from_wire("dnssec"), None);
        assert_eq!(Kind::from_wire("QUIC"), None, "names are exact");
    }
}
