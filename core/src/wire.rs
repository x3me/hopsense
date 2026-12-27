//! Protocol v1 on the wire (`spec/protocol-v1.md`): the record types, the
//! probe configuration a sink hands down, request signing, and the client.
//!
//! The client only ever opens outbound HTTPS connections and never listens.

use std::collections::{BTreeMap, HashMap};
use std::io::{Read, Write};
use std::net::IpAddr;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use flate2::Compression;
use flate2::write::GzEncoder;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::bench::Kind;
use crate::identity::Identity;
use crate::{PROTOCOL_VERSION, SPEC_VERSION};

/// Signing prefix, protocol v1.
pub const SIGNING_PREFIX: &str = "hopsense-v1";

// --------------------------------------------------------------- probe config

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct InstrumentCfg {
    pub key: String,
    pub kind: Kind,
    /// The address or name probed. Empty, and absent on the wire, for a
    /// `dns-common` instrument, whose targets are the system's resolvers
    /// (`design/dns.md`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub target: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    /// The name presented in the TLS handshake of a `quic` instrument.
    /// Absent, the target itself is presented (an IP literal is a valid
    /// server name). Ignored by the other kinds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sni: Option<String>,
    /// The request path of an `http` instrument, starting with `/`
    /// (`design/dns.md`). Required for that kind, refused
    /// on every other.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Observed, not folded: the instrument runs at full cadence beside the
    /// pool but never competes for a seat, and its minute statistics go to
    /// the row's `observed` map rather than the internet leg. Since
    /// 2026-09-12. A `quic` instrument stays observed: its comparison with
    /// TCP closed on 2026-09-17 with TCP in the pool, to be run again on a
    /// network that treats UDP differently from TCP.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub observed: bool,
}

impl InstrumentCfg {
    pub fn port(&self) -> u16 {
        self.port.unwrap_or(443)
    }
    /// The server name a `quic` instrument presents.
    pub fn sni(&self) -> &str {
        self.sni.as_deref().unwrap_or(&self.target)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GatewayCfg {
    #[serde(default = "default_true")]
    pub icmp: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ContentCheckCfg {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_interval_min")]
    pub interval_min: u64,
    #[serde(default = "default_engine")]
    pub engine: String,
    /// How long each stream of the check aims to spend carrying bytes, in
    /// seconds: every stream is sized from the rate this line last showed
    /// to run about this long, within its floor and its cap
    /// (`content::content_stream_bytes`,
    /// `design/speed-check.md`). The check's data cost is
    /// tuned here rather than in `interval_min`, which stays hourly
    /// (decided 2026-09-21). A smaller target sends less, down to
    /// [`crate::content::CONTENT_STREAM_FLOOR`] a stream. **Zero turns
    /// nothing off**: it leaves every stream at its cap, the most data a
    /// check can send.
    #[serde(default = "default_sustain_target_s")]
    pub sustain_target_s: f64,
}

fn default_sustain_target_s() -> f64 {
    crate::content::CONTENT_TARGET_S
}

fn default_interval_min() -> u64 {
    60
}
fn default_engine() -> String {
    "cloudflare".into()
}

/// The per-tenant probe configuration. Delivered at enrolment and refreshed
/// on ingest responses; nothing in the agent hard-codes a tenant's targets.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProbeConfig {
    pub version: u64,
    #[serde(default = "default_probe_interval")]
    pub probe_interval_ms: u64,
    #[serde(default = "default_gateway")]
    pub gateway: GatewayCfg,
    #[serde(default, deserialize_with = "lenient_instruments")]
    pub edge: Vec<InstrumentCfg>,
    #[serde(deserialize_with = "lenient_instruments")]
    pub internet: Vec<InstrumentCfg>,
    #[serde(default = "default_content_check")]
    pub content_check: ContentCheckCfg,
    #[serde(default = "default_upload_interval")]
    pub upload_interval_s: u64,
    /// The measurement modules the sink switched on for this machine
    /// (2026-12-09): checks built into the agent that the sink switches on
    /// per tenant, cohort or machine, never touching the index.
    /// Additive: absent from older sinks and when none is on, and never
    /// serialised empty, so a config without modules reads as before.
    #[serde(default, skip_serializing_if = "Modules::is_empty")]
    pub modules: Modules,
    /// What the minute row may say of the DNS server each DNS instrument
    /// asked (2026-12-10, `design/dns.md`): `whose`
    /// says whose server it was and whether it changed within the minute,
    /// `address` says its address too. A sink sends `address` to an ISP's
    /// machines and `whose` to a hosted home's. Absent, the row says
    /// nothing: a sink from before this refuses a word in `observed`, so
    /// the agent waits to hear that its sink reads them. A word this build
    /// does not know says nothing too, rather than failing the
    /// configuration. Additive; never serialised absent.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient_dns_server"
    )]
    pub dns_server: Option<crate::probe::dns_server::Say>,
}

/// `dns_server` as it arrives: a known word, or `None` for null, a word
/// this build does not know, or anything that is not a string.
fn lenient_dns_server<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<crate::probe::dns_server::Say>, D::Error> {
    let v = serde_json::Value::deserialize(d)?;
    Ok(v.as_str()
        .and_then(crate::probe::dns_server::Say::from_wire))
}

fn default_probe_interval() -> u64 {
    500
}

/// One entry of an instrument list as it arrives: either a kind this build
/// knows, or anything else with a `kind` string, which is skipped. The
/// untagged order matters: an entry of a *known* kind that fails to parse
/// lands in `Unknown` too, and is turned back into the error it deserves,
/// so a malformed `tcp` entry still fails the response and the agent keeps
/// its current configuration.
#[derive(Deserialize)]
#[serde(untagged)]
enum WireInstrument {
    Known(InstrumentCfg),
    Unknown { kind: String },
}

/// Deserialise an instrument list, keeping the kinds this build knows and
/// skipping the rest with one log line each. A sink may serve a kind newer
/// than the agent (protocol-v1.md, `kind`): the response as a whole must
/// still parse, or an agent one release behind its sink would fail every
/// enrol and ingest response until it was upgraded.
fn lenient_instruments<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Vec<InstrumentCfg>, D::Error> {
    let entries: Vec<WireInstrument> = Vec::deserialize(d)?;
    let mut out = Vec::with_capacity(entries.len());
    for entry in entries {
        match entry {
            // `target` has a default so a `dns-common` entry may omit it;
            // for every other kind an entry without one is as malformed as
            // it was before the default existed.
            WireInstrument::Known(cfg) if cfg.target.is_empty() && cfg.kind != Kind::DnsCommon => {
                return Err(serde::de::Error::custom(format!(
                    "instrument entry of kind {:?} is malformed: no target",
                    cfg.kind.wire_name()
                )));
            }
            WireInstrument::Known(cfg) => out.push(cfg),
            WireInstrument::Unknown { kind } if Kind::from_wire(&kind).is_some() => {
                return Err(serde::de::Error::custom(format!(
                    "instrument entry of kind {kind:?} is malformed"
                )));
            }
            WireInstrument::Unknown { kind } => {
                log::warn!(
                    "probe config: skipping an instrument of kind {kind:?}, which this agent does not know (it knows {}); a newer agent would run it",
                    Kind::ALL.map(Kind::wire_name).join(", ")
                );
            }
        }
    }
    Ok(out)
}
fn default_gateway() -> GatewayCfg {
    GatewayCfg { icmp: true }
}
fn default_content_check() -> ContentCheckCfg {
    ContentCheckCfg {
        enabled: true,
        interval_min: 60,
        sustain_target_s: crate::content::CONTENT_TARGET_S,
        engine: "cloudflare".into(),
    }
}
fn default_upload_interval() -> u64 {
    60
}

/// The module names and versions this agent runs, sent in every upload's
/// envelope (`modules`): a sink serves a machine only the modules it
/// advertises, as it serves only the instrument kinds an agent parses.
///
/// `capacity@2` (decided 2026-12-10) is
/// `capacity@1` with wider bounds: `run_mb` to 1000 and `daily_mb` to
/// 10000. Agents up to 0.1.87 run only `@1` and refuse the whole
/// configuration over a section past 100 and 1000, so a sink serves the
/// wider bounds only to an agent that names `@2`. This agent names both:
/// every `@1` section is a valid `@2` one, so a sink that knows only `@1`
/// still serves it.
///
/// `trace@1` (2026-12-13) is
/// the path to the targets the pool already probes, hop by hop, on Linux.
///
/// `kicks@1` (2026-12-25, `design/wifi-drops.md`) is who ended a Wi-Fi
/// association and the 802.11 reason code, on Linux: it runs on every
/// install by default, and its section only opens the upload gate for the
/// `cause` on the `roam` and `disassociate` events.
///
/// `peak@1` (2026-12-25, `design/modules.md`) is the peak speed test a
/// person presses for, on every platform: its section only opens the upload
/// gate for its results.
///
/// `capacity@3` (2026-12-25, `design/modules.md`) is `capacity@2` with a
/// one-shot run beside the schedule ([`CapacityOnce`]): a sink serves
/// `once` only to an agent that names `@3`, so an older one is never handed
/// a run it would take for nothing.
pub const MODULES_SUPPORTED: &[&str] = &[
    "peak@1",
    "kicks@1",
    "capacity@1",
    "capacity@2",
    "capacity@3",
    "trace@1",
];

/// The probe configuration's `modules` section: one entry per module this
/// build knows. A module it does not know is ignored, not refused, so an
/// agent one release behind its sink still takes the rest of the config.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Modules {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capacity: Option<CapacityCfg>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trace: Option<TraceCfg>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kicks: Option<KicksCfg>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peak: Option<PeakCfg>,
}

impl Modules {
    pub fn is_empty(&self) -> bool {
        self.capacity.is_none()
            && self.trace.is_none()
            && self.kicks.is_none()
            && self.peak.is_none()
    }
}

/// The `peak` module's section (`peak@1`, 2026-12-25): the sink asks for
/// the peak tests a person runs. It sets nothing: a test runs only when
/// pressed, within the caps compiled in (`crate::peak`), and the section is
/// what lets its results leave once the person has said yes
/// (`modules::decide`'s upload gate).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeakCfg {
    pub enabled: bool,
}

/// The `kicks` module's section (`kicks@1`, 2026-12-25): the sink asks for
/// the Wi-Fi drop reasons. It has nothing to set: the module runs on its
/// own default, and the section is what lets its `cause` leave
/// (`modules::decide`'s upload gate).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KicksCfg {
    pub enabled: bool,
}

/// The named destinations a trace may follow (`trace@1`): the pool's
/// Cloudflare anchor and its Google target, each at the address the pool
/// already probes it at, never a name or an address a sink hands down.
pub const TRACE_TARGETS: &[&str] = &["cloudflare", "google"];
/// The least and the most `every_min` a trace section may set: no more
/// often than every five minutes, and at least as often as a kept trace
/// is refreshed (six hours).
pub const TRACE_EVERY_MIN_MIN: u32 = 5;
pub const TRACE_EVERY_MIN_MAX: u32 = 360;

/// The `trace` module (`trace@1`, 2026-12-13): the path to each of `targets`,
/// every `every_min` minutes, kept and sent only when it differs from the
/// last one kept, or six hours after it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TraceCfg {
    pub enabled: bool,
    pub every_min: u32,
    /// Names from [`TRACE_TARGETS`].
    pub targets: Vec<String>,
}

impl TraceCfg {
    /// The bounds a sink cannot widen: every 5 to 360 minutes, to one or
    /// both named targets, each once.
    fn validate(&self) -> Result<(), String> {
        if !(TRACE_EVERY_MIN_MIN..=TRACE_EVERY_MIN_MAX).contains(&self.every_min) {
            return Err(format!(
                "trace: every_min {} outside {TRACE_EVERY_MIN_MIN}..={TRACE_EVERY_MIN_MAX}",
                self.every_min
            ));
        }
        if self.targets.is_empty() {
            return Err("trace: no targets".into());
        }
        if let Some(t) = self
            .targets
            .iter()
            .find(|t| !TRACE_TARGETS.contains(&t.as_str()))
        {
            return Err(format!(
                "trace: target {t:?} is not one of {TRACE_TARGETS:?}"
            ));
        }
        if repeats(&self.targets) {
            return Err(format!("trace: targets {:?} name one twice", self.targets));
        }
        Ok(())
    }
}

/// The most `run_mb` a section may set (`capacity@2`): about 1 GB a run,
/// so a run's parts last long enough to leave TCP's ramp at a gigabit.
pub const CAPACITY_RUN_MB_MAX: u32 = 1000;
/// The most `daily_mb` a section may set (`capacity@2`): eight runs of
/// 1 GB a day, with room.
pub const CAPACITY_DAILY_MB_MAX: u32 = 10_000;

/// The named destinations a capacity run may use: compiled into the agent
/// and declared in EGRESS.md, never a URL a sink hands down.
pub const CAPACITY_TARGETS: &[&str] = &["cloudflare"];

/// The most a one-shot's `until` may lie ahead of this agent's clock
/// (`capacity@3`). A sink sets it at most an hour after its own clock, so
/// one further ahead is a fault or a clock far off, and is ignored rather
/// than run.
pub const CAPACITY_ONCE_AHEAD_MAX_S: i64 = 3600;
/// The longest one-shot `id` (`capacity@3`).
pub const CAPACITY_ONCE_ID_MAX: usize = 32;

/// A one-shot capacity run (`capacity@3`, 2026-12-25, `design/modules.md`):
/// the sink asks for one run now, beside the schedule. The agent runs it
/// once, as soon as the module's guards allow, only while its clock is
/// before `until` and no more than [`CAPACITY_ONCE_AHEAD_MAX_S`] before
/// it, and never again under the same `id`, whether or not it reaches its
/// sink again. Each part of that run carries the `id`
/// ([`ModuleRecord::once`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapacityOnce {
    /// A short token: 1 to [`CAPACITY_ONCE_ID_MAX`] of `A-Z a-z 0-9 _ -`.
    pub id: String,
    /// Unix seconds: past it, the one-shot is ignored.
    pub until: i64,
}

impl CapacityOnce {
    /// The shape a sink cannot widen: a short token and a time after 1970.
    /// Whether it is due is a question of the clock ([`Self::live`]), never
    /// of the configuration's validity.
    fn validate(&self) -> Result<(), String> {
        if !once_id_ok(&self.id) {
            return Err(format!(
                "capacity: once id {:?} is not 1..={CAPACITY_ONCE_ID_MAX} of A-Z a-z 0-9 _ -",
                self.id
            ));
        }
        if self.until <= 0 {
            return Err(format!("capacity: once until {} is not a time", self.until));
        }
        Ok(())
    }

    /// Whether it may run at `now` (Unix seconds): before `until`, and no
    /// more than [`CAPACITY_ONCE_AHEAD_MAX_S`] before it.
    pub fn live(&self, now: f64) -> bool {
        let until = self.until as f64;
        now < until && until - now <= CAPACITY_ONCE_AHEAD_MAX_S as f64
    }
}

/// Whether `id` is a one-shot id: 1 to [`CAPACITY_ONCE_ID_MAX`] bytes of
/// `A-Z a-z 0-9 _ -`.
pub fn once_id_ok(id: &str) -> bool {
    (1..=CAPACITY_ONCE_ID_MAX).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// The `capacity` module: timed transfers of `seconds` each, in every
/// `direction` at every `streams` count, every `every_min` minutes inside
/// `window`, at most `run_mb` a run and `daily_mb` a day.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CapacityCfg {
    pub enabled: bool,
    pub every_min: u32,
    /// `"HH:MM-HH:MM"` in the device's local time; may wrap midnight
    /// (`"22:00-06:00"`). Absent: any time of day.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<String>,
    pub direction: Vec<Direction>,
    /// Parallel connections of each run in turn (`[1, 4]`: one run on one
    /// connection, then one on four).
    pub streams: Vec<u8>,
    pub seconds: f64,
    pub run_mb: u32,
    pub daily_mb: u32,
    /// Names from [`CAPACITY_TARGETS`].
    pub targets: Vec<String>,
    /// A one-shot run the sink asks for (`capacity@3`), beside the
    /// schedule, which it leaves as it is. Absent: none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub once: Option<CapacityOnce>,
}

impl CapacityCfg {
    /// The bounds a sink cannot widen: at most 1000 MB a run and 10 GB a
    /// day to a named target, no more often than every quarter of an hour
    /// (`capacity@2`; `@1`, to 0.1.87, held 100 MB and 1 GB).
    fn validate(&self) -> Result<(), String> {
        if self.every_min < 15 {
            return Err(format!(
                "capacity: every_min {} is under 15",
                self.every_min
            ));
        }
        if !(2.0..=30.0).contains(&self.seconds) {
            return Err(format!("capacity: seconds {} outside 2..=30", self.seconds));
        }
        if !(1..=2).contains(&self.streams.len())
            || self.streams.iter().any(|s| !(1..=8).contains(s))
            || repeats(&self.streams)
        {
            return Err(format!(
                "capacity: streams {:?}; one or two different counts, each 1..=8",
                self.streams
            ));
        }
        if !(1..=CAPACITY_RUN_MB_MAX).contains(&self.run_mb) {
            return Err(format!(
                "capacity: run_mb {} outside 1..={CAPACITY_RUN_MB_MAX}",
                self.run_mb
            ));
        }
        if !(1..=CAPACITY_DAILY_MB_MAX).contains(&self.daily_mb) {
            return Err(format!(
                "capacity: daily_mb {} outside 1..={CAPACITY_DAILY_MB_MAX}",
                self.daily_mb
            ));
        }
        if self.targets.is_empty() {
            return Err("capacity: no targets".into());
        }
        if let Some(t) = self
            .targets
            .iter()
            .find(|t| !CAPACITY_TARGETS.contains(&t.as_str()))
        {
            return Err(format!(
                "capacity: target {t:?} is not one of {CAPACITY_TARGETS:?}"
            ));
        }
        if self.direction.is_empty() {
            return Err("capacity: no direction".into());
        }
        if repeats(&self.direction) {
            return Err(format!(
                "capacity: direction {:?} names one twice",
                self.direction
            ));
        }
        if let Some(w) = &self.window {
            match window_minutes(w) {
                None => {
                    return Err(format!("capacity: window {w:?} is not HH:MM-HH:MM"));
                }
                // Empty or the whole day: neither is what a window says.
                Some((start, end)) if start == end => {
                    return Err(format!("capacity: window {w:?} starts where it ends"));
                }
                Some(_) => {}
            }
        }
        if let Some(once) = &self.once {
            once.validate()?;
        }
        Ok(())
    }
}

/// Does any entry appear twice? (A handful of entries: no set needed.)
fn repeats<T: PartialEq>(items: &[T]) -> bool {
    items
        .iter()
        .enumerate()
        .any(|(i, a)| items[i + 1..].contains(a))
}

/// `"HH:MM-HH:MM"` as minutes after local midnight, start and end, each
/// within 00:00–23:59; `None` for any other shape.
pub fn window_minutes(window: &str) -> Option<(u16, u16)> {
    fn hhmm(s: &str) -> Option<u16> {
        let b = s.as_bytes();
        if b.len() != 5 || b[2] != b':' {
            return None;
        }
        let digits = [b[0], b[1], b[3], b[4]];
        if !digits.iter().all(u8::is_ascii_digit) {
            return None;
        }
        let [h1, h2, m1, m2] = digits.map(|d| u16::from(d - b'0'));
        let (h, m) = (h1 * 10 + h2, m1 * 10 + m2);
        (h < 24 && m < 60).then_some(h * 60 + m)
    }
    let (start, end) = window.split_once('-')?;
    Some((hhmm(start)?, hhmm(end)?))
}

/// Which way a capacity run moves its data.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Direction {
    Up,
    Down,
}

impl Default for ProbeConfig {
    /// The reference implementation's pool: the anchor over ICMP and TCP,
    /// a Cloudflare edge and one host outside Cloudflare so a Cloudflare
    /// incident cannot silence the whole pool.
    fn default() -> Self {
        ProbeConfig {
            version: 0,
            probe_interval_ms: 500,
            gateway: GatewayCfg { icmp: true },
            edge: vec![],
            internet: vec![
                InstrumentCfg {
                    sni: None,
                    path: None,
                    observed: false,
                    key: "icmp-anchor".into(),
                    kind: Kind::Icmp,
                    target: "1.1.1.1".into(),
                    port: None,
                },
                InstrumentCfg {
                    sni: None,
                    path: None,
                    observed: false,
                    key: "tcp-anchor".into(),
                    kind: Kind::Tcp,
                    target: "1.1.1.1".into(),
                    port: Some(443),
                },
                InstrumentCfg {
                    sni: None,
                    path: None,
                    observed: false,
                    // Not speed.cloudflare.com since spec 1.3.4
                    // (probe-pool-v1): the speed check's host holds a
                    // per-address quota.
                    key: "tcp-cf".into(),
                    kind: Kind::Tcp,
                    target: "1.0.0.1".into(),
                    port: Some(443),
                },
                InstrumentCfg {
                    sni: None,
                    path: None,
                    observed: false,
                    key: "tcp-google".into(),
                    kind: Kind::Tcp,
                    target: "dns.google".into(),
                    port: Some(443),
                },
            ],
            content_check: default_content_check(),
            upload_interval_s: 60,
            modules: Modules::default(),
            dns_server: None,
        }
    }
}

/// The most instruments a sink may hand down: one probe thread each, so
/// this is also the thread and socket budget a hostile sink can spend.
/// Ten since 2026-09-20 (from eight), because the household default with
/// `dns-common` is nine internet entries: four seated, five observed. An
/// older agent never sees nine, because the sink's version gate strips
/// the kinds it cannot parse before serving.
pub const MAX_INTERNET_INSTRUMENTS: usize = 10;
pub const MAX_EDGE_INSTRUMENTS: usize = 4;
/// Probes per second across every instrument and the gateway, with every
/// instrument seated (the worst case): two a second per instrument at the
/// default interval leaves a wide margin under this.
pub const MAX_PROBES_PER_SECOND: f64 = 40.0;
/// A sink's response body is read up to this and no further.
pub const RESPONSE_CAP_BYTES: usize = 1024 * 1024;

