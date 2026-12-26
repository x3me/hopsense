//! The report file (`report/1`, `spec/report-v1.md`): what a person saves
//! from the app to show someone else what their connection did. An ISP's
//! support desk above all, reading it on hopsense.net/report, a page that
//! opens the file in the browser and sends it nowhere. Decided 2026-09-28:
//! unsigned, the last hour by default with 6 and 24 hours offered, the public
//! address in it, and the words written for the ISP's support agent first.
//!
//! Not the plain-text report (`crate::report`, what the tray copies), and
//! not `support/v1` (`crate::support`), whose report this file may carry.
//! Three parts, kept apart so each is tested on its own:
//!
//! * [`build`] is pure over [`Inputs`], the shape of
//!   `spec/conformance/report-inputs.json`: the window's stored minute rows,
//!   events, checks and five-second points, the app's own reading at
//!   export, and what the file says about itself. The golden test builds
//!   `spec/conformance/report-example.json` from those inputs.
//! * [`gather`] reads the inputs out of the agent's state directory
//!   (`history.db`, `recent.json`, `live.json`) with the support
//!   collector's discipline: bounded reads, no symbolic link followed, and
//!   nothing created in a directory that has no agent in it.
//! * [`encode`], [`write_gz`], [`save_in`], [`parse`] and [`validate`] are
//!   the file itself.
//!
//! The summary reads ONE network, the one with the most minutes; minutes on
//! any other are a caveat and never mixed into its figures. Its sentences
//! are `spec/report-words.json`'s, filled and never reworded: a sentence is
//! a product decision, and neither this module nor the page that reads the
//! file rewrites one. The per-app verdicts are `crate::apps` — the code the
//! device page's golden vectors pin — over the same minutes, each mapped to
//! a [`apps::MinuteFigures`] the way the sink maps its stored rows.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt;
use std::marker::PhantomData;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use rand::RngCore;
use serde::de::{MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use crate::apps::{self, Basis, Leg, Level};
use crate::minute::MinuteRow;
use crate::recent::{RecentFile, RecentPoint};
use crate::round::{fmean, median, round_half_even};
use crate::score;
use crate::series::Stats;
use crate::store::{self, Store};
use crate::support;
use crate::wire::{self, Link, NetworkKind, PublicAddr, TestRecord};

/// The document's `type`.
pub const DOC_TYPE: &str = "hopsense-report";
/// The document's `v`. A reader refuses a version it does not know.
pub const DOC_VERSION: u32 = 1;
/// A reader refuses more than this compressed, before decompressing.
pub const MAX_COMPRESSED_BYTES: usize = 8 * 1024 * 1024;
/// ... and more than this uncompressed, before parsing.
pub const MAX_BYTES: usize = 32 * 1024 * 1024;
/// The windows a file may cover, in hours; the first is the default.
pub const HOURS: [u32; 3] = [1, 6, 24];
/// `recent` carries at most the last half hour: all `recent.json` holds.
pub const RECENT_MAX_S: i64 = 1800;
/// How far before the window a network's public address may be taken from
/// when none of its minutes in the window carries one.
pub const PUBLIC_LOOKBACK_S: i64 = 86_400;
/// The most events a file carries: the newest of them. A day is hundreds
/// at worst; this is a bound, not a budget.
pub const EVENTS_MAX: usize = 20_000;
/// The panel's `STALE_AFTER_S`: a `live.json` older than this is not shown
/// as the present, so `now` does not carry its index or its link either.
/// Pinned against the panel by its own test of `now` (`panel/src/support.rs`).
pub const STALE_AFTER_S: f64 = 20.0;
/// `live.json` is read through the support collector's door with its cap.
const LIVE_MAX_BYTES: usize = 256 * 1024;
/// `recent.json` is 360 points, about 45 KB.
const RECENT_MAX_BYTES: usize = 2 * 1024 * 1024;
/// A provider's display name longer than this is cut, never trusted whole.
const PROVIDER_MAX_CHARS: usize = 120;

/// The hand-written sentences and thresholds (`spec/report-words.json`).
pub const WORDS_JSON: &str = include_str!("../../spec/report-words.json");

// ------------------------------------------------------------ the document

/// A `report/1` document, field for field as `spec/report-v1.md` has it.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Report {
    #[serde(rename = "type")]
    pub kind: String,
    pub v: u32,
    pub id: String,
    pub exported_at: i64,
    pub tz_offset_s: i32,
    pub window: Window,
    pub agent: AgentInfo,
    pub platform: PlatformInfo,
    pub enrolment: Option<Enrolment>,
    pub support: Option<support::Report>,
    pub summary: Summary,
    pub now: Now,
    pub networks: Vec<NetworkEntry>,
    pub minutes: Vec<MinuteRow>,
    pub events: Vec<ReportEvent>,
    pub tests: Vec<TestRecord>,
    pub recent: Option<Recent>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Window {
    pub from: i64,
    pub to: i64,
    pub hours: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AgentInfo {
    pub version: String,
    pub protocol: u32,
    pub spec: String,
    pub brand: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PlatformInfo {
    pub os: String,
    pub os_version: String,
    pub arch: String,
}

/// The provider this device is enrolled with, by the name a person knows
/// it by. Never a device ID, key, token or link.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Enrolment {
    pub provider: String,
}

/// Where the fault is. One of twelve, in `report-words.json`'s `faults`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Fault {
    None,
    Unknown,
    HomeWifi,
    HomeNetwork,
    Router,
    PastRouter,
    Isp,
    BeyondIsp,
    Spread,
    Phone,
    Tunnel,
    Machine,
}

impl Fault {
    pub const ALL: [Fault; 12] = [
        Fault::None,
        Fault::Unknown,
        Fault::HomeWifi,
        Fault::HomeNetwork,
        Fault::Router,
        Fault::PastRouter,
        Fault::Isp,
        Fault::BeyondIsp,
        Fault::Spread,
        Fault::Phone,
        Fault::Tunnel,
        Fault::Machine,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Fault::None => "none",
            Fault::Unknown => "unknown",
            Fault::HomeWifi => "home-wifi",
            Fault::HomeNetwork => "home-network",
            Fault::Router => "router",
            Fault::PastRouter => "past-router",
            Fault::Isp => "isp",
            Fault::BeyondIsp => "beyond-isp",
            Fault::Spread => "spread",
            Fault::Phone => "phone",
            Fault::Tunnel => "tunnel",
            Fault::Machine => "machine",
        }
    }
}

/// The agent's reading of the window, for a reader to show as it is.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Summary {
    /// The network read, `n1` (the one with the most minutes); `null` only
    /// when the window has no minute on any network at all.
    pub network: Option<String>,
    pub fault: Fault,
    pub customer: String,
    pub headline: String,
    pub evidence: Vec<String>,
    pub check: Vec<String>,
    pub ask: Vec<String>,
    pub caveats: Vec<String>,
    pub figures: Figures,
}

/// The numbers behind the sentences.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Figures {
    pub minutes: MinuteCounts,
    pub outages: Outages,
    pub latency: Latency,
    pub loss_pct: LossPct,
    pub wifi: Option<WifiFigures>,
    pub apps: Vec<apps::Verdict>,
    pub speed: Option<SpeedFigures>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct MinuteCounts {
    pub window: u32,
    pub measured: u32,
    pub read: u32,
    pub other_networks: u32,
    pub tether: u32,
    pub vpn: u32,
    pub captive: u32,
    pub blocked: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct OutageFigure {
    pub count: u32,
    pub seconds: i64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Outages {
    pub router: OutageFigure,
    pub wan: OutageFigure,
    /// `null` without an ISP-edge instrument.
    pub isp: Option<OutageFigure>,
    pub beyond: Option<OutageFigure>,
}

/// One leg over the read minutes: the median of its per-minute `p50` and
/// the mean of its per-minute `p95`, the statistic the per-app verdicts are
/// decided by. A mean of p95s is not the window's p95, and the words say
/// "at the 95th percentile" of the minutes, as the other surfaces do.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LegLatency {
    pub p50: Option<f64>,
    pub p95: Option<f64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Latency {
    pub local: Option<LegLatency>,
    /// Everything past the router.
    pub wan: Option<LegLatency>,
    /// Its split, when an edge is seated; `null` otherwise.
    pub isp: Option<LegLatency>,
    pub beyond: Option<LegLatency>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LossPct {
    pub local: Option<f64>,
    pub internet: Option<f64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WifiFigures {
    pub minutes: u32,
    pub rssi_p50: Option<i32>,
    pub weak: u32,
    pub fair: u32,
    pub drops: u32,
    pub roams: u32,
    pub band_24: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SpeedFigures {
    pub checks: u32,
    pub down_mbps: Option<f64>,
    pub up_mbps: Option<f64>,
}

/// The app's own reading at export, as its panel showed it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Now {
    pub state: String,
    /// The tray's sentence (`verdict.json`), or the panel's words when the
    /// agent is not writing one.
    pub headline: String,
    pub index: Option<i64>,
    /// `score::band` of the index: `unknown` when it is withheld.
    pub band: String,
    pub pillars: Vec<Pillar>,
    /// The link as the panel drew it; `null` without a fresh snapshot.
    pub link: Option<NowLink>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Pillar {
    pub name: String,
    pub value: Option<i64>,
    pub band: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NowLink {
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rssi_dbm: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub band_mhz: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tx_rate_mbps: Option<u32>,
}

/// One network fingerprint seen in `minutes`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NetworkEntry {
    pub id: String,
    pub fingerprint: String,
    pub kind: NetworkKind,
    pub link: String,
    pub minutes: u32,
    pub first: i64,
    pub last: i64,
    pub public: Option<PublicSeen>,
}

/// The newest `network.public` of a network, and the minute it was on.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PublicSeen {
    pub ip: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub country: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub colo: Option<String>,
    pub seen_at: i64,
}

/// An event as the agent stores it, without the store's row id.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReportEvent {
    pub ts: i64,
    pub ended_ts: Option<i64>,
    pub kind: String,
    pub severity: String,
    pub leg: String,
    pub detail: String,
}

impl From<store::Event> for ReportEvent {
    fn from(e: store::Event) -> Self {
        ReportEvent {
            ts: e.ts,
            ended_ts: e.ended_ts,
            kind: e.kind,
            severity: e.severity,
            leg: e.leg,
            detail: e.detail,
        }
    }
}

/// The five-second points of `recent.json` inside the window.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Recent {
    pub bucket_s: u32,
    pub points: Vec<RecentPoint>,
}

// -------------------------------------------------------------- the inputs

/// Everything [`build`] reads: `spec/conformance/report-inputs.json`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Inputs {
    pub id: String,
    pub exported_at: i64,
    pub tz_offset_s: i32,
    pub hours: u32,
    pub agent: AgentInfo,
    pub platform: PlatformInfo,
    #[serde(default)]
    pub enrolment: Option<Enrolment>,
    #[serde(default)]
    pub support: Option<support::Report>,
    pub now: Now,
    /// The window's stored minute rows.
    #[serde(default)]
    pub minutes: Vec<MinuteRow>,
    /// Minute rows from the day before the window, for a network's public
    /// address when none of its minutes in the window carries one.
    #[serde(default)]
    pub earlier_minutes: Vec<MinuteRow>,
    #[serde(default)]
    pub events: Vec<ReportEvent>,
    #[serde(default)]
    pub tests: Vec<TestRecord>,
    #[serde(default)]
    pub recent: Option<RecentIn>,
}

/// `recent.json`'s points as the agent wrote them.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RecentIn {
    pub bucket_s: f64,
    pub points: Vec<RecentPoint>,
}

