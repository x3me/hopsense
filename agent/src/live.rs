//! `live.json`: the operator's window on the daemon, written every couple
//! of seconds to the state dir and printed by `hopsense-agent live`. Port of
//! the spirit of the reference's `compose_live`: it deliberately carries
//! keys no UI reads yet, because this is how every measurement gets verified.

use std::collections::BTreeMap;
use std::path::Path;

use hopsense_core::bench::InstrumentView;
use hopsense_core::score::{EdgeLegs, LagBand, LocalLoss, Pressure};
use hopsense_core::series::Stats;
use hopsense_core::wire::Link;
use serde::{Deserialize, Serialize};

use crate::version::UpdateNotice;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct LiveContent {
    pub last_ts: Option<i64>,
    pub last_down_mbps: Option<f64>,
    pub last_up_mbps: Option<f64>,
    /// Why the last check had no figure, when it had none: `down:http-429`,
    /// `down:timeout` (2026-09-25). Absent after a check that measured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_failure: Option<String>,
    /// The Speed pillar the index was built from, and this line's own
    /// normal that it was judged against. Filled from the published
    /// snapshot, never derived a second time: a panel that recomputes a
    /// pillar prints a number the score did not use, which is how a 59
    /// came to sit under an 88 (2026-09-22).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub score: Option<f64>,
    /// How many checks `score` was taken over, so the panel can say what
    /// the figure is instead of calling it the last check.
    #[serde(default)]
    pub samples: i64,
    /// Whether `score` set the index. With too few checks it did not, and
    /// a surface showing it must say so (2026-09-23).
    #[serde(default)]
    pub scored: bool,
    /// When the newest of the checks behind `score` ran. Not `last_ts`,
    /// which is the last check on any network, failed ones included.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub score_at: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_down_mbps: Option<f64>,
    /// The latency around that check: idle before it, loaded while it ran.
    /// The pair is the measurement; a line can be 6 ms at rest and 200 ms
    /// the moment it carries anything, and only the second figure explains
    /// a slow evening (2026-09-22).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_ping_idle_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_ping_loaded_ms: Option<f64>,
    pub running: bool,
    pub waiting_since: Option<f64>,
    pub boost_at: Option<f64>,
    /// When the check now running began, whoever asked for it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub running_since: Option<f64>,
    /// Which part of the running check is under way: `starting`,
    /// `download`, `upload` or `finishing` (2026-09-23), for the panel's
    /// progress. Absent when no check runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase: Option<String>,
    /// A check the panel asked for that has not finished: when it was
    /// asked (2026-09-18).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asked: Option<f64>,
    /// What an asked-for check that has not started is waiting for:
    /// `starting`, `settling` (the link has not been quiet long enough),
    /// `outage`, `no-network` or `paused`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting_for: Option<String>,
    /// What became of the last check the panel asked for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<CheckOutcome>,
}

/// What became of a check the panel asked for: `ok`, `failed`, `discarded`
/// (the network or the VPN changed under it), `metered` (skipped: someone
/// pays for the data), `disabled` (the service turned checks off) or
/// `paused` (measurement is paused).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CheckOutcome {
    pub asked: f64,
    pub at: f64,
    pub result: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LiveRoute {
    pub iface: String,
    pub kind: String,
    pub gateway: Option<String>,
    pub fingerprint: Option<String>,
    pub network_kind: Option<String>,
}

/// The probes measuring through a VPN: the minute row's `vpn` object, with
/// what only this machine's own window needs beside it. Local only, like the
/// rest of this file.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LiveVpn {
    #[serde(flatten)]
    pub vpn: hopsense_core::wire::Vpn,
    /// The exit's country, from the trace through the tunnel, once known.
    pub country: Option<String>,
    /// The exit the trace through the tunnel answered from (the Cloudflare
    /// colo), once known: the second half of the tunnel's identity, which
    /// the panel's colour baseline is keyed by (`vpn::identity`).
    pub exit: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LiveUpload {
    pub enrolled: bool,
    pub device_id: Option<String>,
    pub sink: Option<String>,
    pub queue_len: i64,
    pub last_upload_ts: Option<i64>,
    pub last_error: Option<String>,
    pub revoked: bool,
    #[serde(default)]
    pub too_old: bool,
    /// Consecutive failed uploads and when the run began.
    #[serde(default)]
    pub failures: u32,
    #[serde(default)]
    pub failing_since: Option<i64>,
    /// The state line's clause once failures exceed the threshold.
    #[serde(default)]
    pub unreachable: Option<String>,
    /// Records discarded, ever, because they were longer than the sink
    /// accepts per line; the panel says so when it is not zero.
    #[serde(default)]
    pub dropped_lines: u64,
    /// The sink removed this computer and it left (`410 device_removed`,
    /// 2026-10-09): when, why and from what, which the panel words with
    /// `Removal::note`. Absent while enrolled and when nothing was removed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub removed: Option<hopsense_core::leave::Removal>,
}

