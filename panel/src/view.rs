//! What the panel shows, as data.
//!
//! Pure: `(the agent's local state, now) -> PanelView`. No window, no
//! webview, no clock of its own and — the rule the decision was recorded
//! for — **no network**. Everything here comes from `live.json` and
//! `history.db` in the agent's state directory, which is the only place
//! the panel is allowed to read (decided 2026-09-09).
//!
//! The withholding rule the whole model runs on applies to every field:
//! a figure the local state does not carry is `None` and is drawn as a
//! dash. It is never a zero, never the previous value, and never
//! something this file worked out from a different number in the hope of
//! filling the space.

use hopsense_core::score;
use hopsense_core::series::Stats;
use hopsense_core::vpn;
use hopsense_core::weburl::Target;
use serde::{Deserialize, Serialize};

/// How old a snapshot may be before the panel stops calling it the
/// present. The agent republishes `live.json` every couple of seconds, so
/// twenty is a long silence, not a slow tick.
pub const STALE_AFTER_S: f64 = 20.0;

/// A bounded selection: the panel reads at most a week of local history.
///
/// The two short ranges are live (2026-09-15): five-second points from the
/// agent's `recent.json`, moving as the window refreshes, the way Nexthop's
/// panel draws its latency. The two long ones are a point per recorded
/// minute. "1m" was one bar and "5m" five, a chart that never moved; a
/// selection saved as "1m" opens the five-minute range. The week
/// (2026-12-25) is a point per hour, from the hours the history keeps
/// (`Store::fold_hours`), and its events a line a day.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum TimeRange {
    #[serde(rename = "5m", alias = "1m")]
    FiveMinutes,
    #[default]
    #[serde(rename = "30m")]
    HalfHour,
    #[serde(rename = "1h")]
    Hour,
    #[serde(rename = "24h")]
    Day,
    #[serde(rename = "7d")]
    Week,
}

impl TimeRange {
    pub fn seconds(self) -> f64 {
        match self {
            Self::FiveMinutes => 300.0,
            Self::HalfHour => 1800.0,
            Self::Hour => 3600.0,
            Self::Day => 86400.0,
            Self::Week => 7.0 * 86400.0,
        }
    }
    /// Seconds per point: `recent.json`'s buckets, a minute row, or an
    /// hour's.
    pub fn bucket_seconds(self) -> f64 {
        match self {
            _ if self.live() => hopsense_core::recent::RECENT_BUCKET_S,
            Self::Week => hopsense_core::hours::HOUR_S as f64,
            _ => 60.0,
        }
    }
    /// Drawn from `recent.json` and moving, rather than from minute rows.
    pub fn live(self) -> bool {
        matches!(self, Self::FiveMinutes | Self::HalfHour)
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::FiveMinutes => "last 5 minutes",
            Self::HalfHour => "last 30 minutes",
            Self::Hour => "last hour",
            Self::Day => "last 24 hours",
            Self::Week => "last 7 days",
        }
    }
}

/// The most recent events the panel lists. Two lines in the design, three
/// in the window, because a third fits and an outage plus its recovery is
/// already two.
pub const EVENT_LINES: usize = 3;

/// The week's events: a line a day, at most the eight calendar days
/// seven days touch.
pub const EVENT_DAYS: usize = 8;

/// One stop on the path: this machine, the router, the ISP's edge, the
/// internet.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Stop {
    /// `machine`, `router`, `phone`, `edge`, `vpn`, `internet` — what the
    /// icon is chosen by.
    pub kind: String,
    pub name: String,
    /// The interface, the address: whatever local state knew. Empty when
    /// it knew nothing, never a placeholder.
    pub detail: String,
    /// False when this stop is not being measured at all, which is how the
    /// ISP edge looks with no edge instrument configured.
    pub known: bool,
}

/// The leg between two stops.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Hop {
    /// `Wi-Fi`, `Local`, `ISP`, `WAN`, `Past router`; through a VPN the
    /// shared spec's `LOCAL`, `TUNNEL`, `EXIT` — the label on the rail.
    pub label: String,
    /// Typical latency for the leg. `None` is a leg not measured or
    /// withheld by the wrong-direction rule, and the panel draws it as a
    /// dashed rail with a dash where the number would be.
    pub ms: Option<f64>,
    pub loss: Option<f64>,
    /// `ok`, `warn`, `bad`, or `none` when there is no number. Through a
    /// VPN the tunnel leg is `vpn` (the mode colour: within its own usual
    /// level, or no baseline yet) unless its excess makes it `warn` or
    /// `bad`, and the exit hop is `exit`: dotted, never a figure.
    pub band: String,
    /// True while this leg is the one that is confirmed down.
    pub down: bool,
    /// Which of `spark`'s values this leg's sparkline draws: `local`,
    /// `wan` (past the router or a phone), `tunnel` (past the router
    /// through a VPN), or `isp` and `beyond` either side of an ISP edge.
    /// `None` for the hop past a VPN, which has no series of its own and
    /// keeps its share bar.
    #[serde(default)]
    pub series: Option<String>,
    /// The near leg's hover while its loss colours it (verdict.json
    /// `local_loss.title`): a few milliseconds drawn amber says why.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

/// What the agent's `scored_lag` was folded from (`live::ScoredFrom`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ScoredFrom {
    pub window_s: f64,
    pub internet: Stats,
}

/// One of the three pillars.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Pillar {
    pub name: String,
    pub value: Option<i64>,
    pub band: String,
    /// Why it is absent, when it is: shown instead of the number.
    pub absent: Option<String>,
    /// The lines behind the pillar's (i), when it has one: Response's Lag
    /// and what it adds up (`response_tip`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tip: Vec<String>,
    /// What the figure covers, when the pillar says it rather than the
    /// page's default for its name: Reliability "watched 14 of 24 h" on a
    /// machine that slept most of the day (spec 1.2.0).
    #[serde(default)]
    pub period: Option<String>,
}

/// One point of the latency chart, `recent.json`'s shape
/// (`hopsense_core::recent`), for a five-second bucket or a minute row.
pub use hopsense_core::recent::RecentPoint as ChartPoint;

/// The internet leg right now, over the agent's live window (30 s), for the
/// chart's heading on the live ranges.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct NowLatency {
    pub p50: Option<f64>,
    pub p95: Option<f64>,
    pub jitter: Option<f64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PanelEvent {
    pub ts: i64,
    pub kind: String,
    pub severity: String,
    pub leg: String,
    pub text: String,
    /// The 802.11 reason behind a Wi-Fi drop the `kicks` module explained,
    /// for the row's (i) (`Reason 4: inactivity`); the row's text then
    /// says only who ended it. Absent everywhere else.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
    /// On the week's line for a day (`history::day_lines`): how many events
    /// that day had. The row's time is then its day, and its text the
    /// day's weightiest event with how many more there were.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub day_events: Option<usize>,
}

/// What Settings shows beyond its switches (2026-10-08), read when it
/// opens: the brand's tagline and website, and what HopSense keeps here.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AboutView {
    pub tagline: Option<String>,
    /// The brand website's host, for its link; none without a website.
    pub site: Option<String>,
    pub footprint: Option<FootprintView>,
    /// Where Connect may sign in (2026-10-24); empty for none.
    #[serde(default)]
    pub home_services: Vec<HomeServiceView>,
}

/// One of the brand's home services: the region a person picks it by and
/// its https origin.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HomeServiceView {
    pub region: String,
    pub url: String,
    /// The time zones it is suggested for (IANA names, or prefixes ending
    /// in `/`); the page suggests the first service otherwise.
    #[serde(default)]
    pub zones: Vec<String>,
}

/// What HopSense keeps on this computer: the history's bytes on disk and
/// its oldest minute, and the last seven days' speed checks with the data
/// they moved.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FootprintView {
    pub history_bytes: u64,
    pub history_from: Option<i64>,
    pub checks_week: u32,
    pub check_bytes_week: u64,
}

/// Everything the window draws.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PanelView {
    /// `macos`, `linux` or `windows`: the page draws the macOS popover's
    /// type and colours on a transparent ground there, and a solid window
    /// elsewhere.
    pub platform: String,
    pub history_range: TimeRange,
    pub history_label: String,
    pub bucket_seconds: u32,
    pub update_required: bool,
    pub brand: String,
    pub agent_version: String,
    /// The snapshot's own wall time, and how old it was when read.
    pub at: Option<f64>,
    pub age_s: Option<f64>,
    /// The device's UTC offset, so the window shows the device's clock.
    pub tz_offset_s: i32,

    pub index: Option<i64>,
    pub band: Option<String>,
    /// Why the index is withheld, when the panel knows: the spec's
    /// `captive.withheld` while a sign-in page answers for the internet
    /// (design/sign-in-pages.md). Drawn under the band line the
    /// way a pillar's `absent` is; `None` when there is nothing to say.
    #[serde(default)]
    pub index_absent: Option<String>,
    /// The one sentence at the top. Always present, because "we do not
    /// know" is a sentence.
    pub headline: String,
    /// The header's figure: the internet leg's median round trip over the
    /// agent's live window (30 s), the chart heading's "now p50" by
    /// construction. It was the folded Lag, which nothing else on the panel
    /// added up to; that Lag is now behind Response's (i), as the figure
    /// Response was scored from (decided 2026-10-12).
    pub round_trip_ms: Option<f64>,
    /// `ok`, `local-down`, `wan-down`, `no-route`, `captive`, `starting`,
    /// `paused`, or `unknown` when there is no snapshot to read.
    pub state: String,
    pub paused: bool,
    /// True when there is no readable snapshot, or it is older than
    /// [`STALE_AFTER_S`]. Nothing measured is shown as current while this
    /// is set.
    pub stale: bool,

    pub route: Vec<Stop>,
    pub hops: Vec<Hop>,
    pub pillars: Vec<Pillar>,
    /// The chart's points, oldest first, between `chart_from` and
    /// `chart_to`. A missing stretch is missing, never zero.
    pub chart: Vec<ChartPoint>,
    pub chart_from: f64,
    pub chart_to: f64,
    /// Whether the chart moves (the live ranges) or is minute history.
    pub chart_live: bool,
    /// The chart's legend: `local`, then the leg past the router as `past
    /// router` and `tunnel` when points of each kind are drawn; an empty
    /// word is not drawn. Never "ISP": the chart has no edge split.
    pub chart_legend: Vec<String>,
    /// The internet leg now, on the live ranges of a fresh snapshot.
    pub now_latency: Option<NowLatency>,
    /// The path's sparklines (2026-09-18, Nexthop's `pathspark.js`): the
    /// last `SPARK_SLOTS` five-second points, whatever range the chart
    /// shows. Each leg draws the value its `series` names.
    #[serde(default)]
    pub spark: Vec<ChartPoint>,
    /// The Wi-Fi's own events inside the sparklines' window, oldest first
    /// (2026-09-28): a roam, a drop, a band or a channel change, marked
    /// where it happened on the signal strip under the Wi-Fi leg.
    /// `events` carries only the newest few lines of every kind, so a roam
    /// could be missing from it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub spark_marks: Vec<PanelEvent>,
    pub events: Vec<PanelEvent>,

    /// The button's destination, or `None` when this device is not
    /// enrolled — which is the shipped default and not an error. The
    /// panel never fetches it; it is handed to the browser.
    pub dashboard_url: Option<String>,
    /// Whether the agent's last snapshot says this computer is enrolled,
    /// which is what offers "Leave this service", and the provider's name
    /// for its confirmation. Read, never decided here: the loop answers a
    /// request on an unenrolled computer with "not enrolled" anyway.
    pub enrolled: bool,
    pub provider: Option<String>,
    /// Where this machine is connected, for the header's second line
    /// (2026-10-08): the sink's words while it vouches for this network
    /// ("On a phone hotspot · Airtel mobile"), otherwise what the agent
    /// knows itself ("On a phone hotspot", "Through a VPN", "On Wi-Fi").
    /// None when nothing is known.
    #[serde(default)]
    pub network: Option<String>,
    /// What kind of link that is, for the icon before it (2026-10-08):
    /// `wifi`, `wired`, `tether`, `vpn` or `none`; none when the agent
    /// cannot say.
    #[serde(default)]
    pub network_kind: Option<String>,
    /// Behind the (i) after the network's line on Wi-Fi (2026-12-25,
    /// design/wifi-names.md): where the names come from, and why the
    /// network's has none where the platform withholds it. Empty off Wi-Fi.
    #[serde(default)]
    pub network_tip: Vec<String>,
    /// What this computer is enrolled with, quieter, beside the brand: the
    /// sink's badge ("Enrolled with Example ISP", "Your home"), else
    /// "Enrolled with" the provider's name, else "Not enrolled". It used to
    /// lead the second line as the bare name, which a laptop on a phone
    /// hotspot read as the network it was on.
    #[serde(default)]
    pub enrolment: Option<String>,
    /// Plain statements about the state of things, in the order they
    /// should be read. Empty on a healthy enrolled agent.
    pub notes: Vec<String>,
    /// The Wi-Fi link under the path (2026-09-19): band, channel, width,
    /// signal with its zone, rate and generation, each only when the radio
    /// reported it. Only on Wi-Fi, only while the snapshot is fresh.
    #[serde(default)]
    pub link: Option<LinkView>,
    /// The band marked on the Wi-Fi link's Band fact while the machine sits
    /// on 2.4 GHz and its link rate has fallen since the move: "23 h" beside
    /// the band, the reason in a hover. It replaced a paragraph under the
    /// chart that nobody read (decided 2026-09-24: fewer words).
    #[serde(default)]
    pub band_flag: Option<BandFlag>,
    /// A line under the path, only while names fail (decided
    /// 2026-09-19): every leg draws healthy and is right to, so
    /// a note at the bottom left the path contradicting the person whose
    /// websites will not open. Nexthop's overview draws the same line. A
    /// sign-in page answering for the internet takes the same line, and
    /// takes it first (design/sign-in-pages.md).
    #[serde(default)]
    pub path_note: Option<String>,
    /// The lines behind the note's (i): while names fail and a check has
    /// settled whose server it is, the public servers that answer, which
    /// no headline names (2026-11-04).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub path_note_tip: Vec<String>,
    /// This computer's own traffic, under This machine while it is busy
    /// (design/own-traffic.md); none while it is quiet.
    #[serde(default)]
    pub own: Option<OwnView>,
    /// The "Run a speed check" button's state.
    #[serde(default)]
    pub check: CheckView,
    /// The "Run a peak test" button's state (design/modules.md): present
    /// only while the agent says the peak test is on.
    #[serde(default)]
    pub peak: Option<PeakView>,
    /// The Apps view (design/apps.md): present only while the agent says
    /// `apps` or `sockets` runs.
    #[serde(default)]
    pub apps: Option<AppsView>,
    /// The agent's notification switches, as it last said them; `None`
    /// from an agent too old to have them, which would not act on a
    /// change, so Settings offers no switches then.
    #[serde(default)]
    pub notices: Option<NoticeSwitches>,
    /// What the Linux tray icon shows, `digits` or `icon`, as the agent
    /// last said it; `None` where the tray has no digits (macOS, Windows)
    /// or from an agent before 2026-12-25, so Settings offers no switch.
    #[serde(default)]
    pub tray_display: Option<String>,
    /// The address on the internet stop, masked until tapped; only from a
    /// fresh snapshot (2026-12-25).
    #[serde(default)]
    pub public: Option<PublicView>,
    /// The person's own settings as the agent last said them; `None` from
    /// an agent before 2026-12-25, so Settings offers no rows.
    #[serde(default)]
    pub settings: Option<SettingsView>,
}

/// `live.json`'s `notices`: which desktop notifications the agent shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct NoticeSwitches {
    pub outages: bool,
    pub wifi: bool,
    pub quality: bool,
}

/// The `live.json` the agent writes. Deliberately a *separate*
/// declaration from the agent's own `Live`: this is a reader of a file
/// format, every field is optional, and an older or newer agent must not
/// make the window fail to open. `serde(default)` on all of it is the
/// whole contract.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct LiveFile {
    pub t: f64,
    pub agent_version: String,
    pub state: String,
    pub route: Option<LiveRoute>,
    /// The Wi-Fi link as the minute row carries it (2026-09-19).
    #[serde(default)]
    pub link: Option<hopsense_core::wire::Link>,
    pub local: Stats,
    /// The near leg's loss over the last ten minutes on this network
    /// (`score::local_loss`, 2026-10-14); absent from an older agent.
    pub local_loss: Option<hopsense_core::score::LocalLoss>,
    pub edge: Option<Stats>,
    pub internet: Stats,
    pub wan: Stats,
    pub edge_legs: Option<LiveEdgeLegs>,
    pub lag: Option<f64>,
    /// The lag the agent's index was scored from: the last flushed minute's,
    /// which is what the sink scores (2026-09-23). Absent from an older
    /// agent, whose index used `lag`.
    #[serde(default)]
    pub scored_lag: Option<f64>,
    /// The internet leg `scored_lag` was folded from and the seconds it
    /// covers. Absent from an agent before 0.1.64.
    #[serde(default)]
    pub scored_from: Option<ScoredFrom>,
    /// Whether the link is carrying traffic, as the agent publishes it.
    /// A degradation measured while this is false was nobody's evening.
    pub loaded: bool,
    /// This computer's own traffic beside the line; absent from an older
    /// agent and while the agent's own speed check runs.
    pub own_traffic: Option<LiveOwnTraffic>,
    pub paused: bool,
    pub content: LiveContent,
    pub tray: LiveTray,
    /// Absent from an agent older than the switches.
    pub notices: Option<NoticeSwitches>,
    /// `live.json`'s `tray_display` (`tray::display` in the agent).
    pub tray_display: Option<String>,
    /// The address the internet sees for this computer on this network
    /// (2026-12-25); absent before a check has asked, and from an older
    /// agent.
    pub public: Option<LivePublic>,
    /// The person's own settings (`settings` in the agent, 2026-12-25);
    /// absent from an older agent, which would not act on a change.
    pub settings: Option<SettingsView>,
    pub upload: LiveUpload,
    /// Present while the probes measure through a VPN.
    pub vpn: Option<LiveVpn>,
    /// What the measurement modules publish; absent from an older agent
    /// and while none is on.
    pub modules: LiveModulesFile,
    /// The Wi-Fi network's name and the person's name for the access point
    /// (2026-12-25); absent off Wi-Fi, with neither known, and from older
    /// agents.
    #[serde(default)]
    pub link_names: Option<LiveLinkNames>,
}

/// `live.json`'s `modules`.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct LiveModulesFile {
    pub peak: Option<hopsense_core::peak::Live>,
    /// The programs using the network, while `apps` runs (design/apps.md).
    pub apps: Option<hopsense_core::sockets::Apps>,
    /// The round trip this computer's connections see, while `sockets`
    /// runs.
    pub sockets: Option<hopsense_core::sockets::Timing>,
}

/// The Apps view (design/apps.md): there while `apps` or `sockets` runs
/// and the snapshot is fresh, its words built here.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppsView {
    /// `apps` runs and its first reading is still the baseline: the view
    /// draws its skeleton.
    pub collecting: bool,
    /// The programs, busiest first; none while only `sockets` runs.
    pub rows: Vec<AppView>,
    /// What the interface carried that no row accounts for.
    pub other: Option<AppView>,
    /// When the totals began, unix seconds.
    pub since: Option<f64>,
    /// "24 ms round trip · 2.9 ms queueing", while `sockets` has figures.
    pub timing: Option<String>,
    /// Behind the timing line's (i).
    pub timing_tip: Vec<String>,
    /// While `sockets` runs with too few connections to time.
    pub timing_absent: Option<String>,
    /// `sockets` runs and has not read the table yet.
    pub timing_collecting: bool,
    /// `apps` runs (the rows are its), else only `sockets`.
    pub apps: bool,
}

/// One row of the Apps view.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppView {
    pub name: String,
    pub other_user: bool,
    pub down: String,
    pub up: String,
    /// Bytes a second, for the row's bar.
    pub down_bps: f64,
    pub up_bps: f64,
    pub conns: u32,
    /// "23 ms", its connections' median round trip.
    pub rtt: Option<String>,
    /// "412 MB down · 9.8 MB up" since the totals began.
    pub total: Option<String>,
    /// The last minute, `[t, down, up]` bytes a second.
    pub hist: Vec<[f64; 3]>,
}

/// A rate as the panel says one: bits, as the line's speed is said.
pub fn rate_words(bytes_per_s: f64) -> String {
    let bits = (bytes_per_s * 8.0).max(0.0);
    if bits >= 1e6 {
        format!("{} Mbps", hopsense_core::figures::quote(bits / 1e6))
    } else if bits >= 1e3 {
        format!("{:.0} kbps", bits / 1e3)
    } else if bits > 0.0 {
        "under 1 kbps".into()
    } else {
        "0".into()
    }
}

/// A total as Settings says one: 9.8 MB, 412 MB.
pub fn bytes_words(n: u64) -> String {
    let units = ["bytes", "KB", "MB", "GB", "TB"];
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1000.0 && i < units.len() - 1 {
        v /= 1000.0;
        i += 1;
    }
    match i {
        0 => format!("{n} bytes"),
        _ if v < 10.0 => format!("{v:.1} {}", units[i]),
        _ => format!("{v:.0} {}", units[i]),
    }
}

/// The Apps view from the agent's snapshot: none while both modules are
/// off or the snapshot is stale.
pub fn apps_view(live: Option<&LiveFile>, stale: bool) -> Option<AppsView> {
    let m = &live.filter(|_| !stale)?.modules;
    if m.apps.is_none() && m.sockets.is_none() {
        return None;
    }
    let mut v = AppsView {
        apps: m.apps.is_some(),
        ..AppsView::default()
    };
    if let Some(a) = &m.apps {
        v.collecting = a.interval_s.is_none();
        v.since = a.since;
        v.rows = a
            .top
            .iter()
            .map(|r| AppView {
                name: match (&r.name, r.other_user) {
                    (_, true) | (None, _) => "Another user's programs".into(),
                    (Some(n), false) => n.clone(),
                },
                other_user: r.other_user,
                down: rate_words(r.down_bytes_per_s.unwrap_or(0.0)),
                up: rate_words(r.up_bytes_per_s.unwrap_or(0.0)),
                down_bps: r.down_bytes_per_s.unwrap_or(0.0),
                up_bps: r.up_bytes_per_s.unwrap_or(0.0),
                conns: r.conns,
                rtt: r
                    .rtt_ms
                    .map(|ms| format!("{} ms", hopsense_core::figures::quote(ms))),
                total: (r.down_total_bytes + r.up_total_bytes > 0).then(|| {
                    format!(
                        "{} down · {} up",
                        bytes_words(r.down_total_bytes),
                        bytes_words(r.up_total_bytes)
                    )
                }),
                hist: r.hist.clone(),
            })
            .collect();
        v.other = a.other.map(|o| AppView {
            name: "Other".into(),
            down: rate_words(o.down_bytes_per_s),
            up: rate_words(o.up_bytes_per_s),
            down_bps: o.down_bytes_per_s,
            up_bps: o.up_bytes_per_s,
            ..AppView::default()
        });
    }
    if let Some(t) = &m.sockets {
        let q = hopsense_core::figures::quote;
        match (t.rtt_p50_ms, t.queue_p50_ms) {
            (Some(rtt), Some(queue)) => {
                v.timing = Some(format!(
                    "{} ms round trip · {} ms queueing",
                    q(rtt),
                    q(queue)
                ));
                let mut tip = vec![format!("Medians over {} connections", t.sockets)];
                if let (Some(r95), Some(q95)) = (t.rtt_p95_ms, t.queue_p95_ms) {
                    tip.push(format!(
                        "95th: {} ms round trip, {} ms queueing",
                        q(r95),
                        q(q95)
                    ));
                }
                if let Some(floor) = t.floor_p50_ms {
                    tip.push(format!("Lowest round trip {} ms", q(floor)));
                }
                if t.resent_sockets > 0 {
                    tip.push(format!("{} sent data again", t.resent_sockets));
                }
                v.timing_tip = tip;
            }
            _ if t.t.is_some() => {
                v.timing_absent = Some("Too few connections to time".into());
            }
            _ => v.timing_collecting = true,
        }
    }
    Some(v)
}