/// The window a file exported at `exported_at` covers: `hours` ending at the
/// export minute's start, so the minute still being measured is not in it.
pub fn window_of(exported_at: i64, hours: u32) -> Window {
    let to = exported_at - exported_at.rem_euclid(60);
    Window {
        from: to - i64::from(hours) * 3600,
        to,
        hours,
    }
}

// --------------------------------------------------------------- the words

/// `spec/report-words.json`, parsed once.
#[derive(Debug, Deserialize)]
pub struct Words {
    pub version: String,
    pub rules: Rules,
    pub plurals: BTreeMap<String, Vec<String>>,
    pub faults: BTreeMap<String, FaultWords>,
    pub evidence: BTreeMap<String, Line>,
    /// In the file's order, which is the order they are said in.
    #[serde(deserialize_with = "in_order")]
    pub caveats: Vec<(String, Line)>,
}

#[derive(Debug, Deserialize)]
pub struct Rules {
    pub min_measured_minutes: u32,
    pub min_measured_share: f64,
    pub context_share: f64,
    pub outage_min_s: i64,
    pub weak_dbm: i32,
    pub fair_dbm: i32,
    pub evidence_max: usize,
}

#[derive(Debug, Deserialize)]
pub struct FaultWords {
    pub customer: String,
    pub headline: String,
    /// The headline when the fault was read off the per-app verdicts (a
    /// slow line) rather than off outages.
    #[serde(default)]
    pub headline_slow: Option<String>,
    pub evidence: Vec<String>,
    pub check: Vec<Line>,
    pub ask: Vec<Line>,
}

#[derive(Debug, Deserialize)]
pub struct Line {
    pub text: String,
    /// The condition the line is used under; none means always.
    #[serde(default)]
    pub when: Option<String>,
}

/// A JSON object's entries in the order the file has them. `serde_json`'s
/// map is sorted, and the caveats are said in the file's order.
fn in_order<'de, D, T>(d: D) -> Result<Vec<(String, T)>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    struct Entries<T>(PhantomData<T>);
    impl<'de, T: Deserialize<'de>> Visitor<'de> for Entries<T> {
        type Value = Vec<(String, T)>;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("an object")
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut out = Vec::new();
            while let Some(entry) = map.next_entry::<String, T>()? {
                out.push(entry);
            }
            Ok(out)
        }
    }
    d.deserialize_map(Entries(PhantomData))
}

static WORDS: OnceLock<Words> = OnceLock::new();

/// The compiled-in words.
pub fn words() -> &'static Words {
    WORDS.get_or_init(|| serde_json::from_str(WORDS_JSON).expect("spec/report-words.json is valid"))
}

/// Every condition a line may name, as `report-words.json`'s note lists
/// them. A test holds the file to this list, so a condition the code does
/// not know cannot quietly never hold.
pub const CONDITIONS: [&str; 24] = [
    "always",
    "wifi",
    "wired",
    "signal_weak",
    "signal_ok",
    "drops",
    "roams",
    "band_24",
    "drops_or_roams",
    "outages",
    "slow",
    "wan",
    "no_wan",
    "local",
    "isp_split",
    "speed",
    "apps_below",
    "other_networks",
    "gaps",
    "captive",
    "tether_part",
    "vpn_part",
    "blocked_part",
    "no_edge",
];

/// Every placeholder a line may use: the figures `values` fills in, and
/// `app_sentence`, which the `apps_below` evidence fills per verdict.
pub const PLACEHOLDERS: [&str; 43] = [
    "window",
    "measured",
    "read",
    "other",
    "gaps",
    "tether",
    "vpn",
    "captive",
    "blocked",
    "local_p50",
    "local_p95",
    "wan_p50",
    "wan_p95",
    "isp_p50",
    "isp_p95",
    "beyond_p50",
    "beyond_p95",
    "local_loss",
    "internet_loss",
    "wifi_minutes",
    "rssi_p50",
    "weak",
    "fair",
    "drops",
    "roams",
    "band_24",
    "router_count",
    "router_duration",
    "router_times",
    "wan_count",
    "wan_duration",
    "wan_times",
    "isp_count",
    "isp_duration",
    "isp_times",
    "beyond_count",
    "beyond_duration",
    "beyond_times",
    "checks",
    "down",
    "up",
    "local_name",
    "app_sentence",
];

// ------------------------------------------------------------ formatting

/// Milliseconds as the words print them: one decimal under 10, whole from
/// 10 up. Decided on the value rounded to one decimal, so 9.96 reads `10`,
/// never `10.0`.
pub fn fmt_ms(v: f64) -> String {
    let one = round_half_even(v, 1);
    if one.abs() < 10.0 {
        format!("{one:.1}")
    } else {
        format!("{v:.0}")
    }
}

/// A percentage with one decimal.
pub fn fmt_pct(v: f64) -> String {
    format!("{v:.1}")
}

/// A signal level with a real minus sign.
pub fn fmt_dbm(v: i32) -> String {
    if v < 0 {
        format!("\u{2212}{}", v.unsigned_abs())
    } else {
        v.to_string()
    }
}

/// Megabits a second, whole.
pub fn fmt_mbps(v: f64) -> String {
    format!("{v:.0}")
}

/// `44 s`, `2 min 10 s`, `1 h 5 min`. A part that is zero is not said:
/// `2 min`, not `2 min 0 s`; `1 h`, not `1 h 0 min`.
pub fn fmt_duration(seconds: i64) -> String {
    let s = seconds.max(0);
    if s < 60 {
        format!("{s} s")
    } else if s < 3600 {
        let (m, r) = (s / 60, s % 60);
        if r == 0 {
            format!("{m} min")
        } else {
            format!("{m} min {r} s")
        }
    } else {
        let (h, m) = (s / 3600, (s % 3600) / 60);
        if m == 0 {
            format!("{h} h")
        } else {
            format!("{h} h {m} min")
        }
    }
}

/// `HH:MM` on the machine's clock.
pub fn clock(ts: i64, tz_offset_s: i32) -> String {
    let s = (ts + i64::from(tz_offset_s)).rem_euclid(86_400);
    format!("{:02}:{:02}", s / 3600, (s % 3600) / 60)
}

/// Intervals as the words list them: `14:02–14:04`, a single time when an
/// interval starts and ends in the same minute, at most five and then
/// `and N more`.
pub fn fmt_times(intervals: &[(i64, i64)], tz_offset_s: i32) -> Option<String> {
    if intervals.is_empty() {
        return None;
    }
    const SHOWN: usize = 5;
    let list = intervals
        .iter()
        .take(SHOWN)
        .map(|&(a, b)| {
            let (x, y) = (clock(a, tz_offset_s), clock(b, tz_offset_s));
            if x == y { x } else { format!("{x}\u{2013}{y}") }
        })
        .collect::<Vec<_>>()
        .join(", ");
    let more = intervals.len().saturating_sub(SHOWN);
    Some(if more > 0 {
        format!("{list} and {more} more")
    } else {
        list
    })
}