/// What the tray is showing, so `hopsense-agent live` is a way to see it
/// without a screen. Built from the same snapshot the tray reads, never
/// from a second pass over the store, so the two cannot disagree.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct LiveTray {
    pub enrolled: bool,
    /// The short form the About line and the report use.
    pub device_id: Option<String>,
    pub tenant: Option<String>,
    /// What this device is enrolled with, in the service's words
    /// ("Enrolled with Example ISP"); absent before a sink has said.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub badge: Option<String>,
    /// Where the sink says this machine is connected ("On a phone hotspot
    /// · Airtel mobile"), while it is on the network the words are about;
    /// absent otherwise, and the panel says what the agent knows itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network_words: Option<String>,
    pub dashboard_url: Option<String>,
    pub index: Option<i64>,
    pub band: Option<String>,
    /// The menu's first line, budgeted to the menu's width.
    pub verdict: String,
    /// The same verdict as a full sentence, for a surface with room for
    /// one. Carries the VPN band suffix already.
    #[serde(default)]
    pub verdict_long: String,
    /// The whole hover surface, as the tray renders it: the state line and
    /// the long forms. It carries the enrolment prefix, which is why it is
    /// the tooltip rather than the long sentence on its own — those two
    /// read as contradicting each other before enrolment.
    pub tooltip: String,
    pub paused: bool,
    pub sink_unreachable: Option<String>,
    /// When the current confirmed outage began, so the panel can say for
    /// how long ("Down 3 min."); `None` when there is none.
    #[serde(default)]
    pub outage_since: Option<f64>,
    /// When fresh names stopped resolving while both legs answer, so the
    /// panel can say for how long; absent when they resolve.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lookups_failing_since: Option<f64>,
    /// Which DNS server fails, while names do and a check has settled it
    /// (`probe::dns_check`): the panel's headline, its note and the note's
    /// (i); absent otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lookups_cause: Option<hopsense_core::probe::dns_check::Finding>,
    /// When part of the internet stopped answering while the rest did, so
    /// the panel can say it under the path; absent otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub part_unreachable_since: Option<f64>,
    /// When this network was confirmed to be a sign-in page answering for
    /// the internet, so the panel can say for how long; absent otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub captive_since: Option<f64>,
    /// Every menu line, exactly as the tray renders it.
    pub lines: Vec<String>,
    /// The system's words while the machine refuses the probe to its
    /// router; absent when the router can be reached.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub router_blocked: Option<String>,
    /// The system's words while the machine refuses every probe to the
    /// internet and the router answers: the panel's headline and note, and
    /// the assistant's `status`; absent otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub internet_blocked: Option<String>,
    /// The router is not being asked: its address goes into a tunnel and
    /// it cannot be probed on its link (2026-10-11); absent otherwise.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub router_unprobed: bool,
    /// "Updated to 0.1.22" for a day after this machine updated itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated: Option<String>,
}

/// One instrument that cannot put probes on the wire. This is the
/// difference between "the router is not answering" and "our socket never
/// sent anything", which are different facts about different things.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LiveBlocked {
    pub key: String,
    pub target: String,
    /// The operating system's own words for the refused send.
    pub reason: String,
    /// When the run of refusals began.
    pub since: f64,
}

/// The address the internet saw for this computer, from the trace fetch a
/// speed check or a sign-in-page check makes on a host it already
/// contacts, on the network it was fetched on (`Daemon::network`'s rule:
/// another network drops it). Through a VPN it is the tunnel's exit.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LivePublic {
    pub ip: String,
    /// `v4` or `v6`.
    pub family: String,
    /// The country the answering service placed it in, when it said one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub country: Option<String>,
}

impl LivePublic {
    pub fn of(addr: &hopsense_core::wire::PublicAddr) -> LivePublic {
        let v6 = addr
            .ip
            .parse::<std::net::IpAddr>()
            .is_ok_and(|a| a.is_ipv6());
        LivePublic {
            ip: addr.ip.clone(),
            family: if v6 { "v6" } else { "v4" }.into(),
            country: addr.country.clone(),
        }
    }
}

/// Latency under load over the load window (`load::BUFFERBLOAT_WINDOW_S`):
/// the seated instruments' probes split by whether this computer carried
/// traffic as each landed. Figures withheld below the sample floor are
/// absent, never zero.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LiveLoad {
    pub window_s: f64,
    pub idle_samples: usize,
    pub loaded_samples: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_p50: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loaded_p50: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loaded_p95: Option<f64>,
    /// How long the round trip took to come back after the load stopped
    /// (`score::drain_after_load`): an upper bound when `drain_settled`,
    /// else the lower bound of a recovery still under way.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drain_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drain_settled: Option<bool>,
}