/// The "Run a peak test" button's state, from what the agent says: `idle`,
/// `running` (with `phase`), a wait (`starting`, `outage`, `sign-in`,
/// `paused`, `check`, `no-network`), or the last press's result (`ok`,
/// `failed`, `stopped`, `metered`, `off`, `cap`, `expired`, `busy`) for
/// `CHECK_RESULT_SHOWN_S` after it, with the agent's own sentence.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PeakView {
    pub stage: String,
    pub phase: Option<String>,
    /// The press this answers: its id, as the click got it back.
    pub id: Option<String>,
    pub message: Option<String>,
    /// With a result: the round trip under load each way, one clause
    /// ("Round trip under load: +18 ms down · +42 ms up",
    /// `hopsense_core::peak::lag::lag_line`), and behind its (i) each
    /// part's legs, idle to loaded (`lag_details`). None before 0.1.97.
    pub lag: Option<String>,
    pub lag_tip: Vec<String>,
}

/// The peak button's state from the agent's snapshot: none while the
/// test is off or the snapshot stale.
pub fn peak_view(live: Option<&LiveFile>, stale: bool, now: f64) -> Option<PeakView> {
    let p = live.filter(|_| !stale)?.modules.peak.as_ref()?;
    if p.running {
        return Some(PeakView {
            stage: "running".into(),
            phase: p.phase.clone(),
            ..PeakView::default()
        });
    }
    if let Some(w) = &p.waiting_for {
        return Some(PeakView {
            stage: w.clone(),
            ..PeakView::default()
        });
    }
    Some(match &p.outcome {
        Some(o) if now - (o.at as f64) < CHECK_RESULT_SHOWN_S => {
            // The round trips are the press's own only beside its figures:
            // `last_*` is the newest press, the one an `ok` or `failed`
            // outcome answers.
            let lag = p
                .last_lag
                .as_ref()
                .filter(|_| matches!(o.result.as_str(), "ok" | "failed"));
            PeakView {
                stage: o.result.clone(),
                phase: None,
                id: Some(o.id.clone()),
                message: Some(o.message.clone()),
                lag: lag.and_then(hopsense_core::peak::lag::lag_line),
                lag_tip: lag
                    .map(hopsense_core::peak::lag::lag_details)
                    .unwrap_or_default(),
            }
        }
        _ => PeakView {
            stage: "idle".into(),
            ..PeakView::default()
        },
    })
}

/// `live.json`'s `link_names`, each already cleaned by the agent.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct LiveLinkNames {
    pub ssid: Option<String>,
    pub ap_name: Option<String>,
}

/// `live.json`'s `public`: the address, `v4` or `v6`, and its country.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct LivePublic {
    pub ip: String,
    pub family: String,
    pub country: Option<String>,
}

/// The address on the internet stop (2026-12-25, Nexthop's rule): masked
/// to its first two parts until a person taps it, because screenshots of
/// the window travel; the tap is the page's and is never kept.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PublicView {
    pub address: String,
    pub masked: String,
    /// The country beside it, when the answering service named one.
    pub country: Option<String>,
    /// The probes leave through a tunnel, so the address is its exit's.
    pub vpn: bool,
}

/// The address with all but its first two parts left out.
pub fn masked_address(ip: &str, family: &str) -> String {
    if family == "v6" || ip.contains(':') {
        format!(
            "{}:\u{2026}",
            ip.split(':').take(2).collect::<Vec<_>>().join(":")
        )
    } else {
        format!(
            "{}.\u{2026}",
            ip.split('.').take(2).collect::<Vec<_>>().join(".")
        )
    }
}

fn public_view(live: &LiveFile) -> Option<PublicView> {
    let p = live.public.as_ref().filter(|p| !p.ip.is_empty())?;
    Some(PublicView {
        address: p.ip.clone(),
        masked: masked_address(&p.ip, &p.family),
        country: p.country.clone().filter(|c| !c.is_empty()),
        vpn: live.vpn.is_some(),
    })
}

/// `live.json`'s `settings`, as Settings shows them and asks for a change.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SettingsView {
    pub plan_down_mbps: Option<f64>,
    pub plan_up_mbps: Option<f64>,
    pub check_interval_min: Option<u64>,
    /// The minutes between scheduled checks now.
    pub check_every_min: u64,
    pub metered_checks: bool,
    /// The most one check moves, bytes: what Settings says a metered check
    /// costs.
    pub check_max_bytes: u64,
    /// The Linux tray icon's choice as the agent keeps it (2026-12-26):
    /// `on`, `off`, `nexthop`, or none made. Never sent back with the
    /// speed check's settings: the bar's section asks for it alone
    /// (`set_tray_icon`).
    pub tray_icon: Option<String>,
    /// The agent offers the tray icon's switch (Linux).
    pub tray_icon_offered: bool,
}

/// The last check against the plan, behind Speed's (i): display only, the
/// pillar is judged against this line's own normal.
fn plan_tip(live: &LiveFile) -> Vec<String> {
    let Some(plan) = live.settings.as_ref() else {
        return Vec::new();
    };
    let line = |dir: &str, got: Option<f64>, of: Option<f64>| {
        let (got, of) = (got.filter(|g| g.is_finite())?, of.filter(|o| *o > 0.0)?);
        Some(format!(
            "Last check {} Mbps {dir}: {}% of your {} Mbps plan",
            got.round(),
            (got / of * 100.0).round(),
            of
        ))
    };
    [
        line("down", live.content.last_down_mbps, plan.plan_down_mbps),
        line("up", live.content.last_up_mbps, plan.plan_up_mbps),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// `live.json`'s `own_traffic` (design/own-traffic.md):
/// this computer's rate each way over the window, the line it is compared
/// with, each direction's share of it and the level.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct LiveOwnTraffic {
    pub window_s: f64,
    pub down_mbps: f64,
    pub up_mbps: f64,
    pub line_down_mbps: Option<f64>,
    pub line_up_mbps: Option<f64>,
    pub line_at: Option<f64>,
    pub down_share: Option<f64>,
    pub up_share: Option<f64>,
    pub down_busy: bool,
    pub up_busy: bool,
    /// `quiet`, `busy` or `most`.
    pub level: String,
}

/// The line under This machine while this computer is busy: a figure
/// beside an arrow for each busy direction, "most of your line" at most of
/// it, and the exact figures behind the (i). The arrows are the page's
/// icons; every word here is `verdict.json`'s `own_traffic`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct OwnView {
    pub down: Option<String>,
    pub up: Option<String>,
    pub most: Option<String>,
    pub tip: String,
    /// The larger share of the line this computer is using, either way, 0
    /// to 1, for the line's meter (2026-10-08); none without a line to
    /// compare with.
    #[serde(default)]
    pub share: Option<f64>,
}

/// verdict.json's `own_traffic` words (1.16.0): the tray's tooltip line and
/// this panel's line come from the same block.
#[derive(Debug, Deserialize)]
struct OwnTrafficWords {
    rate: String,
    most: String,
    most_tether: String,
    down: String,
    up: String,
    tip_rates: String,
    tip_share: String,
    tip_line: String,
    tip_no_line: String,
}

fn own_traffic_words() -> &'static OwnTrafficWords {
    #[derive(Deserialize)]
    struct Spec {
        own_traffic: OwnTrafficWords,
    }
    static WORDS: std::sync::OnceLock<OwnTrafficWords> = std::sync::OnceLock::new();
    WORDS.get_or_init(|| {
        serde_json::from_str::<Spec>(include_str!("../../spec/verdict.json"))
            .expect("spec/verdict.json parses")
            .own_traffic
    })
}

/// The panel's line for this computer's traffic, or none while it is
/// quiet. Only the busy directions get a figure; "most of your line" only
/// at most of a measured line, and on a phone hotspot the phone's
/// connection. The (i) holds the exact figures: each way to a decimal with
/// its share of the line, and the check the line is.
pub fn own_view(live: &LiveFile, now: f64) -> Option<OwnView> {
    let o = live
        .own_traffic
        .as_ref()
        .filter(|o| o.level == "busy" || o.level == "most")?;
    let w = own_traffic_words();
    let tether = live
        .route
        .as_ref()
        .is_some_and(|r| r.network_kind.as_deref() == Some("tether"));
    let rate = |mbps: f64| {
        w.rate
            .replace("{mbps}", &hopsense_core::figures::quote(mbps))
    };
    let exact = |template: &str, mbps: f64, share: Option<f64>| {
        let figure = template.replace("{mbps}", &format!("{mbps:.1}"));
        match share {
            Some(s) => w
                .tip_share
                .replace("{rate}", &figure)
                .replace("{pct}", &format!("{:.0}", s * 100.0)),
            None => figure,
        }
    };
    let mut tip = vec![
        w.tip_rates
            .replace("{window}", &format!("{:.0}", o.window_s))
            .replace("{down}", &exact(&w.down, o.down_mbps, o.down_share))
            .replace("{up}", &exact(&w.up, o.up_mbps, o.up_share)),
    ];
    let checked = |template: &str, mbps: Option<f64>| match mbps {
        Some(m) => template.replace("{mbps}", &hopsense_core::figures::quote(m)),
        None => template.replace("{mbps}", "\u{2014}"),
    };
    tip.push(match (o.line_down_mbps.or(o.line_up_mbps), o.line_at) {
        (Some(_), Some(at)) => w
            .tip_line
            .replace("{ago}", &elapsed_words(now - at))
            .replace("{down}", &checked(&w.down, o.line_down_mbps))
            .replace("{up}", &checked(&w.up, o.line_up_mbps)),
        _ => w.tip_no_line.clone(),
    });
    Some(OwnView {
        down: o.down_busy.then(|| rate(o.down_mbps)),
        up: o.up_busy.then(|| rate(o.up_mbps)),
        most: (o.level == "most").then(|| {
            if tether {
                w.most_tether.clone()
            } else {
                w.most.clone()
            }
        }),
        tip: tip.join("\n"),
        share: o
            .down_share
            .into_iter()
            .chain(o.up_share)
            .filter(|s| s.is_finite())
            .reduce(f64::max)
            .map(|s| s.clamp(0.0, 1.0)),
    })
}

/// `live.json`'s `vpn`: the minute row's object and what the window needs
/// beside it.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct LiveVpn {
    pub iface: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub scope: String,
    pub via: Vec<String>,
    pub since: i64,
    pub probed: Option<usize>,
    pub country: Option<String>,
    pub exit: Option<String>,
}

impl LiveVpn {
    /// The tunnel's identity, as the minute rows carry it.
    pub fn identity(&self) -> String {
        vpn::identity(&self.iface, self.exit.as_deref())
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct LiveRoute {
    pub iface: String,
    pub kind: String,
    pub gateway: Option<String>,
    /// `private`, `tether` or `public`, from the gateway address; absent
    /// from agents before it was published.
    pub network_kind: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct LiveEdgeLegs {
    pub isp: Stats,
    pub beyond: Stats,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct LiveContent {
    pub last_ts: Option<i64>,
    pub last_down_mbps: Option<f64>,
    pub last_up_mbps: Option<f64>,
    /// Why the last check had no figure, when it had none: `down:http-429`,
    /// `down:timeout` (2026-09-25). Absent after a check that measured.
    pub last_failure: Option<String>,
    /// The Speed pillar the agent's index was built from. Read, never
    /// recomputed.
    pub score: Option<f64>,
    /// How many checks `score` was taken over.
    pub samples: i64,
    /// Whether `score` set the index, and when its newest check ran.
    pub scored: bool,
    pub score_at: Option<f64>,
    /// The latency either side of the last check: idle before it, loaded
    /// while it ran. Read, never derived.
    pub last_ping_idle_ms: Option<f64>,
    pub last_ping_loaded_ms: Option<f64>,
    pub running: bool,
    pub running_since: Option<f64>,
    /// Which part of the running check is under way (2026-09-23); absent
    /// from an older agent.
    #[serde(default)]
    pub phase: Option<String>,
    /// A check asked for from this window that has not finished.
    pub asked: Option<f64>,
    /// What an asked-for check that has not started waits for.
    pub waiting_for: Option<String>,
    pub outcome: Option<LiveCheckOutcome>,
}

/// What became of the last check asked for from this window.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct LiveCheckOutcome {
    pub asked: f64,
    pub at: f64,
    pub result: String,
}

/// The "Run a speed check" button's state (2026-09-18), from what the agent
/// says rather than from the click: `idle`, `running`, a wait (`starting`,
/// `settling`, `outage`, `no-network`, `paused`), or the last asked-for
/// check's result (`ok`, `failed`, `discarded`, `metered`, `disabled`)
/// for `CHECK_RESULT_SHOWN_S` after it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CheckView {
    pub stage: String,
    /// When the check now running began, or when the result came.
    pub since: Option<f64>,
    /// Which click this answers: the request's own time.
    pub asked: Option<f64>,
    pub down_mbps: Option<f64>,
    pub up_mbps: Option<f64>,
    /// What the line's latency did while that check ran. A speed alone
    /// does not say whether the connection stayed usable while it was
    /// being used, and that is the half people feel (2026-09-22).
    pub ping_idle_ms: Option<f64>,
    pub ping_loaded_ms: Option<f64>,
    /// While running: `starting`, `download`, `upload` or `finishing`.
    pub phase: Option<String>,
}

/// The Wi-Fi link as the path shows it (decided 2026-09-19: the Wi-Fi's facts
/// on the path, made visible with colour): a row of facts under the chain,
/// the signal in the zone's colour. Nothing on a wire; each field only when
/// the platform read it. The words are the device card's (`deviceCard.ts`)
/// and the signal zones the device page's: good at or above −67 dBm, fair at
/// or above −75, weak below.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LinkView {
    /// `2.4 GHz`, `5 GHz` or `6 GHz`.
    pub band: Option<String>,
    pub channel: Option<u32>,
    pub width_mhz: Option<u32>,
    pub rssi_dbm: Option<i32>,
    /// `good`, `fair` or `weak`, from `rssi_dbm`.
    pub signal: Option<String>,
    pub tx_rate_mbps: Option<u32>,
    /// `Wi-Fi 4` to `Wi-Fi 7`, from the PHY.
    pub generation: Option<String>,
}

pub fn link_view(link: &hopsense_core::wire::Link) -> Option<LinkView> {
    if link.kind != "wifi" {
        return None;
    }
    Some(LinkView {
        band: link.band_mhz.and_then(band_name).map(str::to_string),
        // The channel as the agent's own events number it ("Changed
        // channel · 36 → 149").
        channel: link.band_mhz.and_then(hopsense_core::wifi::freq_to_channel),
        width_mhz: link.width_mhz,
        rssi_dbm: link.rssi_dbm,
        signal: link.rssi_dbm.map(|r| signal_word(r).to_string()),
        tx_rate_mbps: link.tx_rate_mbps,
        generation: link.phy.as_deref().and_then(generation).map(str::to_string),
    })
}

/// The band a centre frequency is in, and none for a frequency in no
/// Wi-Fi band. `hopsense_core::wifi::band_of` names a band for every
/// frequency (2.4 GHz for anything under 4900 MHz) and starts 6 GHz at
/// 5955, so it is not this.
fn band_name(mhz: u32) -> Option<&'static str> {
    match mhz {
        2400..=2500 => Some("2.4 GHz"),
        5000..=5900 => Some("5 GHz"),
        5925..=7125 => Some("6 GHz"),
        _ => None,
    }
}

fn signal_word(dbm: i32) -> &'static str {
    if dbm >= -67 {
        "good"
    } else if dbm >= -75 {
        "fair"
    } else {
        "weak"
    }
}

fn generation(phy: &str) -> Option<&'static str> {
    match phy {
        "be" => Some("Wi-Fi 7"),
        "ax" => Some("Wi-Fi 6"),
        "ac" => Some("Wi-Fi 5"),
        "n" => Some("Wi-Fi 4"),
        _ => None,
    }
}

/// The sparklines' slots: 36 of five seconds, three minutes. The latency
/// chart already draws the half hour; this is what changes while someone
/// watches (Nexthop's `pathspark.js`, `SLOTS`).
pub const SPARK_SLOTS: usize = 36;

/// The Wi-Fi events the signal strip marks: the link watch's own.
pub const SPARK_MARK_KINDS: [&str; 4] = ["roam", "disassociate", "band-change", "channel-change"];

/// How long a check's result stays on the button.
pub const CHECK_RESULT_SHOWN_S: f64 = 60.0;

/// The button's state from the agent's snapshot. A stale snapshot says
/// nothing is happening: nobody is running a check for a window that is
/// not being written.
pub fn check_view(live: Option<&LiveFile>, stale: bool, now: f64) -> CheckView {
    let idle = CheckView {
        stage: "idle".into(),
        ..CheckView::default()
    };
    let Some(c) = live.filter(|_| !stale).map(|l| &l.content) else {
        return idle;
    };
    if c.running {
        return CheckView {
            stage: "running".into(),
            since: c.running_since,
            asked: c.asked,
            phase: c.phase.clone(),
            ..CheckView::default()
        };
    }
    if let Some(w) = &c.waiting_for {
        return CheckView {
            stage: w.clone(),
            asked: c.asked,
            ..CheckView::default()
        };
    }
    match &c.outcome {
        Some(o) if now - o.at < CHECK_RESULT_SHOWN_S => CheckView {
            stage: o.result.clone(),
            since: Some(o.at),
            asked: Some(o.asked),
            down_mbps: (o.result == "ok").then_some(c.last_down_mbps).flatten(),
            up_mbps: (o.result == "ok").then_some(c.last_up_mbps).flatten(),
            ping_idle_ms: (o.result == "ok").then_some(c.last_ping_idle_ms).flatten(),
            ping_loaded_ms: (o.result == "ok")
                .then_some(c.last_ping_loaded_ms)
                .flatten(),
            phase: None,
        },
        _ => idle,
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct LiveTray {
    pub enrolled: bool,
    pub tenant: Option<String>,
    /// The sink's badge, what this device is enrolled with; absent before
    /// a sink said it and from older agents.
    pub badge: Option<String>,
    /// The sink's words for where this machine is, while it is on the
    /// network they are about; absent otherwise and from older agents.
    pub network_words: Option<String>,
    pub dashboard_url: Option<String>,
    pub index: Option<i64>,
    pub band: Option<String>,
    pub verdict: String,
    /// The same verdict as a full sentence, with the VPN band suffix
    /// already applied. Empty on a snapshot from an older agent.
    pub verdict_long: String,
    pub outage_since: Option<f64>,
    /// When fresh names stopped resolving while both legs answer.
    pub lookups_failing_since: Option<f64>,
    /// Which DNS server fails, once a check has settled it; absent from
    /// older agents.
    pub lookups_cause: Option<hopsense_core::probe::dns_check::Finding>,
    /// When part of the internet stopped answering while the rest did
    /// (verdict.json 1.23.0); absent otherwise and from older agents.
    pub part_unreachable_since: Option<f64>,
    /// The first tick a sign-in page was confirmed answering for the
    /// internet, while the state is `captive`
    /// (design/sign-in-pages.md); absent from older agents.
    pub captive_since: Option<f64>,
    /// The system's words while the machine refuses the probe to its
    /// router (design/blocked-and-no-network.md).
    pub router_blocked: Option<String>,
    /// The system's words while the machine refuses every probe to the
    /// internet and the router answers (verdict.json 1.21.0); absent
    /// otherwise and from older agents.
    pub internet_blocked: Option<String>,
    /// The agent is not asking the router: its address goes into a tunnel
    /// and it cannot be probed on its link (verdict.json 1.18.0); absent
    /// otherwise and from older agents.
    pub router_unprobed: bool,
    /// "Updated to 0.1.22" for a day after this machine updated itself.
    pub updated: Option<String>,
}

/// Where this machine is connected, in words (2026-10-08): the sink's,
/// which name the provider, while the agent says they are about this
/// network; otherwise what the route says, in the same words the sink uses
/// for the same things. Nothing for a link kind the agent cannot name.
fn network_line(live: &LiveFile) -> Option<String> {
    let sink = live
        .tray
        .network_words
        .as_deref()
        .map(str::trim)
        .filter(|w| !w.is_empty());
    if let Some(words) = sink {
        return Some(words.to_string());
    }
    let Some(route) = live.route.as_ref() else {
        return Some("No network".into());
    };
    if live.vpn.is_some() {
        return Some("Through a VPN".into());
    }
    if route.network_kind.as_deref() == Some("tether") {
        return Some("On a phone hotspot".into());
    }
    match route.kind.as_str() {
        "wifi" => Some("On Wi-Fi".into()),
        "ethernet" => Some("On a wired network".into()),
        _ => None,
    }
}

/// The network line with the Wi-Fi's names after it (2026-12-25): "On
/// Wi-Fi · Home-5G · Upstairs hallway", the network's name where the
/// platform gave it and the access point's where the person named it.
fn with_wifi_names(line: Option<String>, live: &LiveFile) -> Option<String> {
    let names = live.link_names.as_ref();
    let on_wifi = live.route.as_ref().is_some_and(|r| r.kind == "wifi");
    let parts: Vec<&str> = [
        names.and_then(|n| n.ssid.as_deref()),
        names.and_then(|n| n.ap_name.as_deref()),
    ]
    .into_iter()
    .flatten()
    .map(str::trim)
    .filter(|p| !p.is_empty())
    .collect();
    if !on_wifi || parts.is_empty() {
        return line;
    }
    let mut out = line.unwrap_or_else(|| "On Wi-Fi".into());
    for p in parts {
        out.push_str(" \u{b7} ");
        out.push_str(p);
    }
    Some(out)
}

/// What the network line's (i) says on Wi-Fi: why the network has no name
/// where the platform withholds it, where access points are named, and
/// that neither leaves this computer. Nothing off Wi-Fi.
fn network_tip(live: &LiveFile, ap_file: Option<&str>) -> Vec<String> {
    if !live.route.as_ref().is_some_and(|r| r.kind == "wifi") {
        return Vec::new();
    }
    let mut tip = Vec::new();
    let names = live.link_names.as_ref();
    if names.and_then(|n| n.ssid.as_deref()).is_none() {
        if cfg!(target_os = "macos") {
            tip.push("The network's name is not available on macOS without Location.".into());
        } else if cfg!(windows) {
            tip.push(
                "The network's name is not available on Windows 11 24H2 and later without \
                 Location."
                    .into(),
            );
        }
    }
    if let Some(file) = ap_file {
        tip.push(format!(
            "Name an access point with a line \u{201c}bssid,ap_name\u{201d} in {file}."
        ));
    }
    tip.push("Names stay on this computer.".into());
    tip
}

/// What kind of link the machine is on, from the route, whatever the
/// words say: a VPN over anything, then a phone's hotspot, then the
/// interface. `None` for a link the agent cannot name.
fn network_kind(live: &LiveFile) -> Option<&'static str> {
    let Some(route) = live.route.as_ref() else {
        return Some("none");
    };
    if live.vpn.is_some() {
        return Some("vpn");
    }
    if route.network_kind.as_deref() == Some("tether") {
        return Some("tether");
    }
    match route.kind.as_str() {
        "wifi" => Some("wifi"),
        "ethernet" => Some("wired"),
        _ => None,
    }
}

/// What this computer is enrolled with, for the line beside the brand.
fn enrolment_line(enrolled: bool, badge: Option<&str>, provider: Option<&str>) -> String {
    if !enrolled {
        return "Not enrolled".into();
    }
    match (badge.map(str::trim).filter(|b| !b.is_empty()), provider) {
        (Some(badge), _) => badge.to_string(),
        (None, Some(p)) => format!("Enrolled with {p}"),
        (None, None) => "Enrolled".into(),
    }
}

/// verdict.json's note for a router the agent is not asking (1.18.0): the
/// reason the path's dashes have, in the spec's words.
fn unprobed_notice() -> &'static str {
    #[derive(Deserialize)]
    struct Route {
        unprobed_notice: String,
    }
    #[derive(Deserialize)]
    struct Spec {
        route: Route,
    }
    static WORDS: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    WORDS.get_or_init(|| {
        serde_json::from_str::<Spec>(include_str!("../../spec/verdict.json"))
            .expect("spec/verdict.json parses")
            .route
            .unprobed_notice
    })
}

/// verdict.json's name-lookup words (1.5.0): the tray's line and this
/// panel's notice come from the same file.
#[derive(Debug, Deserialize)]
struct LookupWords {
    notice: String,
    notice_untimed: String,
}