/// `(year, month, day)` of a day count since 1970-01-01 (Howard Hinnant's
/// `civil_from_days`).
fn civil(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d)
}

/// `hopsense-report-YYYY-MM-DD-HHMM.json.gz`, the export's local time.
pub fn file_name(exported_at: i64, tz_offset_s: i32) -> String {
    format!("{}.json.gz", file_stem(exported_at, tz_offset_s))
}

fn file_stem(exported_at: i64, tz_offset_s: i32) -> String {
    let local = exported_at + i64::from(tz_offset_s);
    let (y, m, d) = civil(local.div_euclid(86_400));
    let s = local.rem_euclid(86_400);
    format!(
        "hopsense-report-{y:04}-{m:02}-{d:02}-{:02}{:02}",
        s / 3600,
        (s % 3600) / 60
    )
}

// ------------------------------------------------------------ the build

/// How the fault was decided, which picks between a fault's two headlines
/// and its `outages` and `slow` lines.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Decided {
    /// Too little measured.
    Coverage,
    /// A phone's hotspot, a VPN, or the machine refusing the router probe.
    Context,
    /// Outage events (rules 5 and 6).
    Outages,
    /// The per-app verdicts (rule 7): a slow line.
    Slow,
    /// Nothing held.
    Nothing,
}

fn round2(v: f64) -> f64 {
    round_half_even(v, 2)
}

fn finite(v: Option<f64>) -> Option<f64> {
    v.filter(|x| x.is_finite())
}

/// The median of each minute's `p50` and the mean of each minute's `p95`.
pub fn leg_latency(stats: impl Iterator<Item = Stats>) -> Option<LegLatency> {
    let (mut p50s, mut p95s) = (Vec::new(), Vec::new());
    for s in stats {
        if let Some(v) = finite(s.p50) {
            p50s.push(v);
        }
        if let Some(v) = finite(s.p95) {
            p95s.push(v);
        }
    }
    if p50s.is_empty() && p95s.is_empty() {
        return None;
    }
    p50s.sort_by(f64::total_cmp);
    Some(LegLatency {
        p50: (!p50s.is_empty()).then(|| round2(median(&p50s))),
        p95: (!p95s.is_empty()).then(|| round2(fmean(&p95s))),
    })
}

/// The mean of the minutes' loss fractions, in percent.
pub fn loss_pct(values: impl Iterator<Item = Option<f64>>) -> Option<f64> {
    let v: Vec<f64> = values.filter_map(finite).collect();
    (!v.is_empty()).then(|| round2(fmean(&v) * 100.0))
}

/// The lower middle of a set: of an even count, the lower of the two
/// central values. Speed's rule (`score::speed_from_history`): a figure
/// must not flatter a line on the better of two readings.
pub fn lower_median(mut v: Vec<f64>) -> Option<f64> {
    if v.is_empty() {
        return None;
    }
    v.sort_by(f64::total_cmp);
    Some(v[(v.len() - 1) / 2])
}

/// An event's part inside `[from, to)`, an open one running to `to`.
/// `None` when nothing of it is inside.
fn clip(e: &ReportEvent, from: i64, to: i64) -> Option<(i64, i64)> {
    let start = e.ts.max(from);
    let end = e.ended_ts.unwrap_or(to).min(to);
    (end > start).then_some((start, end))
}

fn overlaps(e: &ReportEvent, from: i64, to: i64) -> bool {
    e.ts < to && e.ended_ts.is_none_or(|end| end >= from)
}

/// The clipped intervals of one kind of event on one leg, oldest first.
fn intervals(events: &[ReportEvent], kind: &str, leg: Option<&str>, w: Window) -> Vec<(i64, i64)> {
    let mut out: Vec<(i64, i64)> = events
        .iter()
        .filter(|e| e.kind == kind && leg.is_none_or(|l| e.leg == l))
        .filter_map(|e| clip(e, w.from, w.to))
        .collect();
    out.sort_unstable();
    out
}

fn union(mut v: Vec<(i64, i64)>) -> Vec<(i64, i64)> {
    v.sort_unstable();
    let mut out: Vec<(i64, i64)> = Vec::new();
    for (a, b) in v {
        match out.last_mut() {
            Some(last) if a <= last.1 => last.1 = last.1.max(b),
            _ => out.push((a, b)),
        }
    }
    out
}

/// Seconds two sets of intervals share.
fn shared_seconds(a: &[(i64, i64)], b: &[(i64, i64)]) -> i64 {
    let (a, b) = (union(a.to_vec()), union(b.to_vec()));
    let mut total = 0;
    for &(x0, x1) in &a {
        for &(y0, y1) in &b {
            total += (x1.min(y1) - x0.max(y0)).max(0);
        }
    }
    total
}

fn outage_figure(iv: &[(i64, i64)]) -> OutageFigure {
    OutageFigure {
        count: iv.len() as u32,
        seconds: iv.iter().map(|(a, b)| b - a).sum(),
    }
}

/// The most common of a set of labels, a tie going to the one seen last.
fn most_common(counts: &BTreeMap<String, (u32, i64)>) -> Option<String> {
    counts
        .iter()
        .max_by(|a, b| (a.1.0, a.1.1).cmp(&(b.1.0, b.1.1)))
        .map(|(k, _)| k.clone())
}

fn fingerprint(m: &MinuteRow) -> Option<&str> {
    m.network.as_ref().map(|n| n.fingerprint.as_str())
}

/// One entry per network fingerprint in `minutes`, most minutes first.
pub fn networks_of(minutes: &[MinuteRow], earlier: &[MinuteRow], w: Window) -> Vec<NetworkEntry> {
    #[derive(Default)]
    struct Acc {
        kinds: BTreeMap<String, (u32, i64)>,
        links: BTreeMap<String, (u32, i64)>,
        minutes: u32,
        first: i64,
        last: i64,
        public: Option<(i64, PublicAddr)>,
    }
    let mut by: BTreeMap<String, Acc> = BTreeMap::new();
    for m in minutes {
        let Some(n) = &m.network else { continue };
        let acc = by.entry(n.fingerprint.clone()).or_insert_with(|| Acc {
            first: m.ts,
            ..Acc::default()
        });
        acc.minutes += 1;
        acc.first = acc.first.min(m.ts);
        acc.last = acc.last.max(m.ts);
        let k = acc.kinds.entry(n.kind.as_str().to_string()).or_default();
        *k = (k.0 + 1, k.1.max(m.ts));
        let l = acc.links.entry(m.link.kind.clone()).or_default();
        *l = (l.0 + 1, l.1.max(m.ts));
        if let Some(p) = &n.public
            && acc.public.as_ref().is_none_or(|(ts, _)| m.ts >= *ts)
        {
            acc.public = Some((m.ts, p.clone()));
        }
    }
    // A network whose window carried no public address takes its newest
    // one from the day before the window, if the agent read one there.
    for m in earlier {
        if m.ts < w.from - PUBLIC_LOOKBACK_S || m.ts >= w.from {
            continue;
        }
        let Some(n) = &m.network else { continue };
        let Some(p) = &n.public else { continue };
        let Some(acc) = by.get_mut(&n.fingerprint) else {
            continue;
        };
        if acc
            .public
            .as_ref()
            .is_none_or(|(ts, _)| *ts < w.from && m.ts >= *ts)
        {
            acc.public = Some((m.ts, p.clone()));
        }
    }
    let mut out: Vec<(String, Acc)> = by.into_iter().collect();
    out.sort_by(|(fa, a), (fb, b)| {
        b.minutes
            .cmp(&a.minutes)
            .then(b.last.cmp(&a.last))
            .then(fa.cmp(fb))
    });
    out.into_iter()
        .enumerate()
        .map(|(i, (fp, acc))| NetworkEntry {
            id: format!("n{}", i + 1),
            kind: match most_common(&acc.kinds).as_deref() {
                Some("tether") => NetworkKind::Tether,
                Some("public") => NetworkKind::Public,
                _ => NetworkKind::Private,
            },
            link: most_common(&acc.links).unwrap_or_else(|| "other".into()),
            fingerprint: fp,
            minutes: acc.minutes,
            first: acc.first,
            last: acc.last,
            public: acc.public.map(|(ts, p)| PublicSeen {
                ip: p.ip,
                country: p.country,
                colo: p.colo,
                seen_at: ts,
            }),
        })
        .collect()
}

/// A minute's state as the sink's scorer gives it (`stateAt`, then the
/// row's own `outage`, in `sink/internal/scorer/scorer.go`): an outage
/// event on the router's leg overlapping the minute outranks one past it,
/// which it explains; an outage still open as the minute closed says so on
/// the row itself.
fn minute_state(events: &[ReportEvent], m: &MinuteRow) -> &'static str {
    let mut state = "ok";
    for e in events {
        if e.kind != "outage" || e.ts >= m.ts + 60 || e.ended_ts.is_some_and(|end| end <= m.ts) {
            continue;
        }
        match e.leg.as_str() {
            "local" => return "local-down",
            "wan" => state = "wan-down",
            "tunnel" => state = "tunnel-down",
            _ => {}
        }
    }
    if state == "ok" {
        match m.outage.as_deref() {
            Some("local") => return "local-down",
            Some("wan") => return "wan-down",
            Some("tunnel") => return "tunnel-down",
            _ => {}
        }
    }
    state
}

