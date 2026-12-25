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
        agent_version,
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
        }),
    }
}
