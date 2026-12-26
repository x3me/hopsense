//! What the system's TCP table says about this computer's own traffic
//! (`design/apps.md`): which programs move how much (the `apps` module)
//! and the round trip their connections see (the `sockets` module).
//!
//! A port of the reference's `apps.py` (`AppTraffic`, `socket_timing`,
//! `latency_stats`), its rules kept whole, reading the kernel's table in
//! process (`platform::sockdiag`, `platform::procsock`) where the reference
//! ran `ss -tinp`. Three departures, each for a reason:
//!
//! - **Connections are keyed by the kernel's socket cookie**, which lives
//!   as long as the socket, its ending after the program closed it
//!   included, where the reference keyed by addresses and process id. No
//!   address is kept anywhere.
//! - **A loopback connection is not counted** in either module: it never
//!   reaches the network, so it is no program's network traffic and its
//!   round trip is the computer talking to itself.
//! - **Every user's connections are read**, as the table gives them; one
//!   of another user's program counts as that, unnamed, and a connection of
//!   this user's whose program was not found counts with the remainder.
//!
//! Nothing here is written anywhere: the readings live in the agent's
//! memory and in `live.json`, and never in the history or on the wire.

use std::collections::{HashMap, VecDeque};

use serde::{Deserialize, Serialize};

use crate::platform::sockdiag::Row;
use crate::round::{median, round_half_even};
use crate::series::nearest_rank;

// ------------------------------------------------------------ owners

/// Whose program a connection is.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Owner {
    /// A program running as this user, by its name (`/proc/<pid>/comm`).
    Program(String),
    /// Another user's program: never looked into.
    OtherUser,
    /// This user's connection whose program was not found: it closed, or
    /// the walk was cut short, or the module asked for no names.
    Unnamed,
}

/// The kernel's name for a process (`/proc/<pid>/comm`), one line of at
/// most 15 characters and shown as itself only where a character is safe
/// to show (`wifinames::clean_name`): a program chooses its own name, so it
/// is text from someone else. `None` when empty.
pub fn program_name(raw: &[u8]) -> Option<String> {
    let line = raw.split(|&b| b == b'\n' || b == 0).next().unwrap_or(&[]);
    let text = String::from_utf8_lossy(line);
    let name = crate::wifinames::clean_name(text.trim(), 15);
    (!name.trim().is_empty()).then(|| name.trim().to_string())
}

/// What one sample's naming did, for the log and the measurements.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct WalkStats {
    /// Connections of this user's not named before.
    pub wanted: usize,
    pub found: usize,
    /// This user's processes looked into; another user's are passed over
    /// unread and counted apart (`others`), against no bound but time.
    pub processes: usize,
    pub others: usize,
    /// This user's processes passed over with more descriptors than their
    /// budget (`procsock::Limits::max_fds`).
    pub heavy: usize,
    pub entries: usize,
    pub elapsed_ms: f64,
    /// Every process was looked at, or every connection wanted found.
    pub complete: bool,
    /// Every process was walked, not only those known lately.
    pub whole: bool,
    /// Stopped at a limit (`procsock::Limits`).
    pub cut: bool,
    /// No walk ran: nothing new, or a walk cut short lately.
    pub skipped: bool,
}

// ------------------------------------------------------------ one sample

/// One connection as a sample holds it.
#[derive(Clone, Debug, PartialEq)]
pub struct Sock {
    pub cookie: u64,
    pub owner: Owner,
    /// Bytes this side sent that the peer acknowledged.
    pub acked: u64,
    pub received: u64,
    /// The kernel's smoothed round trip, ms.
    pub srtt_ms: Option<f64>,
    /// The lowest round trip seen on the connection, ms.
    pub min_rtt_ms: Option<f64>,
    /// Bytes sent again.
    pub retrans: u64,
}

impl Sock {
    /// A connection as the table gave it; `None` for a loopback one, or
    /// one the kernel gave no `tcp_info` for.
    pub fn of(r: &Row, owner: Owner) -> Option<Sock> {
        if r.loopback {
            return None;
        }
        let i = r.info?;
        Some(Sock {
            cookie: r.cookie,
            owner,
            acked: i.bytes_acked.unwrap_or(0),
            received: i.bytes_received.unwrap_or(0),
            srtt_ms: i.rtt_us.map(|us| f64::from(us) / 1000.0),
            min_rtt_ms: i.min_rtt_us.map(|us| f64::from(us) / 1000.0),
            retrans: i.bytes_retrans.unwrap_or(0),
        })
    }
}