/// One stored minute as the per-app verdicts read it. The mapping is the
/// sink's (`scanAppMinute` over `minute_rows` and `minute_scores`,
/// `sink/internal/store/apps.go`): `internet_p95`, `internet_loss` and
/// `local_p95` are the row's own; `wan_p95` is the paired probe's leg when
/// the row has one, else `internet` minus `local` (`score::wan_from`,
/// `MinuteRow::far_leg`), as the scorer stores it; `isp_p95` and
/// `beyond_p95` are `edge - local` and `internet - edge` when an edge was
/// measured; the state is [`minute_state`].
pub fn minute_figures(events: &[ReportEvent], m: &MinuteRow) -> apps::MinuteFigures {
    let (isp, beyond) = match &m.edge {
        Some(edge) => (
            score::wan_from(edge, &m.local).p95,
            score::wan_from(&m.internet, edge).p95,
        ),
        None => (None, None),
    };
    apps::MinuteFigures {
        load: m.load.clone(),
        state: minute_state(events, m).into(),
        internet_p95: m.internet.p95,
        internet_loss: m.internet.loss,
        local_p95: m.local.p95,
        isp_p95: isp,
        beyond_p95: beyond,
        wan_p95: m.far_leg().p95,
    }
}

/// The speed a verdict may read, by the Speed pillar's own rule: the
/// read network's passed content checks outside any tunnel, newest first,
/// through `score::speed_from_history` at the window's end, with the
/// band of the read network's newest minute as the link's band and the
/// newest band change as where the link began for a check without one. The device page passes the
/// pillar's figures the same way (`fillApps`); a figure that may not set
/// the index may not set a verdict, so one check is shown but judges
/// nothing.
/// Whether a speed test record belongs to the read network's plain line
/// (passed content check, outside any VPN tunnel, matching `fp`). Shared by
/// `verdict_speed` and `figures.speed` so the two cannot disagree (2026-12-05).
fn is_plain_line_check(t: &TestRecord, fp: &str) -> bool {
    t.kind == "content" && t.ok && t.vpn.is_none() && t.network.fingerprint == fp
}

fn verdict_speed(
    tests: &[TestRecord],
    network: Option<&str>,
    events: &[ReportEvent],
    w: Window,
    band_now: Option<u32>,
) -> score::SpeedPick {
    let Some(fp) = network else {
        return score::SpeedPick::default();
    };
    let mut checks: Vec<score::SpeedCheck> = tests
        .iter()
        .filter(|t| is_plain_line_check(t, fp))
        .filter_map(|t| {
            finite(t.down_mbps).map(|down| score::SpeedCheck {
                ts: t.ts as f64,
                down_mbps: down,
                up_mbps: finite(t.up_mbps),
                band_mhz: t.band_mhz,
            })
        })
        .collect();
    checks.sort_by(|a, b| b.ts.total_cmp(&a.ts));
    let link_since = events
        .iter()
        .filter(|e| e.kind == "band-change" && e.ts <= w.to)
        .map(|e| e.ts as f64)
        .reduce(f64::max);
    score::speed_from_history(&checks, &checks, w.to as f64, None, link_since, band_now)
}

/// The per-app measurement of a window: the read network's minutes as
/// [`minute_figures`] maps them, and the speed [`verdict_speed`] allows.
/// One function for [`build`] and [`apps_measured`], so the verdicts a file
/// carries and the reasons a reader gives for the ones it does not are
/// read off the same minutes.
fn measure_apps(
    minutes: &[MinuteRow],
    events: &[ReportEvent],
    tests: &[TestRecord],
    network: Option<&str>,
    w: Window,
) -> apps::Measured {
    // A minute measured behind a sign-in page is the portal's answer, not the
    // internet's, so it feeds no per-app basis (2026-12-05).
    let rows: Vec<apps::MinuteFigures> = minutes
        .iter()
        .filter(|m| !m.captive && network.is_some() && fingerprint(m) == network)
        .map(|m| minute_figures(events, m))
        .collect();
    let band_now = minutes
        .iter()
        .filter(|m| network.is_some() && fingerprint(m) == network && m.ts <= w.to)
        .max_by_key(|m| m.ts)
        .and_then(|m| m.link.band_mhz);
    let pick = verdict_speed(tests, network, events, w, band_now);
    apps::measure(&rows, pick.down_mbps, pick.up_mbps, pick.scored)
}

/// The per-app measurement a built report's verdicts were decided from, so
/// a reader can also say which profiles were withheld and why
/// (`apps::withheld`, `hopsense-agent mcp`). `apps::verdicts` of it is the
/// report's `summary.figures.apps`.
pub fn apps_measured(r: &Report) -> apps::Measured {
    let network = r
        .summary
        .network
        .as_deref()
        .and_then(|id| r.networks.iter().find(|n| n.id == id))
        .map(|n| n.fingerprint.as_str());
    measure_apps(&r.minutes, &r.events, &r.tests, network, r.window)
}

fn basis_of(m: &apps::Measured, b: Basis) -> &apps::BasisFigures {
    match b {
        Basis::Quiet => &m.quiet,
        Basis::Busy => &m.busy,
        Basis::Any => &m.any,
    }
}

/// The verdicts below good, most severe first: bad before at-risk, the
/// least headroom first within a level, the spec's order after that.
fn below_good(verdicts: &[apps::Verdict]) -> Vec<&apps::Verdict> {
    let mut v: Vec<&apps::Verdict> = verdicts.iter().filter(|v| v.level != Level::Good).collect();
    v.sort_by(|a, b| {
        b.level
            .cmp(&a.level)
            .then(a.headroom.total_cmp(&b.headroom))
    });
    v
}

/// What the rules read, beside the figures.
struct Read<'a> {
    figures: &'a Figures,
    measured: &'a apps::Measured,
    on_wifi: bool,
    has_edge: bool,
    router: &'a [(i64, i64)],
    drops: &'a [(i64, i64)],
}

/// The fault: the first rule of `spec/report-v1.md` that holds, in its
/// order, over the read network's minutes.
fn classify(r: &Read<'_>, rules: &Rules) -> (Fault, Decided) {
    let c = &r.figures.minutes;
    let read = f64::from(c.read);
    // 1. Too little measured to read anything.
    if c.read < rules.min_measured_minutes || read < rules.min_measured_share * f64::from(c.window)
    {
        return (Fault::Unknown, Decided::Coverage);
    }
    // 2-4. Minutes that were not the fixed line's, or not measurable.
    let share = |n: u32| f64::from(n) >= rules.context_share * read;
    if share(c.tether) {
        return (Fault::Phone, Decided::Context);
    }
    if share(c.vpn) {
        return (Fault::Tunnel, Decided::Context);
    }
    if share(c.blocked) {
        return (Fault::Machine, Decided::Context);
    }
    // 5. The router stopped answering; the Wi-Fi dropping explains it when
    // the drops cover at least half of that time.
    let o = &r.figures.outages;
    if o.router.seconds >= rules.outage_min_s {
        let covered = shared_seconds(r.drops, r.router);
        let fault = if 2 * covered >= o.router.seconds {
            Fault::HomeWifi
        } else {
            Fault::Router
        };
        return (fault, Decided::Outages);
    }
    // 6. Nothing past the router answered. `isp` and `beyond` are figures
    // only where an edge is seated; the agent's arbiter sends outages on
    // `local`, `wan` and `tunnel` today (leg.rs), so the first two are the
    // contract's, ready for an agent that splits them. A `tunnel` outage is
    // the VPN's and is no rule's.
    for (figure, fault) in [
        (o.isp, Fault::Isp),
        (o.beyond, Fault::BeyondIsp),
        (Some(o.wan), Fault::PastRouter),
    ] {
        if figure.is_some_and(|f| f.seconds >= rules.outage_min_s) {
            return (fault, Decided::Outages);
        }
    }
    // 7. The experience: the per-app verdicts below good, and the hop most
    // of them blame. A verdict with no hop named does not vote; a tie, or
    // no vote at all, is `spread`.
    let below = below_good(&r.figures.apps);
    if below.is_empty() {
        return (Fault::None, Decided::Nothing);
    }
    let mut votes: [(Leg, u32); 3] = [(Leg::Local, 0), (Leg::Isp, 0), (Leg::Beyond, 0)];
    for v in &below {
        if let Some(b) = v.blame {
            for (leg, n) in votes.iter_mut() {
                if *leg == b {
                    *n += 1;
                }
            }
        }
    }
    let top = votes.iter().map(|(_, n)| *n).max().unwrap_or(0);
    let leaders: Vec<Leg> = votes
        .iter()
        .filter(|(_, n)| top > 0 && *n == top)
        .map(|(l, _)| *l)
        .collect();
    let fault = match leaders.as_slice() {
        [Leg::Local] if r.on_wifi => Fault::HomeWifi,
        [Leg::Local] => Fault::HomeNetwork,
        [Leg::Isp] => Fault::Isp,
        [Leg::Beyond] => {
            // With an edge split the beyond hop is past the ISP's edge;
            // without one it is everything past the router. Read off the
            // basis that decided the verdict, which is what the blame was
            // computed from.
            let split = below
                .iter()
                .find(|v| v.blame == Some(Leg::Beyond))
                .is_some_and(|v| basis_of(r.measured, v.basis).isp_p95.is_some());
            if split && r.has_edge {
                Fault::BeyondIsp
            } else {
                Fault::PastRouter
            }
        }
        _ => Fault::Spread,
    };
    (fault, Decided::Slow)
}

