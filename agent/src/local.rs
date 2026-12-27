//! The local read interface, version 1 (`spec/local-v1.md`, 2026-12-25):
//! what a program on this computer reads to show the agent's measurements
//! without reading the agent's own files. `hopsense-agent stream` prints
//! the reading now and the last half hour as they change, one line each;
//! `query`, `events` and `tests` print one document of the history each.
//!
//! The agent's files (`live.json`, `recent.json`, `history.db`) are its
//! own and change shape between releases; these documents do not. Each is
//! built here, field by field, from those files, and carries `"v": 1`.
//! Within version 1 a document only gains keys; a key removed or renamed,
//! or a meaning changed, is version 2 (the contract's *Versions*).
//! `spec/conformance/local-v1/` holds a document of each kind and the list
//! of every key path, which a test holds this code to.
//!
//! Every command here only reads: the history is opened read-only beside a
//! running agent (`Store::open_read_only`), and the files are read through
//! a bounded door that refuses a link (`support::read_state_file`). The
//! one thing written is the stream's mark that someone is reading
//! (`stream.rs`), which the agent honours by writing more often. Nothing
//! here sends anything anywhere.

pub mod history;
pub mod stream;

#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::path::Path;

use hopsense_core::reportfile::STALE_AFTER_S;
use hopsense_core::round::round_half_even;
use hopsense_core::series::Stats;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::mcp::tools::clip;

/// The contract's version, in every document.
pub const V: u32 = 1;
/// The longest `live.json` read: the support collector's cap for it.
pub const LIVE_MAX_BYTES: usize = 256 * 1024;
/// The longest `recent.json` read: 360 points are about 45 KB.
pub const RECENT_MAX_BYTES: usize = 2 * 1024 * 1024;

/// One of the agent's files as a reader found it.
#[derive(Clone, Debug, PartialEq)]
pub enum Found {
    /// Not there: no agent, or one that stopped and took its file away.
    Missing,
    /// There, and refused: a link, a FIFO, a folder, too long, or not JSON.
    Refused,
    Read(Value),
}

impl Found {
    /// Read `name` in `state_dir` through the bounded door.
    pub fn read(state_dir: &Path, name: &str, max: usize) -> Found {
        match hopsense_core::support::read_state_file(&state_dir.join(name), max) {
            Ok(None) => Found::Missing,
            Ok(Some(raw)) => match serde_json::from_slice::<Value>(&raw) {
                Ok(v) if v.is_object() => Found::Read(v),
                _ => Found::Refused,
            },
            Err(_) => Found::Refused,
        }
    }

    fn absent(&self) -> Option<&'static str> {
        match self {
            Found::Missing => Some("missing"),
            Found::Refused => Some("refused"),
            Found::Read(_) => None,
        }
    }
}

// ------------------------------------------------------------ reading JSON

fn at<'a>(v: &'a Value, path: &[&str]) -> Option<&'a Value> {
    path.iter().try_fold(v, |cur, key| cur.get(key))
}

fn num(v: &Value, path: &[&str]) -> Option<f64> {
    at(v, path)
        .and_then(Value::as_f64)
        .filter(|x| x.is_finite())
}

fn int(v: &Value, path: &[&str]) -> Option<i64> {
    at(v, path).and_then(|x| {
        x.as_i64()
            .or_else(|| x.as_f64().filter(|f| f.is_finite()).map(|f| f as i64))
    })
}

fn flag(v: &Value, path: &[&str]) -> bool {
    at(v, path).and_then(Value::as_bool).unwrap_or(false)
}

/// A string out of the agent's file, one line and at most 300 characters.
fn text(v: &Value, path: &[&str]) -> Option<String> {
    at(v, path)
        .and_then(Value::as_str)
        .map(clip)
        .filter(|s| !s.is_empty())
}

fn typed<T: DeserializeOwned>(v: &Value, path: &[&str]) -> Option<T> {
    at(v, path)
        .filter(|x| !x.is_null())
        .and_then(|x| serde_json::from_value(x.clone()).ok())
}

fn finite(v: Option<f64>) -> Option<f64> {
    v.filter(|x| x.is_finite())
}

/// A share (0 to 1) as a percentage, to a hundredth.
fn pct(share: Option<f64>) -> Option<f64> {
    finite(share).map(|s| round_half_even(s * 100.0, 2))
}

fn r2(v: Option<f64>) -> Option<f64> {
    finite(v).map(|x| round_half_even(x, 2))
}

// ------------------------------------------------------------ live

/// A leg, or an instrument, over the agent's live window: round trips in
/// milliseconds to a hundredth, loss in percent of the probes sent. With no probe
/// answered or lost (`count` 0) every figure is null.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Leg {
    pub count: usize,
    pub p50_ms: Option<f64>,
    pub p75_ms: Option<f64>,
    pub p95_ms: Option<f64>,
    pub max_ms: Option<f64>,
    pub jitter_ms: Option<f64>,
    pub last_ms: Option<f64>,
    pub loss_pct: Option<f64>,
}