/// One reading of the table.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Sample {
    /// When it was read, wall clock.
    pub t: f64,
    pub socks: Vec<Sock>,
    /// The table had more connections than were read.
    pub truncated: bool,
    /// The table could not be read at all: a reading of nothing, never an
    /// empty table. An empty `socks` without it is a table that held no
    /// connection.
    pub failed: bool,
    /// The route's interface's byte counters (received, sent) read beside
    /// it, for the remainder no connection accounts for.
    pub counters: Option<(u64, u64)>,
    /// How long the kernel's dump took, ms.
    pub dump_ms: f64,
    /// What naming the programs did; `None` when no names were asked.
    pub walk: Option<WalkStats>,
}

impl Sample {
    /// Every connection the table held is here. Only a whole table says
    /// which connections began and ended since the last one: in a failed
    /// or a cut reading a continuing connection is simply missing, and
    /// counted as born at the next would add its whole life again.
    pub fn whole(&self) -> bool {
        !self.failed && !self.truncated
    }
}

// ------------------------------------------------------------ timing

/// A connection has to have carried this much before its floor is
/// trusted: `minrtt` is a minimum over the connection's life, so one that
/// has only ever been busy may never have seen a quiet moment. A floor
/// biased high understates queueing, so this is about honesty, not safety
/// (the reference's `MIN_LATENCY_BYTES`).
pub const MIN_LATENCY_BYTES: u64 = 4096;
/// Past this, a figure describes a broken measurement, not a slow link.
pub const MAX_PLAUSIBLE_RTT_MS: f64 = 10_000.0;
/// The reference read `ss`'s three decimals; a floor more than this above
/// the average cannot happen and is a stale field.
pub const RTT_INVERSION_TOLERANCE_MS: f64 = 0.05;
/// Below this many qualifying connections nothing is published: three is
/// not much of a distribution, and two is none.
pub const MIN_LATENCY_SOCKETS: usize = 3;

/// `(srtt, floor, queue)` for one connection, or `None` when it does not
/// qualify. One guard for the aggregate and every program's medians, so a
/// connection refused in one cannot count in the other.
pub fn socket_timing(s: &Sock) -> Option<(f64, f64, f64)> {
    let (srtt, floor) = (s.srtt_ms?, s.min_rtt_ms?);
    if s.acked.saturating_add(s.received) < MIN_LATENCY_BYTES {
        return None;
    }
    if !(srtt > 0.0 && floor > 0.0) {
        return None;
    }
    if srtt > MAX_PLAUSIBLE_RTT_MS || floor > MAX_PLAUSIBLE_RTT_MS {
        return None;
    }
    if floor > srtt + RTT_INVERSION_TOLERANCE_MS {
        return None;
    }
    Some((srtt, floor, (srtt - floor).max(0.0)))
}

fn ms2(x: f64) -> f64 {
    round_half_even(x, 2)
}

/// `live.modules.sockets`: what this computer's own connections see, to
/// the hosts its programs talk to, at no probe's cost. Read with every
/// field defaulted, since the panel reads it from a file another release
/// may have written.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Timing {
    /// When the table was read.
    pub t: Option<f64>,
    /// Connections that qualified.
    pub sockets: u32,
    /// Timed connections the guards refused (a connection the kernel has
    /// not timed is not one: absent evidence is not bad evidence).
    pub rejected: u32,
    /// What the programs see, end to end, distance included.
    pub rtt_p50_ms: Option<f64>,
    pub rtt_p95_ms: Option<f64>,
    /// The paths' own floor.
    pub floor_p50_ms: Option<f64>,
    /// Queueing, the distance divided out: the figure that compares
    /// across connections.
    pub queue_p50_ms: Option<f64>,
    pub queue_p95_ms: Option<f64>,
    /// Qualifying connections that have sent anything again.
    pub resent_sockets: u32,
}