/// The figures a sentence can use, as the words print them. A name not in
/// the map is a figure that is missing.
#[derive(Default)]
struct Values {
    text: BTreeMap<&'static str, String>,
    number: BTreeMap<&'static str, f64>,
}

impl Values {
    fn count(&mut self, name: &'static str, n: u32) {
        self.text.insert(name, n.to_string());
        self.number.insert(name, f64::from(n));
    }
    fn put(&mut self, name: &'static str, text: Option<String>) {
        if let Some(t) = text {
            self.text.insert(name, t);
        }
    }
}

/// A line filled in, whether a figure it names was missing, and whether it
/// spoke of everything past the router (a `wan_*` figure), which is what
/// the `no_edge` caveat answers.
struct Filled {
    text: String,
    missing: bool,
    past_router: bool,
}

/// Fill `{name}` with the figure and `{noun:name}` with the noun's singular
/// when the figure is 1 and its plural otherwise. A missing figure reads
/// as an em dash and is reported, so an evidence line can be left out.
fn fill(template: &str, v: &Values, plurals: &BTreeMap<String, Vec<String>>) -> Filled {
    let mut out = String::with_capacity(template.len() + 16);
    let (mut missing, mut past_router) = (false, false);
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        let Some(close) = after.find('}') else {
            out.push_str(&rest[open..]);
            rest = "";
            break;
        };
        let token = &after[..close];
        rest = &after[close + 1..];
        let (noun, name) = match token.split_once(':') {
            Some((noun, name)) => (Some(noun), name),
            None => (None, token),
        };
        past_router |= name.starts_with("wan_");
        let word = match noun {
            Some(noun) => match (v.number.get(name), plurals.get(noun)) {
                (Some(n), Some(forms)) if forms.len() == 2 => {
                    Some(if *n == 1.0 { &forms[0] } else { &forms[1] }.clone())
                }
                _ => None,
            },
            None => v.text.get(name).cloned(),
        };
        match word {
            Some(w) => out.push_str(&w),
            None => {
                missing = true;
                out.push('\u{2014}');
            }
        }
    }
    out.push_str(rest);
    Filled {
        text: out,
        missing,
        past_router,
    }
}

/// The figures as text, for [`fill`].
fn values(f: &Figures, legs: &[(&'static str, Vec<(i64, i64)>)], on_wifi: bool, tz: i32) -> Values {
    let mut v = Values::default();
    let c = &f.minutes;
    v.count("window", c.window);
    v.count("measured", c.measured);
    v.count("read", c.read);
    v.count("other", c.other_networks);
    v.count("gaps", c.window.saturating_sub(c.measured));
    v.count("tether", c.tether);
    v.count("vpn", c.vpn);
    v.count("captive", c.captive);
    v.count("blocked", c.blocked);
    let ms = |l: &Option<LegLatency>, p95: bool| {
        l.and_then(|l| if p95 { l.p95 } else { l.p50 }).map(fmt_ms)
    };
    v.put("local_p50", ms(&f.latency.local, false));
    v.put("local_p95", ms(&f.latency.local, true));
    v.put("wan_p50", ms(&f.latency.wan, false));
    v.put("wan_p95", ms(&f.latency.wan, true));
    v.put("isp_p50", ms(&f.latency.isp, false));
    v.put("isp_p95", ms(&f.latency.isp, true));
    v.put("beyond_p50", ms(&f.latency.beyond, false));
    v.put("beyond_p95", ms(&f.latency.beyond, true));
    v.put("local_loss", f.loss_pct.local.map(fmt_pct));
    v.put("internet_loss", f.loss_pct.internet.map(fmt_pct));
    if let Some(w) = &f.wifi {
        v.count("wifi_minutes", w.minutes);
        v.put("rssi_p50", w.rssi_p50.map(fmt_dbm));
        v.count("weak", w.weak);
        v.count("fair", w.fair);
        v.count("drops", w.drops);
        v.count("roams", w.roams);
        v.count("band_24", w.band_24);
    }
    for (leg, iv) in legs {
        let (count, duration, times) = match *leg {
            "router" => ("router_count", "router_duration", "router_times"),
            "wan" => ("wan_count", "wan_duration", "wan_times"),
            "isp" => ("isp_count", "isp_duration", "isp_times"),
            _ => ("beyond_count", "beyond_duration", "beyond_times"),
        };
        let figure = outage_figure(iv);
        v.count(count, figure.count);
        v.put(duration, Some(fmt_duration(figure.seconds)));
        v.put(times, fmt_times(iv, tz));
    }
    if let Some(s) = &f.speed {
        v.count("checks", s.checks);
        v.put("down", s.down_mbps.map(fmt_mbps));
        v.put("up", s.up_mbps.map(fmt_mbps));
    }
    v.put(
        "local_name",
        Some(if on_wifi { "Wi-Fi" } else { "Home network" }.into()),
    );
    v
}

/// Whether each condition holds. `no_edge` is settled last, from the lines
/// already said.
fn conditions(
    f: &Figures,
    fault: Fault,
    decided: Decided,
    on_wifi: bool,
    wired: bool,
) -> BTreeMap<&'static str, bool> {
    let c = &f.minutes;
    let wifi = f.wifi.as_ref();
    let w = |pick: fn(&WifiFigures) -> bool| wifi.is_some_and(pick);
    BTreeMap::from([
        ("always", true),
        ("wifi", on_wifi && wifi.is_some()),
        ("wired", wired),
        ("signal_weak", w(|w| w.weak > 0)),
        ("signal_ok", w(|w| w.weak == 0 && w.rssi_p50.is_some())),
        ("drops", w(|w| w.drops > 0)),
        ("roams", w(|w| w.roams > 0)),
        ("band_24", w(|w| w.band_24 > 0)),
        ("drops_or_roams", w(|w| w.drops > 0 || w.roams > 0)),
        ("outages", decided == Decided::Outages),
        ("slow", decided == Decided::Slow),
        ("wan", f.latency.wan.is_some()),
        ("no_wan", f.latency.wan.is_none()),
        ("local", f.latency.local.is_some()),
        (
            "isp_split",
            f.latency.isp.is_some() && f.latency.beyond.is_some(),
        ),
        ("speed", f.speed.is_some()),
        ("apps_below", f.apps.iter().any(|v| v.level != Level::Good)),
        ("other_networks", c.other_networks > 0),
        ("gaps", c.window > c.measured),
        ("captive", c.captive > 0),
        ("tether_part", c.tether > 0 && fault != Fault::Phone),
        ("vpn_part", c.vpn > 0 && fault != Fault::Tunnel),
        ("blocked_part", c.blocked > 0 && fault != Fault::Machine),
        ("no_edge", false),
    ])
}

fn holds(conds: &BTreeMap<&'static str, bool>, when: Option<&str>) -> bool {
    when.is_none_or(|w| conds.get(w).copied().unwrap_or(false))
}

/// The sentences of the summary, in the order the words give them.
struct Said {
    customer: String,
    headline: String,
    evidence: Vec<String>,
    check: Vec<String>,
    ask: Vec<String>,
    caveats: Vec<String>,
}

/// What the words are filled from.
struct Context<'a> {
    figures: &'a Figures,
    fault: Fault,
    decided: Decided,
    on_wifi: bool,
    wired: bool,
    has_edge: bool,
    /// Each leg's outages, clipped to the window: `router`, `wan`, and
    /// `isp` and `beyond` where an edge is seated.
    legs: &'a [(&'static str, Vec<(i64, i64)>)],
    tz_offset_s: i32,
}

/// The lines said so far, and whether any of them spoke of everything past
/// the router as one leg.
struct Speaker<'a> {
    words: &'a Words,
    values: Values,
    past_router: bool,
}

impl Speaker<'_> {
    /// A line, with a missing figure as an em dash.
    fn line(&mut self, template: &str) -> String {
        self.fill(template).text
    }
    fn fill(&mut self, template: &str) -> Filled {
        let filled = fill(template, &self.values, &self.words.plurals);
        self.past_router |= filled.past_router;
        filled
    }
    /// An evidence line, or nothing when a figure it names is missing: a
    /// line that is left out says nothing about the figure.
    fn evidence(&mut self, template: &str) -> Option<String> {
        let filled = fill(template, &self.values, &self.words.plurals);
        if filled.missing {
            return None;
        }
        self.past_router |= filled.past_router;
        Some(filled.text)
    }
}