/// An IPv4 address hidden in an IPv6 one (`::ffff:10.0.0.1`) is the IPv4
/// address for every rule below.
pub fn canonical_ip(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => ip,
        },
        v4 => v4,
    }
}

/// Is this address one the bench must never be pointed at?
pub fn is_lan_address(ip: IpAddr) -> bool {
    let ip = canonical_ip(ip);
    match ip {
        IpAddr::V4(v4) => {
            v4.is_private()
                || v4.is_loopback()
                || v4.is_link_local()
                || v4.is_multicast()
                || v4.is_broadcast()
                || v4.is_unspecified()
                || (v4.octets()[0] == 100 && (v4.octets()[1] & 0xc0) == 64) // CGNAT
        }
        IpAddr::V6(v6) => {
            let seg = v6.segments()[0];
            v6.is_loopback()
                || v6.is_multicast()
                || v6.is_unspecified()
                || (seg & 0xfe00) == 0xfc00
                || (seg & 0xffc0) == 0xfe80
        }
    }
}

/// Why an address may not be an internet instrument, or `Ok`.
pub fn vet_internet_address(ip: IpAddr) -> Result<(), &'static str> {
    let ip = canonical_ip(ip);
    match ip {
        IpAddr::V4(v4) => {
            if v4.is_loopback() {
                return Err("loopback");
            }
            if v4.is_private() {
                return Err("private (RFC 1918)");
            }
            if v4.octets()[0] == 100 && (v4.octets()[1] & 0xc0) == 64 {
                return Err("CGNAT (100.64/10)");
            }
            if v4.is_link_local() {
                return Err("link-local");
            }
            if v4.is_multicast() {
                return Err("multicast");
            }
            if v4.is_unspecified() || v4.is_broadcast() {
                return Err("unspecified or broadcast");
            }
        }
        IpAddr::V6(v6) => {
            let seg = v6.segments()[0];
            if v6.is_loopback() {
                return Err("loopback");
            }
            if v6.is_unspecified() {
                return Err("unspecified");
            }
            if v6.is_multicast() {
                return Err("multicast");
            }
            if (seg & 0xfe00) == 0xfc00 {
                return Err("unique local (fc00::/7)");
            }
            if (seg & 0xffc0) == 0xfe80 {
                return Err("link-local");
            }
        }
    }
    Ok(())
}

/// An edge instrument lives inside the ISP's network by definition, so a
/// private address is expected; what it may still not be is this machine
/// or this link.
pub fn vet_edge_address(ip: IpAddr) -> Result<(), &'static str> {
    let ip = canonical_ip(ip);
    match ip {
        IpAddr::V4(v4) => {
            if v4.is_loopback() {
                return Err("loopback");
            }
            if v4.is_link_local() {
                return Err("link-local");
            }
            if v4.is_multicast() {
                return Err("multicast");
            }
            if v4.is_unspecified() || v4.is_broadcast() {
                return Err("unspecified or broadcast");
            }
        }
        IpAddr::V6(v6) => {
            if v6.is_loopback() {
                return Err("loopback");
            }
            if v6.is_unspecified() {
                return Err("unspecified");
            }
            if v6.is_multicast() {
                return Err("multicast");
            }
            if (v6.segments()[0] & 0xffc0) == 0xfe80 {
                return Err("link-local");
            }
        }
    }
    Ok(())
}

/// A resolver: every address a name has, in the order the platform gives
/// them. Injected so vetting is tested without DNS.
pub type Resolver<'a> = dyn Fn(&str) -> std::io::Result<Vec<IpAddr>> + 'a;

/// Whether this machine reaches an address directly on its own network
/// (`platform::on_link` on a real machine). Injected so vetting is tested
/// without a routing table.
pub type OnLink<'a> = dyn Fn(IpAddr) -> bool + 'a;

/// The addresses a config's instruments resolved and passed vetting, by
/// instrument key. The probes are pointed at exactly these addresses, so
/// what was vetted is what is used (no second lookup).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct VettedTargets {
    pub addresses: HashMap<String, Vec<IpAddr>>,
}

impl VettedTargets {
    /// The address to probe for `key`: the first IPv4 if there is one,
    /// else the first address.
    pub fn address(&self, key: &str) -> Option<IpAddr> {
        let list = self.addresses.get(key)?;
        list.iter()
            .find(|a| a.is_ipv4())
            .or_else(|| list.first())
            .copied()
    }
}

impl ProbeConfig {
    /// Probes per second, the sink's formula exactly so both sides refuse
    /// the same configs: the gateway at `1000 / probe_interval_ms`, every
    /// ICMP instrument at the same rate, every TCP instrument at one a
    /// second, all counted as if seated. The default pool is 7/s.
    pub fn probes_per_second(&self) -> f64 {
        let per_icmp = 1000.0 / self.probe_interval_ms.max(1) as f64;
        let mut rate = per_icmp; // the gateway
        for inst in self.internet.iter().chain(self.edge.iter()) {
            rate += match inst.kind {
                Kind::Icmp => per_icmp,
                Kind::Tcp | Kind::Quic => 1.0,
                Kind::Dns => 1.0 / crate::probe::dns::DNS_PROBE_INTERVAL_S,
                Kind::Http => 1.0 / crate::probe::http::HTTP_PROBE_INTERVAL_S,
                Kind::DnsCommon => 1.0 / crate::probe::dns_common::DNS_COMMON_INTERVAL_S,
            };
        }
        rate
    }

    /// Resolve every target and vet every address it has: an internet
    /// instrument may not resolve to anything private, loopback, CGNAT,
    /// link-local, multicast or unspecified (IPv4-mapped IPv6 unwrapped
    /// first); an edge instrument may be private but not loopback or
    /// link-local. One bad address rejects the whole configuration, so a
    /// dual-stack name with one private answer is out. Called at every
    /// rebuild, because answers change.
    pub fn vet(&self, resolve: &Resolver<'_>) -> Result<VettedTargets, String> {
        self.vet_on(resolve, &|_| false)
    }

    /// [`ProbeConfig::vet`], and no address may be one this machine reaches
    /// directly on its own network (`on_link`): a private edge target is
    /// allowed for an ISP's own network beyond the router, never for a
    /// neighbour on the subscriber's (security review S12). The answer
    /// changes with the network, so it is asked at every rebuild, which a
    /// change of network makes.
    pub fn vet_on(
        &self,
        resolve: &Resolver<'_>,
        on_link: &OnLink<'_>,
    ) -> Result<VettedTargets, String> {
        self.validate()?;
        let mut out = VettedTargets::default();
        for (inst, edge) in self
            .internet
            .iter()
            .map(|i| (i, false))
            .chain(self.edge.iter().map(|i| (i, true)))
        {
            // A zone is looked up afresh on every sample and never
            // connected to: there is no address to vet, and resolving the
            // apex here would only warm a cache the instrument avoids. A
            // `dns-common` instrument's targets are the system's resolvers,
            // read on the device.
            if inst.kind.unaddressed() {
                continue;
            }
            let addrs = if let Ok(ip) = inst.target.parse::<IpAddr>() {
                vec![ip]
            } else {
                resolve(&inst.target).map_err(|e| {
                    format!(
                        "instrument {}: {} does not resolve: {e}",
                        inst.key, inst.target
                    )
                })?
            };
            if addrs.is_empty() {
                return Err(format!(
                    "instrument {}: {} resolves to nothing",
                    inst.key, inst.target
                ));
            }
            for ip in &addrs {
                let verdict = if edge {
                    vet_edge_address(*ip)
                } else {
                    vet_internet_address(*ip)
                };
                if let Err(why) = verdict {
                    return Err(format!(
                        "instrument {}: {} resolves to {ip}, which is {why}",
                        inst.key, inst.target
                    ));
                }
                if on_link(*ip) {
                    return Err(format!(
                        "instrument {}: {} resolves to {ip}, which this machine reaches directly on its own network",
                        inst.key, inst.target
                    ));
                }
            }
            out.addresses.insert(
                inst.key.clone(),
                addrs.into_iter().map(canonical_ip).collect(),
            );
        }
        Ok(out)
    }

    /// The protocol's acceptance rules. A config that fails is not applied
    /// and the previous one is kept.
    pub fn validate(&self) -> Result<(), String> {
        if !(200..=2000).contains(&self.probe_interval_ms) {
            return Err(format!(
                "probe_interval_ms {} outside 200..=2000",
                self.probe_interval_ms
            ));
        }
        if !self.internet.iter().any(|i| !i.observed) {
            return Err("internet pool is empty".into());
        }
        for inst in self.internet.iter().chain(self.edge.iter()) {
            if inst.kind == Kind::Quic && !inst.observed {
                return Err(format!(
                    "quic instrument {} must be observed (observed: true) until the comparison is decided",
                    inst.key
                ));
            }
            if inst.kind.observed_only() && !inst.observed {
                return Err(format!(
                    "{} instrument {} must be observed (observed: true): it measures a service, not the internet leg",
                    inst.kind.wire_name(),
                    inst.key
                ));
            }
            match inst.kind {
                Kind::Dns => {
                    crate::probe::dns::valid_zone(&inst.target).map_err(|why| {
                        format!("dns instrument {}: zone {:?}: {why}", inst.key, inst.target)
                    })?;
                    if inst.port.is_some() || inst.sni.is_some() || inst.path.is_some() {
                        return Err(format!(
                            "dns instrument {} carries no port, sni or path",
                            inst.key
                        ));
                    }
                }
                Kind::DnsCommon => {
                    if !inst.target.is_empty() {
                        return Err(format!(
                            "dns-common instrument {}: no target; the resolvers are the system's",
                            inst.key
                        ));
                    }
                    if inst.port.is_some() || inst.sni.is_some() || inst.path.is_some() {
                        return Err(format!(
                            "dns-common instrument {} carries no port, sni or path",
                            inst.key
                        ));
                    }
                }
                Kind::Http => {
                    let path = inst
                        .path
                        .as_deref()
                        .ok_or_else(|| format!("http instrument {} needs a path", inst.key))?;
                    crate::probe::http::valid_path(path)
                        .map_err(|why| format!("http instrument {}: {why}", inst.key))?;
                    if inst.target.parse::<IpAddr>().is_ok() {
                        return Err(format!(
                            "http instrument {}: the target is the host name the certificate is for, not an address",
                            inst.key
                        ));
                    }
                    if inst.sni.is_some() {
                        return Err(format!(
                            "http instrument {}: the host name is the target; no sni",
                            inst.key
                        ));
                    }
                }
                _ => {
                    if inst.path.is_some() {
                        return Err(format!(
                            "instrument {}: path is only for http instruments",
                            inst.key
                        ));
                    }
                }
            }
            // What EGRESS.md declares, and nothing a sink can widen: a TCP,
            // QUIC or HTTP instrument opens port 443 and no other (security
            // review S12; HTTP added 2026-12-05).
            if matches!(inst.kind, Kind::Tcp | Kind::Quic | Kind::Http) && inst.port() != 443 {
                return Err(format!(
                    "instrument {}: port {}; a tcp, quic or http instrument probes port 443 only",
                    inst.key,
                    inst.port()
                ));
            }
            if let Some(sni) = &inst.sni {
                if sni.is_empty() || sni.len() > 253 || sni.chars().any(|c| c.is_whitespace()) {
                    return Err(format!(
                        "instrument {}: sni {sni:?} is not a host name",
                        inst.key
                    ));
                }
            }
        }
        if let Some(inst) = self.edge.iter().find(|i| i.observed) {
            return Err(format!(
                "edge instrument {} cannot be observed: the edge leg has no bench",
                inst.key
            ));
        }
        if self.internet.len() > MAX_INTERNET_INSTRUMENTS {
            return Err(format!(
                "{} internet instruments, at most {MAX_INTERNET_INSTRUMENTS}",
                self.internet.len()
            ));
        }
        if self.edge.len() > MAX_EDGE_INSTRUMENTS {
            return Err(format!(
                "{} edge instruments, at most {MAX_EDGE_INSTRUMENTS}",
                self.edge.len()
            ));
        }
        let mut keys = std::collections::HashSet::new();
        for inst in self.internet.iter().chain(self.edge.iter()) {
            if inst.key.is_empty() || (inst.target.is_empty() && inst.kind != Kind::DnsCommon) {
                return Err("instrument with empty key or target".into());
            }
            if !keys.insert(inst.key.as_str()) {
                return Err(format!("duplicate instrument key {}", inst.key));
            }
        }
        for inst in &self.internet {
            if let Ok(ip) = inst.target.parse::<IpAddr>() {
                if is_lan_address(ip) {
                    return Err(format!(
                        "internet instrument {} points at a LAN address",
                        inst.key
                    ));
                }
            }
        }
        let rate = self.probes_per_second();
        if rate > MAX_PROBES_PER_SECOND {
            return Err(format!(
                "{rate:.1} probes a second with every instrument seated, at most {MAX_PROBES_PER_SECOND}"
            ));
        }
        if self.upload_interval_s < 10 || self.upload_interval_s > 3600 {
            return Err(format!(
                "upload_interval_s {} outside 10..=3600",
                self.upload_interval_s
            ));
        }
        if let Some(cap) = &self.modules.capacity {
            cap.validate()?;
        }
        if let Some(trace) = &self.modules.trace {
            trace.validate()?;
        }
        Ok(())
    }

    /// The same probes, whatever the `version` and `modules`: a config that
    /// changed only those reconfigures the modules without rebuilding the
    /// probes, because a rebuild is a seam
    /// (`design/unwatched-time.md`). Every field is named, so a
    /// field added to the config cannot be left out of the comparison.
    pub fn same_probes(&self, other: &ProbeConfig) -> bool {
        let ProbeConfig {
            version: _,
            probe_interval_ms,
            gateway,
            edge,
            internet,
            content_check,
            upload_interval_s,
            modules: _,
            dns_server: _,
        } = self;
        *probe_interval_ms == other.probe_interval_ms
            && *gateway == other.gateway
            && *edge == other.edge
            && *internet == other.internet
            && *content_check == other.content_check
            && *upload_interval_s == other.upload_interval_s
    }
}

// ------------------------------------------------------------------ records

/// Wi-Fi state where the platform gives it without a location permission.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Link {
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rssi_dbm: Option<i32>,
    /// The noise floor in dBm (macOS only for now): with `rssi_dbm` it is
    /// the SNR, which is what macOS offers in place of the Wi-Fi retry
    /// counters Windows and Linux expose. Optional; absent elsewhere.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub noise_dbm: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub band_mhz: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width_mhz: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tx_rate_mbps: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rx_rate_mbps: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phy: Option<String>,
    /// Airtime health over the minute, in percent of the frames the radio
    /// transmitted (Windows only for now): retransmissions, frames the
    /// access point never acknowledged, and frames that arrived corrupt.
    /// Absent where the platform has no counters, and for the minute
    /// after an adapter reset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_pct: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ack_failure_pct: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fcs_error_pct: Option<f64>,
    /// The air around the link, read once a minute where the platform gives
    /// it without a permission prompt (Linux, 2026-09-24). Observed, not
    /// shown, until a week of it sets the thresholds of a "busy channel"
    /// mark.
    /// `ap_load_pct`: the access point's own report of how busy its channel
    /// is (802.11 BSS Load, x/255 as a percentage); `ap_stations`: its
    /// client count. Absent when the access point does not advertise it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ap_load_pct: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ap_stations: Option<u32>,
    /// Other access points heard on our frequency, not counting our own
    /// access point's other networks, and the strongest of them on the
    /// 0–100 signal scale NetworkManager reports. From its cached list: the
    /// agent never scans.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub co_channel_aps: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub co_channel_best_pct: Option<u32>,
}

impl Link {
    pub fn of_kind(kind: &str) -> Link {
        Link {
            kind: kind.into(),
            rssi_dbm: None,
            noise_dbm: None,
            band_mhz: None,
            width_mhz: None,
            tx_rate_mbps: None,
            rx_rate_mbps: None,
            phy: None,
            retry_pct: None,
            ack_failure_pct: None,
            fcs_error_pct: None,
            ap_load_pct: None,
            ap_stations: None,
            co_channel_aps: None,
            co_channel_best_pct: None,
        }
    }
    pub fn other() -> Link {
        Link::of_kind("other")
    }
}

/// What the gateway address says about the network: a private router, a
/// phone or laptop sharing its connection, or a public address. Exactly the
/// wire's three values; "unknown" is `network: null` on the row, never a
/// fourth variant.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NetworkKind {
    Private,
    Tether,
    Public,
}

impl NetworkKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            NetworkKind::Private => "private",
            NetworkKind::Tether => "tether",
            NetworkKind::Public => "public",
        }
    }
}

/// What the internet sees, from the agent's own trace fetch on the host
/// the content check already contacts. Display only: the sink decides
/// on-net and tenant scoping from the source address it observed itself,
/// never from anything the client reports. Parser and reasoning in
/// [`crate::trace`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PublicAddr {
    pub ip: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub country: Option<String>,
    /// Cloudflare's datacentre, which is provenance, not a location.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub colo: Option<String>,
}

/// The probes' routes leave through a tunnel (`crate::vpn`,
/// `design/vpn.md`). Additive on the minute row, absent when no
/// scored probe's route uses one. Never carries the VPN server's address.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Vpn {
    /// The tunnel interface (`wg0`, `ppp0`, `utun4`).
    pub iface: String,
    #[serde(rename = "type")]
    pub kind: crate::vpn::TunnelType,
    pub scope: crate::vpn::Scope,
    /// The scored internet instrument keys whose route uses the tunnel.
    pub via: Vec<String>,
    /// Scored internet instruments whose route was read: the `m` of
    /// "partly · n of m probes" (`via` is the `n`). HopSense's wire carries
    /// it because a page cannot count the benched instruments itself.
    pub probed: usize,
    /// Epoch seconds: the start of the open `vpn` interval.
    pub since: i64,
}

/// A probe this machine cannot send (2026-09-18,
/// `design/blocked-and-no-network.md`): the kernel refused every send, so
/// its leg has no samples and none of them can be called lost. The agent
/// always knew this and said so in its own panel; a device page could only
/// say "no recent readings", which reads as the network when it is the
/// machine (a Mac's router pings refused by a firewall rule or Local
/// Network privacy). Additive on the minute row, absent when nothing is
/// refused. Never carries an address: the target is the instrument's key.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BlockedProbe {
    /// `local`, `edge` or `internet`.
    pub leg: String,
    /// The instrument's key (`local` for the router probe).
    pub instrument: String,
    /// The operating system's own words for the last refused send, as
    /// [`blocked_reason`] cleans them.
    pub reason: String,
    /// Epoch seconds: when the run of refusals began.
    pub since: i64,
}

/// The longest reason the wire carries, in bytes.
pub const MAX_BLOCKED_REASON_BYTES: usize = 160;
/// The most blocked probes one minute carries.
pub const MAX_BLOCKED: usize = 16;