/// The reference's `latency_stats`: the figures `null` below
/// [`MIN_LATENCY_SOCKETS`].
pub fn timing<'a>(t: f64, socks: impl IntoIterator<Item = &'a Sock>) -> Timing {
    let (mut srtts, mut floors, mut queues) = (Vec::new(), Vec::new(), Vec::new());
    let (mut rejected, mut resent) = (0u32, 0u32);
    for s in socks {
        if s.srtt_ms.is_none() || s.min_rtt_ms.is_none() {
            continue;
        }
        let Some((srtt, floor, queue)) = socket_timing(s) else {
            rejected += 1;
            continue;
        };
        srtts.push(srtt);
        floors.push(floor);
        queues.push(queue);
        if s.retrans > 0 {
            resent += 1;
        }
    }
    let n = srtts.len();
    let mut out = Timing {
        t: Some(t),
        sockets: n as u32,
        rejected,
        resent_sockets: resent,
        ..Timing::default()
    };
    if n < MIN_LATENCY_SOCKETS {
        return out;
    }
    for v in [&mut srtts, &mut floors, &mut queues] {
        v.sort_by(f64::total_cmp);
    }
    out.rtt_p50_ms = Some(ms2(median(&srtts)));
    out.rtt_p95_ms = Some(ms2(nearest_rank(&srtts, 0.95)));
    out.floor_p50_ms = Some(ms2(median(&floors)));
    out.queue_p50_ms = Some(ms2(median(&queues)));
    out.queue_p95_ms = Some(ms2(nearest_rank(&queues, 0.95)));
    out
}

// ------------------------------------------------------------ traffic

/// How many programs `top` lists: the reference's eight.
pub const TOP: usize = 8;
/// The history a program keeps: its samples of the last minute, at most
/// the reference's twenty.
pub const HIST_S: f64 = 60.0;
pub const HIST_MAX: usize = 20;
/// How many programs' totals are kept once the rest are idle: a target,
/// not a bound. A program with a connection in the interval is always
/// kept; past this many, the quietest of those with none in the interval
/// are forgotten, toward it. The table's own bound (`MAX_SOCKETS`) bounds
/// how many can be active at once.
pub const MAX_PROGRAMS: usize = 128;
/// A longer interval than this counts nothing: the agent was paused, the
/// computer slept, or the clock stepped. The counters' difference across
/// it is not an interval's traffic.
pub const MAX_INTERVAL_S: f64 = 90.0;

/// `live.modules.apps`, read with every field defaulted as [`Timing`] is.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Apps {
    /// When the table was last read; `null` before the first reading.
    pub t: Option<f64>,
    /// The interval the rates are over; `null` while there is none yet
    /// (the first reading is the baseline).
    pub interval_s: Option<f64>,
    /// When the totals began: the module turned on.
    pub since: Option<f64>,
    /// The busiest programs first, then quiet ones with totals.
    pub top: Vec<App>,
    /// What the interface carried that no row accounts for: UDP (QUIC
    /// among it), connections whose program was not found, and the
    /// protocols' own overhead. Never negative; `null` without an
    /// interval or the interface's counters.
    pub other: Option<Rates>,
    /// The table had more connections than were read.
    pub truncated: bool,
}

/// One program's row.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct App {
    /// The program's name; `null` for another user's programs, all of
    /// them one row.
    pub name: Option<String>,
    pub other_user: bool,
    /// Over the interval; `null` without one.
    pub down_bytes_per_s: Option<f64>,
    pub up_bytes_per_s: Option<f64>,
    /// Connections open now.
    pub conns: u32,
    /// Since `since`.
    pub down_total_bytes: u64,
    pub up_total_bytes: u64,
    /// Medians over its qualifying connections now (the `sockets` guard);
    /// `null` when none qualifies, so a program talking only QUIC shows no
    /// figure rather than zero.
    pub rtt_ms: Option<f64>,
    pub queue_ms: Option<f64>,
    /// The last minute, oldest first: `[t, down_bytes_per_s,
    /// up_bytes_per_s]`, a quiet interval as zeros.
    pub hist: Vec<[f64; 3]>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Rates {
    pub down_bytes_per_s: f64,
    pub up_bytes_per_s: f64,
}

/// Whose row a connection counts in.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum Key {
    Program(String),
    OtherUser,
}

impl Key {
    fn of(o: &Owner) -> Option<Key> {
        match o {
            Owner::Program(n) => Some(Key::Program(n.clone())),
            Owner::OtherUser => Some(Key::OtherUser),
            Owner::Unnamed => None,
        }
    }
}