/// verdict.json's part-of-the-internet words (1.23.0): the panel's note
/// under the path, from the same file as the tray's line.
#[derive(Debug, Deserialize)]
struct PartWords {
    notice: String,
}

fn part_words() -> &'static PartWords {
    #[derive(Deserialize)]
    struct Spec {
        part: PartWords,
    }
    static WORDS: std::sync::OnceLock<PartWords> = std::sync::OnceLock::new();
    WORDS.get_or_init(|| {
        serde_json::from_str::<Spec>(include_str!("../../spec/verdict.json"))
            .expect("spec/verdict.json parses")
            .part
    })
}

fn lookup_words() -> &'static LookupWords {
    #[derive(Deserialize)]
    struct Spec {
        lookups: LookupWords,
    }
    static WORDS: std::sync::OnceLock<LookupWords> = std::sync::OnceLock::new();
    WORDS.get_or_init(|| {
        serde_json::from_str::<Spec>(include_str!("../../spec/verdict.json"))
            .expect("spec/verdict.json parses")
            .lookups
    })
}

/// verdict.json's sign-in page words (1.6.0, design/sign-in-pages.md):
/// the notice under the path, the reason on the withheld index and on
/// Reliability, and the tray's short line for a headline the agent left
/// empty. The words are the spec's; nothing here rephrases them.
#[derive(Debug)]
struct CaptiveWords {
    notice: String,
    notice_untimed: String,
    withheld: String,
    short: String,
}

fn captive_words() -> &'static CaptiveWords {
    #[derive(Deserialize)]
    struct Block {
        notice: String,
        notice_untimed: String,
        withheld: String,
    }
    #[derive(Deserialize)]
    struct Short {
        captive: String,
    }
    #[derive(Deserialize)]
    struct Spec {
        captive: Block,
        sentences_short: Short,
    }
    static WORDS: std::sync::OnceLock<CaptiveWords> = std::sync::OnceLock::new();
    WORDS.get_or_init(|| {
        let spec = serde_json::from_str::<Spec>(include_str!("../../spec/verdict.json"))
            .expect("spec/verdict.json parses");
        CaptiveWords {
            notice: spec.captive.notice,
            notice_untimed: spec.captive.notice_untimed,
            withheld: spec.captive.withheld,
            short: spec.sentences_short.captive,
        }
    })
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct LiveUpload {
    pub enrolled: bool,
    pub sink: Option<String>,
    pub queue_len: i64,
    pub revoked: bool,
    pub too_old: bool,
    pub unreachable: Option<String>,
    /// Records discarded as longer than the sink accepts per line.
    pub dropped_lines: u64,
    /// The sink removed this computer and it left (2026-10-09); absent
    /// from older agents and while nothing needs explaining.
    pub removed: Option<hopsense_core::leave::Removal>,
}

/// The reliability window's own figures, as the store reports them:
/// the outage and disruption fractions are shares of the time watched, and
/// `watched_s` is that time (spec 1.2.0, `Store::unwatched`). Under an hour
/// watched the model withholds the pillar, and the panel says how much was
/// watched instead of the "your line was perfect" 100 the old `covered`
/// rule existed to avoid.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Coverage {
    pub outage_fraction: f64,
    pub disruptions: i64,
    pub disruption_fraction: f64,
    pub watched_s: f64,
    pub window_s: f64,
    /// Outages and disruptions charged: what the first hour on a network
    /// says in place of a figure.
    pub dropouts: i64,
}

/// Everything the panel is allowed to know, gathered by the caller.
///
/// A struct rather than three arguments so a test can build the awkward
/// combinations — a snapshot with no history, history with no snapshot —
/// without a file system.
#[derive(Clone, Debug, Default)]
pub struct Local {
    pub history_range: TimeRange,
    pub live: Option<LiveFile>,
    pub chart: Vec<ChartPoint>,
    /// The last five minutes of five-second points, for the sparklines.
    pub spark: Vec<ChartPoint>,
    pub events: Vec<PanelEvent>,
    /// The events of the sparklines' last minutes, whatever the chosen
    /// window, for the signal strip's marks.
    pub spark_events: Vec<PanelEvent>,
    /// The day's newest band change and the falls in link rate since it,
    /// for the Band fact's mark. A cause is not obliged to be recent: the
    /// band change that decided a Mac's night was twelve hours from
    /// the panel its owner read it on (2026-09-22).
    pub band_move: Option<BandMove>,
    /// The 24-hour outage figures the reliability pillar is scored from,
    /// straight out of the store. `None` when there is no history to read.
    pub outage: Option<Coverage>,
    pub tz_offset_s: i32,
    pub brand: String,
    /// The tunnel leg's own recent level, from the last day of minute rows
    /// through the same tunnel (`history::tunnel_baseline`); `None` without
    /// a VPN or below the spec's thirty minutes.
    pub tunnel_baseline: Option<vpn::Baseline>,
    /// The VPN server macOS names for the connection (`scutil --nwi`).
    /// Shown here and nowhere else: it names the person's VPN provider, and
    /// it never reaches `live.json`, the wire or a report.
    pub vpn_server: Option<String>,
    /// Where the person names their access points (`access-points.csv` in
    /// the state folder), for the network line's (i).
    pub ap_file: Option<String>,
}

fn band_of(score: Option<f64>) -> String {
    match score {
        Some(s) => match score::band(Some(s)) {
            "excellent" | "good" => "ok".into(),
            "okay" | "fair" => "warn".into(),
            _ => "bad".into(),
        },
        None => "none".into(),
    }
}

/// The band for a latency, by the same thresholds the pressure model
/// uses: under `PRESSURE_BUSY_MS` is well, under `PRESSURE_CONGESTED_MS`
/// is worth a look.
fn latency_band(ms: Option<f64>) -> String {
    match ms {
        None => "none".into(),
        Some(v) if v < score::PRESSURE_BUSY_MS => "ok".into(),
        Some(v) if v < score::PRESSURE_CONGESTED_MS => "warn".into(),
        Some(_) => "bad".into(),
    }
}

/// The near leg's band and hover: the worse of its latency band and its
/// loss over the last ten minutes (`score::local_loss`,
/// design/wifi-loss.md), so a link losing one packet in thirty
/// without slowing is not drawn green. A leg with no figure stays `none`.
fn near_leg(live: &LiveFile) -> (String, Option<String>) {
    let latency = latency_band(leg_ms(&live.local));
    let rank = |b: &str| match b {
        "bad" => 2,
        "warn" => 1,
        _ => 0,
    };
    match live
        .local_loss
        .as_ref()
        .filter(|l| latency != "none" && rank(&l.band) > 0)
    {
        Some(l) => {
            let title = local_loss_title().replace("{loss}", &format!("{:.1}%", l.loss * 100.0));
            let band = if rank(&l.band) > rank(&latency) {
                l.band.clone()
            } else {
                latency
            };
            (band, Some(title))
        }
        None => (latency, None),
    }
}

/// verdict.json's `local_loss.title` (1.19.0).
fn local_loss_title() -> &'static str {
    #[derive(Deserialize)]
    struct Block {
        title: String,
    }
    #[derive(Deserialize)]
    struct Spec {
        local_loss: Block,
    }
    static TITLE: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    TITLE.get_or_init(|| {
        serde_json::from_str::<Spec>(include_str!("../../spec/verdict.json"))
            .expect("spec/verdict.json parses")
            .local_loss
            .title
    })
}

/// The typical latency of a leg, by the model's own rule rather than a
/// percentile picked here.
fn leg_ms(s: &Stats) -> Option<f64> {
    if s.count == 0 { None } else { s.p50 }
}

/// The sentence at the top. The agent already writes one for the tray;
/// this uses it when there is one, and says the honest thing when there
/// is not. It never invents a verdict from the numbers: the model owns
/// what the numbers mean.
fn headline(live: Option<&LiveFile>, stale: bool) -> String {
    let line = match live {
        None => return "The agent is not running on this machine".into(),
        Some(_) if stale => return "The agent has stopped reporting".into(),
        Some(l) if l.paused => return "Paused".into(),
        // The agent's full sentence where there is one. It already
        // carries the band suffix, so it returns rather than falling
        // through to the append below. `verdict` is the menu's short
        // form, kept as the fallback for an older agent's snapshot.
        Some(l) if !l.tray.verdict_long.is_empty() => return l.tray.verdict_long.clone(),
        Some(l) if !l.tray.verdict.is_empty() => l.tray.verdict.clone(),
        Some(l) => match l.state.as_str() {
            "local-down" => "Your router is not answering".into(),
            "wan-down" => "No internet".into(),
            "tunnel-down" => vpn::strings().strings.state_tunnel_down.clone(),
            "no-route" => "No network".into(),
            // The agent writes the timed sentence; this is the tray's short
            // line for a snapshot that carries none.
            "captive" => captive_words().short.clone(),
            "starting" | "" => "Starting up".into(),
            _ => "Measuring".into(),
        },
    };
    // The band line says the figures are the tunnel's (`band_suffix`),
    // except where it already says so.
    match live {
        Some(l) if l.vpn.is_some() && l.state != "tunnel-down" => {
            format!("{line}{}", vpn::strings().strings.band_suffix)
        }
        _ => line,
    }
}

/// `3 min`, `45 s`, `1 h 5 min`: how long an outage has lasted.
pub fn elapsed_words(seconds: f64) -> String {
    let s = seconds.max(0.0) as i64;
    if s < 60 {
        format!("{s} s")
    } else if s < 3600 {
        format!("{} min", s / 60)
    } else if s % 3600 < 60 {
        format!("{} h", s / 3600)
    } else {
        format!("{} h {} min", s / 3600, (s % 3600) / 60)
    }
}

/// The strip's legend, one word per stacked part (near, middle, far,
/// tunnel), "" for a part no column draws. The words come from the columns
/// themselves: the legend once followed the live state, and a VPN switched
/// on at 07:11 labelled the whole hour before it "tunnel" (a MacBook Air,
/// 2026-09-14). Only an hour with nothing drawn yet falls back to now.
fn chart_legend(points: &[ChartPoint], through_vpn_now: bool) -> Vec<String> {
    let drawn: Vec<&ChartPoint> = points.iter().filter(|p| p.total.is_some()).collect();
    let past = if drawn.iter().any(|p| !p.vpn) || (drawn.is_empty() && !through_vpn_now) {
        "past router"
    } else {
        ""
    };
    let tunnel = if drawn.iter().any(|p| p.vpn) || (drawn.is_empty() && through_vpn_now) {
        "tunnel"
    } else {
        ""
    };
    ["local", past, tunnel].map(String::from).to_vec()
}

/// The tunnel connector's band word, by the shared spec's rule.
fn tunnel_band(live: &LiveFile, baseline: Option<vpn::Baseline>) -> String {
    let ms = leg_ms(&live.wan);
    match vpn::tunnel_band(ms, live.state == "tunnel-down", baseline) {
        vpn::TunnelBand::Down => "bad".into(),
        _ if ms.is_none() => "none".into(),
        vpn::TunnelBand::Mode => "vpn".into(),
        vpn::TunnelBand::Amber => "warn".into(),
        vpn::TunnelBand::Red => "bad".into(),
    }
}

/// The path, as the design page draws it: four stops and the three legs
/// between them.
///
/// The ISP edge is a stop only when there is an edge instrument. Without
/// one there are three stops and two legs, and the window is shorter —
/// rather than a fourth stop with a dash beside it, which would read as
/// "the edge is broken" when it means "nobody is measuring it".
/// The leg the internet probes would have measured says why it has no
/// figure while this computer refuses them, as the device page's path does:
/// the last leg that carries a figure (the tunnel's through a VPN, never the
/// dotted hop past it).
fn mark_refused_internet(live: &LiveFile, hops: &mut [Hop]) {
    if live.tray.internet_blocked.is_some() {
        if let Some(h) = hops.iter_mut().rev().find(|h| h.band != "exit") {
            h.title = Some(INTERNET_REFUSED_HOP.into());
        }
    }
}

fn path(live: &LiveFile, baseline: Option<vpn::Baseline>) -> (Vec<Stop>, Vec<Hop>) {
    let near = near_leg(live);
    let wireless = live.route.as_ref().is_some_and(|r| r.kind == "wifi");
    let mut stops = vec![Stop {
        kind: "machine".into(),
        name: "This machine".into(),
        detail: match live.route.as_ref() {
            Some(r) if !r.iface.is_empty() => {
                // Windows names its adapter "Wi-Fi" or "WiFi": the name
                // already says the kind, and "WiFi · Wi-Fi" said it twice.
                let says_wifi = r
                    .iface
                    .chars()
                    .filter(|c| c.is_ascii_alphanumeric())
                    .collect::<String>()
                    .eq_ignore_ascii_case("wifi");
                if wireless && says_wifi {
                    "Wi-Fi".into()
                } else if wireless {
                    format!("{} · Wi-Fi", r.iface)
                } else {
                    r.iface.clone()
                }
            }
            _ => String::new(),
        },
        known: live.route.is_some(),
    }];
    let gateway = live.route.as_ref().and_then(|r| r.gateway.clone());
    let tether = live
        .route
        .as_ref()
        .is_some_and(|r| r.network_kind.as_deref() == Some("tether"));
    stops.push(if tether {
        // A phone sharing its connection, not a router. Its address is a
        // fixed per-platform constant (172.20.10.1 on every iPhone), so
        // there is nothing to read out beside it.
        Stop {
            kind: "phone".into(),
            name: "Phone hotspot".into(),
            detail: String::new(),
            known: gateway.is_some(),
        }
    } else {
        Stop {
            kind: "router".into(),
            name: "Router".into(),
            detail: gateway.clone().unwrap_or_default(),
            known: gateway.is_some(),
        }
    });

    // Drawing B (design/vpn.md): this machine, the router, the VPN,
    // the internet; the hop past the VPN is dotted and carries no figure,
    // because nothing measures it apart from the tunnel.
    if let Some(v) = &live.vpn {
        let s = &vpn::strings().strings;
        let wire = hopsense_core::wire::Vpn {
            iface: v.iface.clone(),
            kind: vpn::TunnelType::Tunnel,
            scope: if v.scope == "partial" {
                vpn::Scope::Partial
            } else {
                vpn::Scope::Full
            },
            via: v.via.clone(),
            probed: v.probed.unwrap_or(v.via.len()),
            since: v.since,
        };
        stops.push(Stop {
            kind: "vpn".into(),
            name: s.node_vpn_title.clone(),
            detail: vpn::node_detail(&wire, v.country.as_deref()),
            known: true,
        });
        stops.push(Stop {
            kind: "internet".into(),
            name: "Internet".into(),
            detail: String::new(),
            known: live.internet.count > 0,
        });
        let hops = vec![
            Hop {
                label: s.leg_local.clone(),
                ms: leg_ms(&live.local),
                loss: live.local.loss,
                band: near.0.clone(),
                title: near.1.clone(),
                down: live.state == "local-down",
                series: Some("local".into()),
            },
            Hop {
                label: s.leg_tunnel.clone(),
                ms: leg_ms(&live.wan),
                loss: live.wan.loss,
                band: tunnel_band(live, baseline),
                down: live.state == "tunnel-down",
                series: Some("tunnel".into()),
                title: None,
            },
            Hop {
                label: s.leg_exit.clone(),
                ms: None,
                loss: None,
                band: "exit".into(),
                down: false,
                series: None,
                title: None,
            },
        ];
        return (stops, hops);
    }

    let mut hops = vec![Hop {
        label: if wireless {
            "Wi-Fi".into()
        } else {
            "Local".into()
        },
        ms: leg_ms(&live.local),
        loss: live.local.loss,
        band: near.0.clone(),
        title: near.1.clone(),
        down: live.state == "local-down",
        series: Some("local".into()),
    }];

    match (&live.edge, &live.edge_legs) {
        // Past a phone is its mobile network and the internet behind it, one
        // leg: an edge instrument measures the subscriber's ISP, reached
        // here through somebody else's network, so it is neither a stop nor
        // an "ISP" leg on a tether.
        _ if tether => hops.push(Hop {
            label: "Past phone".into(),
            ms: leg_ms(&live.wan),
            loss: live.wan.loss,
            band: latency_band(leg_ms(&live.wan)),
            down: live.state == "wan-down",
            series: Some("wan".into()),
            title: None,
        }),
        // Three-hop split when the edge answered (has a median) or while a
        // `wan-down` outage is open on a configured edge; outside an outage,
        // an edge with every probe lost (`p50 == None`) falls back to the
        // two-hop "Past router" leg. During `wan-down`, the ISP leg is marked
        // down only when the router answered and the edge itself did not,
        // matching the sink's `pathchain.go` (DIAGS-5, 2026-12-05).
        (Some(edge), legs)
            if (edge.p50.is_some() && legs.is_some())
                || (edge.count > 0 && live.state == "wan-down") =>
        {
            let empty = Stats::default();
            let isp = legs.as_ref().map_or(&empty, |l| &l.isp);
            let beyond = legs.as_ref().map_or(&empty, |l| &l.beyond);
            let wan_down = live.state == "wan-down";
            let isp_down = wan_down && live.local.p50.is_some() && edge.p50.is_none();
            hops.push(Hop {
                label: "ISP".into(),
                ms: leg_ms(isp),
                loss: isp.loss,
                band: latency_band(leg_ms(isp)),
                down: isp_down,
                series: Some("isp".into()),
                title: None,
            });
            stops.push(Stop {
                kind: "edge".into(),
                name: "ISP edge".into(),
                detail: String::new(),
                known: true,
            });
            hops.push(Hop {
                label: "WAN".into(),
                ms: leg_ms(beyond),
                loss: beyond.loss,
                band: latency_band(leg_ms(beyond)),
                down: wan_down,
                series: Some("beyond".into()),
                title: None,
            });
        }
        // Without an edge instrument the leg past the router is the ISP and
        // the internet together. Labelled "ISP" it said the ISP was slow
        // when the internet was (a MacBook Air, 2026-09-13), where the device
        // page says "everything past your router".
        _ => hops.push(Hop {
            label: "Past router".into(),
            ms: leg_ms(&live.wan),
            loss: live.wan.loss,
            band: latency_band(leg_ms(&live.wan)),
            down: live.state == "wan-down",
            series: Some("wan".into()),
            title: None,
        }),
    }
    stops.push(Stop {
        kind: "internet".into(),
        name: "Internet".into(),
        detail: String::new(),
        known: live.internet.count > 0,
    });
    (stops, hops)
}

/// The three pillars, each scored by the model's own function from an
/// input local state actually carried.
///
/// Speed is the one that is usually absent, and it says so: a machine
/// that has never run a content check has no speed pillar, and the index
/// the agent published was computed without one. Filling it in from the
/// interface's link rate would be exactly the invented figure the model
/// forbids.
fn pillars(live: &LiveFile, outage: Option<Coverage>, now: f64) -> Vec<Pillar> {
    // From the lag, not from `live.json`'s own `responsiveness`: the model's
    // `responsiveness(None)` is 0.0, which is the right answer for an
    // index that has to be a number and the wrong one for a panel, where
    // a hard zero beside "Response" says the link is unusable rather than
    // unmeasured. Mapping over the `Option` keeps absent absent.
    //
    // The lag the index was scored from, so the pillar beside the index is
    // the one that built it: the minute the dashboard also scores, not the
    // live 30 s (scoring-review 11, 2026-09-23).
    let resp = live
        .scored_lag
        .or(live.lag)
        .map(|l| score::responsiveness(Some(l)));
    let rel = outage.and_then(|c| {
        score::reliability(
            c.outage_fraction,
            c.disruptions,
            c.disruption_fraction,
            Some(c.watched_s),
        )
    });
    let watched = outage.and_then(|c| score::watched_words(c.watched_s, c.window_s, c.dropouts));
    // The pillar the index used, as the agent published it. Deriving one
    // here from the last check alone printed a Speed the score had not
    // used: on 2026-09-22 a panel showed 88 beside an index of 59 that was
    // built on 55.2, on a line that had recovered twenty minutes earlier.
    // Absent when the agent has too few checks to score one, which is the
    // honest answer and not a reason to invent a figure from the last.
    let spd = live.content.score;
    let pillar = |name: &str, v: Option<f64>, absent: &str| Pillar {
        name: name.into(),
        value: v.map(|x| x.round() as i64),
        band: band_of(v),
        absent: v.is_none().then(|| absent.to_string()),
        period: None,
        tip: Vec::new(),
    };
    // Nothing will be measured while this computer refuses the probes,
    // so the pillar says why rather than that it is waiting.
    let response = Pillar {
        tip: response_tip(live),
        ..pillar(
            "Response",
            resp,
            if live.tray.internet_blocked.is_some() {
                INTERNET_REFUSED_PILLAR
            } else {
                "nothing measured yet"
            },
        )
    };
    // One Speed pillar for every branch below. The sign-in and refused-
    // router branches built their own with no caption, so the page's
    // fallback printed "Last check" under a median of three (2026-09-23).
    let speed = Pillar {
        period: speed_period(live, now),
        tip: plan_tip(live),
        ..pillar("Speed", spd, "no check yet")
    };
    // A Speed with no figure because the newest check failed says how it
    // failed, while that check is recent enough to have counted: a refusal
    // by the endpoint's quota read as "no check yet" (2026-09-25).
    let speed = match (&speed.absent, speed_failure(live, now)) {
        (Some(_), Some(words)) => Pillar {
            absent: Some(words),
            ..speed
        },
        _ => speed,
    };
    // Withheld for too little watched time says how little; a figure over
    // part of the day says which part it is of.
    // While a sign-in page answers for the internet nothing measured here
    // was the line's, so Reliability is withheld with the same reason the
    // index carries (design/sign-in-pages.md), the way a refused
    // router withholds it. Response and Speed stay drawn: the notice under
    // the path says whose figures they are.
    if live.state == "captive" {
        return vec![
            response,
            pillar("Reliability", None, &captive_words().withheld),
            speed,
        ];
    }
    // With the router probe refused no outage here could be judged, so the
    // figure would be one nobody measured (2026-09-18, the agent's rule).
    if live.tray.router_blocked.is_some() {
        return vec![
            response,
            pillar("Reliability", None, ROUTER_REFUSED_PILLAR),
            speed,
        ];
    }
    let reliability = match (&outage, rel, watched) {
        (Some(_), None, Some(words)) => Pillar {
            absent: Some(words),
            ..pillar("Reliability", None, "no history yet")
        },
        (_, Some(_), Some(words)) => Pillar {
            period: Some(words),
            ..pillar("Reliability", rel, "no history yet")
        },
        _ => pillar("Reliability", rel, "no history yet"),
    };
    vec![response, reliability, speed]
}

/// Behind Response's (i): the Lag Response was scored from and what it adds
/// up, so the pillar can be checked against the chart (2026-10-12). Only
/// what the agent sent: an agent that sent no figures for that Lag gets the
/// Lag alone, and a window with no reply says so rather than showing the
/// 1500 anchor (spec 1.2.1).
fn response_tip(live: &LiveFile) -> Vec<String> {
    let Some(lag) = live.scored_lag.or(live.lag) else {
        return Vec::new();
    };
    let Some(from) = live
        .scored_from
        .as_ref()
        .filter(|_| live.scored_lag.is_some())
    else {
        // Without the figures the anchor is known by its exact value; a
        // live window's Lag is the anchor when that window has no p75. A
        // real Lag can fold past 1500 on a dying link and is shown as one.
        let lost = match live.scored_lag {
            Some(l) => l == score::ALL_LOST_LAG_MS,
            None => live.internet.p75.is_none(),
        };
        return if lost {
            vec!["No reply from the internet".into()]
        } else {
            vec![format!("Lag {lag:.1} ms")]
        };
    };
    let over = if (from.window_s - 60.0).abs() < 1.0 {
        "last minute".to_string()
    } else {
        format!("last {:.0} s", from.window_s)
    };
    let Some(p) = score::lag_parts(&from.internet) else {
        return vec![format!("No reply from the internet \u{b7} {over}")];
    };
    let mut lines = vec![
        format!("Lag {:.1} ms \u{b7} {over}", p.lag),
        format!("= {:.1} ms round trip (p75)", p.typical),
        format!("+ {:.1} ms for jitter {:.1} ms", p.jitter_charge, p.jitter),
    ];
    if p.loss_charge > 0.0 {
        lines.push(format!(
            "+ {:.1} ms for loss {:.1}%",
            p.loss_charge,
            p.loss * 100.0
        ));
    }
    lines
}