impl LiveLoad {
    /// The figures of `bloat`, each only over enough samples to mean
    /// something (`load::MIN_LOAD_SPLIT_SAMPLES`), as `pressure` takes
    /// them.
    pub fn of(bloat: &hopsense_core::load::Bloat, window_s: f64) -> LiveLoad {
        let floor = hopsense_core::load::MIN_LOAD_SPLIT_SAMPLES;
        let idle = bloat.idle_samples >= floor;
        let loaded = bloat.loaded_samples >= floor;
        let drain = bloat.drain.ms.filter(|_| bloat.drain.source.is_some());
        LiveLoad {
            window_s,
            idle_samples: bloat.idle_samples,
            loaded_samples: bloat.loaded_samples,
            idle_p50: bloat.idle_p50.filter(|_| idle),
            loaded_p50: bloat.loaded_p50.filter(|_| loaded),
            loaded_p95: bloat.loaded_p95.filter(|_| loaded),
            drain_settled: drain.and(bloat.drain.settled),
            drain_ms: drain,
        }
    }
}

/// The Wi-Fi station's counters as the kernel keeps them, from the
/// association on: frames sent, retried and never acknowledged, and beacons
/// lost. Read once a minute with the air report (`Daemon::minute_link`);
/// nothing new is asked of the radio for them.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LiveStation {
    /// When the counters were read.
    pub read_ts: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tx_packets: Option<u64>,
    /// Absent where the driver keeps no retries: zero after
    /// `wifi::RETRIES_UNKEPT_AFTER_FRAMES` frames is not a count.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tx_retries: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tx_failed: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub beacon_loss: Option<u64>,
}