/// An operating system's words for a refused send, fit for the wire: control
/// characters become spaces, runs of space collapse, and the text is cut at
/// a character boundary to [`MAX_BLOCKED_REASON_BYTES`]. Empty stays empty.
pub fn blocked_reason(raw: &str) -> String {
    let spaced: String = raw
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let mut out = String::new();
    for word in spaced.split_whitespace() {
        let extra = if out.is_empty() {
            word.len()
        } else {
            word.len() + 1
        };
        if out.len() + extra > MAX_BLOCKED_REASON_BYTES {
            // Room for part of the word: cut on a character boundary.
            let room =
                MAX_BLOCKED_REASON_BYTES.saturating_sub(out.len() + usize::from(!out.is_empty()));
            if room > 0 {
                if !out.is_empty() {
                    out.push(' ');
                }
                out.extend(word.chars().scan(0, |n, c| {
                    *n += c.len_utf8();
                    (*n <= room).then_some(c)
                }));
            }
            break;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    out
}

/// The longest tunnel interface name the wire carries (Windows aliases can
/// be long; Linux's are 15 bytes).
pub const MAX_VPN_IFACE_BYTES: usize = 64;
/// The most instrument keys `vpn.via` carries.
pub const MAX_VPN_VIA: usize = 32;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Network {
    pub fingerprint: String,
    pub kind: NetworkKind,
    /// The subscriber's own LAN gateway, as the routing table gave it: a
    /// label for the person reading their device page and for a support
    /// desk to read out loud. The fingerprint stays the identity, here and
    /// everywhere else.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gateway: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public: Option<PublicAddr>,
}

impl Network {
    /// A network with the two labels absent, for the many places that only
    /// carry the identity.
    pub fn new(fingerprint: &str, kind: NetworkKind) -> Network {
        Network {
            fingerprint: fingerprint.into(),
            kind,
            gateway: None,
            public: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EventRecord {
    #[serde(rename = "type")]
    pub kind_tag: String,
    pub kind: String,
    /// The leg the event is about. Absent on the wire when the event is
    /// about no leg at all — an `away` is about the machine, and naming a
    /// leg for it would say something about the network that nothing
    /// measured.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub leg: String,
    pub ts: i64,
    pub ended_ts: Option<i64>,
    pub severity: String,
    pub detail: String,
    /// Why, for the kinds that have a why (`away`). Optional and absent
    /// everywhere else; a reader that does not know it ignores it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Who ended the Wi-Fi association and the 802.11 reason code, on a
    /// `roam` or `disassociate` (the `kicks` module, 2026-12-25). Sent only
    /// past the upload gate (`modules::decide`); absent otherwise. Additive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cause: Option<crate::kicks::Cause>,
}

impl EventRecord {
    pub fn new(
        kind: &str,
        leg: &str,
        ts: i64,
        ended_ts: Option<i64>,
        severity: &str,
        detail: &str,
    ) -> EventRecord {
        EventRecord {
            kind_tag: "event".into(),
            kind: kind.into(),
            leg: leg.into(),
            ts,
            ended_ts,
            severity: severity.into(),
            detail: detail.into(),
            reason: None,
            cause: None,
        }
    }

    /// The record for an interval this machine was not measuring: open when
    /// the agent is announcing its own departure and does not know when it
    /// will be back, closed when it returned and can say.
    ///
    /// Severity is `ok`. A machine being away is not a fault and must never
    /// colour like one — that is the whole point of sending it.
    pub fn away(ts: i64, ended_ts: Option<i64>, reason: &str, detail: &str) -> EventRecord {
        EventRecord {
            kind_tag: "event".into(),
            kind: crate::away::AWAY_KIND.into(),
            leg: String::new(),
            ts,
            ended_ts,
            severity: "ok".into(),
            detail: detail.into(),
            reason: Some(reason.into()),
            cause: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TestRecord {
    #[serde(rename = "type")]
    pub kind_tag: String,
    pub kind: String,
    pub ts: i64,
    pub engine: String,
    pub down_mbps: Option<f64>,
    pub up_mbps: Option<f64>,
    pub ping_idle: Option<f64>,
    pub ping_loaded: Option<f64>,
    pub jitter: Option<f64>,
    pub bytes: Option<u64>,
    pub ok: bool,
    pub network: Network,
    /// The check's first request by phase, milliseconds (2026-09-13): the
    /// name lookup, the connect, TLS, the wait for the first byte, and
    /// `ttfb_ms` from the connect's start to that byte. Additive; each
    /// absent when not measured or withheld (a rescued connect).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dns_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connect_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tls_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttfb_ms: Option<f64>,
    /// The tunnel the check ran through, as its identity (`wg0`, or
    /// `wg0@AMS` once the trace through it named the exit); absent when the
    /// check was not measured through a tunnel. Speed's own-network baseline
    /// is keyed by (network, vpn). Additive (2026-09-13).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vpn: Option<String>,
    /// The machine as the check found it (2026-09-23,
    /// `design/speed-check.md`), so the rules on when a
    /// check may run can be verified from real machines rather than only in
    /// a suite. `quiet_s`: whole seconds this machine had carried nothing
    /// above its busy floor when the check started; `awake_s`: whole
    /// seconds it had been watched without a break (since it last came
    /// back from sleep, or since the agent started). Each is capped at
    /// [`CHECK_CONTEXT_MAX_S`], meaning "that long or more", and absent
    /// when unknown (no interface counters, for `quiet_s`). `asked`: the
    /// person asked for this check, which neither rule holds back.
    /// Additive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quiet_s: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub awake_s: Option<u32>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub asked: bool,
    /// Why this check, or one direction of it, has no figure or lost a
    /// stream (2026-09-25): `down:` or `up:` and `http-<status>`,
    /// `timeout`, `lookup`, `connect`, `reset`, `empty` or `other`, the
    /// first failure in the check. A failed check is now recorded, with
    /// `ok` false and no figures, where it used to be dropped. Absent when
    /// every stream crossed. Additive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<String>,
    /// The Wi-Fi centre frequency, in MHz, the link was on while the check
    /// ran (2026-11-15), with the meaning the minute's `link.band_mhz` has:
    /// Speed counts the check while the link is on that band again
    /// (`score::speed_check_counts`). Absent off Wi-Fi, where the platform
    /// gives none, and when the band moved while the check ran. Additive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub band_mhz: Option<u32>,
}

/// The cap on a test's `quiet_s` and `awake_s`: an hour or more is all
/// either rule needs to know.
pub const CHECK_CONTEXT_MAX_S: u32 = 3600;

/// One result of a measurement module (`{"type":"module"}`, 2026-12-09):
/// a record type of its own, so it touches neither the content check's
/// `test` records nor anything scored from them. `kind` is the module
/// (`capacity`), `target` the named destination. For `capacity`:
/// `direction`, `streams` and `seconds` say what was run; `mbps` and
/// `bytes` what crossed; `retrans_pct` and `rtt_ms` come from the kernel's
/// TCP statistics where it gives them (Linux uploads) and are absent
/// elsewhere, as is `ooo_pct` (Linux downloads, 2026-12-11). A run that failed or was stopped has `ok` false and its
/// reason in `failure` (`up:http-429`, or a guard's name), and no figure
/// it did not measure. Every optional field is absent when unknown.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ModuleRecord {
    #[serde(rename = "type")]
    pub kind_tag: String,
    pub kind: String,
    pub ts: i64,
    pub ok: bool,
    pub target: String,
    pub network: Network,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direction: Option<Direction>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub streams: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seconds: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mbps: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retrans_pct: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rtt_ms: Option<f64>,
    /// A download part's share of the data segments its first connection
    /// received that arrived out of order, percent, from the kernel's
    /// counters (`capacity::ooo_pct`, Linux 5.4 and later): a signal to
    /// compare, never a loss rate. Absent on uploads, off Linux, on an
    /// older kernel and on a part that failed. Additive (2026-12-11): an
    /// older sink stores the line whole and reads none of it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ooo_pct: Option<f64>,
    /// `trace` (2026-12-13): the address the trace followed, the target's
    /// address in the pool when it ran.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dest: Option<String>,
    /// `trace`: whether the destination answered within the hops tried.
    /// Present on a trace that ran, absent on one that failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reached: Option<bool>,
    /// `trace`: every hop tried, from the first, unanswered ones too.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hops: Option<Vec<TraceHop>>,
    /// `trace`: whether this path differs from the last one kept for the
    /// target on the same network to the same address. Absent when there
    /// was none to compare it with (the first, another network, another
    /// address, a failure on either side).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changed: Option<bool>,
    /// `trace`: the first hop whose address differs from the last kept
    /// path's, and that path's address there. Absent unless `changed`, and
    /// when only `reached` changed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changed_ttl: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changed_from: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<String>,
    /// `peak` (2026-12-25): the tunnel the part ran through, as a content
    /// check's `vpn` names it (`wg0`, `wg0@AMS`), and the Wi-Fi centre
    /// frequency it ran on, as a check's `band_mhz`. Absent without a
    /// tunnel, off Wi-Fi, and on every other module. Additive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vpn: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub band_mhz: Option<u32>,
    /// `capacity` (`capacity@3`, 2026-12-25): the one-shot's `id`
    /// ([`CapacityOnce`]) on every part of the run it started, so the sink
    /// knows its request was met. Absent on a scheduled run and on every
    /// other module. Additive: an older sink stores the line whole.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub once: Option<String>,
    /// `peak` (2026-12-26): the round trips the agent's own probes took
    /// just before the press and while this part held the line
    /// ([`PeakLag`], `hopsense_core::peak::lag`, `design/modules.md`).
    /// Absent on every other module and from an agent before 0.1.97.
    /// Additive: an older sink stores the line whole.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lag: Option<PeakLag>,
}

/// The round trips beside one part of a peak test (2026-12-26): the
/// agent's own probes, idle in the [`PeakLag::idle_s`] seconds before the
/// press and loaded in the seconds this part held the line, per leg. Every
/// key is always written, `null` where there is no figure.
///
/// - `idle_s`: the idle window's length; `loaded_s` the seconds this part
///   held the line (each a reading of the interface's counters with at
///   least three quarters of the part's settled rate), `0` when not
///   counted.
/// - `withheld`: why the loaded side has no figure, `null` when it has:
///   `failed` (the part failed or was stopped), `short` (it carried data
///   for under five seconds), `idle-busy` (this computer moved traffic for
///   half the idle window or more), `idle-missing` (too few idle round
///   trips to the internet), `few-seconds` (it held the line for under five
///   seconds). Open.
/// - `local` (the router), `wan` (past the router, from the paired probe)
///   and `internet` (the whole round trip, the pool's seated instruments).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PeakLag {
    pub idle_s: f64,
    pub loaded_s: f64,
    pub withheld: Option<String>,
    pub local: LegLag,
    pub wan: LegLag,
    pub internet: LegLag,
}

/// One leg's round trips beside a peak test's part, in milliseconds: the
/// answered probes on each side (`idle_n`, `loaded_n`) and the lost ones
/// (`idle_lost`, `loaded_lost`: sent in the side's seconds and charged as
/// lost by their own probe; a refused send or one still in flight is
/// neither), the answered ones' median from ten and their 95th percentile
/// from twenty, and `rise_ms`, the loaded median less the idle one, as
/// measured: below zero when the loaded median came out lower, never
/// clamped. A loss withholds no figure.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LegLag {
    pub idle_n: u32,
    pub idle_lost: u32,
    pub idle_p50_ms: Option<f64>,
    pub idle_p95_ms: Option<f64>,
    pub loaded_n: u32,
    pub loaded_lost: u32,
    pub loaded_p50_ms: Option<f64>,
    pub loaded_p95_ms: Option<f64>,
    pub rise_ms: Option<f64>,
}

/// One hop of a trace (`trace@1`): the time-to-live its echoes were sent
/// with, the address that answered most of them (absent when none did),
/// the median round trip of that address's answers in milliseconds, and
/// any other address that answered one (a path split across links).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TraceHop {
    pub ttl: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub addr: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub others: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Envelope {
    #[serde(rename = "type")]
    pub kind_tag: String,
    pub protocol_version: u32,
    pub device_id: String,
    pub agent_version: String,
    pub spec_version: String,
    pub probe_config_version: u64,
    pub sent_at: i64,
    /// What this agent can do with an install instruction
    /// (`design/updates.md`): `unattended` (an official
    /// signed build with its updater, allowed to install), `notify` (it can
    /// only say an update exists) or `off` (the person at the machine turned
    /// updates off). Absent from agents before the decision. Additive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub can_update: Option<String>,
    /// The hash of the token this agent minted for a new dashboard link
    /// ([`crate::dashlink::hash`]), sent while the sink asks for one
    /// (`dashboard_link: "renew"` in its answers). A sink takes it only
    /// while it asks. Absent otherwise. Additive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dashboard_token_hash: Option<String>,
    /// The module names and versions this agent runs
    /// ([`MODULES_SUPPORTED`], `capacity@1` to `@3`): a sink serves a machine only
    /// the modules it advertises. Absent from agents before modules.
    /// Additive (2026-12-09).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modules: Option<Vec<String>>,
    /// For each module the sink's configuration serves this machine, the
    /// person's answer (`crate::modules::Said`): `on` (it runs and its
    /// results come), `off` (the person turned it off, which wins over the
    /// sink), `waiting` (it waits for the person's yes). Nothing about a
    /// module the sink did not serve. Absent when it serves none, and from
    /// agents before the local switch. Additive (2026-12-25).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modules_said: Option<BTreeMap<String, String>>,
}

/// What an upload's envelope says besides the device and its versions.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EnvelopeNotes {
    /// What this agent can do with an install instruction: the envelope's
    /// `can_update`.
    pub can_update: Option<String>,
    /// The envelope's `dashboard_token_hash`.
    pub dashboard_token_hash: Option<String>,
    /// The envelope's `modules`.
    pub modules: Option<Vec<String>>,
    /// The envelope's `modules_said`.
    pub modules_said: Option<BTreeMap<String, String>>,
}

// ------------------------------------------------------------- enrol / ingest

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Platform {
    pub os: String,
    pub os_version: String,
    pub arch: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EnrolRequest {
    pub protocol_version: u32,
    pub code: String,
    pub public_key: String,
    pub platform: Platform,
    pub agent_version: String,
    pub spec_version: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Tenant {
    pub name: String,
    #[serde(default)]
    pub badge: String,
}

/// The longest record the sink accepts, in bytes, not counting the newline
/// the agent ends every line with (protocol-v1.md, "64 KiB per line"): the
/// sink's scanner has to hold a line and its newline in 64 KiB. One longer
/// line makes the whole batch `413`, whatever else is in it, so the agent
/// never sends one. Pinned on the sink by
/// `TestTheLongestAcceptedLineIs65535BytesPlusItsNewline`.
pub const MAX_LINE_BYTES: usize = 64 * 1024 - 1;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct UploadLimits {
    #[serde(default = "default_upload_interval")]
    pub interval_s: u64,
    #[serde(default = "default_max_lines")]
    pub max_lines: usize,
    #[serde(default = "default_max_body")]
    pub max_body_bytes: usize,
}

fn default_max_lines() -> usize {
    2000
}
fn default_max_body() -> usize {
    1_048_576
}

impl Default for UploadLimits {
    fn default() -> Self {
        UploadLimits {
            interval_s: 60,
            max_lines: 2000,
            max_body_bytes: 1_048_576,
        }
    }
}

impl UploadLimits {
    /// The agent's own bounds on what a sink may ask for, whatever it
    /// sends (security review S13): a zero interval would upload at every
    /// tick, a huge batch would read the whole queue, and a huge body
    /// overflowed the arithmetic that sizes a batch. The interval's bounds
    /// are the probe config's `upload_interval_s`'s.
    pub const INTERVAL_S: std::ops::RangeInclusive<u64> = 10..=3600;
    pub const LINES: std::ops::RangeInclusive<usize> = 1..=10_000;
    /// At least one longest line and its newline; at most 8 MiB.
    pub const BODY_BYTES: std::ops::RangeInclusive<usize> = (MAX_LINE_BYTES + 1)..=8 * 1024 * 1024;

    /// The protocol's acceptance rules. Limits that fail are not stored or
    /// used, and the last good ones (or the defaults) stay.
    pub fn validate(&self) -> Result<(), String> {
        if !Self::INTERVAL_S.contains(&self.interval_s) {
            return Err(format!(
                "upload interval_s {} outside {}..={}",
                self.interval_s,
                Self::INTERVAL_S.start(),
                Self::INTERVAL_S.end()
            ));
        }
        if !Self::LINES.contains(&self.max_lines) {
            return Err(format!(
                "upload max_lines {} outside {}..={}",
                self.max_lines,
                Self::LINES.start(),
                Self::LINES.end()
            ));
        }
        if !Self::BODY_BYTES.contains(&self.max_body_bytes) {
            return Err(format!(
                "upload max_body_bytes {} outside {}..={}",
                self.max_body_bytes,
                Self::BODY_BYTES.start(),
                Self::BODY_BYTES.end()
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EnrolResponse {
    pub protocol_version: u32,
    pub device_id: String,
    pub tenant: Tenant,
    #[serde(default)]
    pub dashboard_url: Option<String>,
    pub probe_config: ProbeConfig,
    #[serde(default)]
    pub upload: UploadLimits,
    #[serde(default)]
    pub spec_version: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RejectedLine {
    pub line: usize,
    pub error: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AgentVersion {
    pub latest: String,
    #[serde(default)]
    pub download_url: Option<String>,
    #[serde(default)]
    pub sha256: Option<String>,
    #[serde(default)]
    pub notes_url: Option<String>,
    #[serde(default)]
    pub min_supported: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct IngestResponse {
    #[serde(default)]
    pub protocol_version: u32,
    #[serde(default)]
    pub accepted: usize,
    #[serde(default)]
    pub duplicates: usize,
    #[serde(default)]
    pub rejected: Vec<RejectedLine>,
    #[serde(default)]
    pub probe_config: Option<ProbeConfig>,
    #[serde(default)]
    pub agent: Option<AgentVersion>,
    /// Whether to install the newest release this sink offers without a
    /// click (`design/updates.md`). Absent: notify only,
    /// which is every sink before the decision. Its own field rather than a
    /// part of `agent`, because a macOS agent reads its notice from the
    /// signed catalogue and drops `agent` from ingest responses. Additive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub install: Option<InstallDirective>,
    /// The address the sink answers at as its own (2026-09-25). An agent
    /// enrolled at another of the sink's names moves there itself: its next
    /// upload goes to this address, and only if that is accepted, by a sink
    /// naming the same address, is it stored. Additive; absent from a sink
    /// with no configured name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sink_url: Option<String>,
    /// `renew` ([`crate::dashlink::RENEW`]) while the sink has replaced this
    /// device's dashboard link and has not taken the hash of a new one;
    /// `registered` ([`crate::dashlink::REGISTERED`]) when the hash this
    /// upload carried is the device's link (`spec/protocol-v1.md`, "A
    /// replaced dashboard link"). Additive; absent otherwise and from every
    /// sink before it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dashboard_link: Option<String>,
    /// Where the machine is connected, in the words its page leads with,
    /// and the network they are about (2026-10-08, `spec/protocol-v1.md`).
    /// Display only. Additive; absent from a sink with no address table
    /// and from every sink before it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub now_on: Option<NowOn>,
    /// What the device is enrolled with, in the service's words ("Enrolled
    /// with Example ISP", a household's "Your home"). Additive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub badge: Option<String>,
}

/// The upload answer's `now_on`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NowOn {
    /// The network fingerprint the words are about.
    pub network: String,
    #[serde(default)]
    pub kind: String,
    pub words: String,
}

/// The longest line a sink may put on this machine's screen through the
/// upload answer. Its own words are under fifty characters.
pub const SINK_WORDS_MAX: usize = 120;

/// A sink's words fit for a person's screen: trimmed, non-empty, at most
/// [`SINK_WORDS_MAX`] characters and no control characters. `None`
/// otherwise, so a sink that sends something else changes nothing.
pub fn sink_words(words: &str) -> Option<String> {
    let w = words.trim();
    (!w.is_empty() && w.chars().count() <= SINK_WORDS_MAX && !w.chars().any(char::is_control))
        .then(|| w.to_string())
}

/// A sink's instruction to install. The release is always the newest one the
/// sink offers this platform, and it is always verified against the key the
/// agent carries: a sink chooses when, never what.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct InstallDirective {
    /// `auto`: on the agent's own schedule. `now`: an owner or operator
    /// asked, so at once. Anything else is ignored.
    pub mode: String,
    /// When `now` was asked, so each request is acted on once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_at: Option<i64>,
}

/// `POST /v1/leave`'s body (2026-09-14): this device asks its sink to stop
/// it, before it leaves locally. The only reason a v1 agent sends is
/// `left`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LeaveRequest {
    pub reason: String,
}

/// `POST /v1/leave`'s answer: `left` is true when the sink stopped the
/// device, which it also says when the device was already stopped.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LeaveResponse {
    #[serde(default)]
    pub left: bool,
}

#[derive(Serialize)]
struct PairRequest<'a> {
    protocol_version: u32,
    secret: &'a str,
}

/// `POST /v1/pair`'s answer as sent; [`PairAnswer`] is what it means.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
pub struct PairResponse {
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub code: Option<String>,
    #[serde(default)]
    pub tenant: Option<Tenant>,
}

/// Whether a home has taken the computer in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PairAnswer {
    Waiting,
    /// A home's code to enrol with at once, and the home's name.
    Approved {
        code: String,
        tenant: String,
    },
    /// Added, then cancelled on the home's page or run out.
    Cancelled,
}

impl PairAnswer {
    pub fn from_response(resp: PairResponse) -> Result<PairAnswer, WireError> {
        match resp.state.as_str() {
            "waiting" => Ok(PairAnswer::Waiting),
            "cancelled" => Ok(PairAnswer::Cancelled),
            "approved" => {
                let code = resp
                    .code
                    .as_deref()
                    .and_then(|c| crate::enrolcode::normalise(c).ok())
                    .ok_or_else(|| {
                        WireError::Decode("an approved pairing without a usable code".into())
                    })?;
                Ok(PairAnswer::Approved {
                    code,
                    tenant: resp.tenant.map(|t| t.name).unwrap_or_default(),
                })
            }
            other => Err(WireError::Decode(format!(
                "a pairing state this agent does not know: {}",
                other.chars().take(32).collect::<String>()
            ))),
        }
    }
}

/// How long leaving waits for the sink before leaving locally anyway. A
/// person is looking at a dialog or a terminal while it runs, and the
/// answer only decides what they are told, never whether they leave.
pub const LEAVE_TIMEOUT_S: u64 = 10;

#[derive(Clone, Debug, Default, Deserialize)]
struct ErrorBody {
    #[serde(default)]
    error: String,
    #[serde(default)]
    min_protocol_version: Option<u32>,
    #[serde(default)]
    agent: Option<AgentVersion>,
    /// `410 device_removed`'s why. Any JSON at all, so a sink that sends a
    /// number here still has its code read; [`removal_reason`] keeps it
    /// only when it is a word.
    #[serde(default)]
    reason: Option<serde_json::Value>,
    /// `409 key_enrolled`'s id of the device this key already is. Any JSON,
    /// so a malformed one leaves the error code read; [`held_device_id`]
    /// keeps it only when it is a device id.
    #[serde(default)]
    device_id: Option<serde_json::Value>,
}

/// Whether `s` has the shape of a device id as the sink mints one: `d_`
/// and a 26-character ULID in Crockford's base 32, the shape the sink
/// itself holds every `X-Device-Id` to.
pub fn valid_device_id(s: &str) -> bool {
    s.len() == 28
        && s.starts_with("d_")
        && s[2..]
            .bytes()
            .all(|b| b.is_ascii_digit() || (b.is_ascii_uppercase() && !b"ILOU".contains(&b)))
}

/// The `device_id` of a `409 key_enrolled`, when it is one.
pub fn held_device_id(v: Option<&serde_json::Value>) -> Option<String> {
    v?.as_str()
        .filter(|s| valid_device_id(s))
        .map(str::to_string)
}

/// The longest `reason` a `410 device_removed` may carry and be kept.
pub const REMOVAL_REASON_MAX: usize = 32;

/// The `reason` of a `410 device_removed` (2026-10-09), when it is a word:
/// one to [`REMOVAL_REASON_MAX`] lowercase ASCII letters and hyphens. An
/// absent one, or anything else, is none, which the agent words as a plain
/// removal.
pub fn removal_reason(v: Option<&serde_json::Value>) -> Option<String> {
    let s = v?.as_str()?;
    let word = !s.is_empty()
        && s.len() <= REMOVAL_REASON_MAX
        && s.bytes().all(|b| b.is_ascii_lowercase() || b == b'-');
    word.then(|| s.to_string())
}

// ------------------------------------------------------------------ signing

pub fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub fn sha256_hex(body: &[u8]) -> String {
    hex::encode(Sha256::digest(body))
}

/// The bytes a request signature covers.
pub fn signing_message(method: &str, path: &str, timestamp: i64, body: &[u8]) -> Vec<u8> {
    format!(
        "{SIGNING_PREFIX}\n{method}\n{path}\n{timestamp}\n{}",
        sha256_hex(body)
    )
    .into_bytes()
}

/// `ed25519:<base64>` for the `X-Signature` header.
pub fn signature_header(
    identity: &Identity,
    method: &str,
    path: &str,
    timestamp: i64,
    body: &[u8],
) -> String {
    let sig = identity.sign(&signing_message(method, path, timestamp, body));
    format!("ed25519:{}", B64.encode(sig))
}

/// Verify a request signature the way the sink does: the header must carry
/// an Ed25519 signature over [`signing_message`] by the key in
/// `public_key` (`ed25519:<base64>`). Used for the conformance fixtures and
/// so that the two implementations of the gate are tested against each
/// other, negatives included.
pub fn verify_signature(
    public_key: &str,
    method: &str,
    path: &str,
    timestamp: i64,
    body: &[u8],
    signature_header: &str,
) -> bool {
    use ed25519_dalek::{Signature, Verifier, VerifyingKey};
    let Some(pk_b64) = public_key.strip_prefix("ed25519:") else {
        return false;
    };
    let Some(sig_b64) = signature_header.strip_prefix("ed25519:") else {
        return false;
    };
    let Ok(pk_bytes) = B64.decode(pk_b64) else {
        return false;
    };
    let Ok(sig_bytes) = B64.decode(sig_b64) else {
        return false;
    };
    let Ok(pk_arr) = <[u8; 32]>::try_from(pk_bytes.as_slice()) else {
        return false;
    };
    let Ok(sig_arr) = <[u8; 64]>::try_from(sig_bytes.as_slice()) else {
        return false;
    };
    let Ok(vk) = VerifyingKey::from_bytes(&pk_arr) else {
        return false;
    };
    vk.verify(
        &signing_message(method, path, timestamp, body),
        &Signature::from_bytes(&sig_arr),
    )
    .is_ok()
}

/// Where a sink URL may point. `https://` anywhere; plain `http://` only to
/// a development sink on this machine or on the local network — loopback,
/// RFC 1918, link-local, or an IPv6 ULA — and never to a public address,
/// because a signed upload is still readable in transit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SinkTransport {
    Https,
    /// Unencrypted, allowed for development, always logged as such.
    DevHttp,
}

pub fn check_sink_url(url: &str) -> Result<SinkTransport, String> {
    let url = url.trim();
    if url.starts_with("https://") {
        return Ok(SinkTransport::Https);
    }
    let Some(rest) = url.strip_prefix("http://") else {
        return Err(
            "the sink URL must start with https:// (or http:// for a development sink on the LAN)"
                .into(),
        );
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let authority = authority.rsplit('@').next().unwrap_or(authority);
    let host = if let Some(bracketed) = authority.strip_prefix('[') {
        // A zone id (`fe80::1%en0`, or `%25en0` percent-encoded in a URL)
        // names the interface, not the address.
        bracketed
            .split(']')
            .next()
            .unwrap_or("")
            .split('%')
            .next()
            .unwrap_or("")
    } else {
        authority.split(':').next().unwrap_or("")
    };
    if host.is_empty() {
        return Err("the sink URL has no host".into());
    }
    if host.eq_ignore_ascii_case("localhost") {
        return Ok(SinkTransport::DevHttp);
    }
    let private = match host.parse::<IpAddr>() {
        Ok(IpAddr::V4(v4)) => v4.is_loopback() || v4.is_private() || v4.is_link_local(),
        Ok(IpAddr::V6(v6)) => {
            let seg = v6.segments()[0];
            v6.is_loopback() || (seg & 0xfe00) == 0xfc00 || (seg & 0xffc0) == 0xfe80
        }
        Err(_) => false,
    };
    if private {
        Ok(SinkTransport::DevHttp)
    } else {
        Err(format!(
            "plain http:// is only allowed to a development sink on this machine or the local network (loopback, RFC 1918, link-local, IPv6 ULA); {host} is not one — use https://"
        ))
    }
}

/// The sink's clock-skew rule (`protocol-v1.md`): a request timestamp more
/// than `max_skew_s` from the sink's clock is rejected. Shared here so the
/// conformance fixtures pin both implementations to the same edge.
pub const MAX_SKEW_S: i64 = 300;

pub fn timestamp_within_skew(now: i64, timestamp: i64, max_skew_s: i64) -> bool {
    (timestamp - now).abs() <= max_skew_s
}

/// Read at most `cap` bytes; one byte more means the answer is over the cap
/// and is not read further. `(bytes, over_cap)`.
pub fn read_capped(reader: &mut dyn Read, cap: usize) -> std::io::Result<(Vec<u8>, bool)> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 16 * 1024];
    loop {
        let want = (cap + 1 - buf.len()).min(chunk.len());
        if want == 0 {
            return Ok((buf, true));
        }
        let n = reader.read(&mut chunk[..want])?;
        if n == 0 {
            return Ok((buf, false));
        }
        buf.extend_from_slice(&chunk[..n]);
        if buf.len() > cap {
            buf.truncate(cap);
            return Ok((buf, true));
        }
    }
}

pub fn gzip(bytes: &[u8]) -> std::io::Result<Vec<u8>> {
    let mut enc = GzEncoder::new(Vec::new(), Compression::default());
    enc.write_all(bytes)?;
    enc.finish()
}

// ------------------------------------------------------------------- client

#[derive(Debug, thiserror::Error)]
pub enum WireError {
    #[error("network: {0}")]
    Network(String),
    #[error("signature rejected by the sink")]
    SignatureInvalid,
    #[error("device revoked by the sink")]
    Revoked,
    /// `410 device_removed` (2026-10-09): the sink deleted this device and
    /// says so only to a request signed with the key it held. Not
    /// retryable: the device is gone, and the agent leaves the way a
    /// completed leave does.
    #[error("device removed by the sink{}", removal_words(reason))]
    Removed { reason: Option<String> },
    #[error("update required to send results to the provider (minimum version: {min_supported})")]
    AgentTooOld {
        min_supported: String,
        agent: Option<Box<AgentVersion>>,
    },
    #[error("batch too large")]
    TooLarge,
    #[error("batch spans too many days for one request")]
    TooManyDays,
    #[error("rate limited, retry after {retry_after_s} s")]
    RateLimited { retry_after_s: u64 },
    #[error("sink unavailable ({status}), retry after {retry_after_s:?} s")]
    Unavailable {
        status: u16,
        retry_after_s: Option<u64>,
    },
    #[error("sink answered {status}: {body}")]
    Server { status: u16, body: String },
    #[error("enrolment code invalid, expired or already used")]
    CodeInvalid,
    /// `409 key_enrolled`: this key is already a device on the sink. The
    /// sink names the device so that an agent which lost the answer to its
    /// enrolment, or its state, can take its identity back
    /// (`protocol-v1.md`); `None` when the answer named none that is a
    /// device id.
    #[error("this key is already enrolled")]
    KeyEnrolled { device_id: Option<String> },
    #[error(
        "update required: the provider no longer accepts protocol v{PROTOCOL_VERSION} (minimum v{min})"
    )]
    ProtocolRetired { min: u32 },
    #[error("invalid request: {0}")]
    Invalid(String),
    #[error("could not decode the sink's answer: {0}")]
    Decode(String),
}

fn removal_words(reason: &Option<String>) -> String {
    reason
        .as_deref()
        .map(|r| format!(" ({r})"))
        .unwrap_or_default()
}

/// What the client does with one `(status, error code)` pair. The table is
/// the contract with `protocol-v1.md`; a conformance test checks that every
/// code the document names has a row here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorAction {
    SignatureInvalid,
    Revoked,
    /// `410 device_removed`: the sink deleted this device.
    Removed,
    /// `426 agent_too_old`: measure locally, stop uploading, say so.
    AgentTooOld,
    CodeInvalid,
    KeyEnrolled,
    ProtocolRetired,
    TooLarge,
    /// `400 too_many_days`: the batch is split like an oversized one.
    TooManyDays,
    RateLimited,
    Invalid,
    /// `GET /v1/version` with nothing published for this platform.
    NoRelease,
    NotFound,
    /// The sink is up but cannot serve (its database, an internal fault).
    Unavailable,
}

/// `(status, error code or "" for any, action)`, first match wins, so a
/// status's named rows come before its `""` row.
///
/// Scoped to what an agent can actually be handed: the codes the routes it
/// calls return (`POST /v1/enrol`, `POST /v1/ingest`, `POST /v1/leave`,
/// `GET /v1/version`, `GET /healthz`). The sink also serves an operator console whose codes
/// (`unauthorized`, `not_configured`) reach no agent; protocol-v1.md keeps
/// those in its "not part of the agent contract" section and the conformance
/// tests read that split rather than a list of exceptions. A code that can
/// reach an agent belongs here, whatever route returns it.
pub const ERROR_TABLE: &[(u16, &str, ErrorAction)] = &[
    (401, "signature_invalid", ErrorAction::SignatureInvalid),
    (401, "", ErrorAction::SignatureInvalid),
    (403, "device_revoked", ErrorAction::Revoked),
    (403, "", ErrorAction::Revoked),
    (426, "agent_too_old", ErrorAction::AgentTooOld),
    (426, "", ErrorAction::AgentTooOld),
    (404, "code_invalid", ErrorAction::CodeInvalid),
    // Before the bare 404 below, which is the enrolment code's: read as
    // one, a sink with no release, or with no such route, would be telling
    // the person their code is wrong.
    (404, "no_release", ErrorAction::NoRelease),
    (404, "not_found", ErrorAction::NotFound),
    (404, "", ErrorAction::CodeInvalid),
    (409, "key_enrolled", ErrorAction::KeyEnrolled),
    (409, "", ErrorAction::KeyEnrolled),
    // Before the bare 410 below, which is a retired protocol: a removal
    // read as one would ask a deleted device for an update, every day.
    (410, "device_removed", ErrorAction::Removed),
    (410, "protocol_retired", ErrorAction::ProtocolRetired),
    (410, "", ErrorAction::ProtocolRetired),
    (413, "too_large", ErrorAction::TooLarge),
    (413, "", ErrorAction::TooLarge),
    (400, "too_many_days", ErrorAction::TooManyDays),
    (429, "rate_limited", ErrorAction::RateLimited),
    (429, "", ErrorAction::RateLimited),
    (503, "database", ErrorAction::Unavailable),
    (503, "overloaded", ErrorAction::Unavailable),
    (500, "internal", ErrorAction::Unavailable),
    (400, "invalid_request", ErrorAction::Invalid),
    (400, "", ErrorAction::Invalid),
];

/// Every error code the client knows by name.
pub fn known_error_codes() -> Vec<&'static str> {
    let mut v: Vec<&str> = ERROR_TABLE
        .iter()
        .map(|r| r.1)
        .filter(|c| !c.is_empty())
        .collect();
    v.sort();
    v.dedup();
    v
}

impl WireError {
    /// Whether the same request may be retried later unchanged.
    pub fn retryable(&self) -> bool {
        matches!(
            self,
            WireError::Network(_)
                | WireError::RateLimited { .. }
                | WireError::Unavailable { .. }
                | WireError::Server { .. }
        )
    }
}

pub struct Client {
    agent: ureq::Agent,
    base: String,
    user_agent: String,
}

struct RawResponse {
    status: u16,
    body: Vec<u8>,
    retry_after: Option<u64>,
}

impl Client {
    pub fn new(base_url: &str, agent_version: &str, os: &str, arch: &str) -> Client {
        Client::with_timeout(base_url, agent_version, os, arch, Duration::from_secs(30))
    }

    /// A client whose every request gives up after `timeout`.
    ///
    /// The dying gasp needs one: it has a second and a half between the
    /// platform saying "I am about to sleep" and having to let go, and a
    /// socket that is already on a dead network must not be what spends it.
    /// The caller still enforces its own deadline over the top — this only
    /// stops the abandoned attempt from lingering behind it.
    pub fn with_timeout(
        base_url: &str,
        agent_version: &str,
        os: &str,
        arch: &str,
        timeout: Duration,
    ) -> Client {
        // Never follow a redirect: a signed request goes to the path it was
        // signed for and nowhere else (a 3xx is an error below).
        let cfg = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .max_redirects(0)
            .timeout_global(Some(timeout))
            .build();
        Client {
            agent: cfg.into(),
            base: base_url.trim_end_matches('/').to_string(),
            user_agent: format!("hopsense-agent/{agent_version} ({os}; {arch})"),
        }
    }

    pub fn base_url(&self) -> &str {
        &self.base
    }

    fn post(
        &self,
        path: &str,
        body: &[u8],
        content_type: &str,
        gzipped: bool,
        identity: Option<&Identity>,
        device_id: Option<&str>,
    ) -> Result<RawResponse, WireError> {
        let mut req = self
            .agent
            .post(format!("{}{}", self.base, path))
            .header("User-Agent", &self.user_agent)
            .header("Content-Type", content_type);
        // Unsigned only where the protocol says so (`/v1/pair`).
        if let Some(identity) = identity {
            let ts = unix_now();
            let sig = signature_header(identity, "POST", path, ts, body);
            req = req
                .header("X-Timestamp", ts.to_string())
                .header("X-Signature", &sig);
        }
        if let Some(id) = device_id {
            req = req.header("X-Device-Id", id);
        }
        if gzipped {
            req = req.header("Content-Encoding", "gzip");
        }
        let mut resp = req
            .send(body)
            .map_err(|e| WireError::Network(e.to_string()))?;
        let status = resp.status().as_u16();
        let retry_after = resp
            .headers()
            .get("Retry-After")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse::<u64>().ok());
        let (buf, over) = read_capped(&mut resp.body_mut().as_reader(), RESPONSE_CAP_BYTES)
            .map_err(|e| WireError::Network(e.to_string()))?;
        if over {
            return Err(WireError::Decode(format!(
                "the sink's answer is larger than {RESPONSE_CAP_BYTES} bytes; not read"
            )));
        }
        Ok(RawResponse {
            status,
            body: buf,
            retry_after,
        })
    }

    fn classify(raw: &RawResponse) -> Option<WireError> {
        if (200..300).contains(&raw.status) {
            return None;
        }
        if (300..400).contains(&raw.status) {
            return Some(WireError::Server {
                status: raw.status,
                body: "redirect refused: the sink must answer at the signed path".into(),
            });
        }
        let err: ErrorBody = serde_json::from_slice(&raw.body).unwrap_or_default();
        let action = ERROR_TABLE
            .iter()
            .find(|(status, code, _)| {
                *status == raw.status && (code.is_empty() || *code == err.error)
            })
            .map(|r| r.2);
        Some(match action {
            Some(ErrorAction::SignatureInvalid) => WireError::SignatureInvalid,
            Some(ErrorAction::Revoked) => WireError::Revoked,
            Some(ErrorAction::Removed) => WireError::Removed {
                reason: removal_reason(err.reason.as_ref()),
            },
            Some(ErrorAction::AgentTooOld) => WireError::AgentTooOld {
                min_supported: err
                    .agent
                    .as_ref()
                    .and_then(|a| a.min_supported.clone())
                    .unwrap_or_default(),
                agent: err.agent.map(Box::new),
            },
            Some(ErrorAction::CodeInvalid) => WireError::CodeInvalid,
            Some(ErrorAction::KeyEnrolled) => WireError::KeyEnrolled {
                device_id: held_device_id(err.device_id.as_ref()),
            },
            Some(ErrorAction::ProtocolRetired) => WireError::ProtocolRetired {
                min: err.min_protocol_version.unwrap_or(PROTOCOL_VERSION + 1),
            },
            Some(ErrorAction::TooLarge) => WireError::TooLarge,
            Some(ErrorAction::TooManyDays) => WireError::TooManyDays,
            Some(ErrorAction::RateLimited) => WireError::RateLimited {
                retry_after_s: raw.retry_after.unwrap_or(60),
            },
            Some(ErrorAction::Invalid) => WireError::Invalid(err.error),
            Some(ErrorAction::NoRelease) | Some(ErrorAction::NotFound) => WireError::Server {
                status: raw.status,
                body: err.error,
            },
            Some(ErrorAction::Unavailable) => WireError::Unavailable {
                status: raw.status,
                retry_after_s: raw.retry_after,
            },
            None if raw.status >= 500 => WireError::Unavailable {
                status: raw.status,
                retry_after_s: raw.retry_after,
            },
            None => WireError::Server {
                status: raw.status,
                body: String::from_utf8_lossy(&raw.body)
                    .chars()
                    .take(200)
                    .collect(),
            },
        })
    }

    /// `POST /v1/enrol`, signed with the key being enrolled.
    pub fn enrol(
        &self,
        identity: &Identity,
        code: &str,
        platform: Platform,
        agent_version: &str,
    ) -> Result<EnrolResponse, WireError> {
        // One notion of a valid code, the sink's, pinned by
        // `spec/conformance/codes.json`. This used to keep any eight
        // alphanumerics, which meant the last gate before the wire had
        // its own idea of the alphabet and sent codes the sink could only
        // answer "unknown" to.
        let code = crate::enrolcode::normalise(code)
            .map_err(|e| WireError::Invalid(format!("enrolment code: {e}")))?;
        let req = EnrolRequest {
            protocol_version: PROTOCOL_VERSION,
            code,
            public_key: identity.public_key_str(),
            platform,
            agent_version: agent_version.into(),
            spec_version: SPEC_VERSION.into(),
        };
        let body = serde_json::to_vec(&req).map_err(|e| WireError::Invalid(e.to_string()))?;
        let raw = self.post(
            "/v1/enrol",
            &body,
            "application/json",
            false,
            Some(identity),
            None,
        )?;
        if let Some(e) = Self::classify(&raw) {
            return Err(e);
        }
        let resp: EnrolResponse =
            serde_json::from_slice(&raw.body).map_err(|e| WireError::Decode(e.to_string()))?;
        if resp.protocol_version > PROTOCOL_VERSION {
            return Err(WireError::ProtocolRetired {
                min: resp.protocol_version,
            });
        }
        resp.probe_config.validate().map_err(WireError::Decode)?;
        resp.upload.validate().map_err(WireError::Decode)?;
        Ok(resp)
    }

    /// `POST /v1/ingest`: the envelope plus `lines`, gzip-compressed NDJSON.
    pub fn ingest(
        &self,
        identity: &Identity,
        device_id: &str,
        agent_version: &str,
        probe_config_version: u64,
        notes: &EnvelopeNotes,
        lines: &[String],
    ) -> Result<IngestResponse, WireError> {
        let envelope = Envelope {
            kind_tag: "envelope".into(),
            protocol_version: PROTOCOL_VERSION,
            device_id: device_id.into(),
            agent_version: agent_version.into(),
            spec_version: SPEC_VERSION.into(),
            probe_config_version,
            sent_at: unix_now(),
            can_update: notes.can_update.clone(),
            dashboard_token_hash: notes.dashboard_token_hash.clone(),
            modules: notes.modules.clone(),
            modules_said: notes.modules_said.clone(),
        };
        let mut nd =
            serde_json::to_vec(&envelope).map_err(|e| WireError::Invalid(e.to_string()))?;
        for line in lines {
            nd.push(b'\n');
            nd.extend_from_slice(line.as_bytes());
        }
        nd.push(b'\n');
        let body = gzip(&nd).map_err(|e| WireError::Invalid(e.to_string()))?;
        let raw = self.post(
            "/v1/ingest",
            &body,
            "application/x-ndjson",
            true,
            Some(identity),
            Some(device_id),
        )?;
        if let Some(e) = Self::classify(&raw) {
            return Err(e);
        }
        let mut resp: IngestResponse =
            serde_json::from_slice(&raw.body).map_err(|e| WireError::Decode(e.to_string()))?;
        if resp.protocol_version > PROTOCOL_VERSION {
            return Err(WireError::ProtocolRetired {
                min: resp.protocol_version,
            });
        }
        if let Some(cfg) = &resp.probe_config {
            if let Err(why) = cfg.validate() {
                log::warn!("sink sent an invalid probe config, keeping the current one: {why}");
                resp.probe_config = None;
            }
        }
        Ok(resp)
    }

    /// `POST /v1/leave`: signed exactly like an ingest (the device id, the
    /// timestamp, the signature over the body as sent), with a small JSON
    /// body that is not compressed. The caller builds the client with
    /// [`LEAVE_TIMEOUT_S`]; this function does not decide what an answer
    /// means for the person, only what the sink said.
    pub fn leave(&self, identity: &Identity, device_id: &str) -> Result<LeaveResponse, WireError> {
        let body = serde_json::to_vec(&LeaveRequest {
            reason: "left".into(),
        })
        .map_err(|e| WireError::Invalid(e.to_string()))?;
        let raw = self.post(
            "/v1/leave",
            &body,
            "application/json",
            false,
            Some(identity),
            Some(device_id),
        )?;
        if let Some(e) = Self::classify(&raw) {
            return Err(e);
        }
        serde_json::from_slice(&raw.body).map_err(|e| WireError::Decode(e.to_string()))
    }

    /// `POST /v1/pair` (2026-10-24), unsigned: whether a home has taken in
    /// the computer holding `secret` (`crate::pairing`).
    pub fn pair(&self, secret: &str) -> Result<PairAnswer, WireError> {
        if !crate::pairing::well_formed(secret) {
            return Err(WireError::Invalid("pairing secret".into()));
        }
        let body = serde_json::to_vec(&PairRequest {
            protocol_version: PROTOCOL_VERSION,
            secret,
        })
        .map_err(|e| WireError::Invalid(e.to_string()))?;
        let raw = self.post("/v1/pair", &body, "application/json", false, None, None)?;
        if let Some(e) = Self::classify(&raw) {
            return Err(e);
        }
        let resp: PairResponse =
            serde_json::from_slice(&raw.body).map_err(|e| WireError::Decode(e.to_string()))?;
        PairAnswer::from_response(resp)
    }

    /// `GET /v1/version`, unsigned.
    pub fn version(&self, platform: &str, arch: &str) -> Result<AgentVersion, WireError> {
        let url = format!("{}/v1/version?platform={platform}&arch={arch}", self.base);
        self.version_at(&url)
    }

    /// Same response contract, selecting a brand's signed macOS archive
    /// rather than the notify-only installer catalogue. Other clients keep
    /// the original route and behavior.
    pub fn mac_update_version(&self, brand: &str, arch: &str) -> Result<AgentVersion, WireError> {
        self.version_at(&Self::mac_update_url(&self.base, brand, arch)?)
    }

    /// The address `mac_update_version` asks, or why it cannot. `aarch64`
    /// is what the agent calls Apple silicon (`std::env::consts::ARCH`,
    /// `platform::arch`) and `arm64` what the catalogue calls it. Until
    /// 2026-09-19 this accepted only the catalogue's spelling, so every
    /// Apple-silicon agent refused its own architecture here, before any
    /// request, at debug level: no Mac was ever offered a release by its
    /// agent, and `autoupdate::decide` waits for an offer, so none
    /// installed one unattended (a MacBook Air and a Mac Studio sat on
    /// 0.1.20 while the sink told them `install: auto` every minute).
    pub fn mac_update_url(base: &str, brand: &str, arch: &str) -> Result<String, WireError> {
        let arch = match arch {
            "aarch64" | "arm64" => "arm64",
            "x86_64" => "x86_64",
            _ => {
                return Err(WireError::Decode(
                    "invalid updater brand or architecture".into(),
                ));
            }
        };
        if !valid_brand_slug(brand) {
            return Err(WireError::Decode(
                "invalid updater brand or architecture".into(),
            ));
        }
        Ok(format!(
            "{base}/v1/version?platform=macos&arch={arch}&brand={brand}&updater=1"
        ))
    }

    /// `GET /updates/<brand>/<platform>/<arch>/latest.json`: the signed
    /// update this sink offers, in the manifest shape the macOS helper
    /// reads too. `None` when it offers none (204). Unsigned and anonymous;
    /// the archive it names is trusted only once its signature verifies
    /// against the key compiled into the agent.
    pub fn update_manifest(
        &self,
        platform: &str,
        brand: &str,
        arch: &str,
    ) -> Result<Option<UpdateManifest>, WireError> {
        if !valid_brand_slug(brand)
            || !matches!(platform, "linux" | "darwin")
            || !matches!(arch, "arm64" | "x86_64")
        {
            return Err(WireError::Decode(
                "invalid update platform, brand or architecture".into(),
            ));
        }
        let url = format!(
            "{}/updates/{brand}/{platform}/{arch}/latest.json",
            self.base
        );
        let mut resp = self
            .agent
            .get(&url)
            .header("User-Agent", &self.user_agent)
            .call()
            .map_err(|e| WireError::Network(e.to_string()))?;
        let status = resp.status().as_u16();
        let (buf, over) = read_capped(&mut resp.body_mut().as_reader(), UpdateManifest::MAX_BYTES)
            .map_err(|e| WireError::Network(e.to_string()))?;
        match status {
            204 => Ok(None),
            200 if over => Err(WireError::Decode("the update manifest is too large".into())),
            200 => UpdateManifest::parse(&buf).map(Some),
            300..=399 => Err(WireError::Server {
                status,
                body: "redirect refused".into(),
            }),
            _ => Err(WireError::Server {
                status,
                body: String::from_utf8_lossy(&buf).chars().take(200).collect(),
            }),
        }
    }

    /// The archive a manifest names, fetched only from this sink's own
    /// assets path (`<sink>/updates/assets/<sha256>`, [`update_asset_ok`]),
    /// never followed through a redirect, and at most [`MAX_UPDATE_BYTES`].
    pub fn update_asset(&self, url: &str) -> Result<Vec<u8>, WireError> {
        if !update_asset_ok(&self.base, url) {
            return Err(WireError::Decode(
                "the update is not offered from this sink's own address".into(),
            ));
        }
        self.fetch_update_asset(url)
    }

    fn fetch_update_asset(&self, url: &str) -> Result<Vec<u8>, WireError> {
        let mut resp = self
            .agent
            .get(url)
            .header("User-Agent", &self.user_agent)
            .call()
            .map_err(|e| WireError::Network(e.to_string()))?;
        let status = resp.status().as_u16();
        read_update_asset_body(status, &mut resp.body_mut().as_reader())
    }

    fn version_at(&self, url: &str) -> Result<AgentVersion, WireError> {
        let mut resp = self
            .agent
            .get(url)
            .header("User-Agent", &self.user_agent)
            .call()
            .map_err(|e| WireError::Network(e.to_string()))?;
        let status = resp.status().as_u16();
        let (buf, over) = read_capped(&mut resp.body_mut().as_reader(), 64 * 1024)
            .map_err(|e| WireError::Network(e.to_string()))?;
        if over {
            return Err(WireError::Decode(
                "the version answer is over 64 KiB; not read".into(),
            ));
        }
        if (300..400).contains(&status) {
            return Err(WireError::Server {
                status,
                body: "redirect refused".into(),
            });
        }
        if status != 200 {
            let raw = RawResponse {
                status,
                body: buf,
                retry_after: None,
            };
            return Err(Self::classify(&raw)
                .unwrap_or_else(|| WireError::Decode("unexpected version response".into())));
        }
        serde_json::from_slice(&buf).map_err(|e| WireError::Decode(e.to_string()))
    }
}

/// The largest signed update archive an agent downloads.
pub const MAX_UPDATE_BYTES: usize = 128 * 1024 * 1024;

fn read_update_asset_body(status: u16, body: &mut dyn Read) -> Result<Vec<u8>, WireError> {
    if status != 200 {
        return Err(WireError::Server {
            status,
            body: "the update archive could not be fetched".into(),
        });
    }
    let (buf, over) =
        read_capped(body, MAX_UPDATE_BYTES).map_err(|e| WireError::Network(e.to_string()))?;
    if over {
        return Err(WireError::Decode("the update archive is too large".into()));
    }
    Ok(buf)
}

/// A signed update, as `GET /updates/<brand>/<platform>/<arch>/latest.json`
/// describes it: Tauri's manifest shape, bounded before and after decoding.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct UpdateManifest {
    pub version: String,
    pub url: String,
    /// Base64 of the minisign signature over the archive's bytes.
    pub signature: String,
}