fn say(words: &Words, cx: &Context<'_>) -> Said {
    let f = cx.figures;
    let fw = words
        .faults
        .get(cx.fault.as_str())
        .expect("report-words.json has words for every fault");
    let mut conds = conditions(f, cx.fault, cx.decided, cx.on_wifi, cx.wired);
    let mut s = Speaker {
        words,
        values: values(f, cx.legs, cx.on_wifi, cx.tz_offset_s),
        // The fault itself speaks of everything past the router.
        past_router: cx.fault == Fault::PastRouter,
    };
    let customer = s.line(&fw.customer);
    let headline = match (cx.decided, &fw.headline_slow) {
        (Decided::Slow, Some(slow)) => s.line(slow),
        _ => s.line(&fw.headline),
    };
    // Evidence: each line only when its condition holds and every figure
    // it names is there, an outage line only for a leg that had one, and
    // no more than `evidence_max` of them.
    let outage_count = |leg: &str| -> u32 {
        match leg {
            "router" => f.outages.router.count,
            "wan" => f.outages.wan.count,
            "isp" => f.outages.isp.map_or(0, |o| o.count),
            "beyond" => f.outages.beyond.map_or(0, |o| o.count),
            _ => 0,
        }
    };
    let max = words.rules.evidence_max;
    let mut evidence = Vec::new();
    for key in &fw.evidence {
        if evidence.len() >= max {
            break;
        }
        let Some(line) = words.evidence.get(key) else {
            continue;
        };
        if !holds(&conds, line.when.as_deref()) {
            continue;
        }
        if let Some(leg) = key.strip_prefix("outages_")
            && outage_count(leg) == 0
        {
            continue;
        }
        if key == "apps_below" {
            // One line per verdict below good, most severe first: its own
            // sentence (apps.json) after the profile's name.
            for verdict in below_good(&f.apps) {
                if evidence.len() >= max {
                    break;
                }
                s.values.put(
                    "app_sentence",
                    Some(format!("{}: {}", verdict.name, verdict.sentence)),
                );
                evidence.extend(s.evidence(&line.text));
            }
            continue;
        }
        evidence.extend(s.evidence(&line.text));
    }
    // What to check on the line and what to ask the customer: every line
    // whose condition holds, in the file's order.
    let check = fw
        .check
        .iter()
        .filter(|l| holds(&conds, l.when.as_deref()))
        .map(|l| s.line(&l.text))
        .collect();
    let ask = fw
        .ask
        .iter()
        .filter(|l| holds(&conds, l.when.as_deref()))
        .map(|l| s.line(&l.text))
        .collect();
    // `no_edge`: something said speaks of everything past the router as
    // one leg, and there is no edge to split it at.
    conds.insert("no_edge", !cx.has_edge && s.past_router);
    let caveats = words
        .caveats
        .iter()
        .filter(|(key, line)| holds(&conds, Some(line.when.as_deref().unwrap_or(key.as_str()))))
        .map(|(_, line)| s.line(&line.text))
        .collect();
    Said {
        customer,
        headline,
        evidence,
        check,
        ask,
        caveats,
    }
}

/// The report of a window, from its inputs. Pure: the same inputs build the
/// same document, byte for byte once serialised.
pub fn build(inp: &Inputs) -> Report {
    let words = words();
    let rules = &words.rules;
    let w = window_of(inp.exported_at, inp.hours);
    // The window's rows, oldest first, one a minute, and nothing of them
    // the contract leaves out: the LAN gateway's address is the only field
    // a stored row has that a report file does not.
    let mut minutes: Vec<MinuteRow> = inp
        .minutes
        .iter()
        .filter(|m| m.ts >= w.from && m.ts < w.to)
        .cloned()
        .collect();
    minutes.sort_by_key(|m| m.ts);
    minutes.dedup_by_key(|m| m.ts);
    for m in &mut minutes {
        if let Some(n) = m.network.as_mut() {
            n.gateway = None;
        }
    }
    let mut tests: Vec<TestRecord> = inp
        .tests
        .iter()
        .filter(|t| t.ts >= w.from && t.ts < w.to)
        .cloned()
        .collect();
    tests.sort_by_key(|t| t.ts);
    for t in &mut tests {
        t.network.gateway = None;
    }
    let mut events: Vec<ReportEvent> = inp
        .events
        .iter()
        .filter(|e| overlaps(e, w.from, w.to))
        .cloned()
        .collect();
    events.sort_by_key(|e| e.ts);

    let networks = networks_of(&minutes, &inp.earlier_minutes, w);
    let here = networks.first();
    let read: Vec<&MinuteRow> = match here {
        Some(n) => minutes
            .iter()
            .filter(|m| fingerprint(m) == Some(n.fingerprint.as_str()))
            .collect(),
        None => Vec::new(),
    };
    let on_wifi = here.is_some_and(|n| n.link == "wifi");
    let wired = here.is_some_and(|n| n.link == "ethernet");
    let has_edge = read.iter().any(|m| m.edge.is_some());

    // Outages on each leg, clipped to the window, and the Wi-Fi's drops.
    let router = intervals(&events, "outage", Some("local"), w);
    let wan = intervals(&events, "outage", Some("wan"), w);
    let isp = intervals(&events, "outage", Some("isp"), w);
    let beyond = intervals(&events, "outage", Some("beyond"), w);
    let drops = intervals(&events, "disassociate", None, w);
    let count = |pick: &dyn Fn(&MinuteRow) -> bool| read.iter().filter(|m| pick(m)).count() as u32;
    let minute_counts = MinuteCounts {
        window: w.hours * 60,
        measured: minutes.len() as u32,
        read: read.len() as u32,
        other_networks: (minutes.len() - read.len()) as u32,
        tether: count(&|m| {
            m.network
                .as_ref()
                .is_some_and(|n| n.kind == NetworkKind::Tether)
        }),
        vpn: count(&|m| m.vpn.is_some()),
        captive: count(&|m| m.captive),
        blocked: count(&|m| m.blocked.iter().any(|b| b.leg == "local")),
    };
    let latency = Latency {
        local: leg_latency(read.iter().map(|m| m.local.clone())),
        wan: leg_latency(read.iter().map(|m| m.far_leg())),
        isp: if has_edge {
            leg_latency(
                read.iter()
                    .filter_map(|m| m.edge.as_ref().map(|e| score::wan_from(e, &m.local))),
            )
        } else {
            None
        },
        beyond: if has_edge {
            leg_latency(
                read.iter()
                    .filter_map(|m| m.edge.as_ref().map(|e| score::wan_from(&m.internet, e))),
            )
        } else {
            None
        },
    };
    // The Wi-Fi's figures, on Wi-Fi only: the signal's zones are the
    // device page's and the panel's (weak below −75 dBm, fair to −67), and
    // 2.4 GHz is the panel's band (2400 to 2500 MHz).
    let wifi = on_wifi.then(|| {
        let rows: Vec<&MinuteRow> = read
            .iter()
            .copied()
            .filter(|m| m.link.kind == "wifi")
            .collect();
        let mut rssi: Vec<i32> = rows.iter().filter_map(|m| m.link.rssi_dbm).collect();
        rssi.sort_unstable();
        let levels: Vec<f64> = rssi.iter().copied().map(f64::from).collect();
        let events_of = |k: &str| events.iter().filter(|e| e.kind == k).count() as u32;
        WifiFigures {
            minutes: rows.len() as u32,
            rssi_p50: (!levels.is_empty()).then(|| round_half_even(median(&levels), 0) as i32),
            weak: rssi.iter().filter(|r| **r < rules.weak_dbm).count() as u32,
            fair: rssi
                .iter()
                .filter(|r| (rules.weak_dbm..rules.fair_dbm).contains(*r))
                .count() as u32,
            drops: events_of("disassociate"),
            roams: events_of("roam"),
            band_24: rows
                .iter()
                .filter(|m| m.link.band_mhz.is_some_and(|b| (2400..=2500).contains(&b)))
                .count() as u32,
        }
    });
    let here_fp = here.map(|n| n.fingerprint.as_str());
    let measured = measure_apps(&minutes, &events, &tests, here_fp, w);
    let verdicts = apps::verdicts(&measured);
    let checks: Vec<&TestRecord> = here_fp
        .map(|fp| {
            tests
                .iter()
                .filter(|t| is_plain_line_check(t, fp) && finite(t.down_mbps).is_some())
                .collect()
        })
        .unwrap_or_default();
    let speed = (!checks.is_empty()).then(|| SpeedFigures {
        checks: checks.len() as u32,
        down_mbps: lower_median(checks.iter().filter_map(|t| finite(t.down_mbps)).collect())
            .map(round2),
        up_mbps: lower_median(checks.iter().filter_map(|t| finite(t.up_mbps)).collect())
            .map(round2),
    });
    let figures = Figures {
        minutes: minute_counts,
        outages: Outages {
            router: outage_figure(&router),
            wan: outage_figure(&wan),
            isp: has_edge.then(|| outage_figure(&isp)),
            beyond: has_edge.then(|| outage_figure(&beyond)),
        },
        latency,
        loss_pct: LossPct {
            local: loss_pct(read.iter().map(|m| m.local.loss)),
            internet: loss_pct(read.iter().map(|m| m.internet.loss)),
        },
        wifi,
        apps: verdicts,
        speed,
    };
    let (fault, decided) = classify(
        &Read {
            figures: &figures,
            measured: &measured,
            on_wifi,
            has_edge,
            router: &router,
            drops: &drops,
        },
        rules,
    );
    let mut legs = vec![("router", router), ("wan", wan)];
    if has_edge {
        legs.push(("isp", isp));
        legs.push(("beyond", beyond));
    }
    let said = say(
        words,
        &Context {
            figures: &figures,
            fault,
            decided,
            on_wifi,
            wired,
            has_edge,
            legs: &legs,
            tz_offset_s: inp.tz_offset_s,
        },
    );
    let recent = inp.recent.as_ref().and_then(|r| {
        let lo = w.from.max(w.to - RECENT_MAX_S) as f64;
        let points: Vec<RecentPoint> = r
            .points
            .iter()
            .filter(|p| p.t >= lo && p.t < w.to as f64)
            // The points as `report-v1` names them: the traffic each point
            // has carried since 2026-12-25 is the local read interface's,
            // and stays out of a file that leaves the computer.
            .map(|p| RecentPoint {
                rx_bps: None,
                tx_bps: None,
                ..p.clone()
            })
            .collect();
        (!points.is_empty()).then(|| Recent {
            bucket_s: r.bucket_s.round().clamp(1.0, 3600.0) as u32,
            points,
        })
    });
    Report {
        kind: DOC_TYPE.into(),
        v: DOC_VERSION,
        id: inp.id.clone(),
        exported_at: inp.exported_at,
        tz_offset_s: inp.tz_offset_s,
        window: w,
        agent: inp.agent.clone(),
        platform: inp.platform.clone(),
        enrolment: inp.enrolment.clone(),
        support: inp.support.clone(),
        summary: Summary {
            network: here.map(|n| n.id.clone()),
            fault,
            customer: said.customer,
            headline: said.headline,
            evidence: said.evidence,
            check: said.check,
            ask: said.ask,
            caveats: said.caveats,
            figures,
        },
        now: inp.now.clone(),
        networks,
        minutes,
        events,
        tests,
        recent,
    }
}