impl Leg {
    pub fn of(s: &Stats) -> Leg {
        if s.count == 0 {
            return Leg::default();
        }
        Leg {
            count: s.count,
            p50_ms: r2(s.p50),
            p75_ms: r2(s.p75),
            p95_ms: r2(s.p95),
            max_ms: r2(s.max),
            jitter_ms: r2(s.jitter),
            last_ms: r2(s.last),
            loss_pct: pct(s.loss),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Legs {
    /// This computer to its router: the Wi-Fi or the cable.
    pub local: Leg,
    /// The router to the internet: the provider and beyond.
    pub wan: Leg,
    /// This computer to the internet, the whole trip.
    pub internet: Leg,
    /// This computer to the provider's edge, where the provider measures
    /// one; null otherwise.
    pub edge: Option<Leg>,
    /// The router to the provider's edge, and the edge to the internet:
    /// null without an edge, through a VPN or on a phone's hotspot, where
    /// the split says nothing about the provider.
    pub isp: Option<Leg>,
    pub beyond: Option<Leg>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Pillars {
    /// 0 to 100, each as the index was scored from it; null when it could
    /// not be.
    pub responsiveness: Option<f64>,
    pub reliability: Option<f64>,
    pub speed: Option<f64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Pressure {
    /// `clear`, `busy` or `congested`; null with no reading.
    pub state: Option<String>,
    pub queue_ms: Option<f64>,
    /// `probes`: loaded minus idle round trips.
    pub source: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Lag {
    /// Lag over the live window, ms: what a person reads.
    pub now_ms: Option<f64>,
    /// The Lag Responsiveness and the index were scored from, ms.
    pub scored_ms: Option<f64>,
    /// Lag over the ICMP instruments alone, ms.
    pub icmp_ms: Option<f64>,
    /// This network's own range of Lag, ms.
    pub best_ms: Option<f64>,
    pub typical_ms: Option<f64>,
    pub worst_ms: Option<f64>,
    /// Loaded over idle round trip, a ratio.
    pub inflation: Option<f64>,
    pub pressure: Pressure,
    /// Latency while idle and while this computer carried traffic, over
    /// the load window (2026-12-25).
    pub load: Load,
}

/// Latency under load: the seated instruments' probes over the load
/// window, split by whether this computer carried traffic as each landed.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Load {
    /// The window, seconds (300); null from an agent before 2026-12-25.
    pub window_s: Option<f64>,
    pub idle_samples: i64,
    pub loaded_samples: i64,
    /// The median round trip of each half, ms, and the loaded half's p95;
    /// null below ten samples in that half.
    pub idle_p50_ms: Option<f64>,
    pub loaded_p50_ms: Option<f64>,
    pub loaded_p95_ms: Option<f64>,
    /// What load added to the median, ms: `loaded_p50_ms - idle_p50_ms`,
    /// none below zero; null without both, or when the loaded median is
    /// under 95 % of the idle one (a result wrong in direction).
    pub added_ms: Option<f64>,
    /// How long the round trip took to come back after the load stopped,
    /// ms: an upper bound when `drain_settled`, else the lower bound of a
    /// recovery still under way.
    pub drain_ms: Option<f64>,
    pub drain_settled: Option<bool>,
}

/// What load added to the median, by the rule [`Load::added_ms`] says.
fn added_ms(idle: Option<f64>, loaded: Option<f64>) -> Option<f64> {
    let (i, l) = (finite(idle)?, finite(loaded)?);
    (i > 0.0 && l >= i * 0.95).then(|| round_half_even((l - i).max(0.0), 2))
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct LocalLoss {
    /// Loss on the near leg over the last ten minutes on this network.
    pub loss_pct: Option<f64>,
    /// `ok`, `warn` or `bad`.
    pub band: Option<String>,
    pub minutes: Option<i64>,
    pub router_pct: Option<f64>,
    pub anchor_pct: Option<f64>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Instrument {
    pub key: Option<String>,
    /// `icmp`, `tcp`, `quic`, `dns`, `http`.
    pub kind: Option<String>,
    pub target: Option<String>,
    /// Seated: its samples are the internet leg.
    pub active: bool,
    pub quarantined: bool,
    pub count: Option<i64>,
    pub p50_ms: Option<f64>,
    pub p95_ms: Option<f64>,
    pub jitter_ms: Option<f64>,
    pub loss_pct: Option<f64>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Blocked {
    pub key: Option<String>,
    pub target: Option<String>,
    /// The operating system's words for the refused send.
    pub reason: Option<String>,
    pub since: Option<f64>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Reach {
    /// The last reachability check's verdict.
    pub verdict: Option<String>,
    /// This network is confirmed to be a sign-in page.
    pub captive: bool,
    pub checked_ts: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Vpn {
    pub iface: Option<String>,
    /// `wireguard`, `tailscale`, `tun`, `ppp` or `tunnel`.
    #[serde(rename = "type")]
    pub kind: Option<String>,
    /// `full` or `partial`.
    pub scope: Option<String>,
    /// Instrument keys whose route goes through the tunnel, of `probed`.
    pub via: Vec<String>,
    pub probed: Option<i64>,
    pub since: Option<i64>,
    pub country: Option<String>,
    pub exit: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Route {
    pub iface: Option<String>,
    /// `wifi`, `ethernet` or another link kind.
    pub kind: Option<String>,
    pub gateway: Option<String>,
    /// `private`, `tether` or `public`.
    pub network_kind: Option<String>,
    /// The network's fingerprint, as `query` lists it.
    pub fingerprint: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Link {
    pub kind: Option<String>,
    pub signal_dbm: Option<i64>,
    pub noise_dbm: Option<i64>,
    /// The centre frequency, MHz.
    pub band_mhz: Option<i64>,
    pub width_mhz: Option<i64>,
    pub tx_rate_mbps: Option<i64>,
    pub rx_rate_mbps: Option<i64>,
    pub standard: Option<String>,
    pub retry_pct: Option<f64>,
    /// The Wi-Fi network's name, where the platform gives it without a
    /// permission, and the person's name for the access point
    /// (`access-points.csv`); each cleaned, `null` when not known
    /// (design/wifi-names.md).
    pub ssid: Option<String>,
    pub ap_name: Option<String>,
    /// The Wi-Fi station's counters since association (2026-12-25); null
    /// off Wi-Fi and where the platform gives none (only Linux does).
    pub station: Option<Station>,
}

/// The Wi-Fi station's frame counters, cumulative from the association
/// on, as the kernel keeps them and the agent read them once a minute.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Station {
    /// When they were read.
    pub read_ts: Option<f64>,
    /// Frames sent, sends retried, frames never acknowledged, and beacons
    /// lost.
    pub tx_packets: Option<i64>,
    pub tx_retries: Option<i64>,
    pub tx_failed: Option<i64>,
    pub beacon_loss: Option<i64>,
}

/// The address the internet sees for this computer.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Public {
    pub address: Option<String>,
    /// `ipv4` or `ipv6`.
    pub family: Option<String>,
    /// Two letters, the country the answering service placed it in.
    pub country: Option<String>,
}

/// The person's own settings, and what they make of the schedule.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Settings {
    /// The plan's download and upload as the person typed them, Mbit/s;
    /// shown beside the speed, never scored.
    pub plan_down_mbps: Option<f64>,
    pub plan_up_mbps: Option<f64>,
    /// The person's interval for the speed check, minutes; null keeps the
    /// service's schedule.
    pub check_interval_min: Option<i64>,
    /// The minutes between scheduled checks now: the longer of the
    /// service's and the person's.
    pub check_every_min: Option<i64>,
    /// The check runs on a phone's hotspot and a metered link too.
    pub metered_checks: bool,
    /// The most one check moves on this install, both ways, bytes.
    pub check_max_bytes: Option<i64>,
    /// The Linux tray icon is in the bar unless turned off (2026-12-26):
    /// `false` when turned off, by the person or in Nexthop's name; null
    /// on macOS and Windows, which have no such setting.
    pub tray_icon: Option<bool>,
    /// Who chose `tray_icon`: `you`, `nexthop` (`modules defaults
    /// nexthop`, while its widget reads `live`), or null for no choice.
    pub tray_icon_by: Option<String>,
    /// The desktop notifications' switches (2026-12-26), as the details
    /// window's Settings has them since 2026-10-04: outages, the Wi-Fi
    /// alert, and the internet and websites alerts. Null when the reading
    /// does not say.
    pub notify_outages: Option<bool>,
    pub notify_wifi: Option<bool>,
    pub notify_quality: Option<bool>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Rates {
    /// This computer's traffic on the physical interface, over the agent's
    /// last few seconds.
    pub down_bytes_per_s: Option<f64>,
    pub up_bytes_per_s: Option<f64>,
    pub down_packets_per_s: Option<f64>,
    pub up_packets_per_s: Option<f64>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Outcome {
    pub asked: Option<f64>,
    pub at: Option<f64>,
    /// `ok`, `failed`, `discarded`, `metered`, `disabled` or `paused`.
    pub result: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Speed {
    /// The Speed pillar, 0 to 100, and whether it set the index.
    pub score: Option<f64>,
    pub scored: bool,
    /// How many checks `score` was taken over, and when the newest ran.
    pub samples: i64,
    pub score_at: Option<f64>,
    /// This line's own normal download, Mbit/s.
    pub baseline_down_mbps: Option<f64>,
    /// The last check on any network, failed ones included.
    pub last_ts: Option<i64>,
    pub last_down_mbps: Option<f64>,
    pub last_up_mbps: Option<f64>,
    /// `down:http-429`, `up:timeout`, …; null after a check that measured.
    pub last_failure: Option<String>,
    pub last_ping_idle_ms: Option<f64>,
    pub last_ping_loaded_ms: Option<f64>,
    pub running: bool,
    pub running_since: Option<f64>,
    /// `starting`, `download`, `upload` or `finishing`.
    pub phase: Option<String>,
    /// A check someone asked for that has not finished: when it was asked,
    /// and what it waits for (`starting`, `settling`, `outage`,
    /// `no-network`, `paused`).
    pub asked: Option<f64>,
    pub waiting_for: Option<String>,
    pub outcome: Option<Outcome>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Since {
    /// When the current confirmed outage began.
    pub outage: Option<f64>,
    /// When fresh names stopped resolving while the legs answer.
    pub lookups_failing: Option<f64>,
    /// When part of the internet stopped answering while the rest did.
    pub part_unreachable: Option<f64>,
    /// When this network was confirmed to be a sign-in page.
    pub captive: Option<f64>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct LookupsCause {
    /// `silent`, `refused` or `blocked`.
    pub cause: Option<String>,
    /// `router`, `vpn` or `server`.
    pub whose: Option<String>,
    pub tunnel: Option<String>,
    pub at: Option<f64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Update {
    /// The newest release the service offers, and whether it is newer than
    /// this agent.
    pub latest: Option<String>,
    pub available: bool,
    pub checked_ts: Option<i64>,
    /// "Updated to 0.1.22", for a day after this computer updated itself.
    pub updated: Option<String>,
}

/// What the measurement modules publish, each `null` while it is off.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Modules {
    pub peak: Option<Peak>,
    /// The programs using the network (`design/apps.md`), Linux only.
    pub apps: Option<Apps>,
    /// The round trip this computer's own connections see, Linux only.
    pub sockets: Option<Sockets>,
}

/// `apps`: the busiest programs and the remainder no program accounts for.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Apps {
    /// When the system's table was last read; null before the first.
    pub t: Option<f64>,
    /// The seconds the rates are over; null on a first reading.
    pub interval_s: Option<f64>,
    /// When the totals began.
    pub since: Option<f64>,
    pub top: Vec<AppRow>,
    pub other: Option<AppRates>,
    pub truncated: bool,
}

/// One program, or every other user's program as one row.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct AppRow {
    pub name: Option<String>,
    pub other_user: bool,
    pub down_bytes_per_s: Option<f64>,
    pub up_bytes_per_s: Option<f64>,
    pub conns: Option<i64>,
    pub down_total_bytes: Option<i64>,
    pub up_total_bytes: Option<i64>,
    pub rtt_ms: Option<f64>,
    pub queue_ms: Option<f64>,
    /// `[t, down_bytes_per_s, up_bytes_per_s]`, oldest first.
    pub hist: Vec<[f64; 3]>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct AppRates {
    pub down_bytes_per_s: Option<f64>,
    pub up_bytes_per_s: Option<f64>,
}

/// `sockets`: medians over this computer's qualifying connections.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Sockets {
    pub t: Option<f64>,
    pub sockets: Option<i64>,
    pub rejected: Option<i64>,
    pub rtt_p50_ms: Option<f64>,
    pub rtt_p95_ms: Option<f64>,
    pub floor_p50_ms: Option<f64>,
    pub queue_p50_ms: Option<f64>,
    pub queue_p95_ms: Option<f64>,
    pub resent_sockets: Option<i64>,
}

fn apps_of(l: &Value) -> Option<Apps> {
    let a = at(l, &["modules", "apps"]).filter(|v| v.is_object())?;
    let row = |r: &Value| AppRow {
        name: text(r, &["name"]),
        other_user: flag(r, &["other_user"]),
        down_bytes_per_s: num(r, &["down_bytes_per_s"]),
        up_bytes_per_s: num(r, &["up_bytes_per_s"]),
        conns: int(r, &["conns"]),
        down_total_bytes: int(r, &["down_total_bytes"]),
        up_total_bytes: int(r, &["up_total_bytes"]),
        rtt_ms: num(r, &["rtt_ms"]),
        queue_ms: num(r, &["queue_ms"]),
        hist: r
            .get("hist")
            .and_then(Value::as_array)
            .map(|h| {
                h.iter()
                    .filter_map(|p| {
                        let p = p.as_array()?;
                        let n = |i: usize| p.get(i)?.as_f64().filter(|x| x.is_finite());
                        Some([n(0)?, n(1)?, n(2)?])
                    })
                    .take(hopsense_core::sockets::HIST_MAX)
                    .collect()
            })
            .unwrap_or_default(),
    };
    Some(Apps {
        t: num(a, &["t"]),
        interval_s: num(a, &["interval_s"]),
        since: num(a, &["since"]),
        top: a
            .get("top")
            .and_then(Value::as_array)
            .map(|t| {
                t.iter()
                    .filter(|r| r.is_object())
                    .take(hopsense_core::sockets::TOP)
                    .map(row)
                    .collect()
            })
            .unwrap_or_default(),
        other: at(a, &["other"])
            .filter(|v| v.is_object())
            .map(|o| AppRates {
                down_bytes_per_s: num(o, &["down_bytes_per_s"]),
                up_bytes_per_s: num(o, &["up_bytes_per_s"]),
            }),
        truncated: flag(a, &["truncated"]),
    })
}

fn sockets_of(l: &Value) -> Option<Sockets> {
    let s = at(l, &["modules", "sockets"]).filter(|v| v.is_object())?;
    Some(Sockets {
        t: num(s, &["t"]),
        sockets: int(s, &["sockets"]),
        rejected: int(s, &["rejected"]),
        rtt_p50_ms: num(s, &["rtt_p50_ms"]),
        rtt_p95_ms: num(s, &["rtt_p95_ms"]),
        floor_p50_ms: num(s, &["floor_p50_ms"]),
        queue_p50_ms: num(s, &["queue_p50_ms"]),
        queue_p95_ms: num(s, &["queue_p95_ms"]),
        resent_sockets: int(s, &["resent_sockets"]),
    })
}

/// The peak test (`design/modules.md`), while it is on: available, and
/// what became of the last press.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Peak {
    pub running: bool,
    /// `download` or `upload` while running.
    pub phase: Option<String>,
    /// When the press now waiting or running was made, and what it waits
    /// for (`starting`, `outage`, `sign-in`, `paused`, `check`,
    /// `no-network`).
    pub asked: Option<i64>,
    pub waiting_for: Option<String>,
    /// The newest press kept, on any network.
    pub last_ts: Option<i64>,
    pub last_down_mbps: Option<f64>,
    pub last_up_mbps: Option<f64>,
    pub last_failure: Option<String>,
    /// The newest press's round trips, idle and under load each way
    /// (`hopsense_core::peak::lag`, 2026-12-26); null from an agent before
    /// 0.1.97 or for a press it made.
    pub last_lag: Option<hopsense_core::peak::lag::PressLag>,
    pub outcome: Option<PeakOutcome>,
}

/// What became of the last press, for ten minutes.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct PeakOutcome {
    /// The request's id, which `peak-request.json` carried.
    pub id: Option<String>,
    pub asked: Option<i64>,
    pub at: Option<i64>,
    /// `ok`, `failed`, `stopped`, `metered`, `off`, `cap`, `expired`,
    /// `busy`; open.
    pub result: Option<String>,
    /// `hourly` or `daily` with `cap`, else null.
    pub cap: Option<String>,
    pub message: Option<String>,
}

fn peak_of(l: &Value) -> Option<Peak> {
    let p = at(l, &["modules", "peak"]).filter(|v| v.is_object())?;
    Some(Peak {
        running: flag(p, &["running"]),
        phase: text(p, &["phase"]),
        asked: int(p, &["asked"]),
        waiting_for: text(p, &["waiting_for"]),
        last_ts: int(p, &["last_ts"]),
        last_down_mbps: num(p, &["last_down_mbps"]),
        last_up_mbps: num(p, &["last_up_mbps"]),
        last_failure: text(p, &["last_failure"]),
        last_lag: at(p, &["last_lag"])
            .filter(|v| v.is_object())
            .and_then(|v| serde_json::from_value(v.clone()).ok()),
        outcome: at(p, &["outcome"])
            .filter(|v| v.is_object())
            .map(|o| PeakOutcome {
                id: text(o, &["id"]),
                asked: int(o, &["asked"]),
                at: int(o, &["at"]),
                result: text(o, &["result"]),
                cap: text(o, &["cap"]),
                message: text(o, &["message"]),
            }),
    })
}

/// `stream`'s `live` document: the reading the tray and the details window
/// show now.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Live {
    pub v: u32,
    /// When the agent composed the reading, unix seconds.
    pub t: Option<f64>,
    /// The reading is at most 20 s old: an agent is measuring.
    pub running: bool,
    /// Why there is no reading: `missing` or `refused`; null with one.
    pub absent: Option<&'static str>,
    pub agent_version: Option<String>,
    /// `ok`, `paused`, `no-route`, `captive`, `local-down`, `wan-down` or
    /// `tunnel-down`.
    pub state: Option<String>,
    pub paused: bool,
    pub enrolled: bool,
    /// The index, 0 to 100, and its band.
    pub index: Option<i64>,
    pub band: Option<String>,
    /// The tray's first line, and the same verdict as a sentence.
    pub verdict: Option<String>,
    pub verdict_long: Option<String>,
    pub pillars: Pillars,
    pub legs: Legs,
    pub local_loss: Option<LocalLoss>,
    pub lag: Lag,
    pub instruments: Vec<Instrument>,
    /// Measured beside the legs and never scored, by instrument key.
    pub observed: BTreeMap<String, Leg>,
    pub blocked: Vec<Blocked>,
    /// The words while this computer refuses the probe to its router, or
    /// every probe to the internet; null otherwise.
    pub router_blocked: Option<String>,
    pub internet_blocked: Option<String>,
    /// The router is not asked: its address goes into a tunnel.
    pub router_unprobed: bool,
    pub reach: Option<Reach>,
    pub vpn: Option<Vpn>,
    pub route: Option<Route>,
    pub link: Link,
    pub rates: Rates,
    /// The loop counts this computer as carrying traffic now.
    pub loaded: bool,
    pub speed: Speed,
    pub since: Since,
    pub lookups_cause: Option<LookupsCause>,
    pub update: Update,
    pub modules: Modules,
    /// The address the internet sees for this computer on this network,
    /// once a check has asked (2026-12-25); null before.
    pub public: Option<Public>,
    /// The person's own settings (2026-12-25).
    pub settings: Settings,
}

/// The tray icon's setting as `live.json` says it, where the agent offers
/// one (`settings::Published::tray_icon_offered`): whether it is in the
/// bar by choice, and who chose. A choice this reader does not know is no
/// choice.
fn tray_icon(l: &Value) -> Option<(bool, Option<&'static str>)> {
    use crate::settings::IconChoice;
    if !flag(l, &["settings", "tray_icon_offered"]) {
        return None;
    }
    let choice = match at(l, &["settings", "tray_icon"]).and_then(Value::as_str) {
        Some("on") => Some(IconChoice::On),
        Some("off") => Some(IconChoice::Off),
        Some("nexthop") => Some(IconChoice::Nexthop),
        _ => None,
    };
    Some((
        choice.is_none_or(|c| c == IconChoice::On),
        choice.map(IconChoice::by),
    ))
}

/// The agent's reading is recent enough to be the present.
pub fn running(t: Option<f64>, now: f64) -> bool {
    t.is_some_and(|t| (now - t).max(0.0) <= STALE_AFTER_S)
}

fn leg_at(l: &Value, key: &str) -> Leg {
    Leg::of(&typed::<Stats>(l, &[key]).unwrap_or_default())
}

fn instrument(i: &Value) -> Instrument {
    Instrument {
        key: text(i, &["key"]),
        kind: text(i, &["kind"]),
        target: text(i, &["target"]),
        active: flag(i, &["active"]),
        quarantined: flag(i, &["quarantined"]),
        count: int(i, &["count"]),
        p50_ms: num(i, &["p50"]),
        p95_ms: num(i, &["p95"]),
        jitter_ms: num(i, &["jitter"]),
        loss_pct: pct(num(i, &["loss"])),
    }
}

fn list<T>(l: &Value, key: &str, f: impl Fn(&Value) -> T) -> Vec<T> {
    l.get(key)
        .and_then(Value::as_array)
        .map(|a| a.iter().map(f).collect())
        .unwrap_or_default()
}

fn pair(l: &Value, key: &str, i: usize) -> Option<f64> {
    l.get(key)
        .and_then(Value::as_array)
        .and_then(|a| a.get(i))
        .and_then(Value::as_f64)
        .filter(|x| x.is_finite())
}

fn newer(latest: &str, running: &str) -> bool {
    crate::version::parse_version(latest) > crate::version::parse_version(running)
}

/// The `live` document of what was found, read at `now`.
pub fn live(found: &Found, now: f64) -> Live {
    let Found::Read(l) = found else {
        return Live {
            v: V,
            absent: found.absent(),
            ..Live::default()
        };
    };
    let t = num(l, &["t"]);
    let tether = text(l, &["route", "network_kind"]).as_deref() == Some("tether");
    let vpn = l.get("vpn").is_some_and(|v| !v.is_null());
    let split = (!vpn && !tether)
        .then(|| typed::<hopsense_core::score::EdgeLegs>(l, &["edge_legs"]))
        .flatten();
    let agent_version = text(l, &["agent_version"]);
    let latest = text(l, &["update", "latest"]);
    Live {
        v: V,
        t,
        running: running(t, now),
        absent: None,
        state: text(l, &["state"]),
        paused: flag(l, &["paused"]),
        enrolled: flag(l, &["tray", "enrolled"]) || flag(l, &["upload", "enrolled"]),
        index: int(l, &["tray", "index"]),
        band: text(l, &["tray", "band"]),
        verdict: text(l, &["tray", "verdict"]),
        verdict_long: text(l, &["tray", "verdict_long"]),
        pillars: Pillars {
            responsiveness: num(l, &["responsiveness"]),
            reliability: num(l, &["reliability"]),
            speed: num(l, &["content", "score"]),
        },
        legs: Legs {
            local: leg_at(l, "local"),
            wan: leg_at(l, "wan"),
            internet: leg_at(l, "internet"),
            edge: typed::<Stats>(l, &["edge"]).map(|s| Leg::of(&s)),
            isp: split.as_ref().map(|e| Leg::of(&e.isp)),
            beyond: split.as_ref().map(|e| Leg::of(&e.beyond)),
        },
        local_loss: l
            .get("local_loss")
            .filter(|v| v.is_object())
            .map(|ll| LocalLoss {
                loss_pct: pct(num(ll, &["loss"])),
                band: text(ll, &["band"]),
                minutes: int(ll, &["minutes"]),
                router_pct: pct(num(ll, &["router"])),
                anchor_pct: pct(num(ll, &["anchor"])),
            }),
        lag: Lag {
            now_ms: num(l, &["lag"]),
            scored_ms: num(l, &["scored_lag"]),
            icmp_ms: num(l, &["lag_icmp"]),
            best_ms: num(l, &["lag_band", "best"]),
            typical_ms: num(l, &["lag_band", "typical"]),
            worst_ms: num(l, &["lag_band", "worst"]),
            inflation: num(l, &["inflation"]),
            pressure: Pressure {
                state: text(l, &["pressure", "state"]),
                queue_ms: num(l, &["pressure", "queue_ms"]),
                source: text(l, &["pressure", "source"]),
            },
            load: Load {
                window_s: num(l, &["load", "window_s"]),
                idle_samples: int(l, &["load", "idle_samples"]).unwrap_or(0),
                loaded_samples: int(l, &["load", "loaded_samples"]).unwrap_or(0),
                idle_p50_ms: r2(num(l, &["load", "idle_p50"])),
                loaded_p50_ms: r2(num(l, &["load", "loaded_p50"])),
                loaded_p95_ms: r2(num(l, &["load", "loaded_p95"])),
                added_ms: added_ms(
                    num(l, &["load", "idle_p50"]),
                    num(l, &["load", "loaded_p50"]),
                ),
                drain_ms: r2(num(l, &["load", "drain_ms"])),
                drain_settled: at(l, &["load", "drain_settled"]).and_then(Value::as_bool),
            },
        },
        instruments: list(l, "instruments", instrument),
        observed: l
            .get("observed")
            .and_then(Value::as_object)
            .map(|o| {
                o.iter()
                    .map(|(k, v)| {
                        let s: Stats = serde_json::from_value(v.clone()).unwrap_or_default();
                        (clip(k), Leg::of(&s))
                    })
                    .collect()
            })
            .unwrap_or_default(),
        blocked: list(l, "blocked", |b| Blocked {
            key: text(b, &["key"]),
            target: text(b, &["target"]),
            reason: text(b, &["reason"]),
            since: num(b, &["since"]),
        }),
        router_blocked: text(l, &["tray", "router_blocked"]),
        internet_blocked: text(l, &["tray", "internet_blocked"]),
        router_unprobed: flag(l, &["tray", "router_unprobed"]),
        reach: l.get("reach").filter(|v| v.is_object()).map(|r| Reach {
            verdict: text(r, &["verdict"]),
            captive: flag(r, &["captive"]),
            checked_ts: int(r, &["checked_ts"]),
        }),
        vpn: l.get("vpn").filter(|v| v.is_object()).map(|v| Vpn {
            iface: text(v, &["iface"]),
            kind: text(v, &["type"]),
            scope: text(v, &["scope"]),
            via: list(v, "via", |k| k.as_str().map(clip).unwrap_or_default()),
            probed: int(v, &["probed"]),
            since: int(v, &["since"]),
            country: text(v, &["country"]),
            exit: text(v, &["exit"]),
        }),
        route: l.get("route").filter(|v| v.is_object()).map(|r| Route {
            iface: text(r, &["iface"]),
            kind: text(r, &["kind"]),
            gateway: text(r, &["gateway"]),
            network_kind: text(r, &["network_kind"]),
            fingerprint: text(r, &["fingerprint"]),
        }),
        link: Link {
            kind: text(l, &["link", "kind"]),
            signal_dbm: int(l, &["link", "rssi_dbm"]),
            noise_dbm: int(l, &["link", "noise_dbm"]),
            band_mhz: int(l, &["link", "band_mhz"]),
            width_mhz: int(l, &["link", "width_mhz"]),
            tx_rate_mbps: int(l, &["link", "tx_rate_mbps"]),
            rx_rate_mbps: int(l, &["link", "rx_rate_mbps"]),
            standard: text(l, &["link", "phy"]),
            retry_pct: r2(num(l, &["link", "retry_pct"])),
            ssid: text(l, &["link_names", "ssid"]),
            ap_name: text(l, &["link_names", "ap_name"]),
            station: l
                .get("station")
                .filter(|v| v.is_object())
                .map(|st| Station {
                    read_ts: num(st, &["read_ts"]),
                    tx_packets: int(st, &["tx_packets"]),
                    tx_retries: int(st, &["tx_retries"]),
                    tx_failed: int(st, &["tx_failed"]),
                    beacon_loss: int(st, &["beacon_loss"]),
                }),
        },
        rates: Rates {
            down_bytes_per_s: r2(pair(l, "rates", 0)),
            up_bytes_per_s: r2(pair(l, "rates", 1)),
            down_packets_per_s: r2(pair(l, "packet_rates", 0)),
            up_packets_per_s: r2(pair(l, "packet_rates", 1)),
        },
        loaded: flag(l, &["loaded"]),
        speed: Speed {
            score: num(l, &["content", "score"]),
            scored: flag(l, &["content", "scored"]),
            samples: int(l, &["content", "samples"]).unwrap_or(0),
            score_at: num(l, &["content", "score_at"]),
            baseline_down_mbps: num(l, &["content", "baseline_down_mbps"]),
            last_ts: int(l, &["content", "last_ts"]),
            last_down_mbps: num(l, &["content", "last_down_mbps"]),
            last_up_mbps: num(l, &["content", "last_up_mbps"]),
            last_failure: text(l, &["content", "last_failure"]),
            last_ping_idle_ms: num(l, &["content", "last_ping_idle_ms"]),
            last_ping_loaded_ms: num(l, &["content", "last_ping_loaded_ms"]),
            running: flag(l, &["content", "running"]),
            running_since: num(l, &["content", "running_since"]),
            phase: text(l, &["content", "phase"]),
            asked: num(l, &["content", "asked"]),
            waiting_for: text(l, &["content", "waiting_for"]),
            outcome: at(l, &["content", "outcome"])
                .filter(|v| v.is_object())
                .map(|o| Outcome {
                    asked: num(o, &["asked"]),
                    at: num(o, &["at"]),
                    result: text(o, &["result"]),
                }),
        },
        since: Since {
            outage: num(l, &["tray", "outage_since"]),
            lookups_failing: num(l, &["tray", "lookups_failing_since"]),
            part_unreachable: num(l, &["tray", "part_unreachable_since"]),
            captive: num(l, &["tray", "captive_since"]),
        },
        lookups_cause: at(l, &["tray", "lookups_cause"])
            .filter(|v| v.is_object())
            .map(|c| LookupsCause {
                cause: text(c, &["cause"]),
                whose: text(c, &["whose"]),
                tunnel: text(c, &["tunnel"]),
                at: num(c, &["at"]),
            }),
        update: Update {
            available: match (&latest, &agent_version) {
                (Some(latest), Some(running)) => newer(latest, running),
                _ => false,
            },
            latest,
            checked_ts: int(l, &["update", "checked_ts"]),
            updated: text(l, &["tray", "updated"]),
        },
        modules: Modules {
            peak: peak_of(l),
            apps: apps_of(l),
            sockets: sockets_of(l),
        },
        public: l.get("public").filter(|v| v.is_object()).map(|p| Public {
            address: text(p, &["ip"]),
            family: match text(p, &["family"]).as_deref() {
                Some("v4") => Some("ipv4".into()),
                Some("v6") => Some("ipv6".into()),
                _ => None,
            },
            country: text(p, &["country"]),
        }),
        settings: Settings {
            plan_down_mbps: num(l, &["settings", "plan_down_mbps"]),
            plan_up_mbps: num(l, &["settings", "plan_up_mbps"]),
            check_interval_min: int(l, &["settings", "check_interval_min"]),
            check_every_min: int(l, &["settings", "check_every_min"]),
            metered_checks: flag(l, &["settings", "metered_checks"]),
            check_max_bytes: int(l, &["settings", "check_max_bytes"]),
            tray_icon: tray_icon(l).map(|(shown, _)| shown),
            tray_icon_by: tray_icon(l).and_then(|(_, by)| by).map(str::to_string),
            notify_outages: at(l, &["notices", "outages"]).and_then(Value::as_bool),
            notify_wifi: at(l, &["notices", "wifi"]).and_then(Value::as_bool),
            notify_quality: at(l, &["notices", "quality"]).and_then(Value::as_bool),
        },
        agent_version,
    }
}

// ------------------------------------------------------------ apps

/// `stream`'s `apps` document (2026-12-25, `design/apps.md`): the programs
/// using the network and the timing their connections see, as `live`'s
/// `modules` has them, for a reader that shows them. Streaming it is what
/// has the agent read the system's table every 3 s (`reader-apps`).
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct AppsStream {
    pub v: u32,
    pub t: Option<f64>,
    pub running: bool,
    pub absent: Option<&'static str>,
    pub apps: Option<Apps>,
    pub sockets: Option<Sockets>,
}

pub fn apps_stream(found: &Found, now: f64) -> AppsStream {
    let Found::Read(l) = found else {
        return AppsStream {
            v: V,
            absent: found.absent(),
            ..AppsStream::default()
        };
    };
    let t = num(l, &["t"]);
    AppsStream {
        v: V,
        t,
        running: running(t, now),
        absent: None,
        apps: apps_of(l),
        sockets: sockets_of(l),
    }
}

// ------------------------------------------------------------ recent

/// One five-second point of the last half hour.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Point {
    /// The bucket's start, unix seconds.
    pub t: f64,
    /// The mean round trip in the bucket on each leg, ms; null for a gap.
    pub local_ms: Option<f64>,
    pub wan_ms: Option<f64>,
    pub internet_ms: Option<f64>,
    pub isp_ms: Option<f64>,
    pub beyond_ms: Option<f64>,
    /// Every probe lost over every probe sent, router and internet pooled;
    /// null when nothing was sent. A loss with no `internet_ms` is down.
    pub loss_pct: Option<f64>,
    /// Each leg's own loss; null when that leg sent nothing.
    pub local_loss_pct: Option<f64>,
    pub internet_loss_pct: Option<f64>,
    /// The bucket's last Wi-Fi signal reading, dBm.
    pub signal_dbm: Option<i64>,
    /// A tunnel carried the internet side for some of the bucket.
    pub vpn: bool,
    /// This computer's traffic in the bucket, bytes a second (2026-12-25);
    /// null across a seam or with no counters.
    pub down_bytes_per_s: Option<f64>,
    pub up_bytes_per_s: Option<f64>,
}

/// `stream`'s `recent` document: the last half hour in five-second points.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Recent {
    pub v: u32,
    /// When the agent wrote the points, unix seconds.
    pub t: Option<f64>,
    pub absent: Option<&'static str>,
    pub bucket_s: Option<f64>,
    pub points: Vec<Point>,
}

/// The `recent` document of what was found. Whether the agent runs is
/// the `live` document's to say: this file is written once a minute while
/// nobody reads it.
pub fn recent(found: &Found) -> Recent {
    let Found::Read(r) = found else {
        return Recent {
            v: V,
            absent: found.absent(),
            ..Recent::default()
        };
    };
    let t = num(r, &["t"]);
    Recent {
        v: V,
        t,
        absent: None,
        bucket_s: num(r, &["bucket_s"]),
        points: list(r, "points", |p| Point {
            t: num(p, &["t"]).unwrap_or(0.0),
            local_ms: num(p, &["local"]),
            wan_ms: num(p, &["wan"]),
            internet_ms: num(p, &["total"]),
            isp_ms: num(p, &["isp"]),
            beyond_ms: num(p, &["beyond"]),
            loss_pct: pct(num(p, &["loss"])),
            local_loss_pct: pct(num(p, &["local_loss"])),
            internet_loss_pct: pct(num(p, &["total_loss"])),
            signal_dbm: int(p, &["sig"]),
            vpn: flag(p, &["vpn"]),
            down_bytes_per_s: num(p, &["rx"]),
            up_bytes_per_s: num(p, &["tx"]),
        }),
    }
}