impl UpdateManifest {
    pub const MAX_BYTES: usize = 16 * 1024;

    pub fn parse(bytes: &[u8]) -> Result<UpdateManifest, WireError> {
        if bytes.len() > Self::MAX_BYTES {
            return Err(WireError::Decode("the update manifest is too large".into()));
        }
        let m: UpdateManifest =
            serde_json::from_slice(bytes).map_err(|e| WireError::Decode(e.to_string()))?;
        let stable = !m.version.is_empty()
            && m.version.len() <= 64
            && m.version.split('.').count() == 3
            && m.version
                .split('.')
                .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
        if !stable || m.signature.is_empty() || m.signature.len() > 2048 || m.url.len() > 4096 {
            return Err(WireError::Decode(
                "the update manifest is not a stable signed release".into(),
            ));
        }
        Ok(m)
    }
}

/// Whether `url` is exactly `<base>/updates/assets/<64 lower-case hex>`:
/// the enrolled sink's own address, its assets path and a digest, nothing
/// else. The same origin rule the macOS helper applies to its download.
pub fn update_asset_ok(base: &str, url: &str) -> bool {
    let base = base.trim_end_matches('/');
    if !base.starts_with("https://") {
        return false;
    }
    url.strip_prefix(base)
        .and_then(|rest| rest.strip_prefix("/updates/assets/"))
        .is_some_and(|d| d.len() == 64 && d.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
}

/// A compiled brand's slug, as the sink's update routes take it.
fn valid_brand_slug(brand: &str) -> bool {
    !brand.is_empty()
        && !brand.starts_with('-')
        && brand.len() <= 64
        && brand
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
}

#[cfg(test)]
mod tests {
    #[test]
    fn an_update_manifest_is_a_bounded_stable_signed_release() {
        let ok = br#"{"version":"0.1.22","url":"https://sink.example/updates/assets/ab","signature":"c2ln"}"#;
        assert_eq!(super::UpdateManifest::parse(ok).unwrap().version, "0.1.22");
        for bad in [
            &br#"{"version":"0.1.22-rc1","url":"u","signature":"s"}"#[..],
            br#"{"version":"0.1","url":"u","signature":"s"}"#,
            br#"{"version":"0.1.22","url":"u","signature":""}"#,
            br#"{"version":"0.1.22","url":"u"}"#,
            b"not json",
        ] {
            assert!(
                super::UpdateManifest::parse(bad).is_err(),
                "{}",
                String::from_utf8_lossy(bad)
            );
        }
        let huge = vec![b' '; super::UpdateManifest::MAX_BYTES + 1];
        assert!(super::UpdateManifest::parse(&huge).is_err());
    }

    #[test]
    fn an_update_asset_error_does_not_read_the_body() {
        use std::io::Write;
        struct Counting {
            remaining: usize,
            read: usize,
        }
        impl Read for Counting {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                let n = buf.len().min(self.remaining);
                buf[..n].fill(b'x');
                self.remaining -= n;
                self.read += n;
                Ok(n)
            }
        }
        let mut body = Counting {
            remaining: 4 * 1024 * 1024,
            read: 0,
        };
        let err = super::read_update_asset_body(500, &mut body).unwrap_err();
        assert!(
            matches!(err, WireError::Server { status: 500, .. }),
            "{err:?}"
        );
        assert_eq!(body.read, 0, "non-200 update read {} body bytes", body.read);
        let ok = super::read_update_asset_body(200, &mut &b"archive"[..]).unwrap();
        assert_eq!(ok, b"archive");

        // End-to-end over HTTP: a 500 response whose body never arrives still
        // returns Server { status: 500 } instead of stalling to read the body.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let (done, wait) = std::sync::mpsc::channel::<()>();
        let srv = std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            let mut req = [0u8; 1024];
            let _ = conn.read(&mut req);
            let _ = conn.write_all(
                b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 4194304\r\nConnection: close\r\n\r\n",
            );
            let _ = conn.flush();
            let _ = wait.recv_timeout(Duration::from_secs(30));
        });
        let client = Client::with_timeout(
            &base,
            "0.1.83",
            "linux",
            "x86_64",
            Duration::from_millis(400),
        );
        let url = format!("{base}/updates/assets/{}", "a".repeat(64));
        let got = client.fetch_update_asset(&url);
        let _ = done.send(());
        let _ = srv.join();
        assert!(
            matches!(got, Err(WireError::Server { status: 500, .. })),
            "expected immediate HTTP 500 without reading body, got {got:?}"
        );
    }

    #[test]
    fn an_update_is_fetched_only_from_the_sinks_own_assets_path() {
        let digest = "a".repeat(64);
        let base = "https://sink.example:8443";
        assert!(super::update_asset_ok(
            base,
            &format!("{base}/updates/assets/{digest}")
        ));
        assert!(super::update_asset_ok(
            &format!("{base}/"),
            &format!("{base}/updates/assets/{digest}")
        ));
        for bad in [
            format!("https://elsewhere.example/updates/assets/{digest}"),
            format!("https://sink.example/updates/assets/{digest}"),
            format!("{base}/updates/assets/{}", "A".repeat(64)),
            format!("{base}/updates/assets/{digest}?x=1"),
            format!("{base}/updates/assets/{digest}/../x"),
            format!("{base}/download/linux/x86_64"),
            format!("{base}.evil.example/updates/assets/{digest}"),
        ] {
            assert!(!super::update_asset_ok(base, &bad), "{bad}");
        }
        assert!(!super::update_asset_ok(
            "http://sink.example",
            &format!("http://sink.example/updates/assets/{digest}")
        ));
    }

    #[test]
    fn a_refusal_reason_is_one_clean_bounded_line() {
        assert_eq!(
            blocked_reason("No route to host (os error 65)"),
            "No route to host (os error 65)"
        );
        assert_eq!(
            blocked_reason("  Operation\tnot\n permitted\r\n (os error 1) "),
            "Operation not permitted (os error 1)"
        );
        assert_eq!(blocked_reason(""), "");
        let long = "é".repeat(200);
        let cut = blocked_reason(&long);
        assert!(
            cut.len() <= MAX_BLOCKED_REASON_BYTES && !cut.is_empty(),
            "{}",
            cut.len()
        );
        assert!(cut.chars().all(|c| c == 'é'), "cut on a character boundary");
        let words = "refused ".repeat(40);
        let cut = blocked_reason(&words);
        assert!(cut.len() <= MAX_BLOCKED_REASON_BYTES && cut.starts_with("refused refused"));
        assert!(!cut.ends_with(' '));
    }

    use super::*;
    use ed25519_dalek::Verifier;

    #[test]
    fn signing_message_shape() {
        let m = signing_message("POST", "/v1/ingest", 1757300123, b"{}");
        let s = String::from_utf8(m).unwrap();
        let lines: Vec<&str> = s.split('\n').collect();
        assert_eq!(lines.len(), 5);
        assert_eq!(lines[0], "hopsense-v1");
        assert_eq!(lines[1], "POST");
        assert_eq!(lines[2], "/v1/ingest");
        assert_eq!(lines[3], "1757300123");
        assert_eq!(
            lines[4],
            "44136fa355b3678a1146ad16f7e8649e94fb4fc21fe77e8310c060f61caaff8a"
        );
        assert!(!s.ends_with('\n'));
    }

    #[test]
    fn signature_verifies_with_the_public_key() {
        let dir = tempfile::tempdir().unwrap();
        let id = Identity::load_or_create(dir.path()).unwrap();
        let header = signature_header(&id, "POST", "/v1/enrol", 1, b"body");
        let b64 = header.strip_prefix("ed25519:").unwrap();
        let sig_bytes: [u8; 64] = B64.decode(b64).unwrap().try_into().unwrap();
        let sig = ed25519_dalek::Signature::from_bytes(&sig_bytes);
        assert!(
            id.verifying_key()
                .verify(&signing_message("POST", "/v1/enrol", 1, b"body"), &sig)
                .is_ok()
        );
        assert!(
            id.verifying_key()
                .verify(&signing_message("POST", "/v1/enrol", 2, b"body"), &sig)
                .is_err()
        );
    }

    #[test]
    fn http_sinks_are_allowed_on_the_lan_only() {
        use SinkTransport::*;
        assert_eq!(check_sink_url("https://sink.example"), Ok(Https));
        assert_eq!(check_sink_url("https://203.0.113.5:8443/x"), Ok(Https));
        assert_eq!(check_sink_url("http://localhost:8080"), Ok(DevHttp));
        assert_eq!(check_sink_url("http://LOCALHOST"), Ok(DevHttp));
        assert_eq!(check_sink_url("http://127.0.0.1:8080/"), Ok(DevHttp));
        assert_eq!(check_sink_url("http://192.168.1.10:8080"), Ok(DevHttp));
        assert_eq!(check_sink_url("http://10.0.0.5"), Ok(DevHttp));
        assert_eq!(check_sink_url("http://172.16.4.4:8080/v1"), Ok(DevHttp));
        assert_eq!(check_sink_url("http://169.254.1.1"), Ok(DevHttp));
        assert_eq!(check_sink_url("http://[::1]:8080"), Ok(DevHttp));
        assert_eq!(check_sink_url("http://[fd00::1]:8080"), Ok(DevHttp));
        assert_eq!(check_sink_url("http://[fe80::1%25en0]:8080"), Ok(DevHttp));
        assert!(
            check_sink_url("http://203.0.113.5:8080").is_err(),
            "public address"
        );
        assert!(
            check_sink_url("http://100.64.0.1").is_err(),
            "CGNAT is not the LAN"
        );
        assert!(
            check_sink_url("http://sink.example").is_err(),
            "a hostname cannot be known private"
        );
        assert!(check_sink_url("http://[2001:db8::1]").is_err());
        assert!(check_sink_url("ftp://localhost").is_err());
        assert!(check_sink_url("localhost:8080").is_err());
        assert!(check_sink_url("http://").is_err());
        assert!(check_sink_url("http://user@203.0.113.5").is_err());
    }

    #[test]
    fn verifier_accepts_ours_and_rejects_mutations() {
        let dir = tempfile::tempdir().unwrap();
        let id = Identity::load_or_create(dir.path()).unwrap();
        let pk = id.public_key_str();
        let sig = signature_header(&id, "POST", "/v1/ingest", 10, b"body");
        assert!(verify_signature(
            &pk,
            "POST",
            "/v1/ingest",
            10,
            b"body",
            &sig
        ));
        assert!(!verify_signature(
            &pk,
            "POST",
            "/v1/enrol",
            10,
            b"body",
            &sig
        ));
        assert!(!verify_signature(
            &pk,
            "POST",
            "/v1/ingest",
            11,
            b"body",
            &sig
        ));
        assert!(!verify_signature(
            &pk,
            "POST",
            "/v1/ingest",
            10,
            b"bodz",
            &sig
        ));
        assert!(!verify_signature(
            &pk,
            "GET",
            "/v1/ingest",
            10,
            b"body",
            &sig
        ));
        let other = Identity::load_or_create(tempfile::tempdir().unwrap().path()).unwrap();
        assert!(!verify_signature(
            &other.public_key_str(),
            "POST",
            "/v1/ingest",
            10,
            b"body",
            &sig
        ));
        assert!(!verify_signature(
            &pk,
            "POST",
            "/v1/ingest",
            10,
            b"body",
            &sig[..sig.len() - 4]
        ));
        assert!(!verify_signature(
            &pk,
            "POST",
            "/v1/ingest",
            10,
            b"body",
            "ed25519:not-base64!"
        ));
        assert!(!verify_signature(
            "rsa:abc",
            "POST",
            "/v1/ingest",
            10,
            b"body",
            &sig
        ));
    }

    #[test]
    fn probe_config_rejects_lan_targets() {
        let mut cfg = ProbeConfig::default();
        assert!(cfg.validate().is_ok());
        cfg.internet[0].target = "192.168.1.1".into();
        assert!(cfg.validate().unwrap_err().contains("LAN"));
        cfg.internet[0].target = "100.64.0.1".into();
        assert!(cfg.validate().is_err());
        cfg.internet[0].target = "1.1.1.1".into();
        cfg.edge.push(InstrumentCfg {
            sni: None,
            path: None,
            observed: false,
            key: "icmp-edge".into(),
            kind: Kind::Icmp,
            target: "10.0.0.1".into(),
            port: None,
        });
        assert!(
            cfg.validate().is_ok(),
            "edge instruments may be inside the ISP's network"
        );
        cfg.probe_interval_ms = 100;
        assert!(cfg.validate().is_err());
        cfg.probe_interval_ms = 500;
        cfg.internet.clear();
        assert!(cfg.validate().is_err());
    }

    fn resolver(
        map: Vec<(&'static str, Vec<&'static str>)>,
    ) -> impl Fn(&str) -> std::io::Result<Vec<IpAddr>> {
        move |host: &str| {
            map.iter()
                .find(|(h, _)| *h == host)
                .map(|(_, ips)| ips.iter().map(|i| i.parse().unwrap()).collect())
                .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "no such host"))
        }
    }

    /// Security review S12: no instrument may point at an address this
    /// machine reaches directly on its own network. A private edge target
    /// the routing table puts beyond the router is the ISP's network and
    /// stays allowed.
    #[test]
    fn vetting_refuses_a_target_on_this_machines_own_network() {
        let cfg = cfg_with(
            &[
                ("icmp-anchor", Kind::Icmp, "1.1.1.1"),
                ("tcp-google", Kind::Tcp, "dns.google"),
            ],
            &[("icmp-edge", "10.20.0.1")],
        );
        let dns = resolver(vec![("dns.google", vec!["8.8.8.8"])]);
        let edge: IpAddr = "10.20.0.1".parse().unwrap();
        let vetted = cfg
            .vet_on(&dns, &|_| false)
            .expect("beyond the router: allowed");
        assert_eq!(vetted.address("icmp-edge"), Some(edge));
        let why = cfg.vet_on(&dns, &|ip| ip == edge).unwrap_err();
        assert!(
            why.contains("icmp-edge") && why.contains("its own network"),
            "{why}"
        );
        let why = cfg
            .vet_on(&dns, &|ip| ip == "8.8.8.8".parse::<IpAddr>().unwrap())
            .unwrap_err();
        assert!(
            why.contains("tcp-google"),
            "an internet target on the link too: {why}"
        );
        assert!(
            cfg.vet(&dns).is_ok(),
            "vet without a routing table asks nothing of it"
        );
    }

    /// Security review S12: a tcp or quic instrument probes port 443 and no
    /// other, what EGRESS.md declares.
    #[test]
    fn tcp_and_quic_instruments_probe_port_443_only() {
        let mut cfg = ProbeConfig::default();
        let tcp = cfg
            .internet
            .iter()
            .position(|i| i.kind == Kind::Tcp)
            .expect("the default pool has a tcp instrument");
        for port in [Some(443), None] {
            cfg.internet[tcp].port = port;
            assert!(cfg.validate().is_ok(), "{port:?}");
        }
        for port in [80, 22, 8443] {
            cfg.internet[tcp].port = Some(port);
            let why = cfg.validate().unwrap_err();
            assert!(why.contains("443 only"), "port {port}: {why}");
        }
        // Observed http instruments also probe port 443 only (2026-12-05).
        cfg.internet[tcp].port = Some(443);
        cfg.internet.push(InstrumentCfg {
            key: "http-trace".into(),
            kind: Kind::Http,
            target: "one.one.one.one".into(),
            port: None,
            sni: None,
            path: Some("/cdn-cgi/trace".into()),
            observed: true,
        });
        let http = cfg.internet.len() - 1;
        for port in [None, Some(443)] {
            cfg.internet[http].port = port;
            assert!(cfg.validate().is_ok(), "http {port:?}");
        }
        for port in [0, 80, 22, 8443] {
            cfg.internet[http].port = Some(port);
            let why = cfg.validate().unwrap_err();
            assert!(why.contains("443 only"), "http port {port}: {why}");
        }
    }

    /// The design's example of the `modules` section (part 1: capacity),
    /// with a module this build does not know beside it.
    const MODULES_EXAMPLE: &str = r#"{"capacity":{"enabled":true,"every_min":60,"window":"02:00-06:00","direction":["up"],"streams":[1,4],"seconds":10,"run_mb":100,"daily_mb":1000,"targets":["cloudflare"]},"oneway":{"x":1}}"#;

    fn with_modules(json: &str) -> ProbeConfig {
        ProbeConfig {
            modules: serde_json::from_str(json).unwrap(),
            ..ProbeConfig::default()
        }
    }

    #[test]
    fn capacity_config_round_trips_and_an_unknown_module_is_ignored() {
        let m: Modules = serde_json::from_str(MODULES_EXAMPLE).unwrap();
        let cap = m.capacity.as_ref().expect("capacity parsed");
        assert!(cap.enabled);
        assert_eq!(cap.every_min, 60);
        assert_eq!(cap.window.as_deref(), Some("02:00-06:00"));
        assert_eq!(cap.direction, vec![Direction::Up]);
        assert_eq!(cap.streams, vec![1, 4]);
        assert_eq!(cap.seconds, 10.0);
        assert_eq!((cap.run_mb, cap.daily_mb), (100, 1000));
        assert_eq!(cap.targets, vec!["cloudflare".to_string()]);
        let out = serde_json::to_string(&m).unwrap();
        assert!(!out.contains("oneway"), "{out}");
        assert!(!out.contains("trace"), "{out}");
        assert_eq!(serde_json::from_str::<Modules>(&out).unwrap(), m);

        // In a probe configuration: absent when empty, so a config without
        // modules serialises exactly as before, and read back whole.
        let plain = serde_json::to_value(ProbeConfig::default()).unwrap();
        assert!(plain.get("modules").is_none(), "{plain}");
        let cfg = with_modules(MODULES_EXAMPLE);
        let text = serde_json::to_string(&cfg).unwrap();
        assert_eq!(serde_json::from_str::<ProbeConfig>(&text).unwrap(), cfg);
        // A config from a sink before modules parses with none.
        let old: ProbeConfig = serde_json::from_value(plain).unwrap();
        assert!(old.modules.is_empty());
    }

    /// `trace@1` (2026-12-13): every 5 to 360 minutes, to one or both of
    /// the named targets, each once; a section held to its bounds whether
    /// or not it is enabled, and the whole configuration refused over one.
    #[test]
    fn trace_config_round_trips_and_validate_holds_its_bounds() {
        let json = r#"{"trace":{"enabled":true,"every_min":10,"targets":["cloudflare","google"]}}"#;
        let m: Modules = serde_json::from_str(json).unwrap();
        let t = m.trace.as_ref().expect("trace parsed");
        assert_eq!((t.enabled, t.every_min), (true, 10));
        assert!(!m.is_empty());
        assert_eq!(serde_json::to_string(&m).unwrap(), json);
        assert!(with_modules(json).validate().is_ok());
        for (every, targets, ok) in [
            (5, serde_json::json!(["google"]), true),
            (360, serde_json::json!(["cloudflare"]), true),
            (4, serde_json::json!(["cloudflare"]), false),
            (361, serde_json::json!(["cloudflare"]), false),
            (10, serde_json::json!([]), false),
            (10, serde_json::json!(["cloudflare", "cloudflare"]), false),
            (10, serde_json::json!(["quad9"]), false),
        ] {
            let v = serde_json::json!({"trace": {"enabled": false, "every_min": every, "targets": targets}});
            let cfg = with_modules(&v.to_string());
            assert_eq!(cfg.validate().is_ok(), ok, "{v}");
        }
        // A field it needs, missing: the section does not parse.
        assert!(
            serde_json::from_str::<Modules>(r#"{"trace":{"enabled":true,"targets":["google"]}}"#)
                .is_err()
        );
    }

    #[test]
    fn validate_refuses_capacity_out_of_bounds() {
        let good = with_modules(MODULES_EXAMPLE);
        assert_eq!(good.validate(), Ok(()));
        // `capacity@2`'s bounds (2026-12-10): 1 GB a run and 10 GB a day
        // are taken, as `@1`'s 100 and 1000 still are.
        for (run, daily) in [(1000, 10_000), (100, 1000), (1, 1)] {
            let mut m: serde_json::Value = serde_json::from_str(MODULES_EXAMPLE).unwrap();
            m["capacity"]["run_mb"] = serde_json::json!(run);
            m["capacity"]["daily_mb"] = serde_json::json!(daily);
            assert_eq!(
                with_modules(&m.to_string()).validate(),
                Ok(()),
                "{run}/{daily}"
            );
        }
        let bad: [(&str, serde_json::Value); 18] = [
            ("run_mb", serde_json::json!(0)),
            ("daily_mb", serde_json::json!(0)),
            ("every_min", serde_json::json!(14)),
            ("seconds", serde_json::json!(1.0)),
            ("seconds", serde_json::json!(31.0)),
            ("streams", serde_json::json!([0])),
            ("streams", serde_json::json!([9])),
            ("streams", serde_json::json!([1, 2, 4])),
            ("run_mb", serde_json::json!(1001)),
            ("daily_mb", serde_json::json!(10_001)),
            ("targets", serde_json::json!(["example"])),
            ("targets", serde_json::json!([])),
            ("window", serde_json::json!("25:00-01:00")),
            ("direction", serde_json::json!([])),
            ("window", serde_json::json!("02:00-02:00")),
            ("direction", serde_json::json!(["up", "up"])),
            ("streams", serde_json::json!([4, 4])),
            ("streams", serde_json::json!([1, 1])),
        ];
        for (field, value) in bad {
            let mut m: serde_json::Value = serde_json::from_str(MODULES_EXAMPLE).unwrap();
            m["capacity"][field] = value.clone();
            let cfg = with_modules(&m.to_string());
            assert!(cfg.validate().is_err(), "{field}: {value} was accepted");
        }
        // Further window shapes: wrapping midnight is fine, malformed is not.
        for (window, ok) in [
            ("22:00-06:00", true),
            ("23:00-02:00", true),
            ("00:00-00:00", false),
            ("00:00-23:59", true),
            ("02:60-06:00", false),
            ("2:00-06:00", false),
            ("02:00", false),
            ("02:00-06:00-07:00", false),
            ("+2:00-06:00", false),
        ] {
            let mut m: serde_json::Value = serde_json::from_str(MODULES_EXAMPLE).unwrap();
            m["capacity"]["window"] = serde_json::json!(window);
            let cfg = with_modules(&m.to_string());
            assert_eq!(cfg.validate().is_ok(), ok, "{window}");
        }
    }

    /// `capacity@3` (2026-12-25): a one-shot beside the schedule, read
    /// and written back whole, absent when none; its id a short token and
    /// its `until` a time, or the whole configuration is refused, as any
    /// section out of bounds is. Whether it is due is the clock's question,
    /// never the configuration's: an `until` long past is a valid section.
    #[test]
    fn a_capacity_once_round_trips_and_validate_holds_its_shape() {
        let mut m: serde_json::Value = serde_json::from_str(MODULES_EXAMPLE).unwrap();
        m["capacity"]["once"] = serde_json::json!({"id": "a1B2_c-3", "until": 1767000000});
        let cfg = with_modules(&m.to_string());
        assert_eq!(cfg.validate(), Ok(()));
        let once = cfg.modules.capacity.as_ref().unwrap().once.clone();
        assert_eq!(
            once,
            Some(CapacityOnce {
                id: "a1B2_c-3".into(),
                until: 1767000000
            })
        );
        let text = serde_json::to_string(&cfg.modules).unwrap();
        assert!(
            text.contains(r#""once":{"id":"a1B2_c-3","until":1767000000}"#),
            "{text}"
        );
        // None: absent from the section, which serialises as before.
        let plain = with_modules(MODULES_EXAMPLE);
        assert!(plain.modules.capacity.as_ref().unwrap().once.is_none());
        assert!(
            !serde_json::to_string(&plain.modules)
                .unwrap()
                .contains("once")
        );

        for (id, until, ok) in [
            (serde_json::json!("x"), serde_json::json!(1), true),
            (
                serde_json::json!("a".repeat(32)),
                serde_json::json!(1),
                true,
            ),
            (serde_json::json!(""), serde_json::json!(1767000000), false),
            (
                serde_json::json!("a".repeat(33)),
                serde_json::json!(1767000000),
                false,
            ),
            (
                serde_json::json!("a b"),
                serde_json::json!(1767000000),
                false,
            ),
            (
                serde_json::json!("a.b"),
                serde_json::json!(1767000000),
                false,
            ),
            (serde_json::json!("é"), serde_json::json!(1767000000), false),
            (serde_json::json!("ok"), serde_json::json!(0), false),
            (serde_json::json!("ok"), serde_json::json!(-5), false),
        ] {
            let mut m: serde_json::Value = serde_json::from_str(MODULES_EXAMPLE).unwrap();
            m["capacity"]["once"] = serde_json::json!({"id": id, "until": until});
            assert_eq!(
                with_modules(&m.to_string()).validate().is_ok(),
                ok,
                "{id} {until}"
            );
        }
        // A once missing either field does not parse; a fraction is not a time.
        for once in [
            serde_json::json!({"id": "ok"}),
            serde_json::json!({"until": 1}),
            serde_json::json!({"id": "ok", "until": 1.5}),
            serde_json::json!({"id": 7, "until": 1}),
        ] {
            let mut m: serde_json::Value = serde_json::from_str(MODULES_EXAMPLE).unwrap();
            m["capacity"]["once"] = once.clone();
            assert!(
                serde_json::from_value::<Modules>(m.clone()).is_err(),
                "{once}"
            );
        }
    }

    /// The clock's half: due only before `until`, and only within an hour
    /// of it, so a one-shot set far ahead (a fault, or this clock far
    /// behind the sink's) never runs, and one past its time never does.
    #[test]
    fn a_once_is_live_only_in_the_hour_before_its_until() {
        let once = CapacityOnce {
            id: "t".into(),
            until: 10_000,
        };
        let ahead = CAPACITY_ONCE_AHEAD_MAX_S as f64;
        assert!(once.live(9_999.0));
        assert!(once.live(10_000.0 - ahead), "exactly an hour ahead");
        assert!(
            !once.live(10_000.0 - ahead - 1.0),
            "more than an hour ahead"
        );
        assert!(!once.live(10_000.0), "at until");
        assert!(!once.live(10_001.0), "past until");
        assert!(!once.live(f64::NAN), "no clock");
    }

    #[test]
    fn same_probes_ignores_version_and_modules_only() {
        let a = ProbeConfig::default();
        let b = ProbeConfig {
            version: a.version + 1,
            ..with_modules(MODULES_EXAMPLE)
        };
        assert_ne!(a, b);
        assert!(a.same_probes(&b));
        assert!(b.same_probes(&a));
        let c = ProbeConfig {
            upload_interval_s: a.upload_interval_s + 60,
            ..a.clone()
        };
        assert!(!a.same_probes(&c));
    }

    /// `dns_server` (2026-12-10): a sink's word, read; absent, null, a word
    /// this build does not know or a value that is not a word says nothing
    /// and never fails the configuration; never written absent; and a
    /// change of it alone is not a change of the probes.
    #[test]
    fn dns_server_is_read_leniently_and_changes_no_probe() {
        use crate::probe::dns_server::Say;
        let base = serde_json::to_value(ProbeConfig::default()).unwrap();
        assert!(base.get("dns_server").is_none(), "{base}");
        let with = |v: serde_json::Value| {
            let mut j = base.clone();
            j["dns_server"] = v;
            serde_json::from_value::<ProbeConfig>(j).expect("the configuration parses")
        };
        assert_eq!(
            with(serde_json::json!("address")).dns_server,
            Some(Say::Address)
        );
        assert_eq!(
            with(serde_json::json!("whose")).dns_server,
            Some(Say::Whose)
        );
        for unknown in [
            serde_json::json!("everything"),
            serde_json::json!(null),
            serde_json::json!(true),
            serde_json::json!({"say": "address"}),
        ] {
            assert_eq!(with(unknown.clone()).dns_server, None, "{unknown}");
        }
        let said = with(serde_json::json!("address"));
        let back: ProbeConfig =
            serde_json::from_str(&serde_json::to_string(&said).unwrap()).unwrap();
        assert_eq!(back, said, "round-trips");
        assert!(said.same_probes(&ProbeConfig::default()));
        assert_ne!(said, ProbeConfig::default());
    }

    #[test]
    fn envelope_carries_modules_only_when_given() {
        let envelope = |modules: Option<Vec<String>>| Envelope {
            kind_tag: "envelope".into(),
            protocol_version: PROTOCOL_VERSION,
            device_id: "d_x".into(),
            agent_version: "0.1.0".into(),
            spec_version: SPEC_VERSION.into(),
            probe_config_version: 1,
            sent_at: 1,
            can_update: None,
            dashboard_token_hash: None,
            modules,
            modules_said: None,
        };
        let none = serde_json::to_value(envelope(None)).unwrap();
        assert!(none.get("modules").is_none(), "{none}");
        assert!(none.get("modules_said").is_none(), "{none}");
        let some = serde_json::to_value(envelope(Some(
            MODULES_SUPPORTED.iter().map(|m| m.to_string()).collect(),
        )))
        .unwrap();
        assert_eq!(
            some["modules"],
            serde_json::json!([
                "peak@1",
                "kicks@1",
                "capacity@1",
                "capacity@2",
                "capacity@3",
                "trace@1"
            ])
        );
    }

    fn cfg_with(internet: &[(&str, Kind, &str)], edge: &[(&str, &str)]) -> ProbeConfig {
        ProbeConfig {
            internet: internet
                .iter()
                .map(|(k, kind, t)| InstrumentCfg {
                    sni: None,
                    path: None,
                    observed: false,
                    key: k.to_string(),
                    kind: *kind,
                    target: t.to_string(),
                    port: None,
                })
                .collect(),
            edge: edge
                .iter()
                .map(|(k, t)| InstrumentCfg {
                    sni: None,
                    path: None,
                    observed: false,
                    key: k.to_string(),
                    kind: Kind::Icmp,
                    target: t.to_string(),
                    port: None,
                })
                .collect(),
            ..ProbeConfig::default()
        }
    }

    #[test]
    fn a_hostname_resolving_to_a_private_address_rejects_the_whole_config() {
        let cfg = cfg_with(
            &[
                ("a", Kind::Icmp, "1.1.1.1"),
                ("b", Kind::Tcp, "internal.corp.example"),
            ],
            &[],
        );
        assert!(
            cfg.validate().is_ok(),
            "the literal rule alone lets a hostname through"
        );
        let r = resolver(vec![("internal.corp.example", vec!["10.0.0.1"])]);
        let err = cfg.vet(&r).unwrap_err();
        assert!(err.contains("10.0.0.1") && err.contains("private"), "{err}");
    }

    #[test]
    fn dual_stack_with_one_private_answer_is_rejected() {
        let cfg = cfg_with(&[("a", Kind::Tcp, "dual.example")], &[]);
        let r = resolver(vec![("dual.example", vec!["203.0.113.7", "fd00::1"])]);
        let err = cfg.vet(&r).unwrap_err();
        assert!(
            err.contains("fd00::1") && err.contains("unique local"),
            "{err}"
        );
        // IPv4 hidden in IPv6 is unwrapped before the rule.
        let r = resolver(vec![(
            "dual.example",
            vec!["203.0.113.7", "::ffff:192.168.1.1"],
        )]);
        let err = cfg.vet(&r).unwrap_err();
        assert!(err.contains("private"), "{err}");
        // Loopback, CGNAT and link-local answers too.
        for bad in [
            "127.0.0.1",
            "100.64.3.4",
            "169.254.1.1",
            "fe80::1",
            "224.0.0.1",
            "0.0.0.0",
        ] {
            let r = resolver(vec![("dual.example", vec!["203.0.113.7", bad])]);
            assert!(cfg.vet(&r).is_err(), "{bad} must be refused");
        }
    }

    #[test]
    fn public_only_answers_are_accepted_and_used_as_resolved() {
        let cfg = cfg_with(
            &[
                ("a", Kind::Icmp, "1.1.1.1"),
                ("b", Kind::Tcp, "pub.example"),
            ],
            &[("e", "10.0.0.1")],
        );
        let r = resolver(vec![("pub.example", vec!["2001:db8::1", "203.0.113.9"])]);
        let v = cfg.vet(&r).unwrap();
        assert_eq!(v.address("a"), Some("1.1.1.1".parse().unwrap()));
        assert_eq!(
            v.address("b"),
            Some("203.0.113.9".parse().unwrap()),
            "the first IPv4 of what was vetted"
        );
        assert_eq!(
            v.address("e"),
            Some("10.0.0.1".parse().unwrap()),
            "edge may be private"
        );
        assert_eq!(v.address("nope"), None);
        // A name that does not resolve, or resolves to nothing, rejects too.
        assert!(cfg.vet(&resolver(vec![])).is_err());
        assert!(cfg.vet(&resolver(vec![("pub.example", vec![])])).is_err());
    }

    #[test]
    fn edge_may_be_private_but_not_this_machine_or_this_link() {
        for bad in [
            "127.0.0.1",
            "169.254.9.9",
            "::1",
            "fe80::2",
            "224.0.0.5",
            "255.255.255.255",
        ] {
            let cfg = cfg_with(&[("a", Kind::Icmp, "1.1.1.1")], &[("e", bad)]);
            assert!(
                cfg.vet(&resolver(vec![])).is_err(),
                "{bad} may not be an edge"
            );
        }
        for ok in [
            "10.1.2.3",
            "172.16.0.1",
            "192.168.0.1",
            "100.64.0.1",
            "203.0.113.1",
        ] {
            let cfg = cfg_with(&[("a", Kind::Icmp, "1.1.1.1")], &[("e", ok)]);
            assert!(cfg.vet(&resolver(vec![])).is_ok(), "{ok} is a fine edge");
        }
    }

    #[test]
    fn instrument_counts_and_probe_rate_at_and_over_the_cap() {
        let mut internet: Vec<(String, Kind, String)> = (0..MAX_INTERNET_INSTRUMENTS)
            .map(|i| (format!("i{i}"), Kind::Tcp, format!("203.0.113.{}", i + 1)))
            .collect();
        let edge: Vec<(String, String)> = (0..MAX_EDGE_INSTRUMENTS)
            .map(|i| (format!("e{i}"), format!("10.0.0.{}", i + 1)))
            .collect();
        let build = |internet: &[(String, Kind, String)], edge: &[(String, String)]| ProbeConfig {
            internet: internet
                .iter()
                .map(|(k, kind, t)| InstrumentCfg {
                    sni: None,
                    path: None,
                    observed: false,
                    key: k.clone(),
                    kind: *kind,
                    target: t.clone(),
                    port: None,
                })
                .collect(),
            edge: edge
                .iter()
                .map(|(k, t)| InstrumentCfg {
                    sni: None,
                    path: None,
                    observed: false,
                    key: k.clone(),
                    kind: Kind::Icmp,
                    target: t.clone(),
                    port: None,
                })
                .collect(),
            ..ProbeConfig::default()
        };
        let at_cap = build(&internet, &edge);
        assert!(at_cap.validate().is_ok(), "{:?}", at_cap.validate());
        // 10 TCP at 1/s + 4 edge ICMP at 2/s + gateway 2/s = 20/s, under 40.
        assert!((at_cap.probes_per_second() - 20.0).abs() < 1e-9);
        internet.push(("i10".into(), Kind::Tcp, "203.0.113.99".into()));
        assert!(
            build(&internet, &edge)
                .validate()
                .unwrap_err()
                .contains("at most 10")
        );
        internet.pop();
        let mut edge5 = edge.clone();
        edge5.push(("e4".into(), "10.0.0.9".into()));
        assert!(
            build(&internet, &edge5)
                .validate()
                .unwrap_err()
                .contains("at most 4")
        );
        // The default pool: gateway 2/s + one ICMP 2/s + three TCP = 7/s.
        assert!((ProbeConfig::default().probes_per_second() - 7.0).abs() < 1e-9);
        // The sink's two boundary cases, pinned so both sides refuse the
        // same configs: eight ICMP instruments plus the gateway (eight,
        // whatever the count cap is, so the rate cases stay the sink's).
        let fast: Vec<(String, Kind, String)> = (0..8)
            .map(|i| (format!("i{i}"), Kind::Icmp, format!("203.0.113.{}", i + 1)))
            .collect();
        let mut cfg = build(&fast, &[]);
        cfg.probe_interval_ms = 200;
        assert!(
            (cfg.probes_per_second() - 45.0).abs() < 1e-9,
            "45/s at 200 ms"
        );
        assert!(
            cfg.validate().unwrap_err().contains("probes a second"),
            "refused"
        );
        cfg.probe_interval_ms = 250;
        assert!(
            (cfg.probes_per_second() - 36.0).abs() < 1e-9,
            "36/s at 250 ms"
        );
        assert!(cfg.validate().is_ok(), "accepted");
        // With the four edge instruments too: 65/s at 200 ms, 26/s at 500 ms.
        let mut cfg = build(&fast, &edge);
        cfg.probe_interval_ms = 200;
        assert!((cfg.probes_per_second() - 65.0).abs() < 1e-9);
        assert!(cfg.validate().is_err());
        cfg.probe_interval_ms = 500;
        assert!((cfg.probes_per_second() - 26.0).abs() < 1e-9);
        assert!(cfg.validate().is_ok());
    }

    #[test]
    fn a_quic_instrument_costs_one_probe_a_second_toward_the_cap_observed_or_not() {
        // The sink's formula (probeconfig.ProbesPerSecond) counts a QUIC
        // handshake like a TCP one; "observed" changes where the samples
        // go, never what they cost, so both sides refuse the same configs.
        let quic = InstrumentCfg {
            key: "quic-google".into(),
            kind: Kind::Quic,
            target: "dns.google".into(),
            port: Some(443),
            sni: Some("dns.google".into()),
            path: None,
            observed: true,
        };
        let mut cfg = ProbeConfig::default();
        cfg.internet.push(quic.clone());
        assert!((cfg.probes_per_second() - 8.0).abs() < 1e-9, "7/s + 1/s");
        assert!(cfg.validate().is_ok(), "{:?}", cfg.validate());
        // Seven ICMP at 200 ms plus the gateway is 40/s, exactly the cap;
        // the observed handshake tips it to 41/s and the config is refused.
        let mut fast = ProbeConfig {
            internet: (0..7)
                .map(|i| InstrumentCfg {
                    key: format!("i{i}"),
                    kind: Kind::Icmp,
                    target: format!("203.0.113.{}", i + 1),
                    port: None,
                    sni: None,
                    path: None,
                    observed: false,
                })
                .collect(),
            edge: vec![],
            probe_interval_ms: 200,
            ..ProbeConfig::default()
        };
        assert!((fast.probes_per_second() - 40.0).abs() < 1e-9);
        assert!(fast.validate().is_ok(), "{:?}", fast.validate());
        fast.internet.push(quic);
        assert!((fast.probes_per_second() - 41.0).abs() < 1e-9);
        assert!(
            fast.validate().unwrap_err().contains("probes a second"),
            "an observed instrument still costs its packets"
        );
    }

    #[test]
    fn a_dns_or_http_instrument_is_observed_costs_its_own_cadence_and_is_never_vetted_as_an_address()
     {
        let dns = InstrumentCfg {
            key: "dns-resolver".into(),
            kind: Kind::Dns,
            target: "dns.example".into(),
            port: None,
            sni: None,
            path: None,
            observed: true,
        };
        let http = InstrumentCfg {
            key: "http-trace".into(),
            kind: Kind::Http,
            target: "trace.example".into(),
            port: None,
            sni: None,
            path: Some("/cdn-cgi/trace".into()),
            observed: true,
        };
        let mut cfg = ProbeConfig::default();
        cfg.internet.push(dns.clone());
        cfg.internet.push(http.clone());
        assert!(cfg.validate().is_ok(), "{:?}", cfg.validate());
        // 7/s pool + one lookup every 5 s + one request a minute.
        assert!(
            (cfg.probes_per_second() - (7.0 + 0.2 + 1.0 / 60.0)).abs() < 1e-9,
            "{}",
            cfg.probes_per_second()
        );
        // The zone is never resolved at vetting; the http host is, like any
        // connected instrument, and an unresolvable one fails the config.
        let asked = std::cell::RefCell::new(Vec::new());
        let resolve = |host: &str| -> std::io::Result<Vec<IpAddr>> {
            asked.borrow_mut().push(host.to_string());
            Ok(vec!["203.0.113.80".parse().unwrap()])
        };
        let vetted = cfg.vet(&resolve).unwrap();
        assert!(
            !asked.borrow().iter().any(|h| h == "dns.example"),
            "{:?}",
            asked.borrow()
        );
        assert!(asked.borrow().iter().any(|h| h == "trace.example"));
        assert_eq!(vetted.address("dns-resolver"), None);
        assert!(vetted.address("http-trace").is_some());

        let refused = |mutate: &dyn Fn(&mut InstrumentCfg), base: &InstrumentCfg| {
            let mut cfg = ProbeConfig::default();
            let mut i = base.clone();
            mutate(&mut i);
            cfg.internet.push(i);
            cfg.validate().is_err()
        };
        assert!(
            refused(&|i| i.observed = false, &dns),
            "a dns instrument must be observed"
        );
        assert!(
            refused(&|i| i.observed = false, &http),
            "an http instrument must be observed"
        );
        assert!(
            refused(&|i| i.target = "192.0.2.1".into(), &dns),
            "a zone is not an address"
        );
        assert!(
            refused(&|i| i.target = "localzone".into(), &dns),
            "a zone has two labels"
        );
        assert!(
            refused(&|i| i.port = Some(53), &dns),
            "a dns instrument has no port"
        );
        assert!(refused(&|i| i.path = Some("/x".into()), &dns), "nor a path");
        assert!(
            refused(&|i| i.path = None, &http),
            "an http instrument needs a path"
        );
        assert!(
            refused(&|i| i.path = Some("/a b".into()), &http),
            "a path cannot split a request"
        );
        assert!(
            refused(&|i| i.target = "203.0.113.80".into(), &http),
            "a certificate is for a name"
        );
        assert!(
            refused(&|i| i.sni = Some("x.example".into()), &http),
            "the target is the name"
        );
        let mut tcp = dns.clone();
        tcp.kind = Kind::Tcp;
        tcp.observed = false;
        tcp.port = Some(443);
        assert!(
            refused(&|i| i.path = Some("/x".into()), &tcp),
            "path is only for http"
        );
    }
    /// design/dns.md: a `dns-common` instrument has
    /// no target of its own — the resolvers are read on the device — and
    /// no port, sni or path; it is observed only and costs a tenth of a
    /// probe a second.
    #[test]
    fn a_dns_common_instrument_is_observed_has_no_target_and_costs_a_tenth_of_a_second() {
        let common = InstrumentCfg {
            key: "dns-common".into(),
            kind: Kind::DnsCommon,
            target: String::new(),
            port: None,
            sni: None,
            path: None,
            observed: true,
        };
        let mut cfg = ProbeConfig::default();
        cfg.internet.push(common.clone());
        assert!(cfg.validate().is_ok(), "{:?}", cfg.validate());
        assert!(
            (cfg.probes_per_second() - (7.0 + 0.1)).abs() < 1e-9,
            "{}",
            cfg.probes_per_second()
        );
        // Nothing is resolved for it at vetting, and it has no address.
        let asked = std::cell::RefCell::new(Vec::new());
        let resolve = |host: &str| -> std::io::Result<Vec<IpAddr>> {
            asked.borrow_mut().push(host.to_string());
            Ok(vec!["203.0.113.80".parse().unwrap()])
        };
        let vetted = cfg.vet(&resolve).unwrap();
        assert!(
            asked.borrow().iter().all(|h| !h.is_empty()),
            "only the default pool's names were resolved: {:?}",
            asked.borrow()
        );
        assert_eq!(vetted.address("dns-common"), None);
        // On the wire the entry carries no target at all, and one served
        // without it parses.
        let json = serde_json::to_string(&common).unwrap();
        assert_eq!(
            json,
            r#"{"key":"dns-common","kind":"dns-common","observed":true}"#
        );
        assert_eq!(
            serde_json::from_str::<InstrumentCfg>(&json).unwrap(),
            common
        );
        let served = r#"{"version": 9, "internet": [
            {"key": "icmp-anchor", "kind": "icmp", "target": "1.1.1.1"},
            {"key": "tcp-anchor", "kind": "tcp", "target": "1.1.1.1", "port": 443},
            {"key": "dns-common", "kind": "dns-common", "observed": true}
          ]}"#;
        let cfg: ProbeConfig = serde_json::from_str(served).unwrap();
        assert!(cfg.validate().is_ok(), "{:?}", cfg.validate());
        assert_eq!(cfg.internet[2].kind, Kind::DnsCommon);
        assert_eq!(cfg.internet[2].target, "");

        let refused = |mutate: &dyn Fn(&mut InstrumentCfg)| {
            let mut cfg = ProbeConfig::default();
            let mut i = common.clone();
            mutate(&mut i);
            cfg.internet.push(i);
            cfg.validate().is_err()
        };
        assert!(
            refused(&|i| i.observed = false),
            "a dns-common instrument must be observed"
        );
        assert!(
            refused(&|i| i.target = "203.0.113.53".into()),
            "the resolvers are the system's, never a target"
        );
        assert!(
            refused(&|i| i.target = "resolver.example".into()),
            "nor a name"
        );
        assert!(refused(&|i| i.port = Some(53)), "no port");
        assert!(refused(&|i| i.sni = Some("x.example".into())), "no sni");
        assert!(refused(&|i| i.path = Some("/x".into())), "no path");
        assert!(refused(&|i| i.key = String::new()), "a key it must have");
        // An empty target is only a dns-common instrument's.
        let mut cfg = ProbeConfig::default();
        cfg.internet.push(InstrumentCfg {
            kind: Kind::Tcp,
            observed: false,
            port: Some(443),
            ..common.clone()
        });
        assert!(
            cfg.validate().unwrap_err().contains("empty key or target"),
            "{:?}",
            cfg.validate()
        );
        // And on the edge it is refused as every observed instrument is.
        let mut cfg = ProbeConfig::default();
        cfg.edge.push(common.clone());
        assert!(cfg.validate().is_err());
    }

    #[test]
    fn an_instrument_of_a_kind_this_agent_does_not_know_is_skipped_and_the_rest_is_kept() {
        // A sink one release ahead serves a kind this build has never heard
        // of; the response still parses and the known instruments run.
        let json = r#"{"version": 7, "internet": [
            {"key": "icmp-anchor", "kind": "icmp", "target": "1.1.1.1"},
            {"key": "dnssec-x", "kind": "dnssec", "target": "1.1.1.1", "port": 53, "flavour": "odd"},
            {"key": "tcp-anchor", "kind": "tcp", "target": "1.1.1.1", "port": 443}
          ], "edge": [{"key": "sonar-edge", "kind": "sonar", "target": "10.0.0.1"}]}"#;
        let cfg: ProbeConfig = serde_json::from_str(json).unwrap();
        let keys: Vec<&str> = cfg.internet.iter().map(|i| i.key.as_str()).collect();
        assert_eq!(keys, ["icmp-anchor", "tcp-anchor"]);
        assert!(cfg.edge.is_empty(), "{:?}", cfg.edge);
        assert_eq!(cfg.version, 7);
        assert!(cfg.validate().is_ok(), "{:?}", cfg.validate());
        // The same through an ingest response, which is where it arrives.
        let resp: IngestResponse = serde_json::from_str(&format!(
            r#"{{"protocol_version": 1, "accepted": 1, "duplicates": 0, "rejected": [], "probe_config": {json}}}"#
        ))
        .unwrap();
        assert_eq!(resp.probe_config.unwrap().internet.len(), 2);
    }

    #[test]
    fn a_malformed_entry_of_a_known_kind_still_fails_the_whole_response() {
        // Leniency is for kinds we do not know, never for entries we do:
        // a tcp instrument without a target is the sink's mistake, and the
        // agent keeps its current configuration rather than half of a new one.
        let json = r#"{"version": 7, "internet": [
            {"key": "icmp-anchor", "kind": "icmp", "target": "1.1.1.1"},
            {"key": "tcp-anchor", "kind": "tcp"}]}"#;
        let err = serde_json::from_str::<ProbeConfig>(json)
            .unwrap_err()
            .to_string();
        assert!(err.contains("tcp") && err.contains("malformed"), "{err}");
        // And an entry with no kind at all is not "unknown", it is wrong.
        let json = r#"{"version": 7, "internet": [{"key": "x", "target": "1.1.1.1"}]}"#;
        assert!(serde_json::from_str::<ProbeConfig>(json).is_err());
    }

    /// Security review S13: a sink's upload limits are held to the agent's
    /// own bounds. Zero would upload at every tick, a huge batch would read
    /// the whole queue, and a huge body overflowed the batch arithmetic.
    #[test]
    fn upload_limits_are_held_to_the_agents_own_bounds() {
        let base = UploadLimits::default();
        assert!(base.validate().is_ok(), "the defaults are inside");
        for bad in [
            UploadLimits {
                interval_s: 0,
                ..base.clone()
            },
            UploadLimits {
                interval_s: 9,
                ..base.clone()
            },
            UploadLimits {
                interval_s: 3601,
                ..base.clone()
            },
            UploadLimits {
                max_lines: 0,
                ..base.clone()
            },
            UploadLimits {
                max_lines: 10_001,
                ..base.clone()
            },
            UploadLimits {
                max_lines: usize::MAX,
                ..base.clone()
            },
            UploadLimits {
                max_body_bytes: 0,
                ..base.clone()
            },
            UploadLimits {
                max_body_bytes: MAX_LINE_BYTES,
                ..base.clone()
            },
            UploadLimits {
                max_body_bytes: 8 * 1024 * 1024 + 1,
                ..base.clone()
            },
            UploadLimits {
                max_body_bytes: usize::MAX,
                ..base.clone()
            },
        ] {
            assert!(bad.validate().is_err(), "{bad:?} was accepted");
        }
        for good in [
            UploadLimits {
                interval_s: 10,
                max_lines: 1,
                max_body_bytes: MAX_LINE_BYTES + 1,
            },
            UploadLimits {
                interval_s: 3600,
                max_lines: 10_000,
                max_body_bytes: 8 * 1024 * 1024,
            },
        ] {
            assert!(good.validate().is_ok(), "{good:?} was refused");
        }
    }

    /// An enrolment answer whose upload limits are outside the bounds is a
    /// malformed answer, as one with a bad probe config is: nothing of it
    /// is stored.
    #[test]
    fn an_enrolment_answer_with_limits_outside_the_bounds_is_refused() {
        let answer = EnrolResponse {
            protocol_version: PROTOCOL_VERSION,
            device_id: "d_01M2F6W89F1S47Y8DJZN8QRNNA".into(),
            tenant: Tenant {
                name: "Test".into(),
                badge: String::new(),
            },
            dashboard_url: None,
            probe_config: ProbeConfig::default(),
            upload: UploadLimits {
                interval_s: 0,
                ..UploadLimits::default()
            },
            spec_version: None,
        };
        let body = serde_json::to_string(&answer).unwrap();
        let base = one_shot_server(
            format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .into_bytes(),
        );
        let dir = tempfile::tempdir().unwrap();
        let identity = Identity::load_or_create(dir.path()).unwrap();
        let platform = Platform {
            os: "linux".into(),
            os_version: "test".into(),
            arch: "x86_64".into(),
        };
        match Client::new(&base, "0.0.0", "linux", "x86_64").enrol(
            &identity,
            "H7K2-9QWD",
            platform,
            "0.0.0",
        ) {
            Err(WireError::Decode(why)) => assert!(why.contains("interval_s"), "{why}"),
            other => panic!("an answer asking for a zero upload interval was taken: {other:?}"),
        }
    }

    /// The sink stored an enrolment whose answer never arrived; a second
    /// enrolment with another code is answered `409 key_enrolled` with the
    /// device's id, and that id reaches the caller.
    #[test]
    fn a_key_already_enrolled_hands_back_the_device_id_the_sink_holds() {
        let enrol_against = |body: &str| {
            let base = one_shot_server(http_answer("409 Conflict", body));
            let dir = tempfile::tempdir().unwrap();
            let identity = Identity::load_or_create(dir.path()).unwrap();
            let platform = Platform {
                os: "linux".into(),
                os_version: "test".into(),
                arch: "x86_64".into(),
            };
            Client::new(&base, "0.0.0", "linux", "x86_64")
                .enrol(&identity, "H7K2-9QWD", platform, "0.0.0")
                .unwrap_err()
        };
        let held = "d_01M2F6W89F1S47Y8DJZN8QRNNA";
        let err = enrol_against(&format!(
            r#"{{"error":"key_enrolled","message":"this key already has a device; keep its device_id","device_id":"{held}"}}"#
        ));
        match err {
            WireError::KeyEnrolled { device_id } => assert_eq!(device_id.as_deref(), Some(held)),
            other => panic!("{other:?}"),
        }
        // No id, or one that is not a device id, is the plain refusal it
        // always was, and the error code is still read.
        for body in [
            r#"{"error":"key_enrolled"}"#.to_string(),
            r#"{"error":"key_enrolled","device_id":""}"#.to_string(),
            r#"{"error":"key_enrolled","device_id":42}"#.to_string(),
            r#"{"error":"key_enrolled","device_id":"../../etc/passwd"}"#.to_string(),
            r#"{"error":"key_enrolled","device_id":"d_01m2f6w89f1s47y8djzn8qrnna"}"#.to_string(),
            format!(r#"{{"error":"key_enrolled","device_id":"{held}0"}}"#),
            format!(
                r#"{{"error":"key_enrolled","device_id":"{}"}}"#,
                held.replace('M', "U")
            ),
            "not json".to_string(),
        ] {
            match enrol_against(&body) {
                WireError::KeyEnrolled { device_id: None } => {}
                other => panic!("{body}: {other:?}"),
            }
        }
    }

    /// A one-shot HTTP responder on loopback for client tests (the agent
    /// itself never listens; this is the test's fake sink).
    fn one_shot_server(response: Vec<u8>) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                // Consume the whole request first: closing with unread
                // request bytes in the receive buffer makes the kernel send
                // RST and the client see "peer disconnected".
                let mut req = Vec::new();
                let mut chunk = [0u8; 4096];
                let body_len;
                loop {
                    let n = stream.read(&mut chunk).unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    req.extend_from_slice(&chunk[..n]);
                    if let Some(pos) = req.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&req[..pos]).to_ascii_lowercase();
                        let len: usize = head
                            .lines()
                            .find_map(|l| l.strip_prefix("content-length:"))
                            .and_then(|v| v.trim().parse().ok())
                            .unwrap_or(0);
                        body_len = (pos + 4, len);
                        break;
                    }
                }
                while req.len() < body_len.0 + body_len.1 {
                    let n = stream.read(&mut chunk).unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    req.extend_from_slice(&chunk[..n]);
                }
                let _ = stream.write_all(&response);
                let _ = stream.flush();
                let _ = stream.shutdown(std::net::Shutdown::Write);
                // Keep the socket until the client is done reading.
                let _ = stream.read(&mut chunk);
            }
        });
        format!("http://127.0.0.1:{}", addr.port())
    }

    /// The update feed, a sink's or the brand's update origin for an agent
    /// with no account (2026-12-24), is read where it is and never through
    /// a redirect; a `204` is "nothing offered", and a manifest is parsed
    /// with its bounds.
    #[test]
    fn the_update_feed_refuses_a_redirect_and_reads_204_as_nothing() {
        let ask = |response: Vec<u8>| {
            let base = one_shot_server(response);
            Client::with_timeout(&base, "0.1.0", "linux", "x86_64", Duration::from_secs(5))
                .update_manifest("linux", "hopsense", "x86_64")
        };
        let moved = b"HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:1/updates/hopsense/linux/x86_64/latest.json\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec();
        assert!(
            matches!(ask(moved), Err(WireError::Server { status: 302, ref body }) if body == "redirect refused")
        );
        let none = b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n".to_vec();
        assert!(matches!(ask(none), Ok(None)));
        let body = format!(
            r#"{{"version":"0.2.0","url":"https://updates.example/updates/assets/{}","signature":"c2ln"}}"#,
            "a".repeat(64)
        );
        let got = ask(http_answer("200 OK", &body)).unwrap().unwrap();
        assert_eq!(got.version, "0.2.0");
    }

    #[test]
    fn overloaded_and_too_many_days_classify_to_wait_and_to_split() {
        let raw = RawResponse {
            status: 503,
            body: br#"{"error":"overloaded"}"#.to_vec(),
            retry_after: Some(7),
        };
        assert!(matches!(
            Client::classify(&raw),
            Some(WireError::Unavailable {
                status: 503,
                retry_after_s: Some(7)
            })
        ));
        let raw = RawResponse {
            status: 400,
            body: br#"{"error":"too_many_days"}"#.to_vec(),
            retry_after: None,
        };
        assert!(matches!(
            Client::classify(&raw),
            Some(WireError::TooManyDays)
        ));
        // A plain 400 stays an invalid request, and 400 too_many_days is not
        // retryable unchanged.
        let raw = RawResponse {
            status: 400,
            body: br#"{"error":"schema"}"#.to_vec(),
            retry_after: None,
        };
        assert!(matches!(
            Client::classify(&raw),
            Some(WireError::Invalid(_))
        ));
        assert!(!WireError::TooManyDays.retryable());
    }

    fn classified(status: u16, body: &str) -> Option<WireError> {
        Client::classify(&RawResponse {
            status,
            body: body.as_bytes().to_vec(),
            retry_after: None,
        })
    }

    /// A 404 is the enrolment code's when the sink says so, or says
    /// nothing a client can read. A sink with no release for this platform
    /// answers 404 too, and so does one with no such route (an older sink
    /// asked to leave or to pair, one that keeps no homes): neither is a
    /// refused code.
    #[test]
    fn a_404_with_a_code_of_its_own_is_not_the_enrolment_codes() {
        assert!(matches!(
            classified(404, r#"{"error":"code_invalid"}"#),
            Some(WireError::CodeInvalid)
        ));
        for bare in ["", "404 page not found\n"] {
            assert!(
                matches!(classified(404, bare), Some(WireError::CodeInvalid)),
                "{bare:?}"
            );
        }
        for code in ["no_release", "not_found"] {
            match classified(404, &format!(r#"{{"error":"{code}"}}"#)) {
                Some(WireError::Server { status: 404, body }) => assert_eq!(body, code),
                other => panic!("{code}: {other:?}"),
            }
        }
    }

    /// First match wins, so a named row placed after its status's `""`
    /// row is never reached.
    #[test]
    fn no_named_row_follows_the_bare_row_of_its_status() {
        for (i, (status, code, _)) in ERROR_TABLE.iter().enumerate() {
            if code.is_empty() {
                continue;
            }
            assert!(
                !ERROR_TABLE[..i]
                    .iter()
                    .any(|(s, c, _)| s == status && c.is_empty()),
                "{status} {code} comes after the bare {status} row"
            );
        }
    }

    /// `410 device_removed` (2026-10-09) shares its status with a retired
    /// protocol. Read as one, a deleted device would be told to update,
    /// daily, forever; and a signature the sink no longer knows is still
    /// a 401, not a removal.
    #[test]
    fn a_removed_device_is_not_mistaken_for_a_retired_protocol() {
        for (body, reason) in [
            (
                r#"{"error":"device_removed","reason":"silent"}"#,
                Some("silent"),
            ),
            (
                r#"{"error":"device_removed","reason":"owner"}"#,
                Some("owner"),
            ),
            (
                r#"{"error":"device_removed","reason":"operator"}"#,
                Some("operator"),
            ),
            (
                r#"{"error":"device_removed","reason":"left"}"#,
                Some("left"),
            ),
            // A reason this agent has no words for is still a word: the
            // surfaces word it as a plain removal.
            (
                r#"{"error":"device_removed","reason":"tidied-away"}"#,
                Some("tidied-away"),
            ),
            (r#"{"error":"device_removed"}"#, None),
            (r#"{"error":"device_removed","reason":null}"#, None),
        ] {
            let Some(WireError::Removed { reason: got }) = classified(410, body) else {
                panic!("{body} is not a removal: {:?}", classified(410, body));
            };
            assert_eq!(got.as_deref(), reason, "{body}");
        }
        assert!(matches!(
            classified(
                410,
                r#"{"error":"protocol_retired","min_protocol_version":2}"#
            ),
            Some(WireError::ProtocolRetired { min: 2 })
        ));
        assert!(matches!(
            classified(410, "{}"),
            Some(WireError::ProtocolRetired { .. })
        ));
        assert!(matches!(
            classified(410, "not json"),
            Some(WireError::ProtocolRetired { .. })
        ));
        assert!(matches!(
            classified(401, r#"{"error":"signature_invalid"}"#),
            Some(WireError::SignatureInvalid)
        ));
        assert!(matches!(
            classified(401, ""),
            Some(WireError::SignatureInvalid)
        ));
        // The code decides only on its own status.
        assert!(matches!(
            classified(401, r#"{"error":"device_removed","reason":"owner"}"#),
            Some(WireError::SignatureInvalid)
        ));
        assert!(matches!(
            classified(403, r#"{"error":"device_revoked"}"#),
            Some(WireError::Revoked)
        ));
        assert!(!WireError::Removed { reason: None }.retryable());
        assert!(
            !WireError::Removed {
                reason: Some("silent".into())
            }
            .retryable()
        );
        assert!(known_error_codes().contains(&"device_removed"));
    }

    /// The reason reaches a screen, so only a short word is kept; anything
    /// else is a plain removal, and never stops the code being read.
    #[test]
    fn a_removal_reason_that_is_not_a_short_word_is_none() {
        let long = format!(
            r#"{{"error":"device_removed","reason":"{}"}}"#,
            "a".repeat(REMOVAL_REASON_MAX + 1)
        );
        let exact = format!(
            r#"{{"error":"device_removed","reason":"{}"}}"#,
            "a".repeat(REMOVAL_REASON_MAX)
        );
        for body in [
            r#"{"error":"device_removed","reason":"Owner"}"#,
            r#"{"error":"device_removed","reason":"owner!"}"#,
            r#"{"error":"device_removed","reason":"owner "}"#,
            r#"{"error":"device_removed","reason":"silent_30d"}"#,
            r#"{"error":"device_removed","reason":"silént"}"#,
            r#"{"error":"device_removed","reason":""}"#,
            r#"{"error":"device_removed","reason":5}"#,
            r#"{"error":"device_removed","reason":["owner"]}"#,
            r#"{"error":"device_removed","reason":{"why":"owner"}}"#,
            long.as_str(),
        ] {
            let Some(WireError::Removed { reason }) = classified(410, body) else {
                panic!("{body} is not a removal: {:?}", classified(410, body));
            };
            assert_eq!(reason, None, "{body}");
        }
        let Some(WireError::Removed { reason }) = classified(410, &exact) else {
            panic!("not a removal");
        };
        assert_eq!(reason.map(|r| r.len()), Some(REMOVAL_REASON_MAX));
    }

    #[test]
    fn upgrade_rejection_reads_the_real_sink_shape() {
        let body = br#"{"error":"agent_too_old","agent":{"latest":"2.1.0","min_supported":"2.0.0","download_url":"https://sink.example/download"}}"#;
        let raw = RawResponse {
            status: 426,
            body: body.to_vec(),
            retry_after: None,
        };
        let Some(WireError::AgentTooOld { min_supported, .. }) = Client::classify(&raw) else {
            panic!("not classified as upgrade required")
        };
        assert_eq!(min_supported, "2.0.0");
    }

    #[test]
    fn retired_version_endpoint_is_an_upgrade_requirement() {
        let body = r#"{"error":"protocol_retired","min_protocol_version":2}"#;
        let base = one_shot_server(
            format!(
                "HTTP/1.1 410 Gone\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .into_bytes(),
        );
        let client = Client::new(&base, "0.1.8", "macos", "arm64");
        assert!(matches!(
            client.version("macos", "arm64"),
            Err(WireError::ProtocolRetired { min: 2 })
        ));
    }

    /// A sink with nothing published for this platform says so; the
    /// version check must not read it as a refused enrolment code.
    #[test]
    fn a_sink_with_no_release_is_not_a_refused_code() {
        let base = one_shot_server(http_answer("404 Not Found", r#"{"error":"no_release"}"#));
        let client = Client::new(&base, "0.1.8", "linux", "x86_64");
        match client.version("linux", "x86_64") {
            Err(WireError::Server { status: 404, body }) => assert_eq!(body, "no_release"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_newer_response_protocol_cannot_acknowledge_this_agents_queue() {
        let body = r#"{"protocol_version":2,"accepted":1}"#;
        let base = one_shot_server(
            format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .into_bytes(),
        );
        let client = Client::new(&base, "0.1.8", "macos", "arm64");
        let dir = tempfile::tempdir().unwrap();
        let identity = Identity::load_or_create(dir.path()).unwrap();
        assert!(matches!(
            client.ingest(
                &identity,
                "d_test",
                "0.1.8",
                1,
                &EnvelopeNotes::default(),
                &["{}".into()]
            ),
            Err(WireError::ProtocolRetired { min: 2 })
        ));
    }

    #[test]
    fn a_redirecting_sink_is_an_error_not_followed() {
        let base = one_shot_server(
            b"HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:9/elsewhere\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
        );
        let client = Client::new(&base, "0.0.0-test", "linux", "x86_64");
        let dir = tempfile::tempdir().unwrap();
        let id = Identity::load_or_create(dir.path()).unwrap();
        let err = client
            .ingest(
                &id,
                "d_test",
                "0.0.0-test",
                1,
                &EnvelopeNotes::default(),
                &["{}".into()],
            )
            .unwrap_err();
        match err {
            WireError::Server { status, body } => {
                assert_eq!(status, 302);
                assert!(body.contains("redirect"), "{body}");
            }
            other => panic!("expected the 302 to surface as an error, got {other:?}"),
        }
    }

    #[test]
    fn sink_response_bodies_are_read_up_to_the_cap_only() {
        let mut body = b"{\"accepted\":1,\"pad\":\"".to_vec();
        body.extend(std::iter::repeat_n(b'x', RESPONSE_CAP_BYTES + 4096));
        body.extend_from_slice(b"\"}");
        let mut resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .into_bytes();
        resp.extend_from_slice(&body);
        let base = one_shot_server(resp);
        let client = Client::new(&base, "0.0.0-test", "linux", "x86_64");
        let dir = tempfile::tempdir().unwrap();
        let id = Identity::load_or_create(dir.path()).unwrap();
        let started = std::time::Instant::now();
        let err = client
            .ingest(
                &id,
                "d_test",
                "0.0.0-test",
                1,
                &EnvelopeNotes::default(),
                &["{}".into()],
            )
            .unwrap_err();
        match &err {
            WireError::Decode(why) => assert!(why.contains("larger than"), "{why}"),
            other => panic!("an over-cap body is refused as such, got {other:?}"),
        }
        assert!(started.elapsed() < Duration::from_secs(10));
        // And the helper itself: exactly the cap is fine, one more is over.
        let mut exact = std::io::Cursor::new(vec![7u8; 100]);
        assert_eq!(
            read_capped(&mut exact, 100).unwrap(),
            (vec![7u8; 100], false)
        );
        let mut more = std::io::Cursor::new(vec![7u8; 101]);
        let (got, over) = read_capped(&mut more, 100).unwrap();
        assert!(over);
        assert_eq!(got.len(), 100);
    }

    /// `/v1/pair` goes unsigned with the secret in its body, and an
    /// approval hands back the home's code in the agent's own form.
    #[test]
    fn a_pairing_is_asked_unsigned_and_its_approval_carries_the_code() {
        let body = br#"{"state":"approved","code":"h7k2-9qwd","tenant":{"name":"Asha's flat"}}"#;
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        let (base, seen) = recording_server([resp.as_bytes(), body].concat());
        let secret = "ab".repeat(32);
        let answer = Client::new(&base, "0.0.0", "linux", "x86_64")
            .pair(&secret)
            .unwrap();
        assert_eq!(
            answer,
            PairAnswer::Approved {
                code: "H7K29QWD".into(),
                tenant: "Asha's flat".into()
            }
        );
        let req = String::from_utf8(seen.recv().unwrap()).unwrap();
        assert!(req.starts_with("POST /v1/pair "), "{req}");
        let lower = req.to_ascii_lowercase();
        assert!(
            !lower.contains("x-signature") && !lower.contains("x-timestamp"),
            "{req}"
        );
        assert!(
            req.ends_with(&format!(r#"{{"protocol_version":1,"secret":"{secret}"}}"#)),
            "{req}"
        );
    }

    #[test]
    fn a_pairing_answer_is_one_of_three_states_or_refused() {
        let read = |json: &str| PairAnswer::from_response(serde_json::from_str(json).unwrap());
        assert_eq!(read(r#"{"state":"waiting"}"#).unwrap(), PairAnswer::Waiting);
        assert_eq!(
            read(r#"{"state":"cancelled","extra":1}"#).unwrap(),
            PairAnswer::Cancelled
        );
        assert!(matches!(
            read(r#"{"state":"approved"}"#),
            Err(WireError::Decode(_))
        ));
        assert!(matches!(
            read(r#"{"state":"approved","code":"H7K2-9QWO"}"#),
            Err(WireError::Decode(_))
        ));
        assert!(matches!(
            read(r#"{"state":"later"}"#),
            Err(WireError::Decode(_))
        ));
        assert!(matches!(read(r#"{}"#), Err(WireError::Decode(_))));
        // A malformed secret never leaves the computer.
        let client = Client::new("https://home.example", "0.0.0", "linux", "x86_64");
        assert!(matches!(
            client.pair("not-a-secret"),
            Err(WireError::Invalid(_))
        ));
    }

    /// Like [`one_shot_server`], and hands back the request it read.
    fn recording_server(response: Vec<u8>) -> (String, std::sync::mpsc::Receiver<Vec<u8>>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut req = Vec::new();
                let mut chunk = [0u8; 4096];
                let (head_end, len) = loop {
                    let n = stream.read(&mut chunk).unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    req.extend_from_slice(&chunk[..n]);
                    if let Some(pos) = req.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&req[..pos]).to_ascii_lowercase();
                        let len: usize = head
                            .lines()
                            .find_map(|l| l.strip_prefix("content-length:"))
                            .and_then(|v| v.trim().parse().ok())
                            .unwrap_or(0);
                        break (pos + 4, len);
                    }
                };
                while req.len() < head_end + len {
                    let n = stream.read(&mut chunk).unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    req.extend_from_slice(&chunk[..n]);
                }
                let _ = tx.send(req);
                let _ = stream.write_all(&response);
                let _ = stream.flush();
                let _ = stream.shutdown(std::net::Shutdown::Write);
                let _ = stream.read(&mut chunk);
            }
        });
        (format!("http://127.0.0.1:{}", addr.port()), rx)
    }

    fn http_answer(status: &str, body: &str) -> Vec<u8> {
        format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .into_bytes()
    }

    /// The envelope an upload sends carries the notes' `modules`, and
    /// nothing in their place when there are none.
    #[test]
    fn an_upload_advertises_the_modules_its_notes_carry() {
        use std::io::Read as _;
        let first_line = |modules: Option<Vec<String>>,
                          modules_said: Option<BTreeMap<String, String>>|
         -> serde_json::Value {
            let (base, seen) = recording_server(http_answer(
                "200 OK",
                r#"{"protocol_version":1,"accepted":1}"#,
            ));
            let client = Client::new(&base, "0.0.0-test", "linux", "x86_64");
            let dir = tempfile::tempdir().unwrap();
            let id = Identity::load_or_create(dir.path()).unwrap();
            let notes = EnvelopeNotes {
                modules,
                modules_said,
                ..EnvelopeNotes::default()
            };
            client
                .ingest(&id, "d_test", "0.0.0-test", 1, &notes, &["{}".into()])
                .unwrap();
            let raw = seen.recv_timeout(Duration::from_secs(10)).unwrap();
            let pos = raw.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
            let mut nd = String::new();
            flate2::read::GzDecoder::new(&raw[pos + 4..])
                .read_to_string(&mut nd)
                .unwrap();
            serde_json::from_str(nd.lines().next().unwrap()).unwrap()
        };
        let advertised = first_line(
            Some(MODULES_SUPPORTED.iter().map(|m| m.to_string()).collect()),
            Some(BTreeMap::from([(
                "capacity".to_string(),
                "off".to_string(),
            )])),
        );
        assert_eq!(advertised["type"], "envelope");
        assert_eq!(
            advertised["modules"],
            serde_json::json!([
                "peak@1",
                "kicks@1",
                "capacity@1",
                "capacity@2",
                "capacity@3",
                "trace@1"
            ])
        );
        assert_eq!(
            advertised["modules_said"],
            serde_json::json!({"capacity": "off"})
        );
        let quiet = first_line(None, None);
        assert!(quiet.get("modules").is_none(), "{quiet}");
        assert!(quiet.get("modules_said").is_none(), "{quiet}");
    }

    /// The contract the sink half is built against (2026-09-14): the path,
    /// the device header, a JSON body that is not gzip, and a signature
    /// over exactly those bytes, verifiable with the device's public key.
    #[test]
    fn leaving_is_a_signed_json_post_the_sink_can_verify() {
        let (base, seen) = recording_server(http_answer("200 OK", r#"{"left": true}"#));
        let client = Client::new(&base, "0.1.17", "linux", "x86_64");
        let dir = tempfile::tempdir().unwrap();
        let id = Identity::load_or_create(dir.path()).unwrap();
        let answer = client.leave(&id, "d_leaving").unwrap();
        assert!(answer.left);

        let raw = seen.recv_timeout(Duration::from_secs(10)).unwrap();
        let pos = raw.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
        let head = String::from_utf8_lossy(&raw[..pos]).to_string();
        let body = &raw[pos + 4..];
        assert!(head.starts_with("POST /v1/leave HTTP/1.1"), "{head}");
        let header = |name: &str| {
            head.lines()
                .find_map(|l| {
                    l.split_once(':')
                        .filter(|(k, _)| k.eq_ignore_ascii_case(name))
                        .map(|(_, v)| v.trim().to_string())
                })
                .unwrap_or_else(|| panic!("no {name} in {head}"))
        };
        assert_eq!(body, br#"{"reason":"left"}"#);
        assert_eq!(header("x-device-id"), "d_leaving");
        assert!(header("content-type").starts_with("application/json"));
        assert!(
            !head.to_ascii_lowercase().contains("content-encoding"),
            "the leave body is not compressed: {head}"
        );
        let ts: i64 = header("x-timestamp").parse().unwrap();
        assert!(verify_signature(
            &id.public_key_str(),
            "POST",
            "/v1/leave",
            ts,
            body,
            &header("x-signature"),
        ));
        // Signed for this path and no other.
        assert!(!verify_signature(
            &id.public_key_str(),
            "POST",
            "/v1/ingest",
            ts,
            body,
            &header("x-signature"),
        ));
    }

    /// What the agent's leave decides on is what the sink said, in the
    /// client's vocabulary: stopped, already stopped, not known, or no
    /// usable answer at all.
    #[test]
    fn a_leave_answer_is_classified_like_every_signed_route() {
        let dir = tempfile::tempdir().unwrap();
        let id = Identity::load_or_create(dir.path()).unwrap();
        let ask = |response: Vec<u8>| {
            let base = one_shot_server(response);
            Client::new(&base, "0.1.17", "linux", "x86_64").leave(&id, "d_x")
        };
        assert_eq!(
            ask(http_answer("200 OK", r#"{"left":true}"#)).unwrap(),
            LeaveResponse { left: true }
        );
        assert!(matches!(
            ask(http_answer(
                "403 Forbidden",
                r#"{"error":"device_revoked"}"#
            )),
            Err(WireError::Revoked)
        ));
        assert!(matches!(
            ask(http_answer(
                "401 Unauthorized",
                r#"{"error":"signature_invalid"}"#
            )),
            Err(WireError::SignatureInvalid)
        ));
        // Deleted before this leave (2026-10-09): the body is read, not
        // only the status.
        assert!(matches!(
            ask(http_answer(
                "410 Gone",
                r#"{"error":"device_removed","reason":"owner"}"#
            )),
            Err(WireError::Removed { reason: Some(r) }) if r == "owner"
        ));
        assert!(matches!(
            ask(http_answer(
                "503 Service Unavailable",
                r#"{"error":"database"}"#
            )),
            Err(WireError::Unavailable { .. })
        ));
        // A sink from before the route answers with its router's own 404:
        // not the enrolment code's, and not a sink saying it stopped the
        // device.
        assert!(matches!(
            ask(http_answer("404 Not Found", r#"{"error":"not_found"}"#)),
            Err(WireError::Server { status: 404, .. })
        ));
        assert!(matches!(
            ask(http_answer("200 OK", "not json")),
            Err(WireError::Decode(_))
        ));
    }

    /// A sink that takes the connection and never answers costs the person
    /// the leave timeout and no more.
    #[test]
    fn a_silent_sink_gives_up_at_the_clients_deadline() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let (done, wait) = std::sync::mpsc::channel::<()>();
        let hold = std::thread::spawn(move || {
            let conn = listener.accept();
            // Held open, unanswered, until the client has given up.
            let _ = wait.recv_timeout(Duration::from_secs(30));
            drop(conn);
        });
        let client = Client::with_timeout(
            &base,
            "0.1.17",
            "linux",
            "x86_64",
            Duration::from_millis(300),
        );
        let dir = tempfile::tempdir().unwrap();
        let id = Identity::load_or_create(dir.path()).unwrap();
        let started = std::time::Instant::now();
        assert!(matches!(
            client.leave(&id, "d_x"),
            Err(WireError::Network(_))
        ));
        assert!(started.elapsed() < Duration::from_secs(10));
        let _ = done.send(());
        let _ = hold.join();
    }

    #[test]
    fn probe_config_round_trips_json() {
        let cfg = ProbeConfig::default();
        let json = serde_json::to_string(&cfg).unwrap();
        let back: ProbeConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(cfg, back);
        let minimal: ProbeConfig = serde_json::from_str(
            r#"{"version":3,"internet":[{"key":"a","kind":"icmp","target":"1.1.1.1"}]}"#,
        )
        .unwrap();
        assert_eq!(minimal.probe_interval_ms, 500);
        assert!(minimal.gateway.icmp);
    }
}

#[cfg(test)]
mod mac_update_url_tests {
    use super::*;

    /// The agent names Apple silicon `aarch64` and the catalogue `arm64`;
    /// both must reach the catalogue, spelled its way (2026-09-19).
    #[test]
    fn apple_silicon_is_asked_for_by_either_name_and_spelled_the_catalogues_way() {
        for arch in ["aarch64", "arm64"] {
            let url = Client::mac_update_url("https://s.example", "hopsense", arch).unwrap();
            assert_eq!(
                url,
                "https://s.example/v1/version?platform=macos&arch=arm64&brand=hopsense&updater=1",
                "{arch}"
            );
        }
        assert!(
            Client::mac_update_url("https://s.example", "hopsense", "x86_64")
                .unwrap()
                .contains("arch=x86_64&")
        );
        assert!(Client::mac_update_url("https://s.example", "hopsense", "riscv64").is_err());
        assert!(Client::mac_update_url("https://s.example", "-bad", "arm64").is_err());
        assert!(Client::mac_update_url("https://s.example", "", "arm64").is_err());
    }
}