/// Why the newest check had no figure, in the spec's words, when it failed
/// within the window Speed counts checks from.
fn speed_failure(live: &LiveFile, now: f64) -> Option<String> {
    let c = &live.content;
    let at = c.last_ts? as f64;
    if now - at > score::SPEED_FRESH_S {
        return None;
    }
    hopsense_core::content::failure_words(c.last_failure.as_deref()?)
}

/// What the Speed figure is and how fresh it is: "3 checks · 40 min ago".
///
/// The panel used to caption this "Last check", which was true while the
/// panel derived it from the last check and stopped being true the day the
/// figure became the median of the last few judged against the line's own
/// normal. It also carried no value at all, where the other two captions
/// each say something: "Live", "watched 23 of 24 h". Asked on a live panel
/// the same day: "why is last check empty" (2026-09-22).
fn speed_period(live: &LiveFile, now: f64) -> Option<String> {
    let n = live.content.samples;
    if n <= 0 {
        // Checks exist on this network and none describes the link now
        // (2026-09-23): too old, or from before the Wi-Fi band changed.
        // Said, so a missing Speed is not mistaken for no check at all.
        let at = live.content.score_at?;
        return Some(if now - at > score::SPEED_FRESH_S {
            format!("last check {} · too old to count", ago_words(now - at))
        } else {
            "not counted since the Wi-Fi band changed".to_string()
        });
    }
    let count = if n == 1 {
        "1 check".to_string()
    } else {
        format!("{n} checks")
    };
    // A figure from too few checks is shown and did not set the index. The
    // tray, the dashboard and the plain page all said so; the panel did
    // not, so a Speed of 40 could sit under an index of 95 with nothing to
    // say it was left out (2026-09-23).
    if !live.content.scored {
        return Some(format!("{count} · not counted yet"));
    }
    // Aged from the newest check behind this figure. `last_ts` is the last
    // check on any network, failed ones included, so a check at the office
    // dated the home line's figure (2026-09-23).
    match live.content.score_at {
        Some(at) => Some(format!("{count} · {}", ago_words(now - at))),
        None => Some(count),
    }
}

/// The Reliability pillar's reason while the router probe is refused.
pub const ROUTER_REFUSED_PILLAR: &str = "withheld: the router probe is refused";

/// The note while the machine refuses the probe to its router: what that
/// costs, the fix for the platform, and the system's own words.
pub fn router_refused_note(mac: bool, reason: &str) -> String {
    let fix = if mac {
        "Choose Allow router access in the menu bar item, or quit the app, open it from Applications and click Allow when macOS asks."
    } else {
        "A firewall on this computer usually does this; allow the app there."
    };
    format!(
        "This computer is refusing the probe to your router, so Wi-Fi and internet can't be told apart and outages here can't be judged. {fix} The system said \u{201c}{reason}\u{201d}."
    )
}

/// The Response pillar's reason while the internet probes are refused, and
/// the hover on the leg they would have measured: the device page's own
/// words for a refused leg.
pub const INTERNET_REFUSED_PILLAR: &str = "blocked on this machine";
pub const INTERNET_REFUSED_HOP: &str = "Blocked on this machine";

/// The note while the machine refuses every probe to the internet and the
/// router answers: what that costs, the usual cause on every platform (an
/// internet probe is never the Mac's Local Network permission, which covers
/// the LAN only), and the system's own words.
pub fn internet_refused_note(reason: &str) -> String {
    format!(
        "This computer is refusing the probes to the internet, so the internet is not measured and no score is given. A firewall on this computer usually does this; allow the app there. The system said \u{201c}{reason}\u{201d}."
    )
}

/// Milliseconds as a sentence says them: a decimal only where it carries
/// information, so "6.4 ms" and "220 ms" rather than "6 ms" and "219.7 ms".
fn ms_words(v: f64) -> String {
    if v < 10.0 {
        format!("{v:.1} ms")
    } else {
        format!("{v:.0} ms")
    }
}

/// How long ago, in the words a note uses: "14 h ago", "40 min ago".
fn ago_words(seconds: f64) -> String {
    let s = seconds.max(0.0);
    if s < 90.0 {
        "just now".into()
    } else if s < 5400.0 {
        format!("{} min ago", (s / 60.0).round() as i64)
    } else {
        format!("{} h ago", (s / 3600.0).round() as i64)
    }
}

/// The Band fact's mark: how long the machine has been on 2.4 GHz, and why
/// that matters, in one line for a hover.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct BandFlag {
    /// "23 h": how long since the move.
    pub since: String,
    pub title: String,
}

/// The day's newest Wi-Fi band change, in the events list's words, and how
/// many times the link rate fell at or after it. Asked of the store by
/// kind, so a busy day cannot push it out of a list of the newest events.
#[derive(Clone, Debug, PartialEq)]
pub struct BandMove {
    pub ts: i64,
    pub text: String,
    pub rate_drops: i64,
}

/// The Wi-Fi events that happened inside the sparklines' points, oldest
/// first: from the first point's start to the end of the newest.
fn spark_marks(spark: &[ChartPoint], spark_events: &[PanelEvent]) -> Vec<PanelEvent> {
    let (Some(first), Some(last)) = (spark.first(), spark.last()) else {
        return Vec::new();
    };
    let (from, to) = (first.t, last.t + hopsense_core::recent::RECENT_BUCKET_S);
    let mut out: Vec<PanelEvent> = spark_events
        .iter()
        .filter(|e| SPARK_MARK_KINDS.contains(&e.kind.as_str()))
        .filter(|e| (e.ts as f64) >= from && (e.ts as f64) < to)
        .cloned()
        .collect();
    out.sort_by_key(|e| e.ts);
    out
}

/// The Wi-Fi moved band and its link rate fell after it. Both are needed:
/// the band change says what happened and the rate fall says it cost
/// something. Either alone is a coincidence waiting to be blamed.
///
/// Marked only while the newest band change was the move TO 2.4 GHz, and
/// only when the link rate fell after it: a band change on its own is not a
/// cause (2026-09-22). It used to match any band change naming 2.4 GHz,
/// "Moved to 5 GHz from 2.4 GHz" included.
///
/// And only while the snapshot's own link is on 2.4 GHz. The link watch
/// writes no band change when the band changes across a disconnection or
/// an agent restart, so the newest one can say "Moved to 2.4 GHz" over a
/// link that is back on 5 GHz, for up to a day.
fn band_flag(
    band_move: Option<&BandMove>,
    link: Option<&hopsense_core::wire::Link>,
    now: f64,
) -> Option<BandFlag> {
    let on_2_4 = link
        .filter(|l| l.kind == "wifi")
        .and_then(|l| l.band_mhz)
        .and_then(band_name)
        == Some("2.4 GHz");
    if !on_2_4 {
        return None;
    }
    let newest = band_move?;
    if !newest.text.starts_with("Moved to 2.4 GHz") {
        return None;
    }
    // A fall in rate recorded after the move, not before it.
    let fell = newest.rate_drops;
    if fell <= 0 {
        return None;
    }
    Some(BandFlag {
        since: ago_words(now - newest.ts as f64)
            .trim_end_matches(" ago")
            .to_string(),
        title: format!(
            "Slower, more crowded band; the link rate fell {} since. Speed is measured on it.",
            if fell == 1 {
                "once".into()
            } else {
                format!("{fell} times")
            }
        ),
    })
}

/// A degradation measured while nobody was using the line. The figure is
/// real and stays; the sentence stops it being read as a verdict on an
/// evening its owner slept through.
fn unused_line_note(l: &LiveFile) -> Option<String> {
    let band = l.tray.band.as_deref()?;
    if !matches!(band, "fair" | "poor") {
        return None;
    }
    if l.loaded {
        return None;
    }
    Some("Idle line: no one was using it".into())
}

/// Plain statements about the state of things. Each is a fact the local
/// state carries; none is advice.
///
/// Short statements of state, each a few words (decided 2026-09-24:
/// long explanations go unread): what has a place on the path or a chart
/// is said there, and what has no consequence is not said at all.
fn notes(
    live: Option<&LiveFile>,
    stale: bool,
    chart: &[ChartPoint],
    range: TimeRange,
) -> Vec<String> {
    let mut out = Vec::new();
    let Some(l) = live else {
        out.push("Nothing has been measured on this machine yet.".into());
        return out;
    };
    if stale {
        out.push("These figures are the last ones the agent wrote.".into());
    }
    // First: while it lasts nothing else on the window can be judged.
    if let Some(reason) = &l.tray.router_blocked {
        out.push(router_refused_note(std::env::consts::OS == "macos", reason));
    }
    if let Some(reason) = &l.tray.internet_blocked {
        out.push(internet_refused_note(reason));
    }
    if l.tray.router_unprobed {
        out.push(unprobed_notice().to_string());
    }
    // What the line did while the last check used it. A speed on its own
    // says nothing about whether the connection stayed usable while it was
    // busy, and that is the half a person feels: 7 ms at rest and 220 ms
    // under load is a line that tests fine and ruins a call (2026-09-22).
    // Graded by the model's own `pressure`, so no threshold is invented
    // here; said only when it has something to say.
    if let (Some(idle), Some(loaded)) = (l.content.last_ping_idle_ms, l.content.last_ping_loaded_ms)
    {
        let p = score::pressure(None, Some(loaded), Some(idle));
        if matches!(p.state.as_deref(), Some("busy") | Some("congested")) {
            out.push(format!(
                "Under load: {} \u{2192} {}",
                ms_words(idle),
                ms_words(loaded)
            ));
        }
    }
    // A router slower than the internet behind it leaves a gap in the
    // past-router line; the chart's legend says so on hover, and nothing
    // was lost, so it is no note (2026-09-24: "still a ton of text").
    // Said the same way however the update came: the menu's line does not
    // carry the mode, and "installed itself" beside the event's "by hand"
    // contradicted it (a MacBook Air, 2026-09-23).
    if let Some(line) = &l.tray.updated {
        out.push(line.clone());
    }
    // The band move is marked on the Wi-Fi link's Band fact (`band_flag`),
    // and a thing that happened outside the window is the events list's
    // business: neither is a paragraph here any more (2026-09-24).
    // A figure measured on a line nobody was using. The link was genuinely
    // this bad and the score stands; what must not stand is the reader
    // taking "fair" for a verdict on an evening they slept through
    // (decided 2026-09-22).
    if let Some(note) = unused_line_note(l) {
        out.push(note);
    }
    let local_only = !l.tray.enrolled && !l.upload.enrolled;
    if local_only {
        // Why, before what it means, when the sink removed this computer
        // (2026-10-09): the one explanation of a removal nobody here asked
        // for, in the tray's words.
        if let Some(r) = &l.upload.removed {
            out.push(r.note());
        }
        out.push("Local only: nothing leaves this device".into());
    }
    if l.upload.revoked {
        out.push("This device's enrolment was withdrawn.".into());
    }
    if l.upload.too_old {
        out.push("Update required to send results".into());
    }
    if let Some(u) = &l.upload.unreachable {
        out.push(u.clone());
    }
    // Not beside "nothing leaves this device": an agent that is not
    // enrolled queues as well, so that connecting later can send the last
    // days, and until then nothing is waiting to go anywhere.
    if l.upload.queue_len > 0 && !local_only {
        out.push(format!(
            "{} {} waiting to be sent",
            l.upload.queue_len,
            if l.upload.queue_len == 1 {
                "minute"
            } else {
                "minutes"
            }
        ));
    }
    // Rare, and permanent: said for as long as the count is not zero,
    // because nothing else would ever tell anyone those records are gone.
    if l.upload.dropped_lines > 0 {
        out.push(format!(
            "{} {} too large for the sink and not sent; the local history keeps what was measured.",
            l.upload.dropped_lines,
            if l.upload.dropped_lines == 1 {
                "record was"
            } else {
                "records were"
            }
        ));
    }
    if !stale && chart.iter().all(|p| p.loss.is_none()) {
        out.push(format!("Nothing measured in the {}.", range.label()));
    }
    out
}

/// The dashboard address the button may open: the one the agent recorded,
/// and only if the launch policy allows it for the sink the agent is
/// enrolled with (`hopsense_core::weburl`, the rule the tray uses too).
/// `None` hides the button; `open_dashboard` asks this again on the click.
pub fn dashboard_target(live: &LiveFile) -> Option<&str> {
    let url = live.tray.dashboard_url.as_deref()?;
    Target::Dashboard
        .check(url, live.upload.sink.as_deref())
        .ok()
        .map(|_| url)
}