#[derive(Default)]
struct Slot {
    down: u64,
    up: u64,
    conns: u32,
    rtts: Vec<f64>,
    queues: Vec<f64>,
}

fn rate(bytes: u64, dt: f64) -> f64 {
    round_half_even(bytes as f64 / dt, 0)
}

/// The reference's `AppTraffic`: samples folded into rates over each
/// interval and totals since the module turned on.
#[derive(Default)]
pub struct Traffic {
    /// Each connection's counters at the last reading, by cookie.
    prev: HashMap<u64, (u64, u64)>,
    prev_t: Option<f64>,
    prev_counters: Option<(u64, u64)>,
    since: Option<f64>,
    totals: HashMap<Key, (u64, u64)>,
    hist: HashMap<Key, VecDeque<[f64; 3]>>,
    /// The newest reading, as published.
    pub reading: Apps,
}

impl Traffic {
    /// The next reading is a baseline: what the counters moved across a
    /// pause, a sleep, a step of the clock or a reading not whole is not
    /// counted.
    pub fn forget_interval(&mut self) {
        self.prev_t = None;
    }

    /// Fold one sample in. A reading that is not whole
    /// ([`Sample::whole`]) counts nothing and says no rate: the evidence of
    /// which connections continued is missing, so the next whole reading
    /// is a baseline, never an interval across the gap. Missing evidence
    /// is no traffic, never invented traffic.
    pub fn fold(&mut self, s: &Sample) {
        if !s.whole() {
            self.forget_interval();
            self.reading.interval_s = None;
            self.reading.other = None;
            self.reading.truncated = s.truncated;
            for a in &mut self.reading.top {
                a.down_bytes_per_s = None;
                a.up_bytes_per_s = None;
                a.rtt_ms = None;
                a.queue_ms = None;
            }
            return;
        }
        self.since.get_or_insert(s.t);
        let dt = self
            .prev_t
            .map(|p| s.t - p)
            .filter(|&dt| dt > 0.0 && dt <= MAX_INTERVAL_S);
        let prev = std::mem::take(&mut self.prev);
        let prev_counters = self.prev_counters.take();
        self.prev = s
            .socks
            .iter()
            .map(|k| (k.cookie, (k.acked, k.received)))
            .collect();
        self.prev_t = Some(s.t);
        self.prev_counters = s.counters;
        let Some(dt) = dt.map(|d| d.max(0.5)) else {
            // A baseline: each connection's counters hold its whole life,
            // which is not this interval's traffic.
            self.publish(s, None, HashMap::new(), None);
            return;
        };
        let mut interval: HashMap<Key, Slot> = HashMap::new();
        let (mut named_down, mut named_up) = (0u64, 0u64);
        for k in &s.socks {
            let (d_up, d_down) = match prev.get(&k.cookie) {
                Some(&(acked, received)) => (
                    k.acked.saturating_sub(acked),
                    k.received.saturating_sub(received),
                ),
                // Born since the last reading: its whole life is this
                // interval's.
                None => (k.acked, k.received),
            };
            let Some(key) = Key::of(&k.owner) else {
                continue;
            };
            named_down += d_down;
            named_up += d_up;
            let slot = interval.entry(key).or_default();
            slot.down += d_down;
            slot.up += d_up;
            slot.conns += 1;
            if let Some((srtt, _, queue)) = socket_timing(k) {
                slot.rtts.push(srtt);
                slot.queues.push(queue);
            }
        }
        // A connection that closed between readings takes its last
        // difference with it: the one thing this method cannot count.
        for (key, slot) in &interval {
            let t = self.totals.entry(key.clone()).or_default();
            t.0 += slot.down;
            t.1 += slot.up;
        }
        let other = match (prev_counters, s.counters) {
            (Some((rx0, tx0)), Some((rx1, tx1))) if rx1 >= rx0 && tx1 >= tx0 => Some(Rates {
                down_bytes_per_s: rate((rx1 - rx0).saturating_sub(named_down), dt),
                up_bytes_per_s: rate((tx1 - tx0).saturating_sub(named_up), dt),
            }),
            _ => None,
        };
        self.publish(s, Some(dt), interval, other);
    }

