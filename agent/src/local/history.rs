//! `hopsense-agent query`, `events` and `tests`: one document of the
//! history each (spec/local-v1.md), read from `history.db` opened
//! read-only beside the running agent, which it never blocks or writes
//! (`mcp::tools::open_history`, `Store::open_read_only`). The folds are
//! the assistant tools' own (`bucket_figures`, `event_network`), so the
//! two front ends cannot give different figures for the same minutes.
//!
//! Every document is bounded: a window of at most the seven days the agent
//! keeps (a day at minute resolution), at most [`MAX_EVENTS`] events and
//! [`MAX_TESTS`] checks, and every string copied out of the history cut to
//! one line of 300 characters.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use hopsense_core::minute::MinuteRow;
use hopsense_core::reportfile::LegLatency;
use hopsense_core::store::{self, Store};
use serde::Serialize;

use super::V;
use crate::mcp::clock;
use crate::mcp::tools::{
    EVENT_NETWORK_NEAR_S, EVENTS_READ, KEPT_S, bucket_figures, clip, current_network,
    event_network, open_history, read_error,
};

/// The longest window: what the agent keeps (`history_days`).
pub const MAX_WINDOW_S: i64 = KEPT_S;
/// The longest window at minute resolution: 1,440 rows.
pub const MAX_MINUTE_WINDOW_S: i64 = 86_400;
/// The most events one document lists: the newest, when there are more.
pub const MAX_EVENTS: usize = 1_000;
/// The most checks `tests` lists, and how many when not told.
pub const MAX_TESTS: usize = 200;
pub const DEFAULT_TESTS: usize = 24;

/// Why a command printed nothing: its exit code, `2` for arguments it
/// cannot take and `1` for a history it cannot read, and the sentence.
pub type Fail = (i32, String);

fn bad(why: String) -> Fail {
    (2, why)
}

fn unread(why: String) -> Fail {
    (1, why)
}

/// Where and when a command reads.
pub struct Ctx<'a> {
    pub state_dir: &'a Path,
    /// Unix seconds.
    pub now: i64,
    /// This computer's offset from UTC, seconds east: hours are on its
    /// clock.
    pub tz_offset_s: i32,
}

/// A window as `--window` writes it (`90m`, `24h`, `7d`), within `max`.
pub fn parse_window(text: &str, max: i64) -> Result<i64, String> {
    let span = clock::parse_span(text)?;
    if span > max {
        return Err(format!(
            "{text:?} is longer than {}, the most this reads.",
            span_words(max)
        ));
    }
    Ok(span)
}

fn span_words(s: i64) -> String {
    match s {
        s if s % 86_400 == 0 => format!("{}d", s / 86_400),
        s if s % 3600 == 0 => format!("{}h", s / 3600),
        s => format!("{}m", s / 60),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum Resolution {
    Minute,
    Hour,
}

impl Resolution {
    fn bucket_s(self) -> i64 {
        match self {
            Resolution::Minute => 60,
            Resolution::Hour => 3600,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Resolution::Minute => "minute",
            Resolution::Hour => "hour",
        }
    }
}

/// A network a document names, by the number the history gave it, the
/// same in every document and in the assistant's answers (`n3` there).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Network {
    pub n: u32,
    /// As `live`'s `route.fingerprint`, so a reader can tell which one this
    /// computer is on.
    pub fingerprint: String,
    /// The first and last minute (or check) the history holds on it.
    pub first_ts: i64,
    pub last_ts: i64,
    /// The network of the newest minute: the one this computer is on, or
    /// was on when the agent stopped.
    pub current: bool,
}

/// Every network the history keeps, by fingerprint.
fn directory(store: Option<&Store>) -> Result<BTreeMap<String, Network>, String> {
    let kept = match store {
        Some(s) => s.kept_networks().map_err(read_error)?,
        None => Vec::new(),
    };
    let current = current_network(store);
    Ok(kept
        .into_iter()
        .map(|k| {
            let current = current.as_deref() == Some(k.fingerprint.as_str());
            (
                k.fingerprint.clone(),
                Network {
                    n: k.number,
                    fingerprint: k.fingerprint,
                    first_ts: k.first,
                    last_ts: k.last,
                    current,
                },
            )
        })
        .collect())
}

/// The networks of `used`, by number.
fn listed(dir: &BTreeMap<String, Network>, used: &BTreeSet<u32>) -> Vec<Network> {
    let mut out: Vec<Network> = dir
        .values()
        .filter(|n| used.contains(&n.n))
        .cloned()
        .collect();
    out.sort_by_key(|n| n.n);
    out
}

// ------------------------------------------------------------ query

/// A leg over a row: the median of the minutes' p50s, the mean of their
/// p95s, loss in percent, jitter the median of theirs; null when nothing
/// was measured.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct RowLeg {
    pub p50_ms: Option<f64>,
    pub p95_ms: Option<f64>,
    pub loss_pct: Option<f64>,
    pub jitter_ms: Option<f64>,
}