/// Build the whole view. The only entry point, and the only place the
/// rules above are applied.
pub fn build(local: &Local, now: f64) -> PanelView {
    let age = local.live.as_ref().and_then(|l| {
        if l.t > 0.0 {
            Some((now - l.t).max(0.0))
        } else {
            None
        }
    });
    let stale = match (&local.live, age) {
        (None, _) => true,
        (Some(_), Some(a)) => a > STALE_AFTER_S,
        // A snapshot with no timestamp cannot be shown as the present.
        (Some(_), None) => true,
    };
    let mut view = PanelView {
        history_range: local.history_range,
        history_label: local.history_range.label().into(),
        bucket_seconds: local.history_range.bucket_seconds() as u32,
        update_required: local.live.as_ref().is_some_and(|l| l.upload.too_old),
        brand: local.brand.clone(),
        tz_offset_s: local.tz_offset_s,
        at: local.live.as_ref().map(|l| l.t).filter(|t| *t > 0.0),
        age_s: age,
        stale,
        platform: std::env::consts::OS.to_string(),
        chart: local.chart.clone(),
        chart_from: now - local.history_range.seconds(),
        chart_to: now,
        chart_live: local.history_range.live(),
        events: local
            .events
            .iter()
            .take(match local.history_range {
                TimeRange::Week => EVENT_DAYS,
                _ => EVENT_LINES,
            })
            .cloned()
            .collect(),
        headline: headline(local.live.as_ref(), stale),
        state: local
            .live
            .as_ref()
            .map(|l| {
                if l.state.is_empty() {
                    "starting".to_string()
                } else {
                    l.state.clone()
                }
            })
            .unwrap_or_else(|| "unknown".into()),
        ..PanelView::default()
    };
    view.notes = notes(local.live.as_ref(), stale, &view.chart, local.history_range);
    view.check = check_view(local.live.as_ref(), stale, now);
    view.peak = peak_view(local.live.as_ref(), stale, now);
    view.apps = apps_view(local.live.as_ref(), stale);
    view.chart_legend = chart_legend(
        &local.chart,
        local.live.as_ref().is_some_and(|l| l.vpn.is_some()),
    );
    if let Some(l) = local.live.as_ref().filter(|_| !stale) {
        // The down notice, under the path (2026-09-19, as Nexthop draws
        // it): the router answers and the tunnel does not, and whose that
        // is. Its own colour on the page: a mode, not a fault of the line.
        if l.state == "tunnel-down" {
            let elapsed = l
                .tray
                .outage_since
                .map(|since| elapsed_words(now - since))
                .unwrap_or_default();
            let notice = vpn::strings()
                .strings
                .down_notice
                .replace("{elapsed}", &elapsed);
            let notice = if elapsed.is_empty() {
                notice.replacen("Down . ", "", 1)
            } else {
                notice
            };
            view.path_note = Some(notice);
        }
        // A sign-in page answering for the internet: every figure below is
        // the page's, so the notice says so and for how long, under the
        // path, and the index says why it is withheld. It outranks the
        // lookup notice, which it explains: a portal that blocks names does
        // so from the moment you join.
        if l.state == "captive" {
            let words = captive_words();
            view.path_note = Some(match l.tray.captive_since {
                Some(since) if now >= since => words
                    .notice
                    .replace("{elapsed}", &elapsed_words(now - since)),
                _ => words.notice_untimed.clone(),
            });
            view.index_absent = Some(words.withheld.clone());
        }
        // Names failing while both legs answer: every figure below reads
        // healthy, so the notice says what is wrong and for how long, and
        // it sits under the path rather than among the notes.
        if l.state == "ok" {
            if let Some(since) = l.tray.lookups_failing_since {
                let words = lookup_words();
                let notice = match &l.tray.lookups_cause {
                    // Whose server it is, and the public ones behind (i).
                    Some(f) if now >= since => {
                        view.path_note_tip = f.tip();
                        f.notice(&elapsed_words(now - since))
                    }
                    _ if now >= since => words
                        .notice
                        .replace("{elapsed}", &elapsed_words(now - since)),
                    _ => words.notice_untimed.clone(),
                };
                view.path_note = Some(notice);
            } else if l.tray.part_unreachable_since.is_some() {
                // Part of the internet not answering: the path reads
                // healthy up to the router and past it for the rest, so the
                // note says what is wrong where the person looks first.
                view.path_note = Some(part_words().notice.clone());
            }
        }
        if let (Some(_), Some(server)) = (&l.vpn, &local.vpn_server) {
            view.notes
                .push(format!("VPN server {server}, as macOS names it."));
        }
    }
    let Some(live) = local.live.as_ref() else {
        return view;
    };
    view.agent_version = live.agent_version.clone();
    view.paused = live.paused;
    view.notices = live.notices;
    view.tray_display = live
        .tray_display
        .clone()
        .filter(|d| d == "digits" || d == "icon");
    view.settings = live.settings.clone();
    // Never from a stale snapshot: an address another network gave is not
    // this one's.
    view.public = public_view(live).filter(|_| !view.stale);
    view.dashboard_url = dashboard_target(live).map(str::to_string);
    view.enrolled = live.upload.enrolled || live.tray.enrolled;
    view.provider = live
        .tray
        .tenant
        .as_deref()
        .map(str::trim)
        .filter(|t| view.enrolled && !t.is_empty())
        .map(str::to_string);
    view.network = with_wifi_names(network_line(live), live);
    view.network_kind = network_kind(live).map(str::to_string);
    view.network_tip = network_tip(live, local.ap_file.as_deref());
    view.enrolment = Some(enrolment_line(
        view.enrolled,
        live.tray.badge.as_deref(),
        view.provider.as_deref(),
    ));
    // A stale snapshot keeps its path and its history — those are records
    // of what happened — but not a live index or a live lag, which would
    // be read as "right now".
    if !stale {
        // While a sign-in page answers for the internet the agent withholds
        // the index; a snapshot that carried one anyway carried the sign-in
        // gateway's score, wrong in direction, and it is not shown.
        let captive = live.state == "captive";
        view.index = live.tray.index.filter(|_| !captive);
        view.band = live.tray.band.clone().filter(|_| !captive);
        // With no reply in the window there is no median, and no figure.
        let internet = Some(&live.internet).filter(|i| i.count > 0);
        view.round_trip_ms = internet.and_then(|i| i.p50);
        // The heading of a moving chart says what the leg is doing now;
        // on minute history it would read as a figure for the whole range.
        if local.history_range.live() {
            view.now_latency = internet.map(|i| NowLatency {
                p50: i.p50,
                p95: i.p95,
                jitter: i.jitter,
            });
        }
    }
    let (stops, mut hops) = path(live, local.tunnel_baseline);
    mark_refused_internet(live, &mut hops);
    view.route = stops;
    view.hops = hops;
    // Only for a snapshot being written: a line that stopped would read
    // as a connection that stopped.
    if !stale {
        let from = local.spark.len().saturating_sub(SPARK_SLOTS);
        view.spark = local.spark[from..].to_vec();
        view.spark_marks = spark_marks(&view.spark, &local.spark_events);
    }
    view.pillars = pillars(live, local.outage, now);
    if !stale {
        view.link = live.link.as_ref().and_then(link_view);
        view.band_flag = band_flag(local.band_move.as_ref(), live.link.as_ref(), now);
        view.own = own_view(live, now);
    }
    view
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stats(p50: f64, count: usize) -> Stats {
        Stats {
            count,
            p50: Some(p50),
            p75: Some(p50),
            p95: Some(p50),
            loss: Some(0.0),
            ..Stats::default()
        }
    }

    /// The leave action follows the snapshot: offered to an enrolled
    /// computer with its provider's name, and to nobody before enrolment
    /// or when there is no snapshot at all.
    #[test]
    fn the_view_says_whether_there_is_a_service_to_leave() {
        let mut live = healthy();
        live.upload.enrolled = true;
        live.tray.enrolled = true;
        live.tray.tenant = Some("Example ISP".into());
        let v = build(&local(Some(live.clone())), 1_001.0);
        assert!(v.enrolled);
        assert_eq!(v.provider.as_deref(), Some("Example ISP"));

        live.upload.enrolled = false;
        live.tray.enrolled = false;
        let v = build(&local(Some(live)), 1_001.0);
        assert!(!v.enrolled);
        assert_eq!(
            v.provider, None,
            "no provider named for an unenrolled computer"
        );

        let v = build(&local(None), 1_001.0);
        assert!(!v.enrolled && v.provider.is_none());
    }

    /// The header's lines (2026-10-08): where the machine is connected,
    /// in the sink's words while it vouches for this network and the
    /// route's otherwise, and what it is enrolled with, never the bare
    /// provider's name standing where the network belongs.
    /// On Wi-Fi the line names the network and the access point when they
    /// are known (2026-12-25): "On Wi-Fi · Home-5G · Upstairs hallway", one
    /// clause, and the (i) says where the names come from.
    #[test]
    fn the_header_names_the_wifi_network_and_the_access_point() {
        let mut live = healthy();
        let view = |live: &LiveFile| {
            build(
                &Local {
                    ap_file: Some("/state/access-points.csv".into()),
                    ..local(Some(live.clone()))
                },
                1_001.0,
            )
        };
        let v = view(&live);
        assert_eq!(
            v.network.as_deref(),
            Some("On Wi-Fi"),
            "nothing known, nothing added"
        );
        assert!(
            v.network_tip
                .iter()
                .any(|l| l.contains("/state/access-points.csv"))
        );
        live.link_names = Some(LiveLinkNames {
            ssid: Some("Home-5G".into()),
            ap_name: None,
        });
        assert_eq!(
            view(&live).network.as_deref(),
            Some("On Wi-Fi \u{b7} Home-5G")
        );
        live.link_names = Some(LiveLinkNames {
            ssid: Some("Home-5G".into()),
            ap_name: Some("Upstairs hallway".into()),
        });
        let v = view(&live);
        assert_eq!(
            v.network.as_deref(),
            Some("On Wi-Fi \u{b7} Home-5G \u{b7} Upstairs hallway")
        );
        assert_eq!(
            v.network_tip.last().map(String::as_str),
            Some("Names stay on this computer.")
        );
        // The sink's words keep their place, with the names after them.
        live.tray.network_words = Some("At home \u{b7} Example ISP".into());
        assert_eq!(
            view(&live).network.as_deref(),
            Some("At home \u{b7} Example ISP \u{b7} Home-5G \u{b7} Upstairs hallway")
        );
        // Off Wi-Fi a stale name from the file says nothing, and no (i).
        live.tray.network_words = None;
        live.route.as_mut().unwrap().kind = "ethernet".into();
        let v = view(&live);
        assert_eq!(v.network.as_deref(), Some("On a wired network"));
        assert!(v.network_tip.is_empty());
    }

    #[test]
    fn the_header_says_where_the_machine_is_and_what_it_is_enrolled_with() {
        let mut live = healthy();
        live.upload.enrolled = true;
        live.tray.enrolled = true;
        live.tray.tenant = Some("Example ISP".into());
        let v = build(&local(Some(live.clone())), 1_001.0);
        assert_eq!(
            v.network.as_deref(),
            Some("On Wi-Fi"),
            "the route's own words"
        );
        assert_eq!(v.network_kind.as_deref(), Some("wifi"));
        assert_eq!(
            v.enrolment.as_deref(),
            Some("Enrolled with Example ISP"),
            "an older sink: from the name"
        );

        live.tray.badge = Some("Your home".into());
        live.tray.network_words = Some("On a phone hotspot · Airtel mobile".into());
        let v = build(&local(Some(live.clone())), 1_001.0);
        assert_eq!(
            v.network.as_deref(),
            Some("On a phone hotspot · Airtel mobile"),
            "the sink's words"
        );
        assert_eq!(
            v.enrolment.as_deref(),
            Some("Your home"),
            "the sink's badge"
        );

        // The route's words, one case each.
        live.tray.network_words = None;
        let on = |f: &dyn Fn(&mut LiveFile)| {
            let mut l = live.clone();
            f(&mut l);
            build(&local(Some(l)), 1_001.0).network
        };
        assert_eq!(
            on(&|l| l.route.as_mut().unwrap().network_kind = Some("tether".into())).as_deref(),
            Some("On a phone hotspot")
        );
        assert_eq!(
            on(&|l| l.route.as_mut().unwrap().kind = "ethernet".into()).as_deref(),
            Some("On a wired network")
        );
        assert_eq!(
            on(&|l| l.route.as_mut().unwrap().kind = "other".into()),
            None,
            "a kind the agent cannot name says nothing"
        );
        assert_eq!(on(&|l| l.route = None).as_deref(), Some("No network"));
        let kind = |f: &dyn Fn(&mut LiveFile)| {
            let mut l = live.clone();
            f(&mut l);
            build(&local(Some(l)), 1_001.0).network_kind
        };
        assert_eq!(
            kind(&|l| l.route.as_mut().unwrap().network_kind = Some("tether".into())).as_deref(),
            Some("tether")
        );
        assert_eq!(
            kind(&|l| l.route.as_mut().unwrap().kind = "ethernet".into()).as_deref(),
            Some("wired")
        );
        assert_eq!(kind(&|l| l.route = None).as_deref(), Some("none"));
        assert_eq!(
            kind(&|l| l.route.as_mut().unwrap().kind = "other".into()),
            None
        );
        assert_eq!(
            kind(&|l| l.vpn = serde_json::from_value(serde_json::json!({"iface": "utun4"})).ok())
                .as_deref(),
            Some("vpn")
        );
        assert_eq!(
            on(&|l| l.vpn = serde_json::from_value(serde_json::json!({"iface": "utun4"})).ok())
                .as_deref(),
            Some("Through a VPN")
        );

        live.upload.enrolled = false;
        live.tray.enrolled = false;
        let v = build(&local(Some(live)), 1_001.0);
        assert_eq!(v.enrolment.as_deref(), Some("Not enrolled"));
        assert!(
            !v.network
                .as_deref()
                .unwrap_or_default()
                .contains("Example ISP"),
            "the provider's name never stands for the network"
        );

        let v = build(&local(None), 1_001.0);
        assert_eq!(
            (v.network, v.enrolment),
            (None, None),
            "no snapshot, nothing said"
        );
    }

    /// The notification switches come from the agent's own word, and an
    /// agent older than them offers none: it would not act on a change.
    #[test]
    fn the_notification_switches_follow_the_agent() {
        let mut live = healthy();
        let file: LiveFile = serde_json::from_value(serde_json::json!({
            "notices": { "outages": true, "wifi": false, "quality": true }
        }))
        .unwrap();
        live.notices = file.notices;
        let v = build(&local(Some(live.clone())), 1_001.0);
        assert_eq!(
            v.notices,
            Some(NoticeSwitches {
                outages: true,
                wifi: false,
                quality: true
            })
        );
        let page = serde_json::to_value(&v).unwrap();
        assert_eq!(page["notices"]["wifi"], false);

        let older: LiveFile = serde_json::from_value(serde_json::json!({})).unwrap();
        live.notices = older.notices;
        assert_eq!(build(&local(Some(live)), 1_001.0).notices, None);
        assert_eq!(build(&local(None), 1_001.0).notices, None);
    }

    /// What the tray shows comes from the agent's own word, and only the
    /// two choices it knows; an agent that says nothing (macOS, Windows, an
    /// older one) offers no switch.
    #[test]
    fn the_tray_display_follows_the_agent() {
        let mut live = healthy();
        for (said, shown) in [
            (serde_json::json!("icon"), Some("icon")),
            (serde_json::json!("digits"), Some("digits")),
            (serde_json::json!("sparkles"), None),
            (serde_json::Value::Null, None),
        ] {
            let file: LiveFile =
                serde_json::from_value(serde_json::json!({ "tray_display": said })).unwrap();
            live.tray_display = file.tray_display;
            let v = build(&local(Some(live.clone())), 1_001.0);
            assert_eq!(v.tray_display.as_deref(), shown);
        }
        assert_eq!(build(&local(None), 1_001.0).tray_display, None);
    }

    /// The tray icon's choice reaches Settings as the agent said it, with
    /// whether the agent offers the switch; an older agent says neither.
    #[test]
    fn the_tray_icon_choice_follows_the_agent() {
        let mut live = healthy();
        let file: LiveFile = serde_json::from_value(serde_json::json!({
            "settings": {
                "plan_down_mbps": null, "plan_up_mbps": null, "check_interval_min": null,
                "metered_checks": false, "tray_icon": "nexthop", "tray_icon_offered": true,
                "check_every_min": 60, "check_max_bytes": 44_000_000
            }
        }))
        .unwrap();
        live.settings = file.settings;
        let v = build(&local(Some(live.clone())), 1_001.0);
        let s = v.settings.unwrap();
        assert_eq!(s.tray_icon.as_deref(), Some("nexthop"));
        assert!(s.tray_icon_offered);
        let older: LiveFile = serde_json::from_value(serde_json::json!({
            "settings": { "metered_checks": false, "check_every_min": 60, "check_max_bytes": 1 }
        }))
        .unwrap();
        live.settings = older.settings;
        let s = build(&local(Some(live)), 1_001.0).settings.unwrap();
        assert_eq!((s.tray_icon, s.tray_icon_offered), (None, false));
    }

    /// The address on the internet stop is masked to its first two parts
    /// (the page reveals it on a tap), only from a fresh snapshot, and
    /// absent before a check has asked.
    #[test]
    fn the_public_address_is_masked_and_only_from_a_fresh_snapshot() {
        assert_eq!(masked_address("203.0.113.45", "v4"), "203.0.\u{2026}");
        assert_eq!(
            masked_address("2001:db8:85a3::8a2e:370:7334", "v6"),
            "2001:db8:\u{2026}"
        );
        let mut live = healthy();
        assert_eq!(build(&local(Some(live.clone())), 1_001.0).public, None);
        live.public = serde_json::from_value(
            serde_json::json!({ "ip": "203.0.113.45", "family": "v4", "country": "BG" }),
        )
        .unwrap();
        let v = build(&local(Some(live.clone())), 1_001.0);
        assert_eq!(
            v.public,
            Some(PublicView {
                address: "203.0.113.45".into(),
                masked: "203.0.\u{2026}".into(),
                country: Some("BG".into()),
                vpn: false,
            })
        );
        let stale = build(&local(Some(live)), 1_000.0 + STALE_AFTER_S + 60.0);
        assert!(stale.stale);
        assert_eq!(stale.public, None);
    }

    /// The plan is said against the last check behind Speed's (i), and the
    /// pillar's figure is the agent's, untouched.
    #[test]
    fn the_plan_is_said_beside_speed_and_never_scores() {
        let mut live = healthy();
        let before = build(&local(Some(live.clone())), 1_001.0);
        live.settings = Some(SettingsView {
            plan_down_mbps: Some(400.0),
            plan_up_mbps: None,
            check_every_min: 60,
            ..Default::default()
        });
        live.content.last_down_mbps = Some(300.0);
        let v = build(&local(Some(live)), 1_001.0);
        let speed = |v: &PanelView| {
            v.pillars
                .iter()
                .find(|p| p.name == "Speed")
                .cloned()
                .unwrap()
        };
        assert_eq!(speed(&v).value, speed(&before).value);
        assert_eq!(
            speed(&v).tip,
            vec!["Last check 300 Mbps down: 75% of your 400 Mbps plan".to_string()]
        );
        assert_eq!(v.settings.as_ref().unwrap().check_every_min, 60);
    }

    /// This computer's traffic is a line under This machine only while it
    /// is busy (design/own-traffic.md): a figure for each
    /// busy direction, "most of your line" at most of a measured line, and
    /// the exact figures behind the (i). The words are verdict.json's.
    #[test]
    fn this_computers_traffic_is_said_only_while_it_is_busy() {
        let mut live = healthy();
        assert_eq!(build(&local(Some(live.clone())), 1_001.0).own, None);
        let reading = |level: &str| -> Option<LiveOwnTraffic> {
            serde_json::from_value(serde_json::json!({
                "window_s": 12.0,
                "down_mbps": 164.37,
                "up_mbps": 0.81,
                "line_down_mbps": 200.0,
                "line_up_mbps": 40.0,
                "line_at": 1_000.0 - 720.0,
                "down_share": 0.82,
                "up_share": 0.02,
                "down_busy": level != "quiet",
                "up_busy": false,
                "level": level
            }))
            .ok()
        };
        live.own_traffic = reading("quiet");
        assert_eq!(
            build(&local(Some(live.clone())), 1_001.0).own,
            None,
            "quiet"
        );

        live.own_traffic = reading("most");
        let own = build(&local(Some(live.clone())), 1_001.0)
            .own
            .expect("busy");
        assert_eq!(own.down.as_deref(), Some("164 Mbps"));
        assert_eq!(own.up, None, "only the busy direction");
        assert_eq!(own.most.as_deref(), Some("most of your line"));
        assert_eq!(own.share, Some(0.82), "the larger share, for the meter");
        assert_eq!(
            own.tip,
            "This computer, last 12 s: 164.4 Mbps down (82%) \u{b7} 0.8 Mbps up (2%)\n\
             Speed check 12 min ago: 200 Mbps down \u{b7} 40 Mbps up"
        );
        // Some of the line: the figure, and no "most".
        live.own_traffic = reading("busy");
        let own = build(&local(Some(live.clone())), 1_001.0).own.unwrap();
        assert_eq!(own.most, None);
        // On a phone hotspot the line is the phone's connection.
        live.own_traffic = reading("most");
        live.route.as_mut().unwrap().network_kind = Some("tether".into());
        let own = build(&local(Some(live.clone())), 1_001.0).own.unwrap();
        assert_eq!(own.most.as_deref(), Some("most of the phone's connection"));
        // No line: no share, no "most", and the (i) says there is none.
        live.route.as_mut().unwrap().network_kind = None;
        live.own_traffic = serde_json::from_value(serde_json::json!({
            "window_s": 12.0, "down_mbps": 7.46, "up_mbps": 0.2,
            "down_busy": true, "level": "busy"
        }))
        .ok();
        let own = build(&local(Some(live.clone())), 1_001.0).own.unwrap();
        assert_eq!(own.down.as_deref(), Some("7.5 Mbps"));
        assert_eq!(own.most, None);
        assert_eq!(own.share, None, "no line, no meter");
        assert_eq!(
            own.tip,
            "This computer, last 12 s: 7.5 Mbps down \u{b7} 0.2 Mbps up\n\
             No recent speed check to compare with"
        );
        // A stale snapshot says nothing about now.
        assert_eq!(build(&local(Some(live)), 1_000.0 + 3600.0).own, None);
    }

    fn healthy() -> LiveFile {
        LiveFile {
            t: 1_000.0,
            agent_version: "0.1.3".into(),
            state: "ok".into(),
            route: Some(LiveRoute {
                iface: "en1".into(),
                kind: "wifi".into(),
                gateway: Some("192.168.10.1".into()),
                network_kind: Some("private".into()),
            }),
            local: stats(2.1, 120),
            internet: stats(11.8, 120),
            wan: stats(9.7, 120),
            lag: Some(22.0),
            content: LiveContent {
                last_ts: Some(900),
                last_down_mbps: Some(310.0),
                last_up_mbps: Some(210.0),
                // As the agent publishes it: the pillar its index used.
                score: Some(95.7),
                ..LiveContent::default()
            },
            tray: LiveTray {
                enrolled: true,
                dashboard_url: Some("https://sink.example/d/abc".into()),
                index: Some(94),
                band: Some("excellent".into()),
                verdict: "Your connection is fine".into(),
                ..LiveTray::default()
            },
            upload: LiveUpload {
                enrolled: true,
                sink: Some("https://sink.example".into()),
                ..LiveUpload::default()
            },
            ..LiveFile::default()
        }
    }

    fn measured(t: f64) -> ChartPoint {
        ChartPoint {
            t,
            local: Some(2.0),
            total: Some(11.0),
            wan: Some(9.0),
            loss: Some(0.0),
            ..ChartPoint::default()
        }
    }

    fn local(live: Option<LiveFile>) -> Local {
        Local {
            live,
            chart: vec![measured(995.0)],
            brand: "HopSense".into(),
            outage: Some(Coverage {
                watched_s: hopsense_core::score::RELIABILITY_WINDOW_S,
                window_s: hopsense_core::score::RELIABILITY_WINDOW_S,
                dropouts: 0,
                ..Coverage::default()
            }),
            ..Local::default()
        }
    }

    /// A speed says nothing about whether the line stayed usable while it
    /// was being used. One Mac read 7.4 ms at rest and 219.7 ms under the
    /// check, on a line whose speed looked ordinary, and neither figure
    /// appeared anywhere (2026-09-22).
    #[test]
    fn a_line_that_queues_under_load_says_so() {
        let mut base = local(Some(healthy()));
        let live = base.live.as_mut().unwrap();
        live.content.last_ping_idle_ms = Some(7.4);
        live.content.last_ping_loaded_ms = Some(219.7);
        let note = build(&base, 1_002.0)
            .notes
            .into_iter()
            .find(|n| n.starts_with("Under load"))
            .expect("the load note");
        assert_eq!(note, "Under load: 7.4 ms \u{2192} 220 ms");

        // A line that holds up under its own check has nothing to say.
        let live = base.live.as_mut().unwrap();
        live.content.last_ping_idle_ms = Some(6.3);
        live.content.last_ping_loaded_ms = Some(8.5);
        assert!(
            !build(&base, 1_002.0)
                .notes
                .iter()
                .any(|n| n.starts_with("Under load")),
            "a clear line stays quiet"
        );
    }

    /// A gap in the past-router line where the router answered more slowly
    /// than the internet behind it is no note (2026-09-24): nothing was
    /// lost, and the chart's legend says what such a gap is on hover.
    #[test]
    fn a_router_gap_in_the_chart_is_no_note() {
        let mut base = local(Some(healthy()));
        let mut inverted = measured(996.0);
        inverted.wan = None;
        base.chart = vec![measured(995.0), inverted];
        assert!(
            build(&base, 1_002.0).notes.is_empty(),
            "{:?}",
            build(&base, 1_002.0).notes
        );
    }

    fn ev(ts: i64, kind: &str, text: &str) -> PanelEvent {
        PanelEvent {
            ts,
            kind: kind.into(),
            severity: "info".into(),
            leg: "local".into(),
            text: text.into(),
            why: None,
            day_events: None,
        }
    }

    /// The signal strip's marks: the Wi-Fi's own events inside the
    /// sparklines' three minutes, oldest first; other kinds, and anything
    /// before the first point, are not marked.
    #[test]
    fn the_wifi_events_inside_the_sparklines_are_carried_for_the_strip() {
        let mut base = local(Some(healthy()));
        base.spark = (0..60).map(|i| measured(700.0 + 5.0 * i as f64)).collect();
        // The spark keeps the last 36 points: 820 to the end of 995.
        base.spark_events = vec![
            ev(990, "channel-change", "Changed channel · 36 → 149"),
            ev(960, "dns-failing", "Name lookups failed"),
            ev(900, "roam", "Roamed to another access point · 8 s gap"),
            ev(880, "disassociate", "Disconnected · 8 s"),
            ev(810, "band-change", "Moved to 5 GHz from 2.4 GHz"),
        ];
        let v = build(&base, 1_002.0);
        assert_eq!(v.spark.len(), SPARK_SLOTS);
        let marks: Vec<(i64, &str)> = v
            .spark_marks
            .iter()
            .map(|e| (e.ts, e.kind.as_str()))
            .collect();
        assert_eq!(
            marks,
            [
                (880, "disassociate"),
                (900, "roam"),
                (990, "channel-change")
            ]
        );
        let json = serde_json::to_string(&build(&local(Some(healthy())), 1_002.0)).unwrap();
        assert!(!json.contains("spark_marks"), "absent when there are none");
    }

    /// A Wi-Fi link on `mhz`, as the snapshot reports it.
    fn wifi_on(mhz: u32) -> hopsense_core::wire::Link {
        hopsense_core::wire::Link {
            kind: "wifi".into(),
            rssi_dbm: Some(-55),
            noise_dbm: None,
            band_mhz: Some(mhz),
            width_mhz: None,
            tx_rate_mbps: Some(144),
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

    /// A snapshot whose link is on `mhz`, and the day's newest band change.
    fn on_band(mhz: u32, ago: i64, text: &str, rate_drops: i64) -> Local {
        let mut live = healthy();
        live.link = Some(wifi_on(mhz));
        Local {
            band_move: Some(BandMove {
                ts: 1_002 - ago,
                text: text.into(),
                rate_drops,
            }),
            ..local(Some(live))
        }
    }

    /// The agent logged the move to 2.4 GHz and four falls in link rate,
    /// then told its user only that the Wi-Fi was slow. It knew the cause
    /// and reported the symptom (2026-09-22).
    #[test]
    fn a_band_change_that_cost_something_is_named() {
        let base = on_band(2437, 50_000, "Moved to 2.4 GHz from 5 GHz", 1);
        // Marked on the Band fact, not written under the chart
        // (2026-09-24).
        let v = build(&base, 1_002.0);
        let flag = v.band_flag.expect("the band flag");
        assert_eq!(flag.since, "14 h");
        assert!(flag.title.contains("once"), "{}", flag.title);
        assert!(
            !v.notes.iter().any(|n| n.contains("2.4 GHz")),
            "{:?}",
            v.notes
        );
        let v = build(
            &on_band(2437, 50_000, "Moved to 2.4 GHz from 5 GHz", 8),
            1_002.0,
        );
        assert!(
            v.band_flag.unwrap().title.contains("fell 8 times since"),
            "every drop the store counted"
        );

        // Back on 5 GHz since: nothing to mark. The old note matched any
        // band change that named 2.4 GHz, this one included.
        let back = on_band(2437, 600, "Moved to 5 GHz from 2.4 GHz", 0);
        assert_eq!(build(&back, 1_002.0).band_flag, None);
    }

    /// The link watch writes no band change when the band changes across a
    /// disconnection or an agent restart, so the newest one can still say
    /// "Moved to 2.4 GHz" while the link is back on 5 GHz. The mark follows
    /// the link the snapshot reports, never the events alone.
    #[test]
    fn the_band_mark_is_never_drawn_over_a_link_on_another_band() {
        let base = on_band(5180, 50_000, "Moved to 2.4 GHz from 5 GHz", 1);
        let v = build(&base, 1_002.0);
        assert_eq!(
            v.link.as_ref().and_then(|l| l.band.as_deref()),
            Some("5 GHz")
        );
        assert_eq!(v.band_flag, None, "a 2.4 GHz mark over a 5 GHz link");
        // Nor on 6 GHz, on a wire, with no link read, or over a snapshot
        // nobody is writing.
        assert_eq!(
            build(
                &on_band(5975, 50_000, "Moved to 2.4 GHz from 5 GHz", 1),
                1_002.0
            )
            .band_flag,
            None
        );
        let mut wired = on_band(2437, 50_000, "Moved to 2.4 GHz from 5 GHz", 1);
        if let Some(l) = wired.live.as_mut().and_then(|l| l.link.as_mut()) {
            l.kind = "ethernet".into();
        }
        assert_eq!(build(&wired, 1_002.0).band_flag, None);
        let mut unread = on_band(2437, 50_000, "Moved to 2.4 GHz from 5 GHz", 1);
        unread.live.as_mut().unwrap().link = None;
        assert_eq!(build(&unread, 1_002.0).band_flag, None);
        let still = on_band(2437, 50_000, "Moved to 2.4 GHz from 5 GHz", 1);
        assert!(build(&still, 1_002.0).band_flag.is_some());
        assert_eq!(
            build(&still, 1_002.0 + 3_600.0).band_flag,
            None,
            "a stale snapshot says nothing of the link now"
        );
    }

    /// A band change on its own is not a cause. Without a fall in rate
    /// after it, blaming it is guessing, and a wrong cause is worse than
    /// none.
    #[test]
    fn a_band_change_that_cost_nothing_is_not_blamed() {
        let base = on_band(2437, 50_000, "Moved to 2.4 GHz from 5 GHz", 0);
        assert_eq!(
            build(&base, 1_002.0).band_flag,
            None,
            "no rate fell, so nothing is marked"
        );
        let mut none = on_band(2437, 50_000, "", 0);
        none.band_move = None;
        assert_eq!(build(&none, 1_002.0).band_flag, None);
    }

    /// Something outside the chosen window is the events list's business,
    /// not a sentence under it (2026-09-24).
    #[test]
    fn something_outside_the_window_is_no_note() {
        let mut base = local(Some(healthy()));
        base.history_range = TimeRange::FiveMinutes;
        base.spark_events = vec![ev(1_002 - 50_000, "associate", "Connected")];
        assert!(build(&base, 1_002.0).notes.is_empty());
    }

    /// The figure is real and stays. What must not stand is reading it as
    /// a verdict on an evening its owner slept through
    /// (decided 2026-09-22).
    #[test]
    fn a_figure_measured_on_an_idle_line_says_so() {
        let mut base = local(Some(healthy()));
        let live = base.live.as_mut().unwrap();
        live.tray.band = Some("fair".into());
        live.loaded = false;
        let note = build(&base, 1_002.0)
            .notes
            .into_iter()
            .find(|n| n.starts_with("Idle line"))
            .expect("the idle note");
        assert_eq!(note, "Idle line: no one was using it");

        // A line in use, and a line that is fine, both stay quiet.
        base.live.as_mut().unwrap().loaded = true;
        assert!(
            !build(&base, 1_002.0)
                .notes
                .iter()
                .any(|n| n.starts_with("Idle line"))
        );
        let live = base.live.as_mut().unwrap();
        live.loaded = false;
        live.tray.band = Some("excellent".into());
        assert!(
            !build(&base, 1_002.0)
                .notes
                .iter()
                .any(|n| n.starts_with("Idle line"))
        );
    }

    /// "Last check" was a caption with no value in it, beside two that
    /// each say something, and it stopped being true the day the figure
    /// became the median of the last few checks (2026-09-22).
    #[test]
    fn the_speed_caption_says_what_the_figure_is_and_how_fresh() {
        let mut base = local(Some(healthy()));
        let live = base.live.as_mut().unwrap();
        live.content.samples = 3;
        live.content.scored = true;
        live.content.score_at = Some(1_002.0 - 2400.0);
        // The last check on any network, which must not date this figure:
        // one ran at the office five minutes ago (2026-09-23).
        live.content.last_ts = Some(1_002 - 300);
        let speed = |b: &Local| -> Pillar {
            build(b, 1_002.0)
                .pillars
                .into_iter()
                .find(|p| p.name == "Speed")
                .unwrap()
        };
        assert_eq!(
            speed(&base).period.as_deref(),
            Some("3 checks · 40 min ago")
        );

        // One check did not set the index, and the caption says so, as the
        // tray and the dashboard do (2026-09-23).
        let live = base.live.as_mut().unwrap();
        live.content.samples = 1;
        live.content.scored = false;
        assert_eq!(
            speed(&base).period.as_deref(),
            Some("1 check · not counted yet")
        );

        // Under a sign-in page or a refused router the same caption stands,
        // rather than the page's fallback "Last check".
        let live = base.live.as_mut().unwrap();
        live.content.samples = 3;
        live.content.scored = true;
        live.tray.router_blocked = Some("No route to host".into());
        assert_eq!(
            speed(&base).period.as_deref(),
            Some("3 checks · 40 min ago")
        );

        // Nothing measured yet: no caption is invented.
        let live = base.live.as_mut().unwrap();
        live.tray.router_blocked = None;
        live.content.samples = 0;
        live.content.score_at = None;
        assert_eq!(speed(&base).period, None);
    }

    /// A Speed with no figure because the endpoint refused the check said
    /// "no check yet", which was not true (2026-09-25).
    #[test]
    fn a_blank_speed_says_the_last_check_was_refused() {
        let speed = |b: &Local, now: f64| -> Pillar {
            build(b, now)
                .pillars
                .into_iter()
                .find(|p| p.name == "Speed")
                .unwrap()
        };
        let mut base = local(Some(healthy()));
        let live = base.live.as_mut().unwrap();
        live.content.score = None;
        live.content.samples = 0;
        live.content.score_at = None;
        live.content.last_ts = Some(1_002 - 300);
        live.content.last_failure = Some("down:http-429".into());
        assert_eq!(
            speed(&base, 1_002.0).absent.as_deref(),
            Some("last check refused by the test server: too many checks from this address")
        );
        // Older than the window Speed counts from: it no longer explains it.
        assert_eq!(
            speed(&base, 1_002.0 + score::SPEED_FRESH_S)
                .absent
                .as_deref(),
            Some("no check yet")
        );
        // A Speed with a figure is not explained by a failure beside it.
        let live = base.live.as_mut().unwrap();
        live.content.score = Some(80.0);
        live.content.samples = 2;
        live.content.scored = true;
        live.content.score_at = Some(1_002.0 - 1_200.0);
        assert_eq!(speed(&base, 1_002.0).absent, None);
    }

    #[test]
    fn a_healthy_agent_shows_the_whole_model() {
        let v = build(&local(Some(healthy())), 1_002.0);
        assert!(!v.stale);
        assert_eq!(v.platform, std::env::consts::OS);
        assert_eq!(v.index, Some(94));
        assert_eq!(v.band.as_deref(), Some("excellent"));
        assert_eq!(v.headline, "Your connection is fine");
        assert_eq!(
            v.round_trip_ms,
            Some(11.8),
            "the internet's median, not the Lag"
        );
        // Four stops and three legs is the design's path with an edge; with
        // no edge instrument it is three stops and two legs.
        assert_eq!(v.route.len(), 3, "no edge instrument in this fixture");
        assert_eq!(v.hops.len(), 2);
        assert_eq!(v.hops[0].label, "Wi-Fi");
        assert_eq!(v.hops[0].ms, Some(2.1));
        // Without an edge the leg past the router is not the ISP's.
        assert_eq!(v.hops[1].label, "Past router");
        assert_eq!(v.hops[1].ms, Some(9.7));
        assert_eq!(v.pillars.len(), 3);
        assert_eq!(v.pillars[0].value, Some(94));
        assert!(v.notes.is_empty(), "nothing to say: {:?}", v.notes);
    }

    /// The Speed the panel prints is the Speed the index was built from,
    /// never one derived here from the last check.
    ///
    /// On 2026-09-22 a recovered line showed 88 beside an index of 59: the
    /// panel scored the last check (132 Mbps) while the agent had scored
    /// the median of the last three (18.9 Mbps) against the line's own
    /// normal. Both numbers were right and they could not both be on the
    /// same screen.
    #[test]
    fn the_speed_pillar_is_the_one_the_index_used() {
        let mut base = local(Some(healthy()));
        let live = base.live.as_mut().unwrap();
        // A line that has just recovered: the last check is excellent, the
        // pillar the agent scored is not.
        live.content.last_down_mbps = Some(132.4);
        live.content.last_up_mbps = Some(90.0);
        live.content.score = Some(55.2);
        live.tray.index = Some(59);
        let view = build(&base, 1_002.0);
        let speed = view
            .pillars
            .iter()
            .find(|p| p.name == "Speed")
            .expect("a Speed pillar");
        assert_eq!(speed.value, Some(55), "the pillar the index used");
        assert_eq!(view.index, Some(59));
    }

    /// Too few checks to score one is said, not filled in from the last
    /// check. A figure the index did not use is not evidence for it.
    #[test]
    fn an_unscored_speed_is_absent_rather_than_invented() {
        let mut base = local(Some(healthy()));
        let live = base.live.as_mut().unwrap();
        live.content.last_down_mbps = Some(310.0);
        live.content.last_up_mbps = Some(210.0);
        live.content.score = None;
        let view = build(&base, 1_002.0);
        let speed = view.pillars.iter().find(|p| p.name == "Speed").unwrap();
        assert_eq!(speed.value, None);
        assert_eq!(speed.absent.as_deref(), Some("no check yet"));
    }

    /// A window with room shows the sentence, not the menu's 23-character
    /// budget. "Your Wi-Fi is slow" reads as throughput and sat above a
    /// path showing a healthy Wi-Fi latency; the sentence says which hop
    /// is at fault instead (2026-09-22).
    #[test]
    fn the_headline_prefers_the_sentence_to_the_menu_line() {
        let mut base = local(Some(healthy()));
        let live = base.live.as_mut().unwrap();
        live.tray.verdict = "Your Wi-Fi is slow".into();
        live.tray.verdict_long = "Your Wi-Fi is the problem".into();
        assert_eq!(build(&base, 1_002.0).headline, "Your Wi-Fi is the problem");

        // An older agent publishes no sentence; the menu line still shows.
        base.live.as_mut().unwrap().tray.verdict_long = String::new();
        assert_eq!(build(&base, 1_002.0).headline, "Your Wi-Fi is slow");
    }

    #[test]
    fn history_range_does_not_relabel_the_live_score_or_change_its_pillars() {
        let base = local(Some(healthy()));
        let current = build(&base, 1_002.0);
        for range in [
            TimeRange::FiveMinutes,
            TimeRange::HalfHour,
            TimeRange::Hour,
            TimeRange::Day,
        ] {
            let mut selected = base.clone();
            selected.history_range = range;
            let view = build(&selected, 1_002.0);
            assert_eq!(view.index, current.index);
            assert_eq!(view.pillars, current.pillars);
            assert_eq!(view.history_label, range.label());
            assert_eq!(view.bucket_seconds, range.bucket_seconds() as u32);
            assert_eq!(view.chart_live, range.live());
            assert_eq!(
                (view.chart_from, view.chart_to),
                (1_002.0 - range.seconds(), 1_002.0)
            );
            // "Now" heads a moving chart only.
            assert_eq!(view.now_latency.is_some(), range.live(), "{range:?}");
        }
        assert!(serde_json::from_str::<TimeRange>("\"all\"").is_err());
        // The retired one-minute range opens the five-minute one.
        assert_eq!(
            serde_json::from_str::<TimeRange>("\"1m\"").unwrap(),
            TimeRange::FiveMinutes
        );
        assert_eq!(
            serde_json::to_string(&TimeRange::HalfHour).unwrap(),
            "\"30m\""
        );
        assert_eq!(TimeRange::default(), TimeRange::HalfHour);
        let now = build(&base, 1_002.0).now_latency.unwrap();
        assert_eq!((now.p50, now.p95), (Some(11.8), Some(11.8)));
        let mut blocked = base;
        blocked.live.as_mut().unwrap().upload.too_old = true;
        let view = build(&blocked, 1_002.0);
        assert!(view.update_required);
        assert!(view.notes.iter().any(|n| n.contains("Update required")));
    }

    /// The Apps view is there only while the agent says `apps` or
    /// `sockets` runs, draws its skeleton until a first interval, and
    /// says its rates in bits, as the line's speed is said.
    #[test]
    fn the_apps_view_is_there_while_either_module_runs() {
        use hopsense_core::sockets::{App, Apps, Rates, Timing};
        let mut live = healthy();
        assert_eq!(apps_view(Some(&live), false), None, "both off");
        live.modules.apps = Some(Apps {
            t: Some(1_000.0),
            since: Some(400.0),
            ..Apps::default()
        });
        let v = apps_view(Some(&live), false).unwrap();
        assert!(v.collecting && v.apps && v.rows.is_empty());
        assert_eq!(apps_view(Some(&live), true), None, "stale");
        live.modules.apps = Some(Apps {
            t: Some(1_000.0),
            interval_s: Some(3.0),
            since: Some(400.0),
            top: vec![
                App {
                    name: Some("firefox".into()),
                    down_bytes_per_s: Some(1_250_000.0),
                    up_bytes_per_s: Some(31_000.0),
                    conns: 14,
                    down_total_bytes: 412_000_000,
                    up_total_bytes: 9_800_000,
                    rtt_ms: Some(23.4),
                    ..App::default()
                },
                App {
                    name: None,
                    other_user: true,
                    down_bytes_per_s: Some(0.0),
                    up_bytes_per_s: Some(0.0),
                    conns: 2,
                    ..App::default()
                },
            ],
            other: Some(Rates {
                down_bytes_per_s: 400.0,
                up_bytes_per_s: 0.0,
            }),
            truncated: false,
        });
        let v = apps_view(Some(&live), false).unwrap();
        assert!(!v.collecting);
        let firefox = &v.rows[0];
        assert_eq!(
            (
                firefox.down.as_str(),
                firefox.up.as_str(),
                firefox.rtt.as_deref()
            ),
            ("10 Mbps", "248 kbps", Some("23 ms"))
        );
        assert_eq!(firefox.total.as_deref(), Some("412 MB down · 9.8 MB up"));
        let theirs = &v.rows[1];
        assert_eq!(
            (
                theirs.name.as_str(),
                theirs.down.as_str(),
                theirs.total.as_deref()
            ),
            ("Another user's programs", "0", None)
        );
        let other = v.other.as_ref().unwrap();
        assert_eq!(
            (other.name.as_str(), other.down.as_str()),
            ("Other", "3 kbps")
        );
        assert_eq!(
            (v.timing.as_deref(), v.timing_absent.as_deref()),
            (None, None)
        );
        // Timing alone: no rows, the line, and its (i).
        live.modules.apps = None;
        live.modules.sockets = Some(Timing {
            t: Some(1_000.0),
            sockets: 11,
            rtt_p50_ms: Some(24.1),
            rtt_p95_ms: Some(182.5),
            floor_p50_ms: Some(19.8),
            queue_p50_ms: Some(2.9),
            queue_p95_ms: Some(31.0),
            resent_sockets: 3,
            ..Timing::default()
        });
        let v = apps_view(Some(&live), false).unwrap();
        assert!(!v.apps && v.rows.is_empty());
        assert_eq!(
            v.timing.as_deref(),
            Some("24 ms round trip · 2.9 ms queueing")
        );
        assert_eq!(
            v.timing_tip,
            [
                "Medians over 11 connections",
                "95th: 182 ms round trip, 31 ms queueing",
                "Lowest round trip 20 ms",
                "3 sent data again"
            ]
        );
        live.modules.sockets = Some(Timing {
            t: Some(1_000.0),
            sockets: 2,
            ..Timing::default()
        });
        let v = apps_view(Some(&live), false).unwrap();
        assert_eq!(
            v.timing_absent.as_deref(),
            Some("Too few connections to time")
        );
        assert_eq!(rate_words(0.1), "under 1 kbps");
        assert_eq!(bytes_words(999), "999 bytes");
    }

    /// The peak button is there only while the agent says the test is on,
    /// and follows its account as the check's does.
    #[test]
    fn the_peak_button_is_there_while_the_test_is_on_and_follows_the_agent() {
        use hopsense_core::peak::{Live, Outcome};
        let mut live = healthy();
        assert_eq!(peak_view(Some(&live), false, 1_000.0), None, "off");
        live.modules.peak = Some(Live::default());
        let stage = |l: &LiveFile, now: f64| peak_view(Some(l), false, now).unwrap().stage;
        assert_eq!(stage(&live, 1_000.0), "idle");
        assert_eq!(peak_view(Some(&live), true, 1_000.0), None, "stale");
        let p = live.modules.peak.as_mut().unwrap();
        p.asked = Some(990);
        p.waiting_for = Some("check".into());
        assert_eq!(stage(&live, 1_000.0), "check");
        let p = live.modules.peak.as_mut().unwrap();
        p.waiting_for = None;
        p.running = true;
        p.phase = Some("upload".into());
        let v = peak_view(Some(&live), false, 1_000.0).unwrap();
        assert_eq!(
            (v.stage.as_str(), v.phase.as_deref()),
            ("running", Some("upload"))
        );
        let p = live.modules.peak.as_mut().unwrap();
        p.running = false;
        p.phase = None;
        p.outcome = Some(Outcome {
            id: "abc".into(),
            asked: 990,
            at: 1_010,
            result: "cap".into(),
            cap: "hourly".into(),
            message: "Three peak tests an hour at most: the next can run at 11:00.".into(),
        });
        let v = peak_view(Some(&live), false, 1_020.0).unwrap();
        assert_eq!(
            (v.stage.as_str(), v.id.as_deref(), v.message.as_deref()),
            (
                "cap",
                Some("abc"),
                Some("Three peak tests an hour at most: the next can run at 11:00.")
            )
        );
        assert_eq!(stage(&live, 1_010.0 + CHECK_RESULT_SHOWN_S), "idle");
        assert_eq!(peak_view(Some(&live), false, 1_020.0).unwrap().lag, None);
    }

    /// A press's result carries its round trips under load (2026-12-26):
    /// the internet's rise each way in one clause, each part's legs behind
    /// the (i); a refusal, which ran nothing, carries none, whatever the
    /// last press said.
    #[test]
    fn a_peak_result_says_its_round_trip_under_load() {
        use hopsense_core::peak::lag::PressLag;
        use hopsense_core::peak::{Live, Outcome};
        use hopsense_core::wire::{LegLag, PeakLag};
        let leg = |idle: f64, loaded: f64| LegLag {
            idle_n: 60,
            idle_p50_ms: Some(idle),
            loaded_n: 18,
            loaded_p50_ms: Some(loaded),
            rise_ms: Some(((loaded - idle) * 100.0).round() / 100.0),
            ..LegLag::default()
        };
        let part = |internet: LegLag, local: LegLag| PeakLag {
            idle_s: 30.0,
            loaded_s: 9.0,
            local,
            internet,
            ..PeakLag::default()
        };
        let mut live = healthy();
        live.modules.peak = Some(Live {
            last_lag: Some(PressLag {
                down: Some(part(leg(9.6, 38.4), leg(2.1, 2.6))),
                up: Some(part(leg(9.6, 51.0), leg(2.1, 30.0))),
            }),
            outcome: Some(Outcome {
                id: "abc".into(),
                asked: 990,
                at: 1_010,
                result: "ok".into(),
                message: "Peak: 244 Mbit/s down \u{b7} 38.2 up".into(),
                ..Outcome::default()
            }),
            ..Live::default()
        });
        let v = peak_view(Some(&live), false, 1_020.0).unwrap();
        assert_eq!(
            v.lag.as_deref(),
            Some("Round trip under load: +29 ms down \u{b7} +41 ms up")
        );
        assert_eq!(
            v.lag_tip,
            vec![
                "Download, 9.0 s under load: internet 9.6 \u{2192} 38 ms \u{b7} router 2.1 \u{2192} 2.6 ms",
                "Upload, 9.0 s under load: internet 9.6 \u{2192} 51 ms \u{b7} router 2.1 \u{2192} 30 ms",
            ]
        );
        // Probes lost under the upload (2026-12-27): one clause more, and
        // which leg lost them behind the (i).
        let p = live.modules.peak.as_mut().unwrap();
        let up = p.last_lag.as_mut().unwrap().up.as_mut().unwrap();
        up.internet.loaded_lost = 4;
        up.local.loaded_lost = 2;
        let v = peak_view(Some(&live), false, 1_020.0).unwrap();
        assert_eq!(
            v.lag.as_deref(),
            Some("Round trip under load: +29 ms down \u{b7} +41 ms up \u{b7} 10 % of probes lost")
        );
        assert_eq!(
            v.lag_tip.get(2).map(String::as_str),
            Some("Upload, lost under load: internet 4 of 22 \u{b7} router 2 of 20")
        );
        let p = live.modules.peak.as_mut().unwrap();
        p.outcome.as_mut().unwrap().result = "cap".into();
        let v = peak_view(Some(&live), false, 1_020.0).unwrap();
        assert_eq!((v.lag, v.lag_tip.len()), (None, 0), "a refusal ran nothing");
    }

    /// The button's stage comes from what the agent says (2026-09-18):
    /// running beats waiting beats a result, a result fades after
    /// `CHECK_RESULT_SHOWN_S`, and a stale snapshot says nothing is on.
    #[test]
    fn the_check_button_follows_the_agent() {
        let mut live = healthy();
        let stage = |l: &LiveFile, now: f64| check_view(Some(l), false, now).stage;
        assert_eq!(stage(&live, 1_000.0), "idle");
        live.content.asked = Some(990.0);
        live.content.waiting_for = Some("settling".into());
        assert_eq!(stage(&live, 1_000.0), "settling");
        live.content.running = true;
        live.content.running_since = Some(995.0);
        let v = check_view(Some(&live), false, 1_000.0);
        assert_eq!(
            (v.stage.as_str(), v.since, v.asked),
            ("running", Some(995.0), Some(990.0))
        );
        live.content.running = false;
        live.content.waiting_for = None;
        live.content.asked = None;
        live.content.last_down_mbps = Some(312.4);
        live.content.last_up_mbps = Some(98.2);
        live.content.outcome = Some(LiveCheckOutcome {
            asked: 990.0,
            at: 1_010.0,
            result: "ok".into(),
        });
        let v = check_view(Some(&live), false, 1_020.0);
        assert_eq!(
            (v.stage.as_str(), v.down_mbps, v.asked),
            ("ok", Some(312.4), Some(990.0))
        );
        assert_eq!(stage(&live, 1_010.0 + CHECK_RESULT_SHOWN_S + 1.0), "idle");
        live.content.running = true;
        assert_eq!(
            check_view(Some(&live), true, 1_020.0).stage,
            "idle",
            "stale"
        );
    }

    /// Speed withheld because its checks no longer describe the link
    /// (2026-09-23) says which, rather than leaving the pillar bare.
    #[test]
    fn a_withheld_speed_says_why() {
        let mut live = healthy();
        live.content.samples = 0;
        live.content.scored = false;
        live.content.score_at = Some(1_000.0 - 8.0 * 3600.0);
        assert_eq!(
            speed_period(&live, 1_000.0).as_deref(),
            Some("last check 8 h ago · too old to count")
        );
        live.content.score_at = Some(1_000.0 - 600.0);
        assert_eq!(
            speed_period(&live, 1_000.0).as_deref(),
            Some("not counted since the Wi-Fi band changed")
        );
        live.content.score_at = None;
        assert_eq!(speed_period(&live, 1_000.0), None);
    }

    /// A machine that updated itself says so for a day (2026-09-18).
    #[test]
    fn an_update_is_said_in_the_notes() {
        let mut live = healthy();
        live.tray.updated = Some("Updated to 0.1.22".into());
        let v = build(&local(Some(live)), 1_002.0);
        assert!(
            v.notes.iter().any(|n| n == "Updated to 0.1.22"),
            "{:?}",
            v.notes
        );
        assert!(
            !v.notes.iter().any(|n| n.contains("installed itself")),
            "the menu's line does not know whether a person installed it: {:?}",
            v.notes
        );
    }

    /// The machine refuses the probe to its router (2026-09-18): the note
    /// says so first, with the system's words, and Reliability is withheld
    /// with the reason rather than scored from outages nobody could judge.
    #[test]
    fn a_refused_router_is_said_first_and_withholds_reliability() {
        let mut live = healthy();
        live.tray.router_blocked = Some("No route to host (os error 65)".into());
        live.tray.index = None;
        let v = build(&local(Some(live)), 1_002.0);
        assert!(
            v.notes
                .first()
                .is_some_and(|n| n.contains("refusing the probe to your router")
                    && n.contains("No route to host (os error 65)")),
            "{:?}",
            v.notes
        );
        let rel = v.pillars.iter().find(|p| p.name == "Reliability").unwrap();
        assert_eq!(rel.value, None);
        assert_eq!(rel.absent.as_deref(), Some(ROUTER_REFUSED_PILLAR));
        assert!(
            v.pillars
                .iter()
                .any(|p| p.name == "Response" && p.value.is_some())
        );
        assert_eq!(v.index, None);
        assert!(router_refused_note(true, "x").contains("Allow router access"));
    }

    /// A router the agent is not asking (its address goes into a tunnel and
    /// it cannot be probed on its link, 2026-10-11) is said in a note, so
    /// the dashes on the path have a reason; a router asked says nothing.
    #[test]
    fn a_router_not_asked_is_said_in_a_note() {
        let mut live = healthy();
        live.tray.router_unprobed = true;
        let v = build(&local(Some(live)), 1_002.0);
        assert!(
            v.notes
                .iter()
                .any(|n| n == "Router not measured: its address goes into a VPN tunnel."),
            "{:?}",
            v.notes
        );
        let v = build(&local(Some(healthy())), 1_002.0);
        assert!(
            !v.notes.iter().any(|n| n.starts_with("Router not measured")),
            "{:?}",
            v.notes
        );
    }

    /// Every internet probe in the window lost: the scored lag is the 1500
    /// anchor, which zeroes Responsiveness and is never shown as a round
    /// trip (spec 1.2.1, `measured_lag`).
    #[test]
    fn a_window_with_no_reply_shows_no_lag_rather_than_the_anchor() {
        let mut live = healthy();
        live.lag = Some(1500.0);
        live.internet = Stats {
            count: 60,
            loss: Some(1.0),
            ..Stats::default()
        };
        let v = build(&local(Some(live)), 1_002.0);
        assert_eq!(v.round_trip_ms, None);
    }

    /// The bug this whole crate is shaped to make impossible: a figure on
    /// the window that the machine never measured.
    #[test]
    fn nothing_the_local_state_did_not_carry_appears_as_a_number() {
        let mut live = healthy();
        live.lag = None;
        live.internet = Stats::default();
        live.content = LiveContent::default();
        live.local = Stats::default();
        live.wan = Stats::default();
        live.tray.index = None;
        live.tray.band = None;
        let v = build(
            &Local {
                outage: None,
                ..local(Some(live))
            },
            1_002.0,
        );
        assert_eq!(v.index, None);
        assert_eq!(v.band, None);
        assert_eq!(v.round_trip_ms, None);
        for hop in &v.hops {
            assert_eq!(
                hop.ms, None,
                "{}: a leg with no samples has no number",
                hop.label
            );
            assert_eq!(hop.band, "none");
        }
        for p in &v.pillars {
            assert_eq!(p.value, None, "{} was invented", p.name);
            assert!(p.absent.is_some(), "{} must say why it is absent", p.name);
        }
    }

    /// The wrong-direction case the model's own helper would produce:
    /// `score::responsiveness(None)` is 0.0, and a 0 beside "Response"
    /// says the link is unusable when it means nobody has measured it.
    /// The Response pillar is the one the index was built from: the
    /// minute the dashboard also scores, not the live 30 s
    /// (scoring-review 11, 2026-09-23). An older agent sends no scored lag.
    #[test]
    fn the_response_pillar_is_the_one_the_index_was_scored_from() {
        let resp = |l: &LiveFile| {
            pillars(l, None, 1_000.0)
                .into_iter()
                .find(|p| p.name == "Response")
                .and_then(|p| p.value)
        };
        let mut live = healthy();
        live.lag = Some(40.0);
        live.scored_lag = Some(12.0);
        let round = |l: f64| Some(score::responsiveness(Some(l)).round() as i64);
        assert_eq!(resp(&live), round(12.0));
        live.scored_lag = None;
        assert_eq!(resp(&live), round(40.0));
    }

    /// The header's figure is one the panel draws elsewhere: the chart
    /// heading's "now p50", whatever the window held (2026-10-12; the Lag
    /// it replaced added up to nothing on the panel).
    #[test]
    fn the_headers_round_trip_is_the_chart_headings_median() {
        for internet in [
            stats(11.8, 120),
            Stats {
                p50: Some(8.0),
                p75: Some(9.6),
                p95: Some(33.0),
                jitter: Some(10.0),
                ..stats(8.0, 60)
            },
            Stats {
                count: 60,
                loss: Some(1.0),
                ..Stats::default()
            },
        ] {
            let mut live = healthy();
            live.internet = internet.clone();
            let v = build(&local(Some(live)), 1_002.0);
            assert_eq!(v.round_trip_ms, internet.p50);
            if let Some(now) = &v.now_latency {
                assert_eq!(v.round_trip_ms, now.p50, "{internet:?}");
            }
        }
    }

    /// Response's (i) says what the Lag it was scored from adds up, from the
    /// figures the agent folded it from, and nothing the agent did not send.
    #[test]
    fn responses_tip_adds_up_the_lag_it_was_scored_from() {
        let tip = |l: &LiveFile| {
            pillars(l, None, 1_000.0)
                .into_iter()
                .find(|p| p.name == "Response")
                .unwrap()
                .tip
        };
        let minute = Stats {
            p50: Some(8.0),
            p75: Some(9.6),
            p95: Some(33.0),
            jitter: Some(10.0),
            ..stats(8.0, 120)
        };
        let mut live = healthy();
        live.scored_lag = score::measured_lag(&minute);
        live.scored_from = Some(ScoredFrom {
            window_s: 60.0,
            internet: minute.clone(),
        });
        assert_eq!(
            tip(&live),
            [
                "Lag 24.6 ms \u{b7} last minute",
                "= 9.6 ms round trip (p75)",
                "+ 15.0 ms for jitter 10.0 ms",
            ]
        );
        // Loss adds its own line; the live window names its 30 s.
        live.scored_from = Some(ScoredFrom {
            window_s: 30.0,
            internet: Stats {
                loss: Some(0.01),
                ..minute.clone()
            },
        });
        live.scored_lag = score::measured_lag(&live.scored_from.as_ref().unwrap().internet);
        let lines = tip(&live);
        assert_eq!(lines[0], "Lag 34.6 ms \u{b7} last 30 s");
        assert_eq!(lines[3], "+ 10.0 ms for loss 1.0%");
        // Every probe lost: Response is scored 0 from the anchor, and the
        // tip says why rather than print 1500 as a round trip.
        live.scored_lag = Some(score::ALL_LOST_LAG_MS);
        live.scored_from = Some(ScoredFrom {
            window_s: 60.0,
            internet: Stats {
                count: 60,
                loss: Some(1.0),
                ..Stats::default()
            },
        });
        assert_eq!(
            tip(&live),
            ["No reply from the internet \u{b7} last minute"]
        );
        // An agent before 0.1.64 sends the Lag alone, and gets it alone.
        live.scored_from = None;
        live.scored_lag = Some(37.0);
        assert_eq!(tip(&live), ["Lag 37.0 ms"]);
        live.scored_lag = Some(score::ALL_LOST_LAG_MS);
        assert_eq!(tip(&live), ["No reply from the internet"]);
        // A dying link folds past the anchor and is still a Lag.
        live.scored_lag = Some(1600.0);
        assert_eq!(tip(&live), ["Lag 1600.0 ms"]);
        // An agent before 0.1.33 sends only the live window's Lag.
        live.scored_lag = None;
        live.lag = Some(1500.0);
        assert_eq!(tip(&live), ["Lag 1500.0 ms"], "it had replies");
        live.internet = Stats {
            count: 60,
            loss: Some(1.0),
            ..Stats::default()
        };
        assert_eq!(tip(&live), ["No reply from the internet"]);
        live.lag = None;
        assert!(tip(&live).is_empty(), "no Lag, no tip");
    }

    #[test]
    fn responsiveness_is_absent_rather_than_zero_when_there_is_no_lag() {
        // A file with no lag whose own `responsiveness` says the model's
        // 0.0: the pillar is scored from the lag, and that key is not read.
        let live: LiveFile = serde_json::from_value(serde_json::json!({
            "t": 1_000.0, "state": "ok", "lag": null, "responsiveness": 0.0
        }))
        .unwrap();
        let v = build(&local(Some(live)), 1_002.0);
        let resp = &v.pillars[0];
        assert_eq!(resp.name, "Response");
        assert_eq!(resp.value, None, "0 is not the answer to an unmeasured leg");
        assert_eq!(resp.band, "none");
    }

    /// And its twin: a window too thin to judge is withheld and says how
    /// much was watched, never a 100 reading as "your line was perfect"; a
    /// figure over part of the day says which part (spec 1.2.0).
    #[test]
    fn an_unwatched_window_has_no_reliability_rather_than_a_hundred() {
        let day = hopsense_core::score::RELIABILITY_WINDOW_S;
        let v = build(
            &Local {
                outage: Some(Coverage {
                    watched_s: 1200.0,
                    window_s: day,
                    dropouts: 0,
                    ..Coverage::default()
                }),
                ..local(Some(healthy()))
            },
            1_002.0,
        );
        let rel = &v.pillars[1];
        assert_eq!(rel.name, "Reliability");
        assert_eq!(rel.value, None);
        assert_eq!(
            rel.absent.as_deref(),
            Some("no dropouts so far \u{b7} 20 min")
        );
        // Watched part of the day: the figure, and which part it is of.
        let v = build(
            &Local {
                outage: Some(Coverage {
                    outage_fraction: 1800.0 / (6.0 * 3600.0),
                    watched_s: 6.0 * 3600.0,
                    window_s: day,
                    dropouts: 0,
                    ..Coverage::default()
                }),
                ..local(Some(healthy()))
            },
            1_002.0,
        );
        assert_eq!(v.pillars[1].value, Some(92));
        assert_eq!(v.pillars[1].period.as_deref(), Some("watched 6 of 24 h"));
        // With the whole day watched and no incidents it is the full
        // hundred and says nothing extra.
        let v = build(&local(Some(healthy())), 1_002.0);
        assert_eq!(v.pillars[1].value, Some(100));
        assert_eq!(v.pillars[1].period, None);
        // No history at all is still "no history yet".
        let v = build(
            &Local {
                outage: None,
                ..local(Some(healthy()))
            },
            1_002.0,
        );
        assert_eq!(v.pillars[1].absent.as_deref(), Some("no history yet"));
    }

    #[test]
    fn no_snapshot_at_all_is_a_sentence_and_not_an_empty_window() {
        let v = build(&local(None), 1_000.0);
        assert!(v.stale);
        assert_eq!(v.state, "unknown");
        assert_eq!(v.headline, "The agent is not running on this machine");
        assert!(v.route.is_empty());
        assert!(v.pillars.is_empty());
        assert_eq!(v.index, None);
        assert_eq!(v.notes.len(), 1);
        assert!(v.notes[0].contains("Nothing has been measured"));
        // And it is still serialisable: the window has to open.
        assert!(serde_json::to_string(&v).is_ok());
    }

    #[test]
    fn a_stale_snapshot_keeps_the_record_and_drops_the_present() {
        let v = build(&local(Some(healthy())), 1_000.0 + STALE_AFTER_S + 1.0);
        assert!(v.stale);
        assert_eq!(v.index, None, "an old index is not the index now");
        assert_eq!(v.round_trip_ms, None);
        assert_eq!(v.headline, "The agent has stopped reporting");
        // The path is a record of what was measured, so it survives.
        assert_eq!(v.route.len(), 3);
        assert!(v.notes.iter().any(|n| n.contains("last ones")));
    }

    #[test]
    fn an_edge_instrument_adds_the_fourth_stop_and_splits_the_isp_leg() {
        let mut live = healthy();
        live.edge = Some(stats(5.9, 120));
        live.edge_legs = Some(LiveEdgeLegs {
            isp: stats(3.8, 120),
            beyond: stats(5.9, 120),
        });
        let v = build(&local(Some(live)), 1_002.0);
        assert_eq!(v.route.len(), 4);
        assert_eq!(v.route[2].kind, "edge");
        assert_eq!(
            v.hops.iter().map(|h| h.label.as_str()).collect::<Vec<_>>(),
            ["Wi-Fi", "ISP", "WAN"]
        );
        assert_eq!(v.hops[1].ms, Some(3.8));
        assert_eq!(v.hops[2].ms, Some(5.9));
    }

    #[test]
    fn silent_edge_falls_back_to_two_hop_and_wan_down_marks_isp_only_when_edge_is_silent() {
        let lost = Stats {
            count: 60,
            loss: Some(1.0),
            ..Stats::default()
        };
        // 1. Healthy/degraded with an all-lost edge (count > 0, p50 = None):
        //    must collapse to two-hop "Past router" rather than blank ISP/WAN.
        let mut live = healthy();
        live.edge = Some(lost.clone());
        live.edge_legs = Some(LiveEdgeLegs {
            isp: Stats::default(),
            beyond: Stats::default(),
        });
        let v = build(&local(Some(live)), 1_002.0);
        assert_eq!(
            v.hops.iter().map(|h| h.label.as_str()).collect::<Vec<_>>(),
            ["Wi-Fi", "Past router"],
            "all-lost edge must not take the 3-hop branch"
        );
        assert_eq!(v.hops[1].ms, live_wan_ms());

        // 2. wan-down while the edge answers (edge.p50 = Some): ISP is NOT down,
        //    only WAN (beyond) is down.
        let mut answering = healthy();
        answering.state = "wan-down".into();
        answering.edge = Some(stats(5.9, 60));
        answering.edge_legs = Some(LiveEdgeLegs {
            isp: stats(3.8, 60),
            beyond: Stats::default(),
        });
        let v = build(&local(Some(answering)), 1_002.0);
        assert_eq!(
            v.hops
                .iter()
                .map(|h| (h.label.as_str(), h.down))
                .collect::<Vec<_>>(),
            [("Wi-Fi", false), ("ISP", false), ("WAN", true)]
        );

        // 3. wan-down while the router answers and the edge is silent: ISP IS down.
        let mut silent = healthy();
        silent.state = "wan-down".into();
        silent.edge = Some(lost);
        silent.edge_legs = None;
        let v = build(&local(Some(silent)), 1_002.0);
        assert_eq!(
            v.hops
                .iter()
                .map(|h| (h.label.as_str(), h.down))
                .collect::<Vec<_>>(),
            [("Wi-Fi", false), ("ISP", true), ("WAN", true)]
        );
    }

    fn live_wan_ms() -> Option<f64> {
        leg_ms(&healthy().wan)
    }

    /// The path's sparklines: every leg names the series it draws, and
    /// the view carries the last three minutes of points, whatever range
    /// the chart shows, and none from a snapshot that stopped.
    #[test]
    fn each_leg_names_its_sparkline_and_the_view_carries_three_minutes() {
        let spark: Vec<ChartPoint> = (0..60).map(|i| measured(700.0 + 5.0 * i as f64)).collect();
        let series = |v: &PanelView| {
            v.hops
                .iter()
                .map(|h| h.series.clone().unwrap_or_default())
                .collect::<Vec<_>>()
        };
        let v = build(
            &Local {
                spark: spark.clone(),
                ..local(Some(healthy()))
            },
            1_002.0,
        );
        assert_eq!(series(&v), ["local", "wan"]);
        assert_eq!(v.spark.len(), SPARK_SLOTS);
        assert_eq!(
            v.spark.last(),
            spark.last(),
            "the newest points, not the oldest"
        );

        let mut live = healthy();
        live.edge = Some(stats(5.9, 120));
        live.edge_legs = Some(LiveEdgeLegs {
            isp: stats(3.8, 120),
            beyond: stats(5.9, 120),
        });
        let v = build(&local(Some(live)), 1_002.0);
        assert_eq!(series(&v), ["local", "isp", "beyond"]);

        let v = build(
            &Local {
                spark,
                ..local(Some(healthy()))
            },
            1_000.0 + STALE_AFTER_S + 1.0,
        );
        assert!(v.stale);
        assert!(
            v.spark.is_empty(),
            "a line that stopped reads as a connection that stopped"
        );
    }

    /// On Wi-Fi the path carries the link: band, channel, width, signal
    /// with its zone, rate, generation; on a wire, nothing; from a snapshot
    /// that stopped, nothing.
    #[test]
    fn on_wifi_the_path_carries_the_link_and_on_a_wire_nothing() {
        let link = |v: serde_json::Value| -> hopsense_core::wire::Link {
            serde_json::from_value(v).unwrap()
        };
        let mut live = healthy();
        live.link = Some(link(serde_json::json!({
            "kind": "wifi", "rssi_dbm": -54, "band_mhz": 5180, "width_mhz": 80,
            "tx_rate_mbps": 866, "phy": "ac"
        })));
        let v = build(&local(Some(live.clone())), 1_002.0);
        assert_eq!(
            v.link,
            Some(LinkView {
                band: Some("5 GHz".into()),
                channel: Some(36),
                width_mhz: Some(80),
                rssi_dbm: Some(-54),
                signal: Some("good".into()),
                tx_rate_mbps: Some(866),
                generation: Some("Wi-Fi 5".into()),
            })
        );
        // Only what was read; a weak 2.4 GHz link on channel 6.
        live.link = Some(link(
            serde_json::json!({ "kind": "wifi", "rssi_dbm": -80, "band_mhz": 2437 }),
        ));
        let v = build(&local(Some(live.clone())), 1_002.0);
        assert_eq!(
            v.link,
            Some(LinkView {
                band: Some("2.4 GHz".into()),
                channel: Some(6),
                rssi_dbm: Some(-80),
                signal: Some("weak".into()),
                ..LinkView::default()
            })
        );
        live.link = Some(link(serde_json::json!({ "kind": "ethernet" })));
        let v = build(&local(Some(live.clone())), 1_002.0);
        assert_eq!(v.link, None, "a wire has no such row");
        live.link = Some(link(
            serde_json::json!({ "kind": "wifi", "rssi_dbm": -54, "band_mhz": 5180 }),
        ));
        let v = build(&local(Some(live)), 1_000.0 + STALE_AFTER_S + 1.0);
        assert_eq!(
            v.link, None,
            "a snapshot that stopped says nothing about the link now"
        );
    }

    /// The fact numbers a channel the way the agent's own events do
    /// ("Changed channel · 36 → 149"): a centre frequency the events give
    /// no channel has none on the fact either.
    #[test]
    fn the_links_channel_is_the_one_the_agents_events_name() {
        let channel = |mhz: u32| {
            let link: hopsense_core::wire::Link =
                serde_json::from_value(serde_json::json!({ "kind": "wifi", "band_mhz": mhz }))
                    .unwrap();
            link_view(&link).unwrap().channel
        };
        assert_eq!(channel(2412), Some(1));
        assert_eq!(channel(2484), Some(14));
        assert_eq!(channel(5180), Some(36));
        assert_eq!(channel(5885), Some(177));
        assert_eq!(channel(6115), Some(33));
        // Below 5160 MHz and above 5885 the events name no 5 GHz channel.
        for mhz in [5035, 5080, 5890, 5900] {
            assert_eq!(hopsense_core::wifi::freq_to_channel(mhz), None);
            assert_eq!(channel(mhz), None, "{mhz} MHz");
        }
    }

    /// With no edge instrument there is no ISP-edge stop. A fourth stop
    /// with a dash beside it reads as "the edge is broken"; the truth is
    /// that nobody is measuring it.
    /// On a phone hotspot the middle stop is the phone and there is one leg
    /// past it, even with an edge instrument configured: nothing on the
    /// path says ISP.
    #[test]
    fn a_phone_hotspot_is_a_phone_stop_and_one_leg_past_it() {
        let mut live = healthy();
        live.route = Some(LiveRoute {
            iface: "en0".into(),
            kind: "wifi".into(),
            gateway: Some("172.20.10.1".into()),
            network_kind: Some("tether".into()),
        });
        live.edge = Some(stats(5.9, 120));
        live.edge_legs = Some(LiveEdgeLegs {
            isp: stats(3.8, 120),
            beyond: stats(5.9, 120),
        });
        live.state = "wan-down".into();
        let v = build(&local(Some(live)), 1_002.0);
        assert_eq!(
            v.route.iter().map(|s| s.kind.as_str()).collect::<Vec<_>>(),
            ["machine", "phone", "internet"]
        );
        assert_eq!(v.route[1].name, "Phone hotspot");
        assert_eq!(v.route[1].detail, "", "the phone's address is a constant");
        assert_eq!(
            v.hops.iter().map(|h| h.label.as_str()).collect::<Vec<_>>(),
            ["Wi-Fi", "Past phone"]
        );
        assert_eq!(
            v.hops[1].ms,
            Some(9.7),
            "the leg past the phone is the whole WAN"
        );
        assert!(v.hops[1].down);
        assert!(
            v.route
                .iter()
                .all(|s| !s.name.contains("ISP") && s.kind != "router")
        );
        assert!(v.hops.iter().all(|h| !h.label.contains("ISP")));
        // A private gateway with the same figures keeps its router.
        let v = build(&local(Some(healthy())), 1_002.0);
        assert_eq!(v.route[1].kind, "router");
    }

    #[test]
    fn no_edge_instrument_is_three_stops_not_a_broken_fourth() {
        let v = build(&local(Some(healthy())), 1_002.0);
        assert!(v.route.iter().all(|s| s.kind != "edge"));
    }

    #[test]
    fn a_confirmed_outage_marks_the_leg_that_is_down_and_withholds_the_index() {
        let mut live = healthy();
        live.state = "wan-down".into();
        live.tray.index = None;
        live.tray.verdict = "No internet".into();
        let v = build(&local(Some(live)), 1_002.0);
        assert_eq!(v.state, "wan-down");
        assert_eq!(v.index, None, "the index is withheld while a leg is down");
        assert!(v.hops.iter().any(|h| h.down && h.label == "Past router"));
        assert!(!v.hops[0].down, "the local leg is not the one that is down");
    }

    /// A Windows laptop on 2026-09-14 read "WiFi · Wi-Fi": its adapter is
    /// named for its kind. A name that says only Wi-Fi is said once; any
    /// other name keeps the kind beside it.
    #[test]
    fn an_adapter_named_wifi_is_not_said_twice() {
        for (iface, want) in [
            ("WiFi", "Wi-Fi"),
            ("Wi-Fi", "Wi-Fi"),
            ("Wi-Fi 2", "Wi-Fi 2 · Wi-Fi"),
            ("en0", "en0 · Wi-Fi"),
        ] {
            let mut live = healthy();
            let route = live.route.as_mut().expect("healthy has a route");
            route.iface = iface.into();
            route.kind = "wifi".into();
            let v = build(&local(Some(live)), 1_002.0);
            assert_eq!(v.route[0].detail, want, "{iface}");
        }
    }

    /// A MacBook Air on 2026-09-13: no edge instrument, a slow leg past the
    /// router, and the panel labelled it "ISP". No hop and no stop may name
    /// the ISP without an edge instrument to measure it.
    #[test]
    fn without_an_edge_no_hop_is_labelled_isp() {
        let mut live = healthy();
        live.wan = stats(207.0, 120);
        live.local = stats(4.4, 120);
        live.tray.verdict = "Past router is slow".into();
        let v = build(&local(Some(live)), 1_002.0);
        assert!(
            v.hops.iter().all(|h| !h.label.contains("ISP")),
            "{:?}",
            v.hops
        );
        assert!(v.route.iter().all(|s| !s.name.contains("ISP")));
        assert_eq!(
            v.chart_legend,
            ["local", "past router", ""],
            "nor the chart's legend"
        );
        assert!(!v.headline.contains("ISP"), "{}", v.headline);
    }

    /// The legend names what the columns draw, not what the machine is on
    /// now (a MacBook Air, 2026-09-14): an hour that crossed a VPN switch names
    /// both parts, an hour with no tunnel minute yet names none, and only
    /// an empty hour falls back to the live state.
    #[test]
    fn the_chart_legend_follows_the_points_not_the_live_state() {
        let point = |vpn: bool, total: Option<f64>| ChartPoint {
            total,
            vpn,
            ..measured(0.0)
        };
        let crossed = [point(false, Some(9.0)), point(true, Some(200.0))];
        assert_eq!(
            chart_legend(&crossed, true),
            ["local", "past router", "tunnel"]
        );
        let not_yet = [point(false, Some(9.0))];
        assert_eq!(chart_legend(&not_yet, true), ["local", "past router", ""]);
        let only_tunnel = [point(true, Some(200.0)), point(false, None)];
        assert_eq!(
            chart_legend(&only_tunnel, false),
            ["local", "", "tunnel"],
            "the VPN is off now, the points were through it"
        );
        assert_eq!(chart_legend(&[], true), ["local", "", "tunnel"]);
        assert_eq!(chart_legend(&[], false), ["local", "past router", ""]);
    }

    fn through_vpn(mut live: LiveFile, scope: &str, via: usize) -> LiveFile {
        live.vpn = Some(LiveVpn {
            iface: "ppp0".into(),
            kind: "ppp".into(),
            scope: scope.into(),
            via: (0..via).map(|i| format!("i{i}")).collect(),
            since: 900,
            probed: Some(4),
            country: Some("NL".into()),
            exit: Some("AMS".into()),
        });
        live
    }

    /// Drawing B: machine, router, VPN, internet; LOCAL, TUNNEL, and a
    /// dotted EXIT with no figure. The band line says "via VPN".
    #[test]
    fn a_vpn_is_a_node_with_a_tunnel_leg_and_a_dotted_exit() {
        let mut live = through_vpn(healthy(), "full", 4);
        live.wan = stats(207.0, 120);
        let v = build(&local(Some(live)), 1_002.0);
        assert_eq!(
            v.route.iter().map(|s| s.kind.as_str()).collect::<Vec<_>>(),
            ["machine", "router", "vpn", "internet"]
        );
        assert_eq!(
            (v.route[2].name.as_str(), v.route[2].detail.as_str()),
            ("VPN", "ppp0 · NL")
        );
        assert_eq!(
            v.hops.iter().map(|h| h.label.as_str()).collect::<Vec<_>>(),
            ["LOCAL", "TUNNEL", "EXIT"]
        );
        assert_eq!(v.hops[1].ms, Some(207.0));
        assert_eq!(
            v.hops[1].band, "vpn",
            "no baseline yet: the mode colour, not red"
        );
        assert_eq!((v.hops[2].ms, v.hops[2].band.as_str()), (None, "exit"));
        assert_eq!(
            v.hops
                .iter()
                .map(|h| h.series.as_deref())
                .collect::<Vec<_>>(),
            [Some("local"), Some("tunnel"), None],
            "the dotted exit has no series of its own"
        );
        assert_eq!(v.headline, "Your connection is fine · via VPN");
        assert!(v.hops.iter().all(|h| !h.label.contains("ISP")));

        let split = build(&local(Some(through_vpn(healthy(), "partial", 2))), 1_002.0);
        assert_eq!(split.route[2].detail, "partly · 2 of 4 probes");
        let mut no_country = through_vpn(healthy(), "full", 4);
        no_country.vpn.as_mut().unwrap().country = None;
        assert_eq!(
            build(&local(Some(no_country)), 1_002.0).route[2].detail,
            "ppp0"
        );
    }

    /// The tunnel leg is judged against its own baseline: 207 ms on a 200 ms
    /// tunnel is its usual; 30 ms over it past the spread is red; LOCAL keeps
    /// its own bands.
    #[test]
    fn the_tunnel_leg_is_coloured_against_its_own_baseline() {
        let base = vpn::baseline(&[200.0; 60]);
        let at = |ms: f64| {
            let mut live = through_vpn(healthy(), "full", 4);
            live.wan = stats(ms, 120);
            let mut l = local(Some(live));
            l.tunnel_baseline = base;
            build(&l, 1_002.0).hops[1].band.clone()
        };
        assert_eq!(at(207.0), "vpn");
        assert_eq!(at(212.0), "warn");
        assert_eq!(at(231.0), "bad");
    }

    /// Which DNS server fails (2026-11-04): the note names the machine's
    /// server and its address, and only its (i) names the public servers
    /// that answer.
    #[test]
    fn whose_dns_server_fails_is_said_under_the_path_and_public_ones_behind_the_i() {
        use hopsense_core::probe::dns_check::{Cause, Finding, Whose};
        let mut live = healthy();
        live.tray.verdict_long =
            "Your VPN's DNS server isn't answering: most websites won't open".into();
        live.tray.lookups_failing_since = Some(1_002.0 - 190.0);
        live.tray.lookups_cause = Some(Finding {
            cause: Cause::Silent,
            whose: Whose::Vpn,
            resolver: "10.10.8.1".parse().unwrap(),
            public: vec!["1.1.1.1".parse().unwrap(), "8.8.8.8".parse().unwrap()],
            tunnel: Some("utun4".into()),
            at: 1_000.0,
        });
        let v = build(&local(Some(live.clone())), 1_002.0);
        assert_eq!(
            v.headline,
            "Your VPN's DNS server isn't answering: most websites won't open"
        );
        assert_eq!(
            v.path_note.as_deref(),
            Some(
                "Your VPN's DNS server (10.10.8.1) hasn't answered for 3 min. The router and the internet still answer, so most websites won't open until it does."
            )
        );
        assert_eq!(
            v.path_note_tip,
            [
                "Public DNS answers from this computer: 1.1.1.1, 8.8.8.8.",
                "10.10.8.1 is reached through the VPN (utun4)."
            ]
        );
        assert!(!v.path_note.unwrap().contains("1.1.1.1"));
        // Without a settled cause: the words names failing always had, and
        // no (i).
        live.tray.lookups_cause = None;
        let v = build(&local(Some(live)), 1_002.0);
        assert!(
            v.path_note
                .unwrap()
                .starts_with("Name lookups have been failing for 3 min.")
        );
        assert!(v.path_note_tip.is_empty());
    }

    /// Names failing while both legs answer: the headline is the tray's,
    /// the index stands, and the first note says what is wrong and since
    /// when (design/dns.md).
    #[test]
    fn failing_name_lookups_are_said_under_the_path_and_leave_the_index() {
        let mut live = healthy();
        live.tray.verdict = "Name lookups failing".into();
        live.tray.lookups_failing_since = Some(1_002.0 - 190.0);
        let v = build(&local(Some(live)), 1_002.0);
        assert_eq!(v.headline, "Name lookups failing");
        assert!(v.index.is_some());
        assert_eq!(
            v.path_note.as_deref(),
            Some(
                "Name lookups have been failing for 3 min. The router and the internet still answer, so most websites won't open until names resolve again."
            )
        );
        assert!(
            !v.notes.iter().any(|n| n.contains("Name lookups")),
            "under the path, not among the notes: {:?}",
            v.notes
        );
        // A confirmed outage says its own thing, and no lookup notice.
        let mut down = healthy();
        down.state = "wan-down".into();
        down.tray.lookups_failing_since = Some(1_002.0 - 190.0);
        let v = build(&local(Some(down)), 1_002.0);
        assert!(v.path_note.is_none());
        assert!(
            !v.notes.iter().any(|n| n.contains("Name lookups")),
            "{:?}",
            v.notes
        );
        let v = build(&local(Some(healthy())), 1_002.0);
        assert!(
            !v.notes.iter().any(|n| n.contains("Name lookups")),
            "{:?}",
            v.notes
        );
    }

    /// Part of the internet not answering while the rest does (verdict.json
    /// 1.23.0): the headline is the tray's, the index stands whatever it
    /// is, and the first note under the path says the fault is past the
    /// router. Failing names outrank it, and an outage says its own thing.
    #[test]
    fn part_of_the_internet_not_answering_is_said_under_the_path() {
        let note = "Some services can't be reached from this network right now; others answer normally. The fault is past your router.";
        let mut live = healthy();
        live.tray.verdict = "Part of internet down".into();
        live.tray.verdict_long = "Part of the internet isn't answering".into();
        live.tray.part_unreachable_since = Some(1_002.0 - 190.0);
        let v = build(&local(Some(live.clone())), 1_002.0);
        assert_eq!(v.headline, "Part of the internet isn't answering");
        assert!(v.index.is_some());
        assert_eq!(v.path_note.as_deref(), Some(note));
        assert!(!v.notes.iter().any(|n| n == note), "{:?}", v.notes);

        let mut names = live.clone();
        names.tray.lookups_failing_since = Some(1_002.0 - 60.0);
        let v = build(&local(Some(names)), 1_002.0);
        assert!(
            v.path_note
                .unwrap()
                .starts_with("Name lookups have been failing"),
            "names outrank it"
        );

        let mut down = live;
        down.state = "wan-down".into();
        assert!(build(&local(Some(down)), 1_002.0).path_note.is_none());
        let v = build(&local(Some(healthy())), 1_002.0);
        assert_ne!(v.path_note.as_deref(), Some(note));
    }

    fn captive() -> LiveFile {
        let mut live = healthy();
        live.state = "captive".into();
        live.tray.index = None;
        live.tray.band = None;
        live.tray.verdict =
            "Sign-in required since 19:15: this network answers for the internet".into();
        live.tray.captive_since = Some(1_002.0 - 190.0);
        live
    }

    /// A sign-in page answering for the internet (a MacBook Air, 2026-09-19:
    /// an aircraft's gateway scored 89): the headline is the tray's, the
    /// notice sits under the path with how long, the index and Reliability
    /// are withheld with the spec's reason, and the path marks nothing,
    /// because nothing on it is wrong (design/sign-in-pages.md).
    #[test]
    fn a_sign_in_page_is_said_under_the_path_and_withholds_the_index_with_its_reason() {
        let v = build(&local(Some(captive())), 1_002.0);
        assert_eq!(v.state, "captive");
        assert_eq!(
            v.headline,
            "Sign-in required since 19:15: this network answers for the internet"
        );
        assert_eq!(
            v.path_note.as_deref(),
            Some(
                "This network wants you to sign in. Something here has been answering for the internet for 3 min, so these figures are the sign-in page's, not your connection's; they will count again once you are signed in."
            )
        );
        let reason = "withheld: a sign-in page answered our probes, not the internet";
        assert_eq!((v.index, v.band), (None, None));
        assert_eq!(v.index_absent.as_deref(), Some(reason));
        let rel = v.pillars.iter().find(|p| p.name == "Reliability").unwrap();
        assert_eq!((rel.value, rel.absent.as_deref()), (None, Some(reason)));
        assert!(
            v.pillars
                .iter()
                .any(|p| p.name == "Response" && p.value.is_some()),
            "the page's figures stay drawn; the notice says whose they are"
        );
        assert!(v.hops.iter().all(|h| !h.down), "{:?}", v.hops);
        assert!(
            !v.notes.iter().any(|n| n.contains("sign in")),
            "under the path, not among the notes: {:?}",
            v.notes
        );
        // No first confirmed tick: the untimed form, and no elapsed time
        // invented for it.
        let mut untimed = captive();
        untimed.tray.captive_since = None;
        let v = build(&local(Some(untimed)), 1_002.0);
        assert_eq!(
            v.path_note.as_deref(),
            Some(
                "This network wants you to sign in. Something here answers for the internet, so these figures are the sign-in page's, not your connection's; they will count again once you are signed in."
            )
        );
        // A snapshot that carried an index anyway carried the sign-in
        // gateway's score, and it is not shown.
        let mut scored = captive();
        scored.tray.index = Some(89);
        scored.tray.band = Some("excellent".into());
        let v = build(&local(Some(scored)), 1_002.0);
        assert_eq!((v.index, v.band), (None, None));
        // The tray's short line stands in for a headline the agent left empty.
        let mut unsaid = captive();
        unsaid.tray.verdict = String::new();
        assert_eq!(
            build(&local(Some(unsaid)), 1_002.0).headline,
            "Sign-in required"
        );
        // Stale: the record stays, the present does not.
        let v = build(&local(Some(captive())), 1_000.0 + STALE_AFTER_S + 1.0);
        assert!(v.stale);
        assert_eq!(v.path_note, None);
        assert_eq!(v.index_absent, None);
    }

    /// Captive outranks lookups (the reference's precedence): a portal that
    /// blocks names does so from the moment you join, so the sign-in notice
    /// is the one under the path and the lookup notice is not said.
    #[test]
    fn a_sign_in_page_outranks_failing_lookups_under_the_path() {
        let mut both = captive();
        both.tray.lookups_failing_since = Some(1_002.0 - 400.0);
        let v = build(&local(Some(both)), 1_002.0);
        assert!(
            v.path_note
                .as_deref()
                .is_some_and(|n| n.starts_with("This network wants you to sign in.")),
            "{:?}",
            v.path_note
        );
        assert!(
            !v.notes.iter().any(|n| n.contains("Name lookups")),
            "{:?}",
            v.notes
        );
    }

    /// And a healthy view says none of it: no notice, no reason on the
    /// index, no reason on a pillar, nothing in the headline.
    #[test]
    fn a_healthy_view_says_nothing_about_a_sign_in_page() {
        let v = build(&local(Some(healthy())), 1_002.0);
        assert_eq!(v.path_note, None);
        assert_eq!(v.index_absent, None);
        assert!(
            v.pillars.iter().all(|p| p.absent.is_none()),
            "{:?}",
            v.pillars
        );
        assert!(!v.headline.contains("Sign-in"));
    }

    /// Down through the tunnel: the leg is down, the index withheld, and the
    /// notice says whose it is, with how long, directly under the path.
    #[test]
    fn a_tunnel_outage_says_whose_it_is_and_for_how_long() {
        let mut live = through_vpn(healthy(), "full", 4);
        live.state = "tunnel-down".into();
        live.tray.index = None;
        live.tray.verdict = "VPN down · router OK".into();
        live.tray.outage_since = Some(1_002.0 - 190.0);
        let mut l = local(Some(live));
        l.vpn_server = Some("198.51.100.7".into());
        let v = build(&l, 1_002.0);
        assert_eq!(v.headline, "VPN down · router OK");
        assert_eq!(v.index, None);
        assert!(v.hops[1].down && !v.hops[0].down);
        assert_eq!(
            v.path_note.as_deref(),
            Some(
                "Down 3 min. The router answers; the VPN tunnel does not. Charged to this connection, not to your ISP."
            )
        );
        assert!(
            !v.notes.iter().any(|n| n.contains("VPN tunnel does not")),
            "under the path, not among the notes: {:?}",
            v.notes
        );
        assert!(
            v.notes.iter().any(|n| n.contains("198.51.100.7")),
            "{:?}",
            v.notes
        );
        let mut untimed = through_vpn(healthy(), "full", 4);
        untimed.state = "tunnel-down".into();
        let v = build(&local(Some(untimed)), 1_002.0);
        assert_eq!(
            v.path_note.as_deref(),
            Some(
                "The router answers; the VPN tunnel does not. Charged to this connection, not to your ISP."
            )
        );
    }

    #[test]
    fn a_local_only_install_says_so_rather_than_looking_broken() {
        let mut live = healthy();
        live.tray.enrolled = false;
        live.tray.dashboard_url = None;
        live.upload.enrolled = false;
        let v = build(&local(Some(live)), 1_002.0);
        assert_eq!(
            v.dashboard_url, None,
            "no button destination without a sink"
        );
        assert!(v.notes.iter().any(|n| n.contains("Local only")));
        assert!(
            !v.notes.iter().any(|n| n.starts_with("Removed")),
            "nothing was removed: {:?}",
            v.notes
        );
        // And the model is still all there: local-only is the default, not
        // a degraded mode.
        assert_eq!(v.index, Some(94));
        assert_eq!(v.hops.len(), 2);
    }

    /// An agent that is not enrolled keeps a queue too, so that connecting
    /// later can send the last days. A window that says nothing leaves
    /// this device does not also count what is waiting to leave it; an
    /// enrolled one says its backlog, in the singular for one.
    #[test]
    fn a_local_only_install_says_nothing_is_waiting_to_be_sent() {
        let waiting = |live: &LiveFile| -> Vec<String> {
            build(&local(Some(live.clone())), 1_002.0)
                .notes
                .into_iter()
                .filter(|n| n.contains("waiting to be sent"))
                .collect()
        };
        let mut live = healthy();
        assert!(waiting(&live).is_empty(), "nothing queued, nothing said");
        live.upload.queue_len = 4_320;
        assert_eq!(waiting(&live), ["4320 minutes waiting to be sent"]);
        live.upload.queue_len = 1;
        assert_eq!(waiting(&live), ["1 minute waiting to be sent"]);

        live.tray.enrolled = false;
        live.tray.dashboard_url = None;
        live.upload.enrolled = false;
        live.upload.queue_len = 4_320;
        let v = build(&local(Some(live.clone())), 1_002.0);
        assert!(
            v.notes
                .iter()
                .any(|n| n.contains("nothing leaves this device")),
            "{:?}",
            v.notes
        );
        assert!(waiting(&live).is_empty(), "{:?}", v.notes);
    }

    /// A computer the sink removed (2026-10-09) said "Not enrolled" and
    /// nothing else, to a person who never asked to leave. The panel says
    /// why first, in one sentence per reason, from the agent's record.
    #[test]
    fn a_removed_computer_says_why_first_in_one_sentence() {
        use hopsense_core::leave::{Removal, RemovalReason};
        // Read the way the agent writes it.
        let unenrolled_with = |removed: &str| -> LiveFile {
            let mut live = healthy();
            live.tray.enrolled = false;
            live.tray.dashboard_url = None;
            live.upload = serde_json::from_str(&format!(
                r#"{{"enrolled":false,"queue_len":0,"revoked":false,"removed":{removed}}}"#
            ))
            .unwrap();
            live
        };
        for (reason, said) in [
            (
                "silent",
                "Removed from Example ISP after a long time without contact. Connect it again with a new code.",
            ),
            (
                "owner",
                "Removed from its home by the home's owner. Connect it again with a new code.",
            ),
            (
                "operator",
                "Removed by your provider. Connect it again with a new code.",
            ),
            (
                "unknown",
                "Removed from Example ISP. Connect it again with a new code.",
            ),
            (
                "left",
                "Removed from Example ISP. Connect it again with a new code.",
            ),
            (
                "archived-by-a-later-sink",
                "Removed from Example ISP. Connect it again with a new code.",
            ),
        ] {
            let live = unenrolled_with(&format!(
                r#"{{"at":1000,"reason":"{reason}","service":"Example ISP"}}"#
            ));
            let v = build(&local(Some(live)), 1_002.0);
            assert_eq!(v.notes.first().map(String::as_str), Some(said), "{reason}");
            assert_eq!(
                v.notes.iter().filter(|n| n.starts_with("Removed")).count(),
                1,
                "one sentence, said once: {:?}",
                v.notes
            );
            assert_eq!(v.enrolment.as_deref(), Some("Not enrolled"));
        }
        // From an older agent, with no `removed` at all: as before.
        let v = build(&local(Some(unenrolled_with("null"))), 1_002.0);
        assert_eq!(
            v.notes.first().map(String::as_str),
            Some("Local only: nothing leaves this device")
        );
        // Enrolled: a removal left behind in a snapshot says nothing.
        let mut live = healthy();
        live.tray.enrolled = true;
        live.upload.enrolled = true;
        live.upload.removed = Some(Removal {
            at: 1000,
            reason: RemovalReason::Silent,
            service: "Example ISP".into(),
        });
        let v = build(&local(Some(live)), 1_002.0);
        assert!(
            !v.notes.iter().any(|n| n.starts_with("Removed")),
            "{:?}",
            v.notes
        );
    }

    #[test]
    fn records_discarded_as_too_large_are_said_and_nothing_is_said_without_them() {
        let v = build(&local(Some(healthy())), 1_002.0);
        assert!(!v.notes.iter().any(|n| n.contains("too large")));
        let mut live = healthy();
        live.upload.dropped_lines = 1;
        let v = build(&local(Some(live.clone())), 1_002.0);
        assert!(
            v.notes
                .iter()
                .any(|n| n.starts_with("1 record was too large for the sink"))
        );
        live.upload.dropped_lines = 3;
        let v = build(&local(Some(live)), 1_002.0);
        assert!(
            v.notes
                .iter()
                .any(|n| n.starts_with("3 records were too large for the sink"))
        );
    }

    /// A dashboard URL is opened in the viewer's browser, so anything the
    /// launch policy refuses is dropped rather than handed on: not only
    /// what is not a web address, but a web address on another origin than
    /// the enrolled sink's.
    #[test]
    fn a_dashboard_url_the_launch_policy_refuses_is_dropped() {
        for bad in [
            "file:///etc/passwd",
            "javascript:alert(1)",
            "x-custom-handler://sink.example/run",
            "",
            "sink.example/d/abc",
            "/d/abc",
            "https://evil.example/d/abc",
            "https://sink.example:8443/d/abc",
            "http://sink.example/d/abc",
            // In two parts: the panel's egress scan reads what follows
            // `://` as the host, and here that is a user name.
            concat!("https", "://user:pw@sink.example/d/abc"),
            "https://sink.example\\@evil.example/d/abc",
        ] {
            let mut live = healthy();
            live.tray.dashboard_url = Some(bad.into());
            let v = build(&local(Some(live)), 1_002.0);
            assert_eq!(v.dashboard_url, None, "{bad} must not reach the browser");
        }
        // With no enrolled sink recorded there is nothing to hold it to.
        let mut live = healthy();
        live.upload.sink = None;
        assert_eq!(build(&local(Some(live)), 1_002.0).dashboard_url, None);
        // And the sink's own page survives all of it.
        assert_eq!(
            build(&local(Some(healthy())), 1_002.0)
                .dashboard_url
                .as_deref(),
            Some("https://sink.example/d/abc")
        );
    }

    #[test]
    fn paused_says_paused_and_does_not_pretend_to_measure() {
        let mut live = healthy();
        live.paused = true;
        live.tray.verdict = String::new();
        let v = build(&local(Some(live)), 1_002.0);
        assert!(v.paused);
        assert_eq!(v.headline, "Paused");
    }

    #[test]
    fn only_the_newest_events_are_carried_and_the_order_is_kept() {
        let events: Vec<PanelEvent> = (0..10)
            .map(|i| PanelEvent {
                ts: 1_000 - i,
                kind: "disruption".into(),
                severity: "warn".into(),
                leg: "local".into(),
                text: format!("event {i}"),
                why: None,
                day_events: None,
            })
            .collect();
        let v = build(
            &Local {
                events,
                ..local(Some(healthy()))
            },
            1_002.0,
        );
        assert_eq!(v.events.len(), EVENT_LINES);
        assert_eq!(v.events[0].text, "event 0");
        assert_eq!(v.events[2].text, "event 2");
    }

    /// A stretch with holes in it stays a stretch with holes: the chart
    /// gets the points there are and draws the gaps between them.
    #[test]
    fn the_chart_carries_its_points_as_they_are_gaps_included() {
        let gap = ChartPoint {
            t: 1_000.0,
            ..ChartPoint::default()
        };
        let v = build(
            &Local {
                chart: vec![measured(990.0), gap.clone()],
                ..local(Some(healthy()))
            },
            1_002.0,
        );
        assert_eq!(v.chart, vec![measured(990.0), gap]);
        assert_eq!((v.chart[1].total, v.chart[1].loss), (None, None));
    }

    #[test]
    fn an_empty_chart_is_said_out_loud() {
        let v = build(
            &Local {
                chart: vec![ChartPoint::default()],
                ..local(Some(healthy()))
            },
            1_002.0,
        );
        assert!(
            v.notes
                .iter()
                .any(|n| n.contains("Nothing measured in the last 30 minutes")),
            "{:?}",
            v.notes
        );
    }

    /// A `live.json` from an older or newer agent must still open the
    /// window: every field is optional and an unknown one is ignored.
    #[test]
    fn a_live_file_with_missing_and_unknown_fields_still_parses() {
        let json = r#"{"t": 5.0, "state": "ok", "something_new": {"a": 1}}"#;
        let live: LiveFile = serde_json::from_str(json).expect("a tolerant reader");
        assert_eq!(live.t, 5.0);
        assert_eq!(live.state, "ok");
        assert_eq!(live.lag, None);
        let v = build(&local(Some(live)), 6.0);
        assert_eq!(v.state, "ok");
        assert_eq!(v.index, None);
        // An empty object is the extreme case and must not panic.
        let empty: LiveFile = serde_json::from_str("{}").expect("empty is legal");
        let v = build(&local(Some(empty)), 6.0);
        assert!(v.stale, "no timestamp is not the present");
    }

    #[test]
    fn the_bands_follow_the_spec_and_the_latency_thresholds_follow_pressure() {
        assert_eq!(band_of(Some(95.0)), "ok");
        assert_eq!(band_of(Some(70.0)), "warn");
        assert_eq!(band_of(Some(20.0)), "bad");
        assert_eq!(band_of(None), "none");
        assert_eq!(latency_band(Some(score::PRESSURE_BUSY_MS - 0.1)), "ok");
        assert_eq!(latency_band(Some(score::PRESSURE_BUSY_MS)), "warn");
        assert_eq!(latency_band(Some(score::PRESSURE_CONGESTED_MS)), "bad");
        assert_eq!(latency_band(None), "none");
    }

    /// A Wi-Fi at 2.8 ms that lost 3.9 % of its packets was drawn green
    /// beside "Your connection is fine" (2026-10-14). The near leg takes the
    /// worse of its latency band and its loss band, and its hover says why;
    /// a leg with no figure stays without a colour.
    #[test]
    fn the_near_leg_is_coloured_by_its_loss_too() {
        let loss = |band: &str, l: f64| {
            Some(hopsense_core::score::LocalLoss {
                loss: l,
                band: band.into(),
                minutes: 10,
                router: l,
                anchor: l,
            })
        };
        let mut live = healthy();
        live.local.p50 = Some(2.8);
        live.local_loss = loss("bad", 0.0389);
        let (_, hops) = path(&live, None);
        assert_eq!(hops[0].band, "bad");
        assert_eq!(
            hops[0].title.as_deref(),
            Some("3.9% of packets lost in the last 10 minutes")
        );
        assert!(
            hops[1..].iter().all(|h| h.title.is_none()),
            "only the near leg"
        );
        live.local_loss = loss("warn", 0.0083);
        assert_eq!(path(&live, None).1[0].band, "warn");
        // The worse of the two: a slow link stays red.
        live.local.p50 = Some(score::PRESSURE_CONGESTED_MS + 1.0);
        assert_eq!(path(&live, None).1[0].band, "bad");
        // Under amber, the latency band alone, and no hover.
        live.local.p50 = Some(2.8);
        live.local_loss = loss("ok", 0.004);
        let near = &path(&live, None).1[0];
        assert_eq!((near.band.as_str(), near.title.as_deref()), ("ok", None));
        // No figure, no colour.
        live.local.p50 = None;
        live.local_loss = loss("bad", 0.05);
        assert_eq!(path(&live, None).1[0].band, "none");
    }

    /// A leg with samples but no percentile is not a zero-millisecond leg.
    #[test]
    fn a_leg_with_no_percentile_has_no_number() {
        let s = Stats {
            count: 30,
            p50: None,
            ..Stats::default()
        };
        assert_eq!(leg_ms(&s), None);
        assert_eq!(leg_ms(&Stats::default()), None);
    }

    /// This computer refusing every probe to the internet while the router
    /// answers (verdict.json 1.21.0): the headline is the agent's sentence,
    /// the note says what it costs, the usual cause and the system's words,
    /// Response says it is blocked rather than waiting, and the leg past
    /// the router says so on hover. Nothing of it without the field.
    #[test]
    fn an_internet_this_computer_refuses_is_said_and_not_waited_for() {
        let mut live = healthy();
        live.tray.internet_blocked = Some("Operation not permitted (os error 1)".into());
        live.tray.index = None;
        live.tray.band = None;
        live.tray.verdict = "Internet not measured".into();
        live.tray.verdict_long =
            "The internet is not measured: this computer blocks the probes to it".into();
        live.internet = Stats::default();
        live.wan = Stats::default();
        live.lag = None;
        live.scored_lag = None;
        let v = build(&local(Some(live)), 1_002.0);
        assert_eq!(
            v.headline,
            "The internet is not measured: this computer blocks the probes to it"
        );
        assert_eq!(v.index, None);
        assert!(
            v.notes
                .first()
                .is_some_and(|n| n.contains("refusing the probes to the internet")
                    && n.contains("Operation not permitted (os error 1)")
                    && n.contains("firewall")),
            "{:?}",
            v.notes
        );
        let response = v.pillars.iter().find(|p| p.name == "Response").unwrap();
        assert_eq!(response.value, None);
        assert_eq!(response.absent.as_deref(), Some(INTERNET_REFUSED_PILLAR));
        let far = v.hops.last().unwrap();
        assert_eq!(
            far.title.as_deref(),
            Some(INTERNET_REFUSED_HOP),
            "{:?}",
            v.hops
        );
        assert_eq!(v.hops[0].title, None, "the router's leg answered");

        let v = build(&local(Some(healthy())), 1_002.0);
        assert!(v.hops.iter().all(|h| h.title.is_none()), "{:?}", v.hops);
        assert!(
            v.notes.iter().all(|n| !n.contains("to the internet")),
            "{:?}",
            v.notes
        );
        let response = v.pillars.iter().find(|p| p.name == "Response").unwrap();
        assert!(response.value.is_some());
    }
}