    fn publish(
        &mut self,
        s: &Sample,
        dt: Option<f64>,
        mut interval: HashMap<Key, Slot>,
        other: Option<Rates>,
    ) {
        // Past the target, forget the quietest programs with no connection
        // in this interval; the active ones stay.
        if self.totals.len() > MAX_PROGRAMS {
            let mut idle: Vec<(Key, u64)> = self
                .totals
                .iter()
                .filter(|(k, _)| !interval.contains_key(*k))
                .map(|(k, t)| (k.clone(), t.0 + t.1))
                .collect();
            idle.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
            let over = self.totals.len() - MAX_PROGRAMS;
            for (k, _) in idle.into_iter().take(over) {
                self.totals.remove(&k);
                self.hist.remove(&k);
            }
        }
        // Every program known gets a point each interval, a quiet one
        // zeros, so its strip shows the quiet.
        if let Some(dt) = dt {
            let t = s.t.round();
            for key in self.totals.keys() {
                let h = self.hist.entry(key.clone()).or_default();
                let (down, up) = interval
                    .get(key)
                    .map_or((0.0, 0.0), |v| (rate(v.down, dt), rate(v.up, dt)));
                h.push_back([t, down, up]);
            }
            for h in self.hist.values_mut() {
                while h.len() > HIST_MAX || h.front().is_some_and(|p| p[0] <= t - HIST_S) {
                    h.pop_front();
                }
            }
        }
        let mut conns: HashMap<Key, u32> = HashMap::new();
        if dt.is_none() {
            // A baseline still says which programs hold connections now.
            for k in &s.socks {
                if let Some(key) = Key::of(&k.owner) {
                    *conns.entry(key).or_default() += 1;
                }
            }
        }
        let row = |key: &Key, slot: Option<&mut Slot>, conns: u32| -> App {
            let total = self.totals.get(key).copied().unwrap_or_default();
            let (name, other_user) = match key {
                Key::Program(n) => (Some(n.clone()), false),
                Key::OtherUser => (None, true),
            };
            let mut app = App {
                name,
                other_user,
                down_bytes_per_s: dt.map(|_| 0.0),
                up_bytes_per_s: dt.map(|_| 0.0),
                conns,
                down_total_bytes: total.0,
                up_total_bytes: total.1,
                rtt_ms: None,
                queue_ms: None,
                hist: self
                    .hist
                    .get(key)
                    .map(|h| h.iter().copied().collect())
                    .unwrap_or_default(),
            };
            if let (Some(slot), Some(dt)) = (slot, dt) {
                app.down_bytes_per_s = Some(rate(slot.down, dt));
                app.up_bytes_per_s = Some(rate(slot.up, dt));
                app.conns = slot.conns;
                for v in [&mut slot.rtts, &mut slot.queues] {
                    v.sort_by(f64::total_cmp);
                }
                app.rtt_ms = (!slot.rtts.is_empty()).then(|| ms2(median(&slot.rtts)));
                app.queue_ms = (!slot.queues.is_empty()).then(|| ms2(median(&slot.queues)));
            }
            app
        };
        let mut busy: Vec<App> = Vec::new();
        let mut idle: Vec<App> = Vec::new();
        let mut keys: Vec<&Key> = self.totals.keys().chain(conns.keys()).collect();
        keys.sort();
        keys.dedup();
        for key in keys {
            let n = conns.get(key).copied().unwrap_or(0);
            match interval.get_mut(key) {
                Some(slot) => busy.push(row(key, Some(slot), n)),
                None => idle.push(row(key, None, n)),
            }
        }
        let sum = |a: &App| a.down_bytes_per_s.unwrap_or(0.0) + a.up_bytes_per_s.unwrap_or(0.0);
        let total = |a: &App| a.down_total_bytes + a.up_total_bytes;
        busy.sort_by(|a, b| {
            sum(b)
                .total_cmp(&sum(a))
                .then_with(|| total(b).cmp(&total(a)))
                .then_with(|| a.name.cmp(&b.name))
        });
        idle.sort_by(|a, b| {
            total(b)
                .cmp(&total(a))
                .then_with(|| b.conns.cmp(&a.conns))
                .then_with(|| a.name.cmp(&b.name))
        });
        busy.extend(idle);
        busy.truncate(TOP);
        self.reading = Apps {
            t: Some(s.t),
            interval_s: dt.map(|d| round_half_even(d, 1)),
            since: self.since,
            top: busy,
            other,
            truncated: s.truncated,
        };
    }
}

#[cfg(test)]
mod tests;