/// The window a published lag was scored from (`Live::scored_from`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ScoredFrom {
    pub window_s: f64,
    pub internet: Stats,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Live {
    pub t: f64,
    pub agent_version: String,
    pub spec_version: String,
    /// `ok`, `local-down`, `wan-down`, `tunnel-down`, `no-route`, `captive`,
    /// `paused`.
    pub state: String,
    pub route: Option<LiveRoute>,
    /// `null` unless the scored probes' routes leave through a tunnel
    /// (`design/vpn.md`).
    #[serde(default)]
    pub vpn: Option<LiveVpn>,
    pub local: Stats,
    /// The near leg's loss over the last ten minutes on this network, and
    /// its band (`score::local_loss`, `design/wifi-loss.md`): the
    /// panel colours the near leg by it, and the tray says it. Absent with
    /// too few minutes, or from an older agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_loss: Option<LocalLoss>,
    pub edge: Option<Stats>,
    pub internet: Stats,
    /// The leg past the router: the paired probe's differences where that
    /// probe runs (`score::paired_leg`, `design/paired-legs.md`),
    /// else `internet - local` (`score::wan_from`).
    pub wan: Stats,
    /// With an edge instrument: `edge - local` (the ISP) and
    /// `internet - edge` (beyond the edge), same rules.
    pub edge_legs: Option<EdgeLegs>,
    pub lag: Option<f64>,
    /// The lag Responsiveness and the index were scored from: the last
    /// flushed minute's, which is the row the sink scores, while that
    /// minute is fresh, and the live window's otherwise (before the first
    /// minute, after a gap). `lag` stays the live window's, for the line a
    /// person reads (scoring-review 11, 2026-09-23).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scored_lag: Option<f64>,
    /// What `scored_lag` was folded from, so a reader can show its make-up
    /// (2026-10-12): the internet leg over the seconds it covers, 60 for the
    /// last flushed minute and 30 for the live window. Absent with no lag.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scored_from: Option<ScoredFrom>,
    pub lag_band: LagBand,
    pub lag_icmp: Option<f64>,
    pub responsiveness: Option<f64>,
    /// The Reliability pillar as the index scored it (`Store::reliability`,
    /// design/reliability-per-network.md), copied from the snapshot the
    /// tray reads when the file is written, never computed a second time;
    /// absent below an hour watched on this network, and from an older
    /// agent. Published for `hopsense-agent stream` (spec/local-v1.md,
    /// 2026-12-25), which reads no history to give it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reliability: Option<f64>,
    pub pressure: Pressure,
    pub inflation: Option<f64>,
    pub instruments: Vec<InstrumentView>,
    /// Observed instruments (measured, never scored) over the
    /// live window, by key: beside the pool, never in a leg. Absent when
    /// none is configured, so an older panel sees the file it knows.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub observed: BTreeMap<String, Stats>,
    /// Instruments this machine will not let send at all, and the reason the
    /// operating system gave. Their legs read unknown, not lost: an empty
    /// list means every silence in this snapshot is the network's.
    pub blocked: Vec<LiveBlocked>,
    /// The last reachability check (`crate::captive`): whether the real
    /// internet answered, and whether this network is confirmed to be a
    /// sign-in page answering for it. Absent until a check has answered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reach: Option<crate::captive::ReachView>,
    pub rates: (Option<f64>, Option<f64>),
    /// Packets a second, the same window as `rates`.
    pub packet_rates: (Option<f64>, Option<f64>),
    /// This computer's own traffic beside the line
    /// (`crate::own_traffic`, design/own-traffic.md): the
    /// rate each way over twelve seconds on the physical interface, the
    /// newest check Speed would still count, each direction's share and
    /// the level. Absent while the agent's own speed check runs (and for a
    /// window after it, so its bytes are never counted), and until a whole
    /// window has been counted after a seam.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub own_traffic: Option<crate::own_traffic::Reading>,
    pub loaded: bool,
    /// The Wi-Fi link as the minute row carries it.
    pub link: Link,
    /// The Wi-Fi network's name and the person's name for the access point
    /// (design/wifi-names.md), beside the link and never in it: the link is
    /// the minute row's, and these never leave this computer. Absent off
    /// Wi-Fi and when neither is known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link_names: Option<LinkNames>,
    // ---- 2026-12-25, for the local read interface (spec/local-v1.md):
    // figures the loop already holds, published here and nowhere else.
    /// The address the internet sees for this computer on this network
    /// (`LivePublic`); absent until a check has fetched one here. Local
    /// only: the wire carries what it always carried.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public: Option<LivePublic>,
    /// Latency while idle and while carrying traffic over the load window,
    /// and the drain after it (`load::bufferbloat`, already computed for
    /// `inflation`). Absent from an older agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub load: Option<LiveLoad>,
    /// The Wi-Fi station's frame counters since association, as the last
    /// minute read them; Linux only, absent elsewhere and off Wi-Fi.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub station: Option<LiveStation>,
    /// The person's own settings (`crate::settings`) and what they make of
    /// the speed check's schedule.
    #[serde(default)]
    pub settings: crate::settings::Published,
    // ----
    pub paused: bool,
    pub update: Option<UpdateNotice>,
    pub content: LiveContent,
    pub probe_config_version: u64,
    /// What the tray is showing right now.
    pub tray: LiveTray,
    /// The latest notices the arbiters raised, newest first.
    pub notifications: Vec<String>,
    /// The person's notification switches (`crate::notices`), so the
    /// panel's Settings shows what the agent will do.
    #[serde(default)]
    pub notices: crate::notices::NoticeSettings,
    /// What the tray icon shows, digits or the gauge (`tray::display`):
    /// only where a tray draws digits (Linux), so the panel's Settings
    /// offers the switch there alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tray_display: Option<crate::tray::display::TrayDisplay>,
    pub upload: LiveUpload,
    /// What the measurement modules publish (design/modules.md), each
    /// present only while it is on. Absent while none is.
    #[serde(default, skip_serializing_if = "LiveModules::is_empty")]
    pub modules: LiveModules,
}

/// `live.json`'s `modules`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LiveModules {
    /// The peak test, while it is available (`hopsense_core::peak::Live`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peak: Option<hopsense_core::peak::Live>,
    /// The programs using the network, while `apps` runs
    /// (`hopsense_core::sockets::Apps`, design/apps.md): on this computer
    /// only, never in the history, a record or a report.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub apps: Option<hopsense_core::sockets::Apps>,
    /// The round trip this computer's connections see, while `sockets`
    /// runs (`hopsense_core::sockets::Timing`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sockets: Option<hopsense_core::sockets::Timing>,
}

impl LiveModules {
    pub fn is_empty(&self) -> bool {
        self.peak.is_none() && self.apps.is_none() && self.sockets.is_none()
    }
}

/// [`Live::link_names`]: each cleaned (`hopsense_core::wifinames`), `None`
/// when not known.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LinkNames {
    pub ssid: Option<String>,
    pub ap_name: Option<String>,
}

pub fn write(path: &Path, live: &Live) -> std::io::Result<()> {
    // Whole or not at all: the panel reads this while the daemon rewrites
    // it, so a truncating write shows it an empty file. A failure is the
    // caller's to note — a snapshot nobody could write is not worth
    // stopping a measurement loop for — but a half-written one can no
    // longer be seen. Compact: rewritten every two seconds for programs to
    // read, and a quarter smaller than pretty-printed (`hopsense-agent
    // live` prints it pretty for a person).
    let json = serde_json::to_vec(live).map_err(std::io::Error::other)?;
    hopsense_core::atomic::write_snapshot(path, &json)
}