// ------------------------------------------------------------ the file

/// `rp_` and 32 lowercase hex digits.
pub fn valid_id(s: &str) -> bool {
    s.len() == 35
        && s.starts_with("rp_")
        && s[3..]
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// A fresh random id: for referring to the file in a conversation, never a
/// device identity.
pub fn new_id() -> String {
    let mut random = [0u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut random);
    format!("rp_{}", hex::encode(random))
}

/// Whether a document is one this app writes and reads: the type and the
/// version, the id, a window of 1, 6 or 24 hours ending at the export
/// minute, the summary naming a network the file lists, and every minute,
/// check and point inside the window.
pub fn validate(r: &Report) -> Result<(), String> {
    if r.kind != DOC_TYPE {
        return Err("This is not a HopSense report file.".into());
    }
    if r.v != DOC_VERSION {
        return Err(format!(
            "This report file is version {}; this app reads version {DOC_VERSION}.",
            r.v
        ));
    }
    let invalid = |what: &str| format!("This report file is invalid: {what}.");
    if !valid_id(&r.id) {
        return Err(invalid("its id"));
    }
    let w = r.window;
    if !HOURS.contains(&w.hours) || w.from <= 0 || w.to - w.from != i64::from(w.hours) * 3600 {
        return Err(invalid("its window"));
    }
    if r.exported_at < w.to || r.exported_at >= w.to + 60 {
        return Err(invalid("its export time"));
    }
    if r.tz_offset_s.unsigned_abs() > 14 * 3600 {
        return Err(invalid("its time zone"));
    }
    match &r.summary.network {
        Some(id) if !r.networks.iter().any(|n| &n.id == id) => {
            return Err(invalid("the network its summary reads"));
        }
        None if !r.networks.is_empty() => {
            return Err(invalid("the network its summary reads"));
        }
        _ => {}
    }
    if r.minutes.iter().any(|m| m.ts < w.from || m.ts >= w.to)
        || r.tests.iter().any(|t| t.ts < w.from || t.ts >= w.to)
        || r.events.iter().any(|e| !overlaps(e, w.from, w.to))
    {
        return Err(invalid("a record outside its window"));
    }
    if let Some(recent) = &r.recent
        && recent
            .points
            .iter()
            .any(|p| !(p.t >= w.from as f64 && p.t < w.to as f64))
    {
        return Err(invalid("a point outside its window"));
    }
    if r.minutes
        .iter()
        .any(|m| m.network.as_ref().is_some_and(|n| n.gateway.is_some()))
        || r.tests.iter().any(|t| t.network.gateway.is_some())
    {
        return Err(invalid("a LAN gateway's address"));
    }
    // The support report inside, checked for its shape. Its own clock is
    // the reference, so a file saved a week ago still reads.
    if let Some(s) = &r.support {
        s.validate(s.created_at)
            .map_err(|_| invalid("the support report inside it"))?;
    }
    Ok(())
}

/// The file's bytes: the document as compact JSON, gzipped, within both caps.
pub fn encode(r: &Report) -> Result<Vec<u8>, String> {
    validate(r)?;
    let json = serde_json::to_vec(r).map_err(|_| "Cannot encode the report file.")?;
    if json.len() > MAX_BYTES {
        return Err("This report is larger than 32 MiB; choose a shorter window.".into());
    }
    let gz = wire::gzip(&json).map_err(|_| "Cannot compress the report file.")?;
    if gz.len() > MAX_COMPRESSED_BYTES {
        return Err("This report is larger than 8 MiB compressed; choose a shorter window.".into());
    }
    Ok(gz)
}

fn save_error(e: &std::io::Error) -> String {
    if e.kind() == std::io::ErrorKind::AlreadyExists {
        "A file with this name already exists; choose a new file name.".into()
    } else {
        "Cannot save the report here; choose another folder.".into()
    }
}

/// Write the file at `path`, never over an existing one.
pub fn write_gz(r: &Report, path: &Path) -> Result<(), String> {
    let gz = encode(r)?;
    crate::atomic::write(path, &gz, crate::atomic::Claim::Exclusive).map_err(|e| save_error(&e))
}

/// Write the file into `dir` under its default name, `-2`, `-3` … after the
/// minute when a file of that name is already there (two saves in one
/// minute), and say where.
pub fn save_in(r: &Report, dir: &Path) -> Result<PathBuf, String> {
    let gz = encode(r)?;
    let stem = file_stem(r.exported_at, r.tz_offset_s);
    for n in 1..=99 {
        let path = if n == 1 {
            dir.join(format!("{stem}.json.gz"))
        } else {
            dir.join(format!("{stem}-{n}.json.gz"))
        };
        match crate::atomic::write(&path, &gz, crate::atomic::Claim::Exclusive) {
            Ok(()) => return Ok(path),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(save_error(&e)),
        }
    }
    Err("Too many reports were saved this minute; try again in a minute.".into())
}

/// Read a report file, gzipped or not. Both caps are enforced before the
/// JSON is parsed, the type and the version before the rest of it.
pub fn parse(bytes: &[u8]) -> Result<Report, String> {
    let json: Cow<'_, [u8]> = if bytes.starts_with(&[0x1f, 0x8b]) {
        if bytes.len() > MAX_COMPRESSED_BYTES {
            return Err("This file is larger than a report file may be (8 MiB compressed).".into());
        }
        let mut gz = flate2::read::GzDecoder::new(bytes);
        let (raw, over) = wire::read_capped(&mut gz, MAX_BYTES)
            .map_err(|_| "This report file is damaged: it does not decompress.")?;
        if over {
            return Err("This file is larger than a report file may be (32 MiB).".into());
        }
        Cow::Owned(raw)
    } else {
        if bytes.len() > MAX_BYTES {
            return Err("This file is larger than a report file may be (32 MiB).".into());
        }
        Cow::Borrowed(bytes)
    };
    #[derive(Deserialize)]
    struct Head {
        #[serde(rename = "type", default)]
        kind: Option<String>,
        #[serde(default)]
        v: Option<Value>,
    }
    let head: Head =
        serde_json::from_slice(&json).map_err(|_| "This is not a HopSense report file.")?;
    if head.kind.as_deref() != Some(DOC_TYPE) {
        return Err("This is not a HopSense report file.".into());
    }
    if head.v.as_ref().and_then(Value::as_u64) != Some(u64::from(DOC_VERSION)) {
        return Err(format!(
            "This report file is from another version of HopSense; this app reads version {DOC_VERSION}."
        ));
    }
    let r: Report =
        serde_json::from_slice(&json).map_err(|_| "This report file is damaged or incomplete.")?;
    validate(&r)?;
    Ok(r)
}

// ------------------------------------------------------------ gathering