fn row_leg(l: Option<LegLatency>, loss: Option<f64>, jitter: Option<f64>) -> RowLeg {
    use super::r2;
    RowLeg {
        p50_ms: r2(l.and_then(|l| l.p50)),
        p95_ms: r2(l.and_then(|l| l.p95)),
        loss_pct: r2(loss),
        jitter_ms: r2(jitter),
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Row {
    /// The row's start, unix seconds: a minute's own, or an hour's on this
    /// computer's clock.
    pub t: i64,
    /// Minutes measured in it; a minute with no row was not measured.
    pub minutes: usize,
    pub local: RowLeg,
    pub wan: RowLeg,
    pub internet: RowLeg,
    /// With an edge instrument in the row: router to edge, edge on.
    pub isp: Option<RowLeg>,
    pub beyond: Option<RowLeg>,
    /// This computer's own traffic, Mbit/s over the seconds observed.
    pub own_down_mbps: Option<f64>,
    pub own_up_mbps: Option<f64>,
    /// Most of its minutes went through a tunnel, and how many did.
    pub vpn: bool,
    pub vpn_minutes: usize,
    /// Minutes under a sign-in page, and with an outage open at their end.
    pub captive_minutes: usize,
    pub outage_minutes: usize,
    /// The network most of its minutes were on (`networks`).
    pub network: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Query {
    pub v: u32,
    /// The window, `[from, to)`, unix seconds.
    pub from: i64,
    pub to: i64,
    pub tz_offset_s: i32,
    pub resolution: &'static str,
    pub bucket_s: i64,
    pub networks: Vec<Network>,
    pub rows: Vec<Row>,
}

fn row(t: i64, ms: &[&MinuteRow], ids: &BTreeMap<&str, u32>) -> Row {
    let has_edge = ms.iter().any(|m| m.edge.is_some());
    let f = bucket_figures(ms, has_edge, ids);
    let count = |pick: &dyn Fn(&MinuteRow) -> bool| ms.iter().filter(|m| pick(m)).count();
    let vpn_minutes = count(&|m| m.vpn.is_some());
    Row {
        t,
        minutes: f.minutes,
        local: row_leg(f.local, f.local_loss_pct, f.local_jitter_ms),
        wan: row_leg(f.wan, f.wan_loss_pct, None),
        internet: row_leg(f.internet, f.internet_loss_pct, f.internet_jitter_ms),
        isp: has_edge.then(|| row_leg(f.isp, None, None)),
        beyond: has_edge.then(|| row_leg(f.beyond, None, None)),
        own_down_mbps: f.own_down_mbps,
        own_up_mbps: f.own_up_mbps,
        vpn: vpn_minutes * 2 > ms.len(),
        vpn_minutes,
        captive_minutes: count(&|m| m.captive),
        outage_minutes: count(&|m| m.outage.is_some()),
        network: f.network,
    }
}

/// The minute rows of the last `window_s` seconds, one row a minute or an
/// hour.
pub fn query(ctx: &Ctx<'_>, window_s: i64, resolution: Resolution) -> Result<Query, Fail> {
    let max = match resolution {
        Resolution::Minute => MAX_MINUTE_WINDOW_S,
        Resolution::Hour => MAX_WINDOW_S,
    };
    if !(60..=max).contains(&window_s) {
        return Err(bad(match resolution {
            Resolution::Minute => format!(
                "By the minute the window is at most {}; ask with --resolution hour for longer.",
                span_words(max)
            ),
            Resolution::Hour => format!("The window is at most {}.", span_words(max)),
        }));
    }
    let (from, to) = (ctx.now - window_s, ctx.now);
    let store = open_history(ctx.state_dir).map_err(unread)?;
    let minutes = match &store {
        Some(s) => s
            .minutes_between(from, to)
            .map_err(|e| unread(read_error(e)))?,
        None => Vec::new(),
    };
    let dir = directory(store.as_ref()).map_err(unread)?;
    let ids: BTreeMap<&str, u32> = dir.iter().map(|(fp, n)| (fp.as_str(), n.n)).collect();
    let len = resolution.bucket_s();
    let tz = i64::from(ctx.tz_offset_s);
    let mut buckets: BTreeMap<i64, Vec<&MinuteRow>> = BTreeMap::new();
    for m in &minutes {
        let start = m.ts - (m.ts + tz).rem_euclid(len);
        buckets.entry(start).or_default().push(m);
    }
    let rows: Vec<Row> = buckets
        .iter()
        .map(|(start, ms)| row(*start, ms, &ids))
        .collect();
    let used: BTreeSet<u32> = rows.iter().filter_map(|r| r.network).collect();
    Ok(Query {
        v: V,
        from,
        to,
        tz_offset_s: ctx.tz_offset_s,
        resolution: resolution.name(),
        bucket_s: len,
        networks: listed(&dir, &used),
        rows,
    })
}

// ------------------------------------------------------------ events

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Event {
    /// The history's own id: an event is the same event in every document.
    pub id: i64,
    pub ts: i64,
    /// When it ended, as the agent saw it; null while it is open, and when
    /// its end was not seen.
    pub ended_ts: Option<i64>,
    /// Open in the history: still going, or the agent stopped before it
    /// ended.
    pub open: bool,
    /// Closed without its end being seen (the machine slept, the agent
    /// stopped): `detail` says why, and its stored end is not a
    /// measurement.
    pub end_unseen: bool,
    pub kind: String,
    pub severity: String,
    /// `local`, `wan`, `edge`, `isp`, `beyond`, `tunnel`, or empty.
    pub leg: String,
    pub detail: String,
    /// Who ended the Wi-Fi association and the 802.11 reason code, on a
    /// `roam` or `disassociate` the `kicks` module explained; null
    /// otherwise (2026-12-25).
    pub cause: Option<hopsense_core::kicks::Cause>,
    /// The network it happened on (`networks`), when a minute says.
    pub network: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Events {
    pub v: u32,
    pub from: i64,
    pub to: i64,
    pub networks: Vec<Network>,
    /// Oldest first.
    pub events: Vec<Event>,
    /// Older events of the window not listed, past [`MAX_EVENTS`].
    pub left_out: usize,
}

/// The events that overlap the last `window_s` seconds.
pub fn events(ctx: &Ctx<'_>, window_s: i64) -> Result<Events, Fail> {
    if !(60..=MAX_WINDOW_S).contains(&window_s) {
        return Err(bad(format!(
            "The window is at most {}.",
            span_words(MAX_WINDOW_S)
        )));
    }
    let (from, to) = (ctx.now - window_s, ctx.now + 1);
    let store = open_history(ctx.state_dir).map_err(unread)?;
    let read = match &store {
        Some(s) => s
            .events_between(from, to, EVENTS_READ)
            .map_err(|e| unread(read_error(e)))?,
        None => Vec::new(),
    };
    let left_out = read.len().saturating_sub(MAX_EVENTS);
    let kept = &read[left_out..];
    let minutes = match (&store, kept.first(), kept.last()) {
        (Some(s), Some(first), Some(last)) => s
            .minute_networks_between(
                first.ts - 60 - EVENT_NETWORK_NEAR_S,
                last.ts + 60 + EVENT_NETWORK_NEAR_S,
            )
            .map_err(|e| unread(read_error(e)))?,
        _ => Vec::new(),
    };
    let dir = directory(store.as_ref()).map_err(unread)?;
    let events: Vec<Event> = kept
        .iter()
        .map(|e: &store::Event| {
            let unseen = hopsense_core::leg::end_unseen(&e.detail);
            Event {
                id: e.id,
                ts: e.ts,
                ended_ts: e.ended_ts.filter(|_| !unseen),
                open: e.ended_ts.is_none(),
                end_unseen: unseen && e.ended_ts.is_some(),
                kind: clip(&e.kind),
                severity: clip(&e.severity),
                leg: clip(&e.leg),
                detail: clip(&e.detail),
                cause: e.cause.clone(),
                network: event_network(e, &minutes)
                    .and_then(|m| dir.get(&m.fingerprint))
                    .map(|n| n.n),
            }
        })
        .collect();
    let used: BTreeSet<u32> = events.iter().filter_map(|e| e.network).collect();
    Ok(Events {
        v: V,
        from,
        to: ctx.now,
        networks: listed(&dir, &used),
        events,
        left_out,
    })
}

// ------------------------------------------------------------ tests

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Test {
    pub ts: i64,
    /// `content`: the speed check.
    pub kind: String,
    pub engine: String,
    pub ok: bool,
    pub down_mbps: Option<f64>,
    pub up_mbps: Option<f64>,
    /// The round trip before the check and while it ran, ms.
    pub ping_idle_ms: Option<f64>,
    pub ping_loaded_ms: Option<f64>,
    pub jitter_ms: Option<f64>,
    pub bytes: Option<u64>,
    /// Why it has no figure: `down:http-429`, `up:timeout`, …
    pub failure: Option<String>,
    /// A person asked for it.
    pub asked: bool,
    /// The tunnel it ran through (`wg0`, `wg0@AMS`); null when none.
    pub vpn: Option<String>,
    /// The Wi-Fi centre frequency it ran on, MHz.
    pub band_mhz: Option<u32>,
    pub network: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Tests {
    pub v: u32,
    pub networks: Vec<Network>,
    /// Newest first.
    pub tests: Vec<Test>,
}

fn figure(v: Option<f64>) -> Option<f64> {
    super::r2(v)
}

/// The newest `limit` checks the history keeps.
pub fn tests(ctx: &Ctx<'_>, limit: usize) -> Result<Tests, Fail> {
    if !(1..=MAX_TESTS).contains(&limit) {
        return Err(bad(format!("--limit must be between 1 and {MAX_TESTS}.")));
    }
    let store = open_history(ctx.state_dir).map_err(unread)?;
    let read = match &store {
        Some(s) => s
            .tests_between(ctx.now - MAX_WINDOW_S, ctx.now + 1)
            .map_err(|e| unread(read_error(e)))?,
        None => Vec::new(),
    };
    let dir = directory(store.as_ref()).map_err(unread)?;
    let tests: Vec<Test> = read
        .iter()
        .rev()
        .take(limit)
        .map(|t| Test {
            ts: t.ts,
            kind: clip(&t.kind),
            engine: clip(&t.engine),
            ok: t.ok,
            down_mbps: figure(t.down_mbps),
            up_mbps: figure(t.up_mbps),
            ping_idle_ms: figure(t.ping_idle),
            ping_loaded_ms: figure(t.ping_loaded),
            jitter_ms: figure(t.jitter),
            bytes: t.bytes,
            failure: t.failure.as_deref().map(clip),
            asked: t.asked,
            vpn: t.vpn.as_deref().map(clip),
            band_mhz: t.band_mhz,
            network: dir.get(&t.network.fingerprint).map(|n| n.n),
        })
        .collect();
    let used: BTreeSet<u32> = tests.iter().filter_map(|t| t.network).collect();
    Ok(Tests {
        v: V,
        networks: listed(&dir, &used),
        tests,
    })
}

/// Print a document, or the reason there is none: `0`, `1` when the
/// history could not be read, `2` when the arguments were wrong.
pub fn print<T: Serialize>(doc: Result<T, Fail>) -> i32 {
    match doc {
        Ok(d) => match serde_json::to_string(&d) {
            Ok(text) => {
                use std::io::Write;
                let mut out = std::io::stdout().lock();
                match writeln!(out, "{text}").and_then(|()| out.flush()) {
                    Ok(()) => 0,
                    // Its reader went away: nobody to tell.
                    Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => 0,
                    Err(_) => 1,
                }
            }
            Err(_) => 1,
        },
        Err((code, why)) => {
            eprintln!("{why}");
            code
        }
    }
}