/// The app's own reading at export, as the panel shows it (`view::build`
/// in `panel/src/view.rs`: `headline`, `pillars` and the snapshot's age),
/// from the `live.json` the agent writes and the Reliability the store
/// charges (`Store::reliability`, which the panel reads too). The names and
/// the bands are the contract's: `Responsiveness` where the panel says
/// `Response`, and the score's band words rather than its colours. The
/// panel's test holds this to what it draws.
pub fn now_from_live(live: Option<&Value>, now: f64, reliability: Option<f64>) -> Now {
    let Some(l) = live else {
        return Now {
            state: "unknown".into(),
            headline: "The agent is not running on this machine".into(),
            index: None,
            band: score::band(None).into(),
            pillars: Vec::new(),
            link: None,
        };
    };
    let t = l.get("t").and_then(Value::as_f64).filter(|t| *t > 0.0);
    let stale = t.is_none_or(|t| (now - t).max(0.0) > STALE_AFTER_S);
    let raw_state = l.get("state").and_then(Value::as_str).unwrap_or("");
    let captive = raw_state == "captive";
    let tray = l.get("tray").unwrap_or(&Value::Null);
    let text = |v: &Value, key: &str| -> Option<String> {
        v.get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    let paused = l.get("paused").and_then(Value::as_bool).unwrap_or(false);
    let through_vpn = l.get("vpn").is_some_and(|v| !v.is_null());
    let headline = if stale {
        "The agent has stopped reporting".to_string()
    } else if paused {
        "Paused".to_string()
    } else if let Some(long) = text(tray, "verdict_long") {
        long
    } else {
        let line = text(tray, "verdict").unwrap_or_else(|| {
            match raw_state {
                "local-down" => "Your router is not answering",
                "wan-down" => "No internet",
                "tunnel-down" => crate::vpn::strings().strings.state_tunnel_down.as_str(),
                "no-route" => "No network",
                "captive" => captive_short(),
                "starting" | "" => "Starting up",
                _ => "Measuring",
            }
            .to_string()
        });
        if through_vpn && raw_state != "tunnel-down" {
            format!("{line}{}", crate::vpn::strings().strings.band_suffix)
        } else {
            line
        }
    };
    let index = if stale || captive {
        None
    } else {
        tray.get("index").and_then(Value::as_i64)
    };
    let number =
        |v: &Value, key: &str| v.get(key).and_then(Value::as_f64).filter(|x| x.is_finite());
    let resp = number(l, "scored_lag")
        .or_else(|| number(l, "lag"))
        .map(|lag| score::responsiveness(Some(lag)));
    let router_refused = tray.get("router_blocked").is_some_and(|v| !v.is_null());
    let rel = if captive || router_refused {
        None
    } else {
        reliability
    };
    let spd = l.get("content").and_then(|c| number(c, "score"));
    let pillar = |name: &str, v: Option<f64>| Pillar {
        name: name.into(),
        value: v.map(|x| x.round() as i64),
        band: score::band(v).into(),
    };
    let link = if stale {
        None
    } else {
        l.get("link")
            .and_then(|v| serde_json::from_value::<Link>(v.clone()).ok())
            .map(|link| NowLink {
                kind: link.kind,
                rssi_dbm: link.rssi_dbm,
                band_mhz: link.band_mhz,
                tx_rate_mbps: link.tx_rate_mbps,
            })
    };
    Now {
        state: if raw_state.is_empty() {
            "starting".into()
        } else {
            raw_state.into()
        },
        headline,
        index,
        band: score::band(index.map(|i| i as f64)).into(),
        pillars: vec![
            pillar("Responsiveness", resp),
            pillar("Reliability", rel),
            pillar("Speed", spd),
        ],
        link,
    }
}

/// `verdict.json`'s short line for a sign-in page, which the panel shows
/// for a snapshot that carries no sentence of its own.
fn captive_short() -> &'static str {
    static SHORT: OnceLock<String> = OnceLock::new();
    SHORT.get_or_init(|| {
        #[derive(Deserialize)]
        struct Short {
            captive: String,
        }
        #[derive(Deserialize)]
        struct Spec {
            sentences_short: Short,
        }
        serde_json::from_str::<Spec>(include_str!("../../spec/verdict.json"))
            .expect("spec/verdict.json parses")
            .sentences_short
            .captive
    })
}

/// The provider's name when `live.json` says this device is enrolled, as
/// the panel reads it; `None` when it is not, or no name is known. Never an
/// id or a link.
pub fn enrolment_from_live(live: Option<&Value>) -> Option<Enrolment> {
    let l = live?;
    let flag = |section: &str| {
        l.get(section)
            .and_then(|s| s.get("enrolled"))
            .and_then(Value::as_bool)
            .unwrap_or(false)
    };
    if !(flag("upload") || flag("tray")) {
        return None;
    }
    let name: String = l
        .get("tray")?
        .get("tenant")?
        .as_str()?
        .chars()
        .filter(|c| !c.is_control())
        .take(PROVIDER_MAX_CHARS)
        .collect();
    let name = name.trim();
    (!name.is_empty()).then(|| Enrolment {
        provider: name.to_string(),
    })
}

fn read_json(path: &Path, max: usize) -> Option<Value> {
    let (raw, _) = support::read_file(path, max, false).ok()?;
    serde_json::from_slice(&raw).ok()
}

/// The agent's `live.json`, through the same door and cap as [`gather`]:
/// `Ok(None)` when there is none, and an error in words when there is one
/// that cannot be read or is not JSON, which a reader saying "the agent is
/// not running" would get wrong (`hopsense-agent mcp`).
pub fn read_live(state_dir: &Path) -> Result<Option<Value>, String> {
    let path = crate::statedir::live_dir(state_dir).join(crate::statedir::LIVE_FILE);
    match support::read_file(&path, LIVE_MAX_BYTES, false) {
        Err("missing") => Ok(None),
        Err(_) => Err("The agent's live snapshot is there but cannot be read.".into()),
        Ok((raw, _)) => serde_json::from_slice(&raw)
            .map(Some)
            .map_err(|_| "The agent's live snapshot is there but is not valid JSON.".into()),
    }
}

/// The agent's database, only if it is there and is a regular file: never
/// created here and never reached through a link (`Store::open_existing`,
/// which also reads through a linked folder on the way, 2026-09-29).
fn open_history(path: &Path) -> Result<Option<Store>, String> {
    match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err("Cannot read the local history.".into()),
        Ok(m) if !m.file_type().is_file() => {
            Err("The local history is not a regular file, so it was not read.".into())
        }
        Ok(_) => Store::open_existing(path)
            .map(Some)
            .map_err(|_| "Cannot read the local history.".into()),
    }
}

/// The operating system as the file names it.
fn os_name() -> &'static str {
    match std::env::consts::OS {
        "macos" => "macos",
        "windows" => "windows",
        _ => "linux",
    }
}

/// Everything a report file of the last `hours` is built from, read out of
/// the agent's state directory: the window's minute rows and the day's
/// before it (for public addresses), the events that overlap it and the
/// checks in it from `history.db`; the five-second points from
/// `recent.json`; the app's reading now and the provider's name from
/// `live.json`, both where [`crate::statedir::live_dir`] says. Nothing is
/// created: a directory with no agent in it gives a file that says too
/// little was measured.
pub fn gather(
    state_dir: &Path,
    hours: u32,
    now: i64,
    tz_offset_s: i32,
    version: &str,
    brand: &str,
    support: Option<support::Report>,
) -> Result<Inputs, String> {
    if !HOURS.contains(&hours) {
        return Err("Choose 1, 6 or 24 hours.".into());
    }
    let store = open_history(&state_dir.join("history.db"))?;
    gather_from(
        store.as_ref(),
        state_dir,
        hours,
        now,
        tz_offset_s,
        version,
        brand,
        support,
    )
}

/// [`gather`] over a history the caller opened, or none: for a reader that
/// must not write even what [`Store::open_existing`] may (a checkpoint, when
/// it is the last connection to close), and so opens it with
/// [`Store::open_read_only`] (`hopsense-agent mcp`). The rest is read from
/// `state_dir` as `gather` reads it.
#[allow(clippy::too_many_arguments)]
pub fn gather_from(
    store: Option<&Store>,
    state_dir: &Path,
    hours: u32,
    now: i64,
    tz_offset_s: i32,
    version: &str,
    brand: &str,
    support: Option<support::Report>,
) -> Result<Inputs, String> {
    if !HOURS.contains(&hours) {
        return Err("Choose 1, 6 or 24 hours.".into());
    }
    let w = window_of(now, hours);
    let read_error = |_| "Cannot read the local history.".to_string();
    let (minutes, earlier_minutes, events, tests, reliability) = match store {
        None => (Vec::new(), Vec::new(), Vec::new(), Vec::new(), None),
        Some(store) => (
            store.minutes_between(w.from, w.to).map_err(read_error)?,
            store
                .public_minutes_between(w.from - PUBLIC_LOOKBACK_S, w.from)
                .map_err(read_error)?,
            store
                .events_between(w.from, w.to, EVENTS_MAX)
                .map_err(read_error)?
                .into_iter()
                .map(ReportEvent::from)
                .collect(),
            store.tests_between(w.from, w.to).map_err(read_error)?,
            store.reliability(now as f64).ok().and_then(|r| r.score),
        ),
    };
    let live_dir = crate::statedir::live_dir(state_dir);
    let live = read_json(&live_dir.join(crate::statedir::LIVE_FILE), LIVE_MAX_BYTES);
    let recent = read_json(
        &live_dir.join(crate::statedir::RECENT_FILE),
        RECENT_MAX_BYTES,
    )
    .and_then(|v| serde_json::from_value::<RecentFile>(v).ok())
    .map(|f| RecentIn {
        bucket_s: f.bucket_s,
        points: f.points,
    });
    Ok(Inputs {
        id: new_id(),
        exported_at: now,
        tz_offset_s,
        hours,
        agent: AgentInfo {
            version: version.into(),
            protocol: crate::PROTOCOL_VERSION,
            spec: crate::SPEC_VERSION.into(),
            brand: brand.into(),
        },
        platform: PlatformInfo {
            os: os_name().into(),
            os_version: crate::platform::os_version(),
            arch: std::env::consts::ARCH.into(),
        },
        enrolment: enrolment_from_live(live.as_ref()),
        support,
        now: now_from_live(live.as_ref(), now as f64, reliability),
        minutes,
        earlier_minutes,
        events,
        tests,
        recent,
    })
}

#[cfg(test)]
mod tests;
