//! The tray: the ring gauge for the state (`icon.rs`), a tooltip with the
//! figures, and a short menu. The model here is pure and unit-tested;
//! `platform/` draws it, with `tray-icon` and `tao` on Windows and macOS
//! and as a StatusNotifierItem through `ksni` on Linux (`tray-linux`).
#![cfg_attr(
    not(any(
        windows,
        target_os = "macos",
        all(target_os = "linux", feature = "tray-linux")
    )),
    allow(dead_code)
)]

use crate::control::Snapshot;
use crate::daemon::AGENT_VERSION;
use crate::tray::icon::{Appearance, IconState, Mark};

pub mod anchor;
pub mod display;
pub mod icon;
pub mod panel;
/// The tray's platform layer. Windows and macOS always; Linux only with
/// the `tray-linux` feature, which pulls GTK in.
#[cfg(any(
    windows,
    target_os = "macos",
    all(target_os = "linux", feature = "tray-linux")
))]
pub mod platform;
#[cfg(target_os = "linux")]
#[cfg_attr(not(feature = "tray-linux"), allow(dead_code))]
pub mod theme;
pub mod update;
pub mod verdict;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Colour {
    Ok,
    Degraded,
    Outage,
    NoData,
}

impl Colour {
    /// The reference's ok / warn / red / dim, the palette the mark uses
    /// (`icon::OK`, `WARN`, `BAD`, `IDLE`). One palette, asserted by test;
    /// the mark draws from `icon`, so nothing else calls this.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn rgb(self) -> [u8; 3] {
        match self {
            Colour::Ok => icon::OK,
            Colour::Degraded => icon::WARN,
            Colour::Outage => icon::BAD,
            Colour::NoData => icon::IDLE,
        }
    }
}

/// The Linux tray item's `Id`, the StatusNotifierItem property a bar keys
/// its settings on: Omarchy's bar pins an icon by it, and `autostart
/// install` pins this one (`omarchy.rs`). One function for both, so the
/// pin names the icon the tray draws. Stable across sessions, as the
/// specification asks; HopSense's is `io.hopsense.hopsense`, the id a
/// pin made by hand before 2026-10-18 already holds.
#[cfg_attr(any(windows, target_os = "macos"), allow(dead_code))]
pub fn item_id(brand: &str) -> String {
    format!("io.hopsense.{}", brand.to_lowercase())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Score,
    CompatibilityStatus,
    /// The four disabled lines at the top, refreshed in place. The first
    /// carries the not-enrolled notice instead when there is no enrolment.
    Experience,
    /// One line per hop: the near leg, the ISP's leg, the leg beyond it.
    HopNear,
    HopIsp,
    HopInternet,
    RoundTrip,
    /// The hour's blocks. The caption and the speed are in the tooltip.
    Spark,
    /// "Updated to 0.1.22", for a day after this machine updated itself: a
    /// live line (`live.json`'s `lines`). The menu says it on the version's
    /// row instead, Quit's or About's (2026-10-12), so it costs no row.
    Updated,
    /// "Checking speed…" while a content check runs (2026-09-23), so it is
    /// seen without opening the panel. No figure: no menu row carries a
    /// speed result (2026-09-14).
    Checking,
    /// Opens a dialog that takes an enrolment code, or the panel's Connect
    /// where there is no dialog (2026-10-24). Only ever offered while the
    /// agent is unenrolled, and only where one of the two exists.
    Enrol,
    /// Opens the panel: the same figures as the lines above, drawn
    /// rather than spelled. Only offered where a panel is installed.
    Panel,
    /// Opens the panel at "Download a report": the report file for the last
    /// hour, 6 or 24, saved to Downloads for the person's provider to open
    /// at hopsense.net/report, with the message to send it with
    /// (2026-10-16). It was "Copy report", a day of plain text on the
    /// clipboard that the page cannot read. Without a panel it saves the
    /// last hour and says where.
    DownloadReport,
    OpenDashboard,
    Pause,
    Resume,
    Update,
    /// Leave the service this computer is enrolled with. Confirmed in a
    /// dialog where the platform has one, in the panel where it does not;
    /// never done on the click alone.
    Leave,
    About,
    Quit,
    /// While the machine refuses the probe to its router, on a platform
    /// that asks per app (macOS): explains, then reopens the app so macOS
    /// can ask, or opens the Local Network settings.
    AllowRouter,
}

impl Action {
    #[cfg_attr(all(target_os = "linux", feature = "tray-linux"), allow(dead_code))]
    pub fn id(self) -> &'static str {
        match self {
            Action::Score => "score",
            Action::CompatibilityStatus => "compatibility",
            Action::Experience => "experience",
            Action::HopNear => "hop-near",
            Action::HopIsp => "hop-isp",
            Action::HopInternet => "hop-internet",
            Action::RoundTrip => "round-trip",
            Action::Spark => "spark",
            Action::Updated => "updated",
            Action::Checking => "checking",
            Action::Enrol => "enrol",
            Action::Panel => "panel",
            Action::DownloadReport => "download-report",
            Action::OpenDashboard => "open",
            Action::Pause => "pause",
            Action::Resume => "resume",
            Action::Update => "update",
            Action::Leave => "leave",
            Action::About => "about",
            Action::Quit => "quit",
            Action::AllowRouter => "allow-router",
        }
    }
    /// Whether a click on this item does something. The rows that only
    /// say something (the score, the verdict, the hops, the round trip, the
    /// hour and the lines that come and go) are information. About is a
    /// command: it opens a window where there is one to open.
    pub fn is_command(self) -> bool {
        !matches!(
            self,
            Action::Score
                | Action::CompatibilityStatus
                | Action::Experience
                | Action::HopNear
                | Action::HopIsp
                | Action::HopInternet
                | Action::RoundTrip
                | Action::Spark
                | Action::Updated
                | Action::Checking
        )
    }

    #[cfg_attr(all(target_os = "linux", feature = "tray-linux"), allow(dead_code))]
    pub fn from_id(id: &str) -> Option<Action> {
        Some(match id {
            "score" => Action::Score,
            "compatibility" => Action::CompatibilityStatus,
            "experience" => Action::Experience,
            "hop-near" => Action::HopNear,
            "hop-isp" => Action::HopIsp,
            "hop-internet" => Action::HopInternet,
            "round-trip" => Action::RoundTrip,
            "spark" => Action::Spark,
            "updated" => Action::Updated,
            "checking" => Action::Checking,
            "enrol" => Action::Enrol,
            "panel" => Action::Panel,
            "download-report" => Action::DownloadReport,
            "open" => Action::OpenDashboard,
            "pause" => Action::Pause,
            "resume" => Action::Resume,
            "update" => Action::Update,
            "leave" => Action::Leave,
            "about" => Action::About,
            "quit" => Action::Quit,
            "allow-router" => Action::AllowRouter,
            _ => return None,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    pub action: Action,
    pub label: String,
    pub enabled: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Model {
    pub score: Option<i64>,
    pub update_required: bool,
    pub update_available: bool,
    pub colour: Colour,
    pub tooltip: String,
    pub items: Vec<Item>,
}

/// The state line while the machine refuses the probe to its router
/// (design/blocked-and-no-network.md). The device page says it as
/// "Blocked on this machine".
pub const ROUTER_REFUSED_STATE: &str = "Router blocked on this machine";

/// The menu's first line while the router probe is refused: on a Mac the
/// permission that fixes it, elsewhere the firewall that usually causes it.
pub fn router_refused_line(mac: bool) -> &'static str {
    if mac {
        "Needs permission to see your router"
    } else {
        "A firewall on this computer blocks the router"
    }
}

/// The notice once the refusal has held fifteen minutes
/// (`crate::blocked_notice`), `(summary, body)`.
pub fn router_refused_notice(mac: bool) -> (&'static str, &'static str) {
    if mac {
        (
            "Can't see your router",
            "macOS is not letting this app reach your router, so Wi-Fi and internet can't be told apart. Choose Allow router access in its menu.",
        )
    } else {
        (
            "Can't see your router",
            "Something on this computer, usually a firewall, blocks the probe to your router, so Wi-Fi and internet can't be told apart.",
        )
    }
}

/// The notice once this computer has refused every probe to the internet
/// for fifteen minutes (`crate::blocked_notice`), `(summary, body)`.
pub fn internet_refused_notice() -> (&'static str, &'static str) {
    (
        "Can't measure your internet",
        "Something on this computer, usually a firewall, blocks the probes to the internet, so no score is given. Allow this app there.",
    )
}

/// The confirmation behind "Allow router access…", `(title, message)`.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn allow_router_dialog(brand: &str) -> (String, String) {
    (
        "Allow router access".into(),
        format!(
            "macOS is not letting {brand} reach your router, so it can't tell your Wi-Fi from your internet or judge outages here.\n\nReopen {brand} and click Allow when macOS asks. If macOS doesn't ask, open the Local Network settings and turn {brand} on there."
        ),
    )
}

/// What the state line says, in the reference's words.
pub fn state_text(s: &Snapshot) -> String {
    if s.paused {
        return "Paused".into();
    }
    if s.internet_silent_unjudged {
        return verdict::spec().sentences_short.wan_outage_unknown.clone();
    }
    if s.router_blocked.is_some() {
        return ROUTER_REFUSED_STATE.into();
    }
    match s.state.as_str() {
        "captive" => verdict::spec().sentences_short.captive.clone(),
        "local-down" => "Router unreachable".into(),
        "wan-down" => "No internet".into(),
        "tunnel-down" => hopsense_core::vpn::strings()
            .strings
            .state_tunnel_down
            .clone(),
        "no-route" => "No network".into(),
        "" => "Starting".into(),
        _ if s.lookups_failing_since.is_some() => match &s.lookups_cause {
            Some(f) => f.short(),
            None => verdict::spec().sentences_short.lookups_failing.clone(),
        },
        // Not "OK" over a leg this computer will not let anyone measure.
        _ if s.internet_blocked.is_some() => {
            verdict::spec().sentences_short.internet_blocked.clone()
        }
        // Nor while part of the internet does not answer.
        _ if s.part_unreachable_since.is_some() => {
            verdict::spec().sentences_short.part_unreachable.clone()
        }
        _ => match s.pressure.as_deref() {
            Some("congested") => "Congested".into(),
            // The line under load (`pressure`), not this computer: "This
            // computer is busy" is the tray's Busy case (2026-10-04).
            Some("busy") => "Line loaded".into(),
            _ => "OK".into(),
        },
    }
}

/// The first frame's snapshot: whatever the loop has published so far,
/// with the enrolment details read from the store so the menu is built
/// right rather than right-after-one-second. Everything measured stays as
/// published; only what the store already knows is filled in.
pub fn seed_snapshot(mut s: Snapshot, state_dir: &std::path::Path) -> Snapshot {
    use hopsense_core::identity::Identity;
    use hopsense_core::store::Store;
    if s.enrolled {
        return s;
    }
    // `load`, not `load_or_create`: minting an identity is the measurement
    // loop's job and nobody else's. This ran on the tray's thread while the
    // loop was starting on its own, both created the key with `create_new`,
    // and on a brand-new state directory the loser killed the agent with
    // `cannot start: File exists (os error 17)` — on the first launch after
    // an install, and never again (found 2026-09-09).
    if let Ok(Some(identity)) = Identity::load(state_dir) {
        s.enrolled = identity.enrolled();
        s.device_id = identity.device_id.clone();
        s.sink = identity.sink_url.clone();
    }
    // Where updates come from, as the loop will say it: the sink, or with
    // no account the brand's update origin.
    let brand_updates = crate::config::brand().updates_origin();
    s.update_origin =
        crate::autoupdate::origin_for(s.enrolled, s.sink.as_deref(), brand_updates.as_deref())
            .map(str::to_string);
    // The store the same way, `open_existing` and never `open`: opening
    // creates the database, its schema and its journal, and when both did
    // it on a new folder the loop's open came back `database is locked`
    // and stopped the agent (2026-10-18). A reader only ever makes it wait.
    if let Ok(store) = Store::open_existing(&state_dir.join("history.db")) {
        let get = |k: &str| store.meta_get(k).ok().flatten().filter(|v| !v.is_empty());
        // The loop's snapshot holds it to the launch policy; so does this
        // first frame, or the item is live for a tick on an address the
        // click would refuse.
        s.dashboard_url = crate::weblaunch::allowed(
            hopsense_core::weburl::Target::Dashboard,
            get(crate::daemon::META_DASHBOARD_URL),
            s.sink.as_deref(),
        );
        s.tenant = get(crate::daemon::META_TENANT);
    }
    s
}

/// How old a snapshot may be before the mark says it has nothing: the
/// reference's staleness window on the bar.
pub const STALE_AFTER_S: f64 = 5.0;

/// What the tray draws for this snapshot: the arc gauge's state, plus the
/// update dot. `now` is the wall clock, so a snapshot that stopped being
/// published shows as idle rather than freezing on its last number.
pub fn mark_of(s: &Snapshot, now: f64) -> Mark {
    let stale = s.t > 0.0 && now - s.t > STALE_AFTER_S;
    // A leg confirmed down, or no network at all. With no network nothing
    // is sent, so the live window (`has_data`) empties half a minute in;
    // the state still says what to draw.
    let down = matches!(
        s.state.as_str(),
        "local-down" | "wan-down" | "tunnel-down" | "no-route"
    );
    let state = if s.paused {
        IconState::Paused
    } else if !(s.has_data || down) || stale {
        // An agent with no account scores too (decided 2026-12-25): its
        // history is read here, in the details window and by the local
        // interface, so a score measured is a score shown.
        IconState::Idle
    } else if s.state == "captive" {
        // A sign-in page answering for the internet: the index is withheld
        // (the figures are the page's), and the mark is the amber ring and
        // dot, as for failing lookups — a gate, not a fault
        // (design/sign-in-pages.md).
        IconState::Lookups
    } else if s.lookups_failing_since.is_some() && s.state == "ok" {
        // The index stands (it is the model's, and closed), but a healthy
        // arc beside websites that will not open is the complaint the
        // lookup watch exists for (2026-09-14). Amber, as Nexthop draws it
        // (2026-09-15): worth a look, not the outage cross.
        IconState::Lookups
    } else if s.part_unreachable_since.is_some() && s.state == "ok" {
        // Part of the internet not answering: a green arc beside it is the
        // "fine" this state exists to replace. Amber, as for failing names.
        IconState::Lookups
    } else {
        match s.index {
            Some(i) => IconState::Scored(i),
            // Withheld while a leg is confirmed down, or nothing to score.
            None if down => IconState::Outage,
            None => IconState::Idle,
        }
    };
    Mark {
        state,
        update: s
            .update
            .as_ref()
            .is_some_and(|u| u.available(AGENT_VERSION))
            || s.too_old,
    }
}

pub fn colour_of(s: &Snapshot) -> Colour {
    if s.paused {
        return Colour::NoData;
    }
    // An enrolled agent is grey until its first upload, so a connection
    // that never reached its service does not look healthy. One with no
    // account is judged by what it measures (decided 2026-12-25): its own
    // history is read on this computer.
    if s.enrolled && s.last_upload_ts.is_none() {
        return Colour::NoData;
    }
    // Nothing about the connection can be judged while the router probe
    // is refused: grey, never a green that was not measured.
    if s.router_blocked.is_some() || s.internet_silent_unjudged {
        return Colour::NoData;
    }
    match s.state.as_str() {
        "local-down" | "wan-down" | "tunnel-down" => Colour::Outage,
        "no-route" | "" => Colour::NoData,
        // A sign-in page is a gate, not a fault: amber, as for failing names.
        "captive" => Colour::Degraded,
        _ if s.lookups_failing_since.is_some() => Colour::Degraded,
        // Grey, as for a refused router: never a green nothing measured.
        _ if s.internet_blocked.is_some() => Colour::NoData,
        _ if s.part_unreachable_since.is_some() => Colour::Degraded,
        _ => {
            if s.pressure.as_deref() == Some("congested") || s.revoked || s.too_old {
                Colour::Degraded
            } else {
                Colour::Ok
            }
        }
    }
}

/// A figure that is not measured, or was withheld: the reference's em
/// dash, never a zero and never an invented number.
pub const NONE: &str = "\u{2014}";

/// A latency in milliseconds as the tray writes it: one decimal under
/// 10 ms, whole numbers above, an em dash when there is none.
fn ms(v: Option<f64>) -> String {
    match v {
        Some(v) if v < 10.0 => format!("{v:.1}"),
        Some(v) => format!("{:.0}", v),
        None => NONE.into(),
    }
}

/// The round trip as the panel's header writes it (`types.ts`'s `ms`): one
/// decimal under 100 ms, so the tray and the window say the same figure to
/// the digit ("10.5 ms", where the hop lines' rule says "10 ms").
fn ms_as_panel(v: Option<f64>) -> String {
    match v {
        Some(v) if v < 100.0 => format!("{v:.1}"),
        Some(v) => format!("{:.0}", v),
        None => NONE.into(),
    }
}

/// How long ago, in the words the tray uses. Under a minute is "just now".
fn ago(seconds: f64) -> String {
    let s = seconds.max(0.0) as i64;
    if s < 60 {
        "just now".into()
    } else if s < 3600 {
        format!("{} min ago", s / 60)
    } else if s < 86400 {
        format!("{} h ago", s / 3600)
    } else {
        format!("{} d ago", s / 86400)
    }
}

/// Line 1: the product's answer, in the menu's short form
/// (`spec/verdict.json`). The index is not repeated here: the icon is the
/// gauge, and on macOS the bar title carries the number.
pub fn experience_line(s: &Snapshot) -> String {
    if s.router_blocked.is_some() && !s.paused && !s.internet_silent_unjudged {
        return router_refused_line(cfg!(target_os = "macos")).into();
    }
    verdict::verdict_short(s)
}

/// The same verdict as a full sentence, for a surface with room for one.
/// `experience_line` is budgeted to the menu's 23 characters, which buys
/// brevity by dropping words the sentence needs: "Your Wi-Fi is slow"
/// against "Your Wi-Fi is the problem", where *slow* reads as throughput
/// beside a path showing a healthy Wi-Fi latency (2026-09-22).
///
/// Carries `spec/vpn.json`'s band suffix already, as the tooltip's first
/// line does, so nothing downstream appends it a second time.
pub fn experience_sentence(s: &Snapshot) -> String {
    if s.router_blocked.is_some() && !s.paused && !s.internet_silent_unjudged {
        return router_refused_line(cfg!(target_os = "macos")).into();
    }
    verdict::verdict_line(s)
}

/// The path as the tooltip carries it: one line, node by node, with room
/// for the names. The menu shows the same hops one per line instead
/// (`verdict::route_lines`), because a menu is narrow.
pub fn path_line(s: &Snapshot) -> String {
    if let Some(v) = s.vpn.as_ref().filter(|_| s.legs.vpn) {
        // Drawing B: the router, then the VPN, then a dotted hop to the
        // internet that carries no figure, because nothing measures it apart
        // from the tunnel.
        let near = if s.legs.tether {
            "Phone hotspot"
        } else {
            "Router"
        };
        let title = &hopsense_core::vpn::strings().strings.node_vpn_title;
        return format!(
            "You \u{2192}{}\u{2192} {near} \u{2192}{}\u{2192} {title} {} \u{b7}\u{b7}\u{b7} Internet",
            ms(s.legs.local_ms),
            ms(s.legs.internet_ms),
            v.iface
        );
    }
    if s.legs.tether {
        // The phone is the stop, and past it is one leg: its mobile network
        // and the internet behind, which nothing here can split.
        return format!(
            "You \u{2192}{}\u{2192} Phone hotspot \u{2192}{}\u{2192} Internet",
            ms(s.legs.local_ms),
            ms(s.legs.internet_ms)
        );
    }
    let mut line = format!("You \u{2192}{}\u{2192} Router", ms(s.legs.local_ms));
    if s.legs.isp_ms.is_some() {
        line.push_str(&format!(" \u{2192}{}\u{2192} ISP", ms(s.legs.isp_ms)));
    }
    line.push_str(&format!(
        " \u{2192}{}\u{2192} Internet",
        ms(s.legs.internet_ms)
    ));
    line
}

/// The internet's round trip with the loss, and the pressure suffix only
/// when the link is not clear. The round trip is the panel header's figure,
/// the internet leg's median over the live window (`legs.total_ms`) in its
/// own format (`ms_as_panel`), since
/// 2026-10-13 (decided that day); the line showed the Lag fold until then, a
/// figure nothing else on screen added up to.
///
/// `wide` keeps the whole line, for a menu its host draws as wide as its
/// widest row (`Caps::wide_menu`) and for the tooltip. Elsewhere it is held
/// to the menu's budget: the loss term goes rather than the line being
/// truncated, then the pressure. Pressure is the news; the loss is still
/// in the panel.
pub fn round_trip_line(s: &Snapshot, wide: bool) -> String {
    let rt = format!("{} ms", ms_as_panel(s.legs.total_ms));
    let loss = match s.loss {
        Some(l) => format!("{:.1}%", l * 100.0),
        None => NONE.into(),
    };
    let pressure = match s.pressure.as_deref() {
        Some("busy") => " \u{b7} busy",
        Some("congested") => " \u{b7} congested",
        _ => "",
    };
    let full = format!("Round trip {rt} \u{b7} loss {loss}{pressure}");
    if wide || full.chars().count() <= budget() {
        return full;
    }
    let without_loss = format!("Round trip {rt}{pressure}");
    if without_loss.chars().count() <= budget() {
        return without_loss;
    }
    format!("Round trip {rt}")
}

/// The menu's width budget, from the spec.
pub fn budget() -> usize {
    verdict::spec().menu_budget.max_chars
}

/// The speed as the tooltip says it, with the arrows and the words.
///
/// The tooltip is the only tray surface that carries it. The menu had a
/// short form of its own ("288 / 61 Mbps · 33m") until 2026-09-14, when
/// the macOS menu was decided for every platform with the speed
/// results taken out of it `[D]`. The panel and the report still show
/// the checks.
///
/// A Speed with no figure because the newest check failed says how, in
/// `spec/check-failures.json`'s words, as the panel and the device page do;
/// it said "no check yet" over a refused check until 2026-10-12. Paused
/// checks outrank it: none will run until the connection changes.
pub fn speed_long(s: &Snapshot) -> String {
    let paused = &verdict::spec().checks_paused;
    let (Some(down), Some(at)) = (s.speed.down_mbps, s.speed.at) else {
        if s.checks_paused {
            return if s.legs.tether {
                paused.tether.clone()
            } else {
                paused.metered.clone()
            };
        }
        let why = s
            .speed_failure
            .as_deref()
            .and_then(hopsense_core::content::failure_words)
            .unwrap_or_else(|| "no check yet".into());
        return format!("Speed {NONE} \u{b7} {why}");
    };
    let up = match s.speed.up_mbps {
        Some(u) => format!("{u:.0}"),
        None => NONE.into(),
    };
    let mut line = format!(
        "Speed {down:.0} \u{2193} / {up} \u{2191} Mbps \u{b7} {}",
        ago(s.t - at)
    );
    if !s.speed.scored {
        line.push_str(" \u{b7} unconfirmed");
    }
    // Speed through a VPN is the tunnel's own checks (keyed by network and
    // tunnel), and says so.
    if s.legs.vpn {
        line.push_str(&hopsense_core::vpn::strings().strings.band_suffix);
    }
    line
}

/// This computer's own traffic while it is busy: the tooltip's line
/// (design/own-traffic.md). It names only the directions
/// that are busy, says "most of your line" only against a measured line,
/// and always says this computer: the agent sees no other device, so it
/// never speaks for the household. On a phone hotspot the line is the
/// phone's connection.
pub fn own_traffic_line(s: &Snapshot) -> Option<String> {
    use crate::own_traffic::Level;
    use hopsense_core::figures::quote;
    let o = s.own.filter(|o| o.busy())?;
    let w = &verdict::spec().own_traffic;
    let mut rates = Vec::new();
    if o.down_busy {
        rates.push(w.down.replace("{mbps}", &quote(o.down_mbps)));
    }
    if o.up_busy {
        rates.push(w.up.replace("{mbps}", &quote(o.up_mbps)));
    }
    let rates = rates.join(", ");
    Some(if o.level == Level::Most {
        let most = if s.legs.tether {
            &w.most_tether
        } else {
            &w.most
        };
        w.tooltip_most
            .replace("{rates}", &rates)
            .replace("{most}", most)
    } else {
        w.tooltip.replace("{rates}", &rates)
    })
}

/// The hour's blocks and the caption that describes them.
///
/// Only the blocks reach the menu. The caption moved to the tooltip on
/// 2026-09-10, for two reasons. The menu was one row taller than
/// the host will draw without a scrollbar, and this was the row worth
/// losing: on a quiet hour it says "last hour", a label under a sparkline
/// that plainly covers recent time, and on an eventful one it repeats what
/// the verdict row two lines above has already said in better words.
///
/// And its long form never fitted. `caption_with_event` produces things
/// like "last hour · 3 outages at 11:04", which is 30 characters against a
/// 23-character budget, so the host truncated it — the one thing the spec
/// says must never happen to a label of ours. The width sweep missed it
/// because no state in it had an eventful hour. The tooltip has no budget,
/// so the words are all still there, in full.
pub fn spark_lines(s: &Snapshot) -> (String, String) {
    (
        verdict::sparkline(&s.hour),
        verdict::spark_caption(
            s.hour_drops,
            s.hour_outages,
            s.hour_first_event.map(|at| (at, s.tz_offset_s)),
        ),
    )
}

/// The menu's and the tooltip's line while a content check runs.
pub const CHECKING_LINE: &str = "Checking speed\u{2026}";

/// The live lines, in order: the verdict, then one line per hop, the round
/// trip and the hour. Every one of them fits the menu's width; the tooltip
/// carries the long forms, the caption and the speed.
pub fn info_lines(s: &Snapshot, wide: bool) -> Vec<(Action, String)> {
    let (blocks, _caption) = spark_lines(s);
    let hops = verdict::route_lines(s);
    let mut out = vec![(Action::Experience, experience_line(s))];
    if let Some(u) = &s.updated {
        out.push((Action::Updated, u.clone()));
    }
    if s.checking {
        out.push((Action::Checking, CHECKING_LINE.into()));
    }
    // Two hops without an edge instrument, three with one.
    let actions: &[Action] = if hops.len() == 3 {
        &[Action::HopNear, Action::HopIsp, Action::HopInternet]
    } else {
        &[Action::HopNear, Action::HopInternet]
    };
    for (action, label) in actions.iter().zip(hops) {
        out.push((*action, label));
    }
    out.push((Action::RoundTrip, round_trip_line(s, wide)));
    out.push((Action::Spark, blocks));
    out
}

/// What the macOS menu bar carries beside the icon: the index once there
/// is one, and the brand's initial until then. Windows ignores titles, and
/// a StatusNotifierItem has no room for one, so both carry the index in
/// the tooltip instead.
///
/// Never empty. An item with an empty title and an icon that failed to
/// draw is invisible, and a menu-bar agent nobody can see is a menu-bar
/// agent that is not running as far as the user is concerned. The initial
/// is one character, which is what the menu bar has room for.
#[cfg_attr(all(target_os = "linux", feature = "tray-linux"), allow(dead_code))]
pub fn title(s: &Snapshot, brand: &str) -> String {
    match s.index {
        Some(i) if !s.paused => i.to_string(),
        _ => brand
            .chars()
            .find(|c| c.is_alphanumeric())
            .map(|c| c.to_uppercase().to_string())
            .unwrap_or_else(|| "\u{25cf}".to_string()),
    }
}

/// Whether this build can put an enrolment dialog on screen.
///
/// macOS only, and that is a decision rather than an oversight. On macOS
/// AppKit hands us a modal prompt with a text field for almost nothing,
/// and a Mac subscriber has no other way in: the app is dragged out of a
/// disk image, and nothing ever asks them for a code. Windows enrols
/// through the installer's own wizard page, and Win32 has no stock input
/// box — a dialog there is a hand-built window class and message loop,
/// which is not a cheap thing to add for a path the wizard already
/// covers. Since 2026-10-24 a Windows or Linux computer installed without
/// a link connects later from the panel's own Connect, which the menu's
/// item opens (`Caps::panel`); `hopsense-agent enrol` is still there.
pub const ENROL_DIALOG: bool = cfg!(target_os = "macos");

/// Whether this build can ask "are you sure?" in a dialog of its own.
///
/// Wider than [`ENROL_DIALOG`], because a question with two buttons is not
/// a text field: Windows has `MessageBoxW` and macOS an `NSAlert`. The
/// Linux tray has neither without a toolkit it does not carry, and sends
/// the person to the panel's confirmation instead.
pub const CONFIRM_DIALOG: bool = cfg!(any(windows, target_os = "macos"));

/// What this build and this install can actually do, so the menu offers
/// exactly what will work.
///
/// A value rather than a `cfg!` or a filesystem probe inside [`model`],
/// for the reason `enrol_item` already took a parameter: every rule about
/// which items appear is then testable on every platform, including the
/// Linux machine most of this is written on, and a test's menu does not
/// change shape depending on the laptop it runs on. That was the quiet
/// fault in the old index assertions — `m.items[8]` meant a different item
/// on a Mac — and it is fixed by making the capabilities an input.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Caps {
    /// The menu leads with a Score row (the ring gauge beside it) and puts
    /// a pending update at the top. The macOS shape since 0.1.8, and every
    /// tray's since 2026-09-14, when the Mac's menu was decided for
    /// Windows and Linux too `[D]`. Still an input rather than always on:
    /// `Caps::NONE` leaves the row out, so a test about the live lines
    /// reads them from the top of the menu.
    pub rich_menu: bool,
    /// This build can install an update itself (`update::available`): the
    /// macOS updater is installed and carries a verification key, or on
    /// Linux `linuxupdate::installable`.
    pub updater: bool,
    /// This build can put an enrolment dialog on screen ([`ENROL_DIALOG`]).
    pub enrol_dialog: bool,
    /// This build can ask a yes-or-no question in a dialog of its own
    /// ([`CONFIRM_DIALOG`]): what "Leave this service" confirms with. Where
    /// it cannot, the item opens the panel's confirmation instead, and
    /// where there is neither there is no item (the CLI still leaves).
    pub confirm_dialog: bool,
    /// A panel binary is installed beside this agent **and** this machine
    /// can draw its window (`panel::available`). Both halves matter: on
    /// Windows 10 without the WebView2 runtime the binary is installed and
    /// would open nothing, and an item that does nothing is the defect.
    pub panel: bool,
    /// About opens something when it is clicked (a message box, on
    /// Windows). Where it does not, there is no About row at all and the
    /// version rides on the Quit row instead.
    ///
    /// A capability rather than a `cfg!(windows)` inside `model`, for the
    /// reason the tests beside it already give about the other two: an
    /// input can be asserted from any machine, and a `cfg!` can only ever
    /// be tested on the platform that happens to be running. Five tests
    /// described the non-Windows menu and passed on Linux for a day while
    /// failing on Windows (2026-09-10).
    pub about_window: bool,
    /// The platform decides per app whether it may reach the local network
    /// (macOS), so a refused router probe has a fix the menu can offer.
    pub local_network: bool,
    /// The host draws the menu as wide as its widest row, so a line may run
    /// past the budget: macOS's menu (a screenshot, 2026-10-13) and a
    /// Win32 popup menu. Omarchy's shell draws a fixed 232 px and cuts a
    /// longer label (`Tray.qml`'s `fittedContentWidth(Style.space(232))`,
    /// `Text.ElideRight`), which is what the budget is for. Only the round
    /// trip line uses it (`round_trip_line`).
    pub wide_menu: bool,
}

impl Caps {
    /// What the running agent can do, asked once when the tray is built.
    ///
    /// Once, not per refresh: the compiled-in answer cannot change, the
    /// binary beside us cannot appear without an installer having replaced
    /// a running install, and the WebView2 runtime arriving from Windows
    /// Update is picked up at the agent's next start — which is the next
    /// logon at the latest.
    pub fn detect() -> Caps {
        Caps {
            // Every tray backend: macOS, Windows and the Linux
            // StatusNotifierItem. The pictures beside the rows come from
            // `row_icon` on all three; only the bold, coloured Score title
            // is macOS's own (`platform::mac_menu`), because a Win32 menu
            // label and a DBusMenu label are plain text.
            rich_menu: true,
            updater: update::available(),
            enrol_dialog: ENROL_DIALOG,
            confirm_dialog: CONFIRM_DIALOG,
            panel: panel::available(),
            about_window: cfg!(windows),
            local_network: cfg!(target_os = "macos"),
            wide_menu: cfg!(any(windows, target_os = "macos")),
        }
    }
    /// A build that can do none of these. What the daemon uses for the tooltip,
    /// which no capability changes, and what a test names when it wants
    /// the plainest menu.
    pub const NONE: Caps = Caps {
        rich_menu: false,
        updater: false,
        enrol_dialog: false,
        confirm_dialog: false,
        panel: false,
        about_window: false,
        local_network: false,
        wide_menu: false,
    };
    /// Every dialog and the panel, for the tests that have to see every item
    /// at once.
    #[cfg(test)]
    pub const ALL: Caps = Caps {
        rich_menu: false,
        updater: false,
        enrol_dialog: true,
        confirm_dialog: true,
        panel: true,
        about_window: false,
        local_network: true,
        wide_menu: false,
    };
    /// What Windows builds: About is a real action there, so it keeps its
    /// own row and the version does not ride on Quit. Named so the shape
    /// can be asserted from a Linux machine, which is the whole point of
    /// it being an input.
    #[cfg(test)]
    pub const WINDOWS: Caps = Caps {
        rich_menu: true,
        updater: false,
        enrol_dialog: false,
        confirm_dialog: true,
        panel: true,
        about_window: true,
        local_network: false,
        wide_menu: true,
    };
    /// What macOS builds with its updater installed and a panel beside it.
    #[cfg(test)]
    pub const MAC: Caps = Caps {
        rich_menu: true,
        updater: true,
        enrol_dialog: true,
        confirm_dialog: true,
        panel: true,
        about_window: false,
        local_network: true,
        wide_menu: true,
    };
    /// What the Linux tray builds with a panel beside it: no updater, no
    /// enrolment dialog, no About window.
    #[cfg(test)]
    pub const LINUX: Caps = Caps {
        rich_menu: true,
        updater: false,
        enrol_dialog: false,
        confirm_dialog: false,
        panel: true,
        about_window: false,
        local_network: false,
        wide_menu: false,
    };
}

/// The panel item, or `None` when there is no panel to open.
///
/// One condition, and it is about this machine rather than this build: a
/// panel binary beside the agent. The tray design page's Option D is the
/// window this opens, and the read-only lines above it in the menu
/// are the same figures cramped into a menu — so the item says what the
/// person gets, not what we call it.
///
/// The label is "Show details" rather than "Open panel" for two reasons.
/// "Panel" is our word for it and not a subscriber's; and the menu already
/// has "Open dashboard", which goes somewhere else entirely — the
/// provider's page, in a browser, over a network that may be the thing
/// that is broken. Two items starting with "Open" would read as two routes
/// to one place.
pub fn panel_item(available: bool) -> Option<Item> {
    if !available {
        return None;
    }
    Some(Item {
        action: Action::Panel,
        // No ellipsis: an ellipsis of ours would be mistaken for the
        // host's truncation, which is the rule the width test enforces.
        label: "Show details".into(),
        enabled: true,
    })
}

/// The enrolment item, or `None` when there should not be one.
///
/// Two conditions, both of them real: the agent must be unenrolled (an
/// enrolled one has nothing to do with a code, and offering the item
/// would invite somebody to strand their own history), and this build
/// must have somewhere to take the code: a dialog, or since 2026-10-24
/// the panel's Connect for the menu. `available` is a parameter rather
/// than a `cfg!` inside so the rule can be tested on every platform,
/// including the Linux machine most of this is written on.
pub fn enrol_item(s: &Snapshot, available: bool) -> Option<Item> {
    if s.enrolled || !available {
        return None;
    }
    Some(Item {
        action: Action::Enrol,
        // No ellipsis: an ellipsis of ours would be mistaken for the
        // host's truncation, which is the rule the width test enforces.
        label: "Enter link or code".into(),
        enabled: true,
    })
}

/// What opening the app shows, by the menu's own two items: the
/// enrolment dialog while there is something to enrol ([`enrol_item`]),
/// else the details window ([`panel_item`]), else nothing. On a Mac the app
/// lives in the menu bar alone, and a person who opened it saw nothing
/// happen (until 2026-10-16). Linux opens
/// its window through `hopsense-agent open` instead (`launcher.rs`).
#[cfg_attr(target_os = "linux", allow(dead_code))]
pub fn opened_action(s: &Snapshot, caps: Caps) -> Option<Action> {
    enrol_item(s, caps.enrol_dialog)
        .or_else(|| panel_item(caps.panel))
        .map(|item| item.action)
}

/// Whether the tray offers "Leave this service": only where it can ask in
/// a dialog of its own (Windows, macOS). The Linux tray has none and used
/// to open the panel at its confirmation; since 2026-10-12 Leave is only in
/// the panel's Settings there, which asks the same question, and the menu
/// is a row shorter under the 420 px Omarchy's shell draws a tray menu in
/// (decided 2026-10-12).
pub fn leave_in_menu(caps: Caps) -> bool {
    caps.confirm_dialog
}

/// The leave item, or `None`: only for an enrolled computer, and only where
/// the tray can ask first ([`leave_in_menu`]). Greyed while a leave is
/// under way. No ellipsis, for the width rule's reason, though it opens a
/// question.
pub fn leave_item(s: &Snapshot, caps: Caps) -> Option<Item> {
    if !s.enrolled || !leave_in_menu(caps) {
        return None;
    }
    Some(Item {
        action: Action::Leave,
        label: "Leave this service".into(),
        enabled: !s.leaving,
    })
}

/// The confirmation's title and words: what stops, what stays, what it
/// takes to come back.
#[cfg_attr(target_os = "linux", allow(dead_code))]
pub fn leave_confirmation(s: &Snapshot) -> (String, String) {
    let service = s
        .tenant
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_string)
        .or_else(|| s.sink.as_deref().map(crate::enrol::host_of))
        .unwrap_or_else(|| "this service".into());
    (
        format!("Leave {service}?"),
        format!(
            "{service} will stop receiving measurements from this computer. \
             Local history stays on this computer. \
             To enrol again you will need a new enrolment link or code."
        ),
    )
}

pub fn model(s: &Snapshot, brand: &str, version: &str, caps: Caps) -> Model {
    // The hover surface: the state line, then the long forms of the live
    // lines. Every backend is handed it (`tray-icon` on Windows and macOS,
    // the StatusNotifierItem's ToolTip on Linux).
    let mut tooltip = format!("{brand} \u{b7} {}", state_text(s));
    if !s.enrolled {
        // A computer the sink removed says why, once and first: Windows
        // keeps a tooltip's first 128 characters, and this is the one
        // explanation of a removal nobody here asked for.
        let why = s
            .removed
            .as_ref()
            .map(hopsense_core::leave::Removal::note)
            .unwrap_or_else(|| "not enrolled".into());
        tooltip = format!("{brand}: {why}\n{tooltip}");
    }
    // No figure on this line since 2026-10-13: the round trip line below
    // says it whole, with its loss, and Windows keeps only the first 128
    // characters, which a second copy of it here pushed that line past on
    // a path with an ISP hop.
    if s.too_old {
        tooltip.push_str(" \u{b7} update required");
    } else if s.revoked {
        tooltip.push_str(" \u{b7} not accepted by the sink");
    } else if s.update.as_ref().is_some_and(|u| u.available(version)) {
        tooltip.push_str(" \u{b7} update available");
    }
    if let Some(u) = &s.unreachable {
        tooltip.push_str(" \u{b7} ");
        tooltip.push_str(u);
    }
    if s.enrolled {
        // The long forms live here: the whole sentence, the path with its
        // node names, the lag, the speed with its age, and who this is.
        let (_, caption) = spark_lines(s);
        // This computer's traffic straight after the sentence it explains:
        // Windows keeps the first 128 characters of a tooltip, and a line
        // at the end would never be shown there.
        let lines = [
            Some(verdict::verdict_line(s)),
            own_traffic_line(s),
            Some(path_line(s)),
            Some(round_trip_line(s, true)),
            Some(caption),
            Some(speed_long(s)),
        ];
        for line in lines.into_iter().flatten() {
            tooltip.push('\n');
            tooltip.push_str(&line);
        }
        if s.checking {
            tooltip.push('\n');
            tooltip.push_str(CHECKING_LINE);
        }
        if let (Some(t), Some(d)) = (&s.tenant, &s.device_id) {
            tooltip.push_str(&format!("\n{t} \u{b7} {}", short_id(d)));
        }
    }
    // "Updated to …" rides on the version's row at the bottom rather than
    // taking one of its own (2026-10-12): a day after every update it was
    // the row that pushed Quit out of Omarchy's 420 px tray menu.
    let mut items: Vec<Item> = info_lines(s, caps.wide_menu)
        .into_iter()
        .filter(|(action, _)| *action != Action::Updated)
        .map(|(action, label)| Item {
            action,
            label,
            enabled: false,
        })
        .collect();
    // The dialog on a Mac; elsewhere the panel's Connect (2026-10-24).
    if let Some(item) = enrol_item(s, caps.enrol_dialog || caps.panel) {
        items.push(item);
    }
    // The fix, first among the commands while it is needed.
    if caps.local_network && s.router_blocked.is_some() {
        items.push(Item {
            action: Action::AllowRouter,
            label: "Allow router access\u{2026}".into(),
            enabled: true,
        });
    }
    // First among the commands after enrolment, because the lines
    // directly above it are a cramped rendering of what it opens: the
    // shortest path from "these figures are too small to read" to the
    // window that draws them. Enrolment still comes first where it is
    // offered — until the agent is enrolled nothing else matters.
    if let Some(item) = panel_item(caps.panel) {
        items.push(item);
    }
    items.push(Item {
        action: Action::DownloadReport,
        // With a panel it opens the window at the download, to choose the
        // hours in; without one it saves the last hour at once.
        label: "Download a report".into(),
        // Always available: the file is built from this machine's own
        // history, so it works before enrolment and with no network.
        enabled: true,
    });
    let installs = update::can_install(caps.updater, s.update_origin.as_deref());
    // With no account there is no dashboard, so the row can never open
    // anything. On Omarchy's narrow menu (420 px, `Caps::wide_menu`) it
    // gives its place to the update row an official build with no account
    // now has (2026-12-24), so Quit stays on screen while a speed check
    // runs; wider menus keep it as they always have.
    if s.enrolled || caps.wide_menu || !installs {
        items.push(Item {
            action: Action::OpenDashboard,
            label: "Open dashboard".into(),
            enabled: s.dashboard_url.is_some(),
        });
    }
    if s.paused {
        items.push(Item {
            action: Action::Resume,
            label: "Resume".into(),
            enabled: true,
        });
    } else {
        items.push(Item {
            action: Action::Pause,
            label: "Pause 1 h".into(),
            enabled: true,
        });
    }
    if installs {
        let newer = s.update.as_ref().is_some_and(|u| u.available(version)) || s.too_old;
        items.push(Item {
            action: Action::Update,
            label: if s.too_old {
                "Update required"
            } else if newer {
                "Update and restart"
            } else {
                "Check for updates"
            }
            .into(),
            enabled: true,
        });
    } else if s.too_old || s.update.as_ref().is_some_and(|u| u.available(version)) {
        items.push(Item {
            action: Action::Update,
            // No ellipsis and no version: the version is in the
            // tooltip, and an ellipsis of ours would be mistaken for
            // the host's truncation.
            label: if s.too_old {
                "Update required".into()
            } else {
                "Update available".into()
            },
            enabled: s.update.as_ref().is_some_and(|u| u.download_url.is_some()),
        });
    }
    // Near the bottom, under everything a person does day to day and above
    // the way out of the app: leaving is rare, deliberate and asked about.
    if let Some(item) = leave_item(s, caps) {
        items.push(item);
    }
    // The version rides on the quit row rather than taking one of its own
    // (decided 2026-09-10): the menu was taller than the host will draw
    // without a scrollbar, and a disabled line whose only job is to state a
    // version is the cheapest row in it. A menu row is a label and not a
    // layout — there are no columns on any of the three platforms — so it
    // reads as one sentence rather than sitting at the right-hand edge.
    //
    // On Windows, where About opens a message box, the row stays: it is a
    // real action there, not an information line. The tenant and the device
    // id are in the tooltip and the report either way.
    // The same condition `enabled_for` uses in the platform layer.
    if caps.about_window {
        items.push(Item {
            action: Action::About,
            // "Updated to 0.1.64" says the version too, for its day.
            label: s
                .updated
                .clone()
                .unwrap_or_else(|| format!("{brand} {version}")),
            enabled: false,
        });
        items.push(Item {
            action: Action::Quit,
            label: "Quit".into(),
            enabled: true,
        });
    } else {
        items.push(Item {
            action: Action::Quit,
            // Just the number, bracketed. A menu row is one label on every
            // platform, so half of it cannot be dimmed: the old version row
            // read as quiet only because a DISABLED item is drawn dim, and
            // disabling this one would grey the word Quit and stop it being
            // clickable. Brackets subordinate what is left, and the brand is
            // dropped because the icon and the tooltip both already say
            // whose menu this is (decided 2026-09-10). For a day after an
            // update it says so: "Quit (0.1.64, updated)" (2026-10-12).
            label: if s.updated.is_some() {
                format!("Quit ({version}, updated)")
            } else {
                format!("Quit ({version})")
            },
            enabled: true,
        });
    }
    let score = if s.has_data && !s.paused {
        s.index
    } else {
        None
    };
    if s.too_old {
        items.insert(
            0,
            Item {
                action: Action::CompatibilityStatus,
                label: "Update to send results".into(),
                enabled: false,
            },
        );
    }
    if caps.rich_menu {
        if s.too_old || s.update.as_ref().is_some_and(|u| u.available(version)) {
            if let Some(at) = items.iter().position(|i| i.action == Action::Update) {
                let item = items.remove(at);
                items.insert(0, item);
            }
        }
        let label = match score {
            Some(value) => format!(
                "Score {value} · {}",
                hopsense_core::score::band(Some(value as f64))
            ),
            None if s.paused => "Score — paused".into(),
            None => "Score — waiting".into(),
        };
        items.insert(
            0,
            Item {
                action: Action::Score,
                label,
                enabled: caps.panel,
            },
        );
    }
    Model {
        score,
        update_required: s.too_old,
        update_available: s.update.as_ref().is_some_and(|u| u.available(version)),
        colour: colour_of(s),
        tooltip,
        items,
    }
}

/// Where the menu's rules go: `true` for each item that has a separator
/// directly above it.
///
/// Two rules. One under the verdict, above the first hop; one above the
/// commands. A promoted update row at the top is a command and does not
/// count as "the commands" for the second rule, or the rule would sit
/// under the Score row and none above Show details. One function for every
/// backend, because the Linux copy of this loop had lost that exception
/// and would have drawn the rule in the wrong place once Linux got the
/// Score row.
pub fn rules_above(items: &[Item]) -> Vec<bool> {
    let mut separated = false;
    items
        .iter()
        .map(|item| {
            let commands_start =
                !separated && item.action.is_command() && item.action != Action::Update;
            if commands_start {
                separated = true;
            }
            item.action == Action::HopNear || commands_start
        })
        .collect()
}

/// The picture beside a menu row: what it shows, not its pixels, so a
/// refresh can compare two of them and redraw only a row whose picture
/// changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowIcon {
    /// The ring gauge, the bar's own mark at menu size, in the palette of
    /// the menu it is drawn on (which is part of what it shows: a switch to
    /// a light menu redraws it).
    Gauge(Mark, Appearance),
    /// A filled dot in one colour.
    Dot([u8; 3]),
}

/// The size every row picture is drawn at, in device pixels. The Mac draws
/// a menu image at 16 points, so this is 2×; Windows' menu scales it to its
/// small-icon size; a StatusNotifierItem host decodes the PNG at the
/// size it lays the row out at (Omarchy's bar asks for 16 logical pixels
/// times the display's scale).
pub const ROW_ICON_PX: u32 = 32;

impl RowIcon {
    /// Straight-alpha RGBA, `ROW_ICON_PX` square: what `muda` takes, and
    /// what the Linux backend encodes as PNG. One drawing for all three.
    pub fn rgba(self) -> Vec<u8> {
        match self {
            RowIcon::Gauge(mark, on) => icon::render(mark, ROW_ICON_PX, on),
            RowIcon::Dot(rgb) => icon::dot(rgb, ROW_ICON_PX),
        }
    }
}

/// Which picture a row carries, on a menu drawn in `on`'s appearance.
///
/// The Score row carries the gauge in the band's colour (a ring with no
/// arc while there is no score), the hops one fixed colour each (green for
/// the near leg, amber for the ISP's, blue for the rest), and an update
/// row that matters is amber or red. Every
/// other row has none. Moved here from the macOS layer on 2026-09-14 so
/// Windows and Linux draw the same pictures from the same function.
pub fn row_icon(action: Action, m: &Model, on: Appearance) -> Option<RowIcon> {
    let palette = icon::palette(on);
    Some(match action {
        Action::Score => RowIcon::Gauge(
            Mark {
                state: m.score.map(IconState::Scored).unwrap_or(IconState::Idle),
                update: false,
            },
            on,
        ),
        Action::Update if m.update_required => RowIcon::Dot(palette.bad),
        Action::Update if m.update_available => RowIcon::Dot(palette.warn),
        Action::CompatibilityStatus => RowIcon::Dot(palette.bad),
        Action::HopNear => RowIcon::Dot(palette.ok),
        Action::HopIsp => RowIcon::Dot(palette.warn),
        Action::HopInternet => RowIcon::Dot(palette.accent),
        _ => return None,
    })
}

/// The row pictures of a whole menu, in item order.
pub fn row_icons(m: &Model, on: Appearance) -> Vec<Option<RowIcon>> {
    m.items.iter().map(|i| row_icon(i.action, m, on)).collect()
}

/// The About text: what a support conversation needs, nothing private.
pub fn about_text(s: &Snapshot, brand: &str, version: &str) -> String {
    let sink_host = s
        .sink
        .as_deref()
        .and_then(|u| u.split("://").nth(1))
        .map(|rest| {
            rest.split(['/', '?', '#'])
                .next()
                .unwrap_or(rest)
                .to_string()
        })
        .unwrap_or_else(|| "not enrolled".into());
    let device = s
        .device_id
        .as_deref()
        .map(short_id)
        .unwrap_or_else(|| "none".into());
    let tenant = s.tenant.clone().unwrap_or_else(|| "not enrolled".into());
    format!(
        "{brand} {version}\nprotocol {}, spec {}\n\nProvider: {tenant}\nSink: {sink_host}\nDevice: {device}",
        hopsense_core::PROTOCOL_VERSION,
        hopsense_core::SPEC_VERSION
    )
}

fn short_id(id: &str) -> String {
    let tail: String = id
        .chars()
        .rev()
        .take(6)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    format!("\u{2026}{tail}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control::{Legs, Speed};
    use crate::version::UpdateNotice;

    /// The tray fills its first frame from the store while the measurement
    /// loop opens it on a thread of its own. On a brand-new state folder
    /// both created the database, and now and then the loop lost with
    /// `cannot start: sqlite: database is locked`, which stops the agent:
    /// the first start of an arm64 build in a slow VM, 2026-10-18, the
    /// identity's race of 2026-09-09 again. The seed only reads.
    #[test]
    fn the_first_frame_never_takes_the_store_from_the_measurement_loop() {
        use hopsense_core::store::Store;
        for _ in 0..200 {
            let dir = tempfile::tempdir().unwrap();
            let state = dir.path().to_path_buf();
            let start = std::sync::Arc::new(std::sync::Barrier::new(2));
            let (go, seed_state) = (start.clone(), state.clone());
            let seed = std::thread::spawn(move || {
                go.wait();
                seed_snapshot(Snapshot::default(), &seed_state);
            });
            start.wait();
            let opened = Store::open(&state.join("history.db"));
            seed.join().unwrap();
            assert!(
                opened.is_ok(),
                "the loop lost its own store: {:?}",
                opened.err()
            );
        }
        // Nor does the seed make a database where there is none,
        let dir = tempfile::tempdir().unwrap();
        seed_snapshot(Snapshot::default(), dir.path());
        assert!(
            !dir.path().join("history.db").exists(),
            "the first frame created the store"
        );
        // and from one that is there it still reads what it knows.
        let store = Store::open(&dir.path().join("history.db")).unwrap();
        store
            .meta_set(crate::daemon::META_TENANT, "Example ISP")
            .unwrap();
        let seeded = seed_snapshot(Snapshot::default(), dir.path());
        assert_eq!(seeded.tenant.as_deref(), Some("Example ISP"));
    }

    #[test]
    fn the_mac_helper_can_check_before_a_notice_and_other_platforms_keep_download_labels() {
        let mut s = snap("ok");
        s.sink = Some("https://sink.example".into());
        s.update_origin = s.sink.clone();
        let mac = Caps {
            updater: true,
            ..PLAIN
        };
        assert_eq!(
            item_of(&model(&s, "Acme", "0.1.6", mac), Action::Update).label,
            "Check for updates"
        );
        assert!(!commands_of(&model(&s, "Acme", "0.1.6", PLAIN)).contains(&Action::Update));
        s.update = Some(UpdateNotice {
            latest: "0.1.7".into(),
            download_url: Some("https://sink.example/download".into()),
            ..Default::default()
        });
        assert_eq!(
            item_of(&model(&s, "Acme", "0.1.6", mac), Action::Update).label,
            "Update and restart"
        );
        assert_eq!(
            item_of(&model(&s, "Acme", "0.1.6", PLAIN), Action::Update).label,
            "Update available"
        );
        // No account and no update origin (a brand without one): nothing
        // to install from, so the download link, as before.
        s.enrolled = false;
        s.update_origin = None;
        assert_eq!(
            item_of(&model(&s, "Acme", "0.1.6", mac), Action::Update).label,
            "Update available"
        );
        // No account, and the brand's update origin (2026-12-24): the same
        // item an enrolled machine has, installing from the brand's feed.
        s.update_origin = Some("https://updates.example".into());
        assert_eq!(
            item_of(&model(&s, "Acme", "0.1.6", mac), Action::Update).label,
            "Update and restart"
        );
        s.update = None;
        assert_eq!(
            item_of(&model(&s, "Acme", "0.1.6", mac), Action::Update).label,
            "Check for updates"
        );
        assert!(!commands_of(&model(&s, "Acme", "0.1.6", PLAIN)).contains(&Action::Update));
    }

    fn snap(state: &str) -> Snapshot {
        Snapshot {
            t: 1_788_900_600.0,
            state: state.into(),
            hour: vec![
                crate::tray::verdict::Bucket {
                    worst_ms: Some(12.0)
                };
                20
            ],
            index: Some(94),
            band: Some("excellent".into()),
            has_data: true,
            legs: Legs {
                local_ms: Some(4.3),
                isp_ms: None,
                internet_ms: Some(7.7),
                total_ms: Some(12.0),
                wireless: true,
                tether: false,
                vpn: false,
                router_unprobed: false,
                local_p95: Some(4.3),
                isp_p95: None,
                internet_p95: Some(7.7),
            },
            loss: Some(0.0),
            speed: Speed {
                down_mbps: Some(234.9),
                up_mbps: Some(67.6),
                at: Some(1_788_899_880.0),
                scored: true,
                samples: 3,
                baseline_down: Some(260.0),
                score: Some(91.2),
            },
            enrolled: true,
            last_upload_ts: Some(1_788_900_000),
            tenant: Some("Example ISP".into()),
            dashboard_url: Some("https://sink.example/d/x".into()),
            device_id: Some("d_01ABCDEFGHIJ".into()),
            ..Snapshot::default()
        }
    }

    /// The plainest build: no enrolment dialog, no panel. Named rather
    /// than written out, because most of these tests are about the lines
    /// and not about the optional items.
    const PLAIN: Caps = Caps::NONE;

    #[test]
    fn mac_menu_leads_with_score_and_promotes_available_and_required_updates() {
        let caps = Caps {
            rich_menu: true,
            updater: true,
            panel: true,
            ..Caps::NONE
        };
        let mut s = snap("ok");
        s.sink = Some("https://sink.example".into());
        s.update_origin = s.sink.clone();
        s.update = Some(UpdateNotice {
            latest: "99.1.0".into(),
            ..Default::default()
        });
        let menu = model(&s, "HopSense", AGENT_VERSION, caps);
        assert_eq!(menu.items[0].action, Action::Score);
        assert_eq!(menu.items[1].action, Action::Update);
        assert!(menu.items[0].label.contains(&s.index.unwrap().to_string()));
        assert!(menu.update_available);
        s.too_old = true;
        s.update = None;
        let menu = model(&s, "HopSense", AGENT_VERSION, caps);
        assert_eq!(menu.items[1].label, "Update required");
        assert!(menu.items[1].enabled);
        assert!(menu.update_required);
        assert!(
            menu.items
                .iter()
                .any(|i| i.action == Action::CompatibilityStatus)
        );
        let plain = model(&s, "HopSense", AGENT_VERSION, Caps::NONE);
        assert_eq!(item_of(&plain, Action::Update).label, "Update required");
        assert!(
            menu.items
                .iter()
                .all(|i| i.label.chars().count() <= budget())
        );
    }

    /// The menu, in order.
    ///
    /// Every test that reaches for a particular item asserts this first.
    /// The order is the assertion: a menu whose items shift silently is
    /// how "Open dashboard" ended up permanently greyed for the life of a
    /// process, so `item_of` below is a *name for an index that has
    /// already been pinned*, and never a substitute for pinning it.
    fn actions_of(m: &Model) -> Vec<Action> {
        m.items.iter().map(|i| i.action).collect()
    }

    /// The item carrying an action, once the order has been asserted.
    fn item_of(m: &Model, a: Action) -> &Item {
        m.items
            .iter()
            .find(|i| i.action == a)
            .unwrap_or_else(|| panic!("{a:?} is not in the menu: {:?}", actions_of(m)))
    }

    /// The commands, in order: everything below the second separator.
    fn commands_of(m: &Model) -> Vec<Action> {
        m.items
            .iter()
            .filter(|i| i.action.is_command())
            .map(|i| i.action)
            .collect()
    }

    /// While the machine refuses the probe to its router (2026-09-18): the
    /// state line says so, the icon is grey rather than a green nobody
    /// measured, the first line asks for the permission, and a Mac's menu
    /// offers the fix first. Where the platform does not ask per app
    /// there is no item to offer.
    #[test]
    fn a_refused_router_asks_for_the_permission_instead_of_looking_well() {
        let well = snap("ok");
        assert_eq!(colour_of(&well), Colour::Ok);
        let mut s = well.clone();
        s.router_blocked = Some("No route to host (os error 65)".into());
        assert_eq!(state_text(&s), ROUTER_REFUSED_STATE);
        assert_eq!(colour_of(&s), Colour::NoData);
        assert_eq!(
            experience_line(&s),
            router_refused_line(cfg!(target_os = "macos"))
        );
        assert!(router_refused_line(true).contains("permission"));
        let mac = model(&s, "HopSense", "0.1.0", Caps::MAC);
        assert_eq!(
            commands_of(&mac)[0],
            Action::AllowRouter,
            "{:?}",
            commands_of(&mac)
        );
        assert!(item_of(&mac, Action::AllowRouter).enabled);
        let linux = model(&s, "HopSense", "0.1.0", Caps::LINUX);
        assert!(!commands_of(&linux).contains(&Action::AllowRouter));
        let calm = model(&well, "HopSense", "0.1.0", Caps::MAC);
        assert!(!commands_of(&calm).contains(&Action::AllowRouter));
        assert_eq!(
            Action::from_id(Action::AllowRouter.id()),
            Some(Action::AllowRouter)
        );
        let (title, message) = allow_router_dialog("Acme");
        assert_eq!(title, "Allow router access");
        assert!(
            message.contains("Reopen Acme") && message.contains("Local Network"),
            "{message}"
        );
        let (summary, body) = router_refused_notice(true);
        assert_eq!(summary, "Can't see your router");
        assert!(body.contains("Allow router access"), "{body}");
    }

    #[test]
    fn state_maps_to_colour_and_words() {
        assert_eq!(colour_of(&snap("ok")), Colour::Ok);
        assert_eq!(colour_of(&snap("local-down")), Colour::Outage);
        assert_eq!(colour_of(&snap("wan-down")), Colour::Outage);
        assert_eq!(colour_of(&snap("tunnel-down")), Colour::Outage);
        assert_eq!(colour_of(&snap("no-route")), Colour::NoData);
        assert_eq!(colour_of(&snap("")), Colour::NoData);
        let mut congested = snap("ok");
        congested.pressure = Some("congested".into());
        assert_eq!(colour_of(&congested), Colour::Degraded);
        assert_eq!(state_text(&congested), "Congested");
        let mut paused = snap("ok");
        paused.paused = true;
        assert_eq!(colour_of(&paused), Colour::NoData);
        assert_eq!(state_text(&paused), "Paused");
        // Names failing while both legs answer: every leg reads healthy and
        // the index stands, and none of the tray may look it.
        let mut lookups = snap("ok");
        lookups.lookups_failing_since = Some(1_788_900_300.0);
        // Amber, as Nexthop draws it (2026-09-15), not the outage colour.
        assert_eq!(colour_of(&lookups), Colour::Degraded);
        assert_eq!(state_text(&lookups), "Name lookups failing");
        assert_eq!(mark_of(&lookups, lookups.t).state, IconState::Lookups);
        assert_eq!(lookups.index, Some(94), "the index is not touched");
        assert_eq!(mark_of(&snap("ok"), lookups.t).state, IconState::Scored(94));
        // A sign-in page answering for the internet: the same amber mark (a
        // gate, not a fault), its own line, and the index withheld.
        let mut captive = snap("captive");
        captive.index = None;
        captive.captive_since = Some(1_788_900_300.0);
        assert_eq!(colour_of(&captive), Colour::Degraded);
        assert_eq!(state_text(&captive), "Sign-in required");
        assert_eq!(mark_of(&captive, captive.t).state, IconState::Lookups);
        assert_eq!(state_text(&snap("local-down")), "Router unreachable");
        assert_eq!(state_text(&snap("wan-down")), "No internet");
        assert_eq!(
            state_text(&snap("tunnel-down")),
            "VPN down \u{b7} router OK"
        );
    }

    #[test]
    fn menu_follows_the_snapshot() {
        let m = model(&snap("ok"), "HopSense", "0.1.0", PLAIN);
        assert!(m.tooltip.starts_with("HopSense \u{b7} OK\n"));
        assert_eq!(
            commands_of(&m),
            vec![
                Action::DownloadReport,
                Action::OpenDashboard,
                Action::Pause,
                Action::Quit
            ],
            "no update item without a notice"
        );
        assert!(item_of(&m, Action::OpenDashboard).enabled, "Open dashboard");
        // The version rides on the quit row where About is only an
        // information line, and keeps its own row where About opens a
        // window. Either way the version is on screen exactly once, and the
        // tenant and device id stay in the tooltip and the report. Both
        // shapes here, from either platform, because the difference is an
        // input and not a `cfg!`.
        assert_eq!(item_of(&m, Action::Quit).label, "Quit (0.1.0)");
        assert!(
            !actions_of(&m).contains(&Action::About),
            "no separate About row where it would only state a version"
        );
        let win = model(&snap("ok"), "HopSense", "0.1.0", Caps::WINDOWS);
        let about = item_of(&win, Action::About);
        assert_eq!(about.label, "HopSense 0.1.0");
        assert!(!about.enabled, "the model keeps it an information line");
        assert_eq!(item_of(&win, Action::Quit).label, "Quit");
        assert_eq!(
            commands_of(&win)
                .iter()
                .rev()
                .take(2)
                .copied()
                .collect::<Vec<_>>(),
            vec![Action::Quit, Action::About],
            "About sits directly above Quit, so the version is the last thing read"
        );

        let mut s = snap("ok");
        s.paused = true;
        s.update = Some(UpdateNotice {
            latest: "0.2.0".into(),
            download_url: Some("https://sink.example/dl".into()),
            ..UpdateNotice::default()
        });
        let m = model(&s, "Acme", "0.1.0", PLAIN);
        assert_eq!(
            commands_of(&m),
            vec![
                Action::DownloadReport,
                Action::OpenDashboard,
                Action::Resume,
                Action::Update,
                Action::Quit
            ]
        );
        assert_eq!(item_of(&m, Action::Update).label, "Update available");
        assert!(
            m.tooltip
                .starts_with("Acme \u{b7} Paused \u{b7} update available\n"),
            "{}",
            m.tooltip
        );

        let mut s = snap("ok");
        s.too_old = true;
        s.update = Some(UpdateNotice {
            latest: "0.2.0".into(),
            ..UpdateNotice::default()
        });
        let m = model(&s, "HopSense", "0.1.0", PLAIN);
        assert_eq!(colour_of(&s), Colour::Degraded);
        assert!(
            m.tooltip.contains("\u{b7} update required\n"),
            "the state line ends with it, the live lines follow: {}",
            m.tooltip
        );
        let upd = item_of(&m, Action::Update);
        assert_eq!(upd.label, "Update required", "no version, no ellipsis");
        assert!(!upd.enabled, "no download URL, nothing to open");

        let mut s = snap("ok");
        s.dashboard_url = None;
        s.tenant = None;
        s.device_id = None;
        let m = model(&s, "HopSense", "0.1.0", PLAIN);
        assert!(
            !item_of(&m, Action::OpenDashboard).enabled,
            "no dashboard without a URL"
        );
        assert_eq!(
            m.items[0].label, "Your connection is fine",
            "still enrolled: only the dashboard link is missing"
        );
        for a in [
            Action::OpenDashboard,
            Action::Pause,
            Action::Resume,
            Action::Update,
            Action::Quit,
        ] {
            assert_eq!(Action::from_id(a.id()), Some(a));
        }
        assert_eq!(Action::from_id("nope"), None);
    }

    /// Every state the model can be in, for the width sweep. Not a
    /// sample: each is a case the tray really renders.
    fn every_state() -> Vec<(String, Snapshot)> {
        let mut out: Vec<(String, Snapshot)> = Vec::new();
        let base = snap("ok");
        out.push(("healthy".into(), base.clone()));

        // An eventful hour. Its absence from this sweep is why the
        // sparkline's caption shipped over the budget for months: the
        // caption is "last hour" until something happens, and only its
        // `caption_with_event` form is long. It has no menu row now, but a
        // state the sweep never visits is a hole whatever occupies it, and
        // the next long label would have gone the same way.
        let mut eventful = snap("ok");
        eventful.hour_outages = 3;
        eventful.hour_drops = 2;
        eventful.hour_first_event = Some(1_788_950_000.0);
        out.push(("an eventful hour".into(), eventful));

        let mut wifi_problem = snap("ok");
        wifi_problem.index = Some(54);
        wifi_problem.band = Some("fair".into());
        wifi_problem.legs.local_ms = Some(60.0);
        wifi_problem.legs.internet_ms = Some(10.0);
        out.push(("wi-fi is slow".into(), wifi_problem));

        let mut wired = snap("ok");
        wired.index = Some(54);
        wired.legs.wireless = false;
        wired.legs.local_ms = Some(60.0);
        wired.legs.internet_ms = Some(10.0);
        out.push(("wired near leg".into(), wired));

        let mut isp = snap("ok");
        isp.index = Some(41);
        isp.legs.isp_ms = Some(120.0);
        isp.legs.internet_ms = Some(20.0);
        out.push(("isp is slow".into(), isp));

        let mut beyond = snap("ok");
        beyond.index = Some(41);
        beyond.legs.isp_ms = Some(2.0);
        beyond.legs.internet_ms = Some(220.0);
        out.push(("beyond the isp".into(), beyond));

        let mut local_down = snap("local-down");
        local_down.index = None;
        local_down.band = None;
        out.push(("router unreachable".into(), local_down));

        let mut wan_down = snap("wan-down");
        wan_down.index = None;
        wan_down.band = None;
        wan_down.outage_since = Some(50_580.0);
        out.push(("no internet, timed".into(), wan_down));

        let mut wan_down_untimed = snap("wan-down");
        wan_down_untimed.index = None;
        wan_down_untimed.outage_since = None;
        out.push(("no internet, untimed".into(), wan_down_untimed));

        let mut lookups = snap("ok");
        lookups.lookups_failing_since = Some(50_580.0);
        out.push(("name lookups failing".into(), lookups));

        let mut fresh = snap("");
        fresh.has_data = false;
        fresh.index = None;
        fresh.band = None;
        out.push(("no data yet".into(), fresh));

        let mut unenrolled = snap("ok");
        unenrolled.enrolled = false;
        unenrolled.tenant = None;
        unenrolled.device_id = None;
        unenrolled.dashboard_url = None;
        let mut removed = unenrolled.clone();
        out.push(("not enrolled".into(), unenrolled));

        removed.removed = Some(hopsense_core::leave::Removal {
            at: 50_580,
            reason: hopsense_core::leave::RemovalReason::Silent,
            service: "Example ISP".into(),
        });
        out.push(("removed by the sink".into(), removed));

        let mut paused = snap("ok");
        paused.paused = true;
        out.push(("paused".into(), paused));

        let mut congested = snap("ok");
        congested.pressure = Some("congested".into());
        congested.legs.total_ms = Some(412.6);
        congested.loss = Some(0.1234);
        out.push(("congested and lossy".into(), congested));

        let mut busy = snap("ok");
        busy.pressure = Some("busy".into());
        busy.legs.total_ms = Some(42.0);
        out.push(("busy".into(), busy));

        let mut nothing = snap("ok");
        nothing.loss = None;
        nothing.legs = Legs::default();
        nothing.speed = Speed::default();
        out.push(("every figure withheld".into(), nothing));

        let mut huge = snap("ok");
        huge.loss = Some(1.0);
        huge.legs.local_ms = Some(999.0);
        huge.legs.isp_ms = Some(1234.0);
        huge.legs.internet_ms = Some(9999.0);
        huge.legs.total_ms = Some(9999.0);
        huge.speed = Speed {
            down_mbps: Some(9999.0),
            up_mbps: Some(8888.0),
            at: Some(huge.t - 86400.0 * 9.0),
            scored: false,
            samples: 0,
            baseline_down: None,
            score: None,
        };
        out.push(("implausibly large figures".into(), huge));

        let mut update = snap("ok");
        update.update = Some(UpdateNotice {
            latest: "10.20.30".into(),
            download_url: Some("https://sink.example/dl".into()),
            ..UpdateNotice::default()
        });
        out.push(("update available".into(), update));

        let mut too_old = snap("ok");
        too_old.too_old = true;
        too_old.update = Some(UpdateNotice {
            latest: "10.20.30".into(),
            ..UpdateNotice::default()
        });
        out.push(("update required".into(), too_old));

        let mut unreachable = snap("ok");
        unreachable.unreachable =
            Some("sink unreachable since 18:48 UTC (5 failed uploads)".into());
        out.push(("sink unreachable".into(), unreachable));

        let mut long_brand = snap("ok");
        long_brand.tenant = Some("A Very Long Provider Name Ltd".into());
        out.push(("long tenant".into(), long_brand));

        // A phone hotspot, degraded past the phone, with no check on it yet
        // and the widest figures: every tether label has to fit too.
        let mut hotspot = snap("ok");
        hotspot.index = Some(41);
        hotspot.legs = Legs {
            local_ms: Some(999.0),
            isp_ms: Some(1234.0),
            internet_ms: Some(9999.0),
            total_ms: None,
            wireless: false,
            tether: true,
            vpn: false,
            router_unprobed: false,
            local_p95: Some(999.0),
            isp_p95: Some(1234.0),
            internet_p95: Some(9999.0),
        };
        hotspot.checks_paused = true;
        hotspot.speed = Speed::default();
        out.push(("phone hotspot".into(), hotspot));

        let mut hotspot_down = snap("local-down");
        hotspot_down.legs.tether = true;
        out.push(("phone hotspot unreachable".into(), hotspot_down));

        // Through a VPN, degraded, a long Windows adapter alias, a split
        // tunnel and the widest figures; then the tunnel down.
        let mut vpn = snap("ok");
        vpn.index = Some(41);
        vpn.legs.local_ms = Some(999.0);
        vpn.legs.isp_ms = None;
        vpn.legs.internet_ms = Some(9999.0);
        vpn.legs.vpn = true;
        vpn.vpn = Some(crate::control::VpnView {
            iface: "ProtonVPN Wintun Userspace Tunnel".into(),
            via: 2,
            probed: 4,
        });
        out.push(("split tunnel, degraded".into(), vpn.clone()));
        let mut vpn_down = vpn.clone();
        vpn_down.state = "tunnel-down".into();
        vpn_down.index = None;
        out.push(("vpn down".into(), vpn_down));
        let mut vpn_hotspot = vpn;
        vpn_hotspot.legs.tether = true;
        vpn_hotspot.checks_paused = true;
        out.push(("vpn over a phone hotspot".into(), vpn_hotspot));
        out
    }

    /// The host truncates a menu label at about this width, so every label
    /// the model can produce must fit, and none of ours may carry an
    /// ellipsis: then an ellipsis a person sees is always the host's. The
    /// one exception is the round trip line on a menu its host draws as
    /// wide as its widest row (`Caps::wide_menu`, macOS and Windows), which
    /// keeps its loss there (2026-10-13).
    #[test]
    fn no_menu_label_exceeds_the_width_budget_or_carries_an_ellipsis() {
        let budget = budget();
        assert_eq!(budget, 23, "the spec's budget");
        for (name, s) in every_state() {
            for brand in ["HopSense", "Acme"] {
                // Every capability, not the running platform's: the
                // optional items carry labels too, and a sweep that only
                // saw the ones this machine offers would let a long one
                // through on somebody else's.
                for caps in every_caps() {
                    let m = model(&s, brand, "0.1.0", caps);
                    for item in &m.items {
                        let n = item.label.chars().count();
                        assert!(
                            n <= budget || (caps.wide_menu && item.action == Action::RoundTrip),
                            "{name} / {brand} / {caps:?}: {:?} is {n} characters, over {budget}",
                            item.label
                        );
                        assert!(
                            !item.label.contains('\u{2026}') && !item.label.contains("..."),
                            "{name} / {brand} / {caps:?}: {:?} carries an ellipsis of ours",
                            item.label
                        );
                    }
                }
                // The sparkline is exactly its bucket count, which the
                // budget also has to hold.
                let (blocks, _) = spark_lines(&s);
                assert!(blocks.chars().count() <= budget, "{name}: {blocks:?}");
            }
        }
    }

    /// The builds the model can be asked for: the plain ones the line
    /// tests use, and the three every platform actually ships.
    fn every_caps() -> [Caps; 7] {
        [
            Caps::NONE,
            Caps {
                rich_menu: false,
                updater: false,
                enrol_dialog: true,
                confirm_dialog: false,
                panel: false,
                about_window: false,
                local_network: false,
                wide_menu: false,
            },
            Caps {
                rich_menu: false,
                updater: false,
                enrol_dialog: false,
                confirm_dialog: false,
                panel: true,
                about_window: false,
                local_network: false,
                wide_menu: false,
            },
            Caps::ALL,
            Caps::MAC,
            Caps::WINDOWS,
            Caps::LINUX,
        ]
    }

    /// Windows keeps a tooltip's first 128 characters. On a path with an
    /// ISP hop the round trip line, with its loss, still lands inside them;
    /// a copy of the figure on the first line pushed it out (2026-10-13).
    #[test]
    fn a_three_hop_tooltip_keeps_the_round_trip_inside_what_windows_shows() {
        let mut s = snap("ok");
        s.legs.local_ms = Some(14.3);
        s.legs.isp_ms = Some(23.1);
        s.legs.internet_ms = Some(47.7);
        s.legs.total_ms = Some(85.1);
        s.loss = Some(0.034);
        let m = model(&s, "HopSense", "0.1.0", Caps::WINDOWS);
        let line = round_trip_line(&s, true);
        assert_eq!(line, "Round trip 85.1 ms \u{b7} loss 3.4%");
        let shown: String = m.tooltip.chars().take(128).collect();
        assert!(shown.contains(&line), "{}", m.tooltip);
    }

    #[test]
    fn the_tooltip_keeps_the_long_forms_the_menu_cannot_hold() {
        let s = snap("ok");
        let m = model(&s, "HopSense", "0.1.0", PLAIN);
        let lines: Vec<&str> = m.tooltip.lines().collect();
        assert_eq!(
            lines[0], "HopSense \u{b7} OK",
            "the round trip is its own line below, whole"
        );
        assert_eq!(
            lines[1], "Your connection is fine \u{b7} 94",
            "the whole sentence"
        );
        assert_eq!(
            lines[2], "You \u{2192}4.3\u{2192} Router \u{2192}7.7\u{2192} Internet",
            "the path with its node names"
        );
        assert_eq!(
            lines[3], "Round trip 12.0 ms \u{b7} loss 0.0%",
            "the whole line, which a budgeted menu cannot hold"
        );
        assert_eq!(
            lines[4], "last hour",
            "the sparkline's caption, which no longer has a menu row of its own"
        );
        assert_eq!(
            lines[5], "Speed 235 \u{2193} / 68 \u{2191} Mbps \u{b7} 12 min ago",
            "the speed with its age"
        );
        assert_eq!(lines[6], "Example ISP \u{b7} \u{2026}EFGHIJ", "who this is");
    }

    /// This computer's own traffic is a tooltip line while it is busy, and
    /// none while it is quiet (design/own-traffic.md). It
    /// comes straight after the sentence, inside the 128 characters Windows
    /// keeps of a tooltip, and names only the busy directions.
    #[test]
    fn the_tooltip_says_this_computers_traffic_while_it_is_busy() {
        use crate::own_traffic::{Level, Reading};
        let mut s = snap("ok");
        let quiet = model(&s, "HopSense", "0.1.0", PLAIN).tooltip;
        s.own = Some(Reading {
            down_mbps: 3.2,
            up_mbps: 0.4,
            line_down_mbps: Some(235.0),
            down_share: Some(0.014),
            level: Level::Quiet,
            ..Reading::default()
        });
        assert_eq!(own_traffic_line(&s), None);
        assert_eq!(
            model(&s, "HopSense", "0.1.0", PLAIN).tooltip,
            quiet,
            "quiet says nothing"
        );

        s.own = Some(Reading {
            down_mbps: 41.6,
            up_mbps: 0.4,
            line_down_mbps: Some(235.0),
            line_up_mbps: Some(68.0),
            down_share: Some(0.18),
            up_share: Some(0.006),
            down_busy: true,
            level: Level::Busy,
            ..Reading::default()
        });
        let m = model(&s, "HopSense", "0.1.0", PLAIN);
        let lines: Vec<&str> = m.tooltip.lines().collect();
        assert_eq!(lines[1], "Your connection is fine \u{b7} 94");
        assert_eq!(lines[2], "This computer: 42 Mbps down");
        assert!(
            m.tooltip
                .chars()
                .take(128)
                .collect::<String>()
                .contains(lines[2]),
            "inside what Windows shows: {}",
            m.tooltip
        );

        s.own = Some(Reading {
            down_mbps: 201.0,
            up_mbps: 52.0,
            line_down_mbps: Some(235.0),
            line_up_mbps: Some(68.0),
            down_share: Some(0.86),
            up_share: Some(0.76),
            down_busy: true,
            up_busy: true,
            level: Level::Most,
            most_since: Some(s.t - 10.0),
            ..Reading::default()
        });
        assert_eq!(
            own_traffic_line(&s).as_deref(),
            Some("This computer: 201 Mbps down, 52 Mbps up \u{b7} most of your line")
        );
        s.legs.tether = true;
        assert_eq!(
            own_traffic_line(&s).as_deref(),
            Some("This computer: 201 Mbps down, 52 Mbps up \u{b7} most of the phone's connection")
        );
        // With no line there is no "most", only the figure.
        s.legs.tether = false;
        s.own = Some(Reading {
            down_mbps: 7.5,
            down_busy: true,
            level: Level::Busy,
            ..Reading::default()
        });
        assert_eq!(
            own_traffic_line(&s).as_deref(),
            Some("This computer: 7.5 Mbps down")
        );
    }

    #[test]
    fn the_live_lines_read_as_the_menu_will_render_them() {
        let s = snap("ok");
        let lines: Vec<String> = info_lines(&s, false).into_iter().map(|(_, l)| l).collect();
        assert_eq!(
            lines,
            vec![
                "Your connection is fine",
                // No edge instrument: two hops, not a dashed third, and the
                // second is everything past the router.
                "Wi-Fi 4.3 ms",
                "Past router 7.7 ms",
                "Round trip 12.0 ms",
                "\u{2581}".repeat(20).as_str(),
            ],
            "no speed row: the speed is in the tooltip and the panel (2026-09-14)"
        );
        // A menu its host draws as wide as its widest row keeps the loss.
        assert_eq!(
            info_lines(&s, true)[3].1,
            "Round trip 12.0 ms \u{b7} loss 0.0%"
        );
        // With an edge instrument the ISP hop appears between them.
        let mut e = snap("ok");
        e.legs.isp_ms = Some(2.8);
        let lines: Vec<String> = info_lines(&e, false).into_iter().map(|(_, l)| l).collect();
        assert_eq!(
            &lines[1..4],
            &["Wi-Fi 4.3 ms", "ISP 2.8 ms", "Internet 7.7 ms"]
        );
        // A wire names the near hop for what it crosses.
        let mut w = snap("ok");
        w.legs.wireless = false;
        assert_eq!(verdict::route_lines(&w)[0], "Router 4.3 ms");
        // A router answering no ping is said, not dashed (2026-09-19);
        // above 10 ms the figures read whole.
        let mut odd = snap("ok");
        odd.legs.local_ms = None;
        odd.legs.isp_ms = Some(14.6);
        odd.legs.internet_ms = Some(212.4);
        assert_eq!(
            verdict::route_lines(&odd),
            vec!["Wi-Fi \u{b7} router silent", "ISP 15 ms", "Internet 212 ms"]
        );
        assert_eq!(
            title(&s, "HopSense"),
            "94",
            "the macOS menu bar carries the bare index"
        );
        // The tooltip keeps the one-line path with its node names.
        assert_eq!(
            path_line(&s),
            "You \u{2192}4.3\u{2192} Router \u{2192}7.7\u{2192} Internet"
        );
    }

    /// On a phone hotspot the tooltip and the menu call the stop a phone,
    /// name no ISP anywhere, and say why there is no speed.
    #[test]
    fn a_phone_hotspot_is_a_phone_in_every_line_and_its_checks_are_said_to_be_paused() {
        let mut s = snap("ok");
        s.index = Some(52);
        s.legs = Legs {
            local_ms: Some(6.0),
            isp_ms: Some(31.0),
            internet_ms: Some(88.0),
            total_ms: None,
            wireless: true,
            tether: true,
            vpn: false,
            router_unprobed: false,
            local_p95: Some(6.0),
            isp_p95: Some(31.0),
            internet_p95: Some(88.0),
        };
        s.speed = Speed::default();
        s.checks_paused = true;
        // The fixture's tenant is called "Example ISP"; the tenant line is
        // who this device belongs to, not a sentence about a hop.
        s.tenant = Some("Example provider".into());
        assert_eq!(
            path_line(&s),
            "You \u{2192}6.0\u{2192} Phone hotspot \u{2192}88\u{2192} Internet"
        );
        assert_eq!(speed_long(&s), "Speed checks paused on a phone hotspot");
        let m = model(&s, "HopSense", "0.1.0", Caps::ALL);
        assert!(!m.tooltip.contains("ISP"), "{}", m.tooltip);
        assert!(!m.tooltip.contains("Router"), "{}", m.tooltip);
        for item in &m.items {
            assert!(!item.label.starts_with("ISP"), "{:?}", item.label);
            assert!(!item.label.contains("ISP"), "{:?}", item.label);
        }
        // A metered connection that is not a phone says so in its own words,
        // and a network with checks running keeps the dash.
        s.legs.tether = false;
        assert_eq!(
            speed_long(&s),
            "Speed checks paused on a metered connection"
        );
        s.checks_paused = false;
        assert_eq!(speed_long(&s), "Speed \u{2014} \u{b7} no check yet");
    }

    #[test]
    fn no_data_paused_outage_and_pressure_each_have_their_own_line() {
        let mut fresh = snap("");
        fresh.has_data = false;
        fresh.index = None;
        fresh.band = None;
        assert_eq!(experience_line(&fresh), "No data yet");
        // Never empty: an empty title beside an icon that failed to draw
        // is an item nobody can see, which is how the macOS build went
        // missing from the menu bar with a clean log.
        assert_eq!(
            title(&fresh, "HopSense"),
            "H",
            "the brand's initial until there is a number"
        );
        assert_eq!(title(&fresh, "Acme"), "A");
        assert_eq!(
            title(&fresh, "\u{92a}\u{902}\u{91a}"),
            "\u{92a}",
            "a script with no case"
        );
        assert_eq!(
            title(&fresh, "  "),
            "\u{25cf}",
            "something rather than nothing"
        );

        // An outage withholds the index (spec `scored_now`): the state is
        // the headline, never a number invented from a pre-outage window.
        let mut down = snap("local-down");
        down.index = None;
        down.band = None;
        assert_eq!(experience_line(&down), "Router unreachable");
        let mut wan = snap("wan-down");
        wan.index = None;
        wan.band = None;
        wan.outage_since = Some(50_580.0);
        wan.tz_offset_s = 0;
        assert_eq!(experience_line(&wan), "No internet since 14:03");

        let mut paused = snap("ok");
        paused.paused = true;
        assert_eq!(experience_line(&paused), "Paused");
        assert_eq!(
            title(&paused, "HopSense"),
            "H",
            "a paused agent shows no number, but is still visible"
        );

        // Pressure appends only when it is not clear. Where the budget
        // holds, the loss goes rather than the line being cut, then the
        // pressure (which the state line and the icon still say); a wide
        // menu keeps all three.
        let mut busy = snap("ok");
        busy.pressure = Some("busy".into());
        busy.legs.total_ms = None;
        busy.loss = Some(0.0123);
        assert_eq!(
            round_trip_line(&busy, false),
            "Round trip \u{2014} ms \u{b7} busy"
        );
        busy.legs.total_ms = Some(41.6);
        assert_eq!(round_trip_line(&busy, false), "Round trip 41.6 ms");
        assert_eq!(
            round_trip_line(&busy, true),
            "Round trip 41.6 ms \u{b7} loss 1.2% \u{b7} busy"
        );
        busy.pressure = Some("congested".into());
        assert_eq!(round_trip_line(&busy, false), "Round trip 41.6 ms");
        assert_eq!(
            round_trip_line(&busy, true),
            "Round trip 41.6 ms \u{b7} loss 1.2% \u{b7} congested"
        );
        busy.pressure = Some("clear".into());
        assert_eq!(
            round_trip_line(&busy, true),
            "Round trip 41.6 ms \u{b7} loss 1.2%"
        );
        busy.legs.total_ms = Some(8.04);
        assert_eq!(
            round_trip_line(&busy, true),
            "Round trip 8.0 ms \u{b7} loss 1.2%",
            "the panel header's figure: a decimal under 100 ms"
        );
        busy.legs.total_ms = Some(123.4);
        assert_eq!(
            round_trip_line(&busy, true),
            "Round trip 123 ms \u{b7} loss 1.2%"
        );
        busy.pressure = None;
        busy.legs.total_ms = None;
        busy.loss = None;
        assert_eq!(round_trip_line(&busy, false), "Round trip \u{2014} ms");
        assert_eq!(
            round_trip_line(&busy, true),
            "Round trip \u{2014} ms \u{b7} loss \u{2014}"
        );
    }

    #[test]
    fn the_tooltip_speed_says_when_it_was_measured_and_when_it_does_not_count() {
        let mut s = snap("ok");
        s.speed.scored = false;
        assert_eq!(
            speed_long(&s),
            "Speed 235 \u{2193} / 68 \u{2191} Mbps \u{b7} 12 min ago \u{b7} unconfirmed"
        );
        let mut none = snap("ok");
        none.speed = Speed::default();
        assert_eq!(speed_long(&none), "Speed \u{2014} \u{b7} no check yet");
        // The age reads in the units a person uses.
        let mut age = snap("ok");
        age.speed.at = Some(age.t - 3.0 * 86400.0);
        assert!(speed_long(&age).ends_with("3 d ago"));
        // A download without an upload figure dashes the upload only.
        let mut half = snap("ok");
        half.speed.up_mbps = None;
        assert!(
            speed_long(&half).starts_with("Speed 235 \u{2193} / \u{2014} \u{2191} Mbps"),
            "{}",
            speed_long(&half)
        );
    }

    /// A blank Speed because the newest check failed says how, in the
    /// shared words the panel and the device page use, and only while
    /// there is no figure: a refusal read "no check yet" (backlog 18).
    #[test]
    fn the_tooltip_says_why_speed_is_blank_when_the_newest_check_failed() {
        let mut s = snap("ok");
        s.speed = Speed::default();
        s.speed_failure = Some("down:http-429".into());
        assert_eq!(
            speed_long(&s),
            "Speed \u{2014} \u{b7} last check refused by the test server: too many checks from this address"
        );
        s.speed_failure = Some("up:timeout".into());
        assert_eq!(speed_long(&s), "Speed \u{2014} \u{b7} last check timed out");
        // A failure the spec has no words for is still a failed check.
        s.speed_failure = Some("down:reset".into());
        assert_eq!(speed_long(&s), "Speed \u{2014} \u{b7} last check failed");
        // Paused checks outrank it: none runs until the connection changes.
        s.checks_paused = true;
        s.legs.tether = true;
        assert_eq!(speed_long(&s), verdict::spec().checks_paused.tether);
        // A figure outranks it: the checks behind it still count.
        let mut fig = snap("ok");
        fig.speed_failure = Some("down:http-429".into());
        assert_eq!(speed_long(&fig), speed_long(&snap("ok")));
        // In the tooltip, on the speed's own line: no menu row is added.
        let mut blank = snap("ok");
        blank.speed = Speed::default();
        blank.speed_failure = Some("up:timeout".into());
        let m = model(&blank, "HopSense", "0.1.0", Caps::LINUX);
        assert!(
            m.tooltip
                .contains("Speed \u{2014} \u{b7} last check timed out"),
            "{}",
            m.tooltip
        );
        let rows = model(&snap("ok"), "HopSense", "0.1.0", Caps::LINUX)
            .items
            .len();
        assert_eq!(m.items.len(), rows);
    }

    /// Decided 2026-09-14: the Mac's menu everywhere, with the speed
    /// results removed from it. No build, in no
    /// state, puts a speed result in a menu row; the tooltip keeps it.
    #[test]
    fn no_menu_row_carries_a_speed_result_in_any_state_or_build() {
        for (name, s) in every_state() {
            for caps in every_caps() {
                let m = model(&s, "HopSense", "0.1.0", caps);
                for item in &m.items {
                    assert!(
                        !item.label.contains("Mbps") && !item.label.starts_with("Speed"),
                        "{name} / {caps:?}: {:?}",
                        item.label
                    );
                }
            }
        }
        let m = model(&snap("ok"), "HopSense", "0.1.0", Caps::LINUX);
        assert!(m.tooltip.contains("Speed 235"), "{}", m.tooltip);
    }

    /// The shape every tray ships, asserted once per platform from any
    /// machine: the Score row first, then the lines, then the commands.
    #[test]
    fn every_platform_leads_with_the_score_row_and_the_same_lines() {
        let s = snap("ok");
        let lines = [
            Action::Score,
            Action::Experience,
            Action::HopNear,
            Action::HopInternet,
            Action::RoundTrip,
            Action::Spark,
        ];
        assert!(
            Caps::detect().rich_menu,
            "the build running this test ships the Score row too"
        );
        for caps in [Caps::MAC, Caps::WINDOWS, Caps::LINUX] {
            let m = model(&s, "HopSense", "0.1.0", caps);
            assert_eq!(&actions_of(&m)[..lines.len()], &lines, "{caps:?}");
            assert_eq!(m.items[0].label, "Score 94 \u{b7} excellent");
            assert!(m.items[0].enabled, "it opens the panel: {caps:?}");
            assert_eq!(commands_of(&m)[0], Action::Panel, "{caps:?}");
        }
        // The Linux menu in full, since it is the one that changed most.
        let m = model(&s, "HopSense", "0.1.0", Caps::LINUX);
        assert_eq!(
            actions_of(&m),
            vec![
                Action::Score,
                Action::Experience,
                Action::HopNear,
                Action::HopInternet,
                Action::RoundTrip,
                Action::Spark,
                Action::Panel,
                Action::DownloadReport,
                Action::OpenDashboard,
                Action::Pause,
                // No Leave: Linux has no dialog of its own to ask in, and
                // the panel's Settings has it (2026-10-12).
                Action::Quit,
            ]
        );
        // Windows keeps its About row above Quit.
        let w = model(&s, "HopSense", "0.1.0", Caps::WINDOWS);
        assert_eq!(
            &actions_of(&w)[actions_of(&w).len() - 2..],
            &[Action::About, Action::Quit]
        );
    }

    /// The two rules: under the verdict, and above the commands — never
    /// under a promoted update row, which is a command at the top of the
    /// menu rather than the start of the commands.
    #[test]
    fn the_rules_sit_under_the_verdict_and_above_the_commands_whatever_is_promoted() {
        let rules_at = |m: &Model| -> Vec<Action> {
            m.items
                .iter()
                .zip(rules_above(&m.items))
                .filter(|(_, r)| *r)
                .map(|(i, _)| i.action)
                .collect()
        };
        let s = snap("ok");
        for caps in [PLAIN, Caps::MAC, Caps::WINDOWS, Caps::LINUX] {
            let m = model(&s, "HopSense", "0.1.0", caps);
            let first_command = commands_of(&m)[0];
            assert_eq!(
                rules_at(&m),
                vec![Action::HopNear, first_command],
                "{caps:?}"
            );
        }
        let mut too_old = snap("ok");
        too_old.too_old = true;
        too_old.update = Some(UpdateNotice {
            latest: "9.9.9".into(),
            download_url: Some("https://sink.example/dl".into()),
            ..UpdateNotice::default()
        });
        for caps in [Caps::MAC, Caps::WINDOWS, Caps::LINUX] {
            let m = model(&too_old, "HopSense", "0.1.0", caps);
            assert_eq!(m.items[1].action, Action::Update, "{caps:?}");
            assert_eq!(
                rules_at(&m),
                vec![Action::HopNear, Action::Panel],
                "{caps:?}: {:?}",
                actions_of(&m)
            );
        }
    }

    /// Which rows carry a picture, and which picture: the gauge on the
    /// Score row in the score's state, a dot per hop, a dot on an update
    /// row that matters, and nothing on the commands or the lines.
    #[test]
    fn the_score_row_carries_the_gauge_and_the_hops_carry_dots() {
        for on in [Appearance::Dark, Appearance::Light] {
            let p = icon::palette(on);
            let mut s = snap("ok");
            s.legs.isp_ms = Some(2.8);
            let m = model(&s, "HopSense", "0.1.0", Caps::LINUX);
            let icons: Vec<(Action, Option<RowIcon>)> = m
                .items
                .iter()
                .map(|i| i.action)
                .zip(row_icons(&m, on))
                .collect();
            for (action, icon) in &icons {
                let want = match action {
                    Action::Score => Some(RowIcon::Gauge(
                        Mark {
                            state: IconState::Scored(94),
                            update: false,
                        },
                        on,
                    )),
                    Action::HopNear => Some(RowIcon::Dot(p.ok)),
                    Action::HopIsp => Some(RowIcon::Dot(p.warn)),
                    Action::HopInternet => Some(RowIcon::Dot(p.accent)),
                    _ => None,
                };
                assert_eq!(*icon, want, "{action:?} on {on:?}");
            }
            // The pixels are the drawing's, at the menu's size.
            for (_, icon) in icons {
                if let Some(icon) = icon {
                    let px = icon.rgba();
                    assert_eq!(px.len(), (ROW_ICON_PX * ROW_ICON_PX * 4) as usize);
                    assert!(px.chunks_exact(4).any(|p| p[3] == 255), "{icon:?}");
                }
            }
            // No score, no arc: the ring the bar draws while waiting.
            let mut paused = snap("ok");
            paused.paused = true;
            let m = model(&paused, "HopSense", "0.1.0", Caps::LINUX);
            assert_eq!(
                row_icon(Action::Score, &m, on),
                Some(RowIcon::Gauge(
                    Mark {
                        state: IconState::Idle,
                        update: false,
                    },
                    on
                ))
            );
            // An update that is required is red, one that is available amber.
            let mut old = snap("ok");
            old.too_old = true;
            let m = model(&old, "HopSense", "0.1.0", Caps::LINUX);
            assert_eq!(row_icon(Action::Update, &m, on), Some(RowIcon::Dot(p.bad)));
            assert_eq!(
                row_icon(Action::CompatibilityStatus, &m, on),
                Some(RowIcon::Dot(p.bad))
            );
            let mut newer = snap("ok");
            newer.update = Some(UpdateNotice {
                latest: "99.0.0".into(),
                ..UpdateNotice::default()
            });
            let m = model(&newer, "HopSense", "0.1.0", Caps::LINUX);
            assert_eq!(row_icon(Action::Update, &m, on), Some(RowIcon::Dot(p.warn)));
            let plain = model(&snap("ok"), "HopSense", "0.1.0", Caps::LINUX);
            assert_eq!(row_icon(Action::Update, &plain, on), None);
        }
    }

    #[test]
    fn the_menu_puts_the_live_lines_first_and_the_actions_after() {
        let m = model(&snap("ok"), "HopSense", "0.1.0", PLAIN);
        assert_eq!(
            actions_of(&m),
            vec![
                Action::Experience,
                Action::HopNear,
                Action::HopInternet,
                Action::RoundTrip,
                Action::Spark,
                Action::DownloadReport,
                Action::OpenDashboard,
                Action::Pause,
                Action::Quit,
            ]
        );
        // And with everything this build could offer, in the one order
        // that is allowed: the lines, then enrolment if there is any, then
        // the panel, then the rest. An item that moves fails here.
        let mut un = snap("ok");
        un.enrolled = false;
        assert_eq!(
            actions_of(&model(&un, "HopSense", "0.1.0", Caps::ALL)),
            vec![
                Action::Experience,
                Action::HopNear,
                Action::HopInternet,
                Action::RoundTrip,
                Action::Spark,
                Action::Enrol,
                Action::Panel,
                Action::DownloadReport,
                Action::OpenDashboard,
                Action::Pause,
                Action::Quit,
            ]
        );
        for i in m.items.iter().take(5) {
            assert!(!i.enabled, "the live lines are information, not controls");
        }
        // The tooltip carries the long forms the menu cannot hold.
        assert_eq!(
            m.tooltip,
            "HopSense \u{b7} OK\nYour connection is fine \u{b7} 94\nYou \u{2192}4.3\u{2192} Router \u{2192}7.7\u{2192} Internet\nRound trip 12.0 ms \u{b7} loss 0.0%\nlast hour\nSpeed 235 \u{2193} / 68 \u{2191} Mbps \u{b7} 12 min ago\nExample ISP \u{b7} \u{2026}EFGHIJ"
        );
    }

    #[test]
    fn an_unenrolled_agent_says_so_first_and_an_enrolled_one_stays_grey_until_its_first_upload() {
        let mut s = snap("ok");
        s.enrolled = false;
        s.last_upload_ts = None;
        s.dashboard_url = None;
        s.tenant = None;
        s.device_id = None;
        let m = model(&s, "Acme", "0.1.0", PLAIN);
        assert_eq!(
            m.items[0],
            Item {
                action: Action::Experience,
                label: "Not enrolled".into(),
                enabled: false,
            },
            "the verdict line says why the dashboard is greyed; the command \
             to run is in the log and the report, which have room for it"
        );
        assert!(!m.items[0].label.contains("://"), "no URL in the menu");
        // The order first, then the items by name: `Caps` is an input, so
        // this is the whole menu of a plain build and not "whatever this
        // laptop happens to offer".
        assert_eq!(
            commands_of(&m),
            vec![
                Action::DownloadReport,
                Action::OpenDashboard,
                Action::Pause,
                Action::Quit
            ]
        );
        assert!(
            item_of(&m, Action::DownloadReport).enabled,
            "the report is built locally, so it works before enrolment"
        );
        assert!(
            !item_of(&m, Action::OpenDashboard).enabled,
            "Open dashboard stays greyed"
        );
        assert!(
            !m.tooltip.contains("Experience"),
            "an unenrolled tooltip does not pretend to have figures: {}",
            m.tooltip
        );
        assert!(
            m.tooltip.starts_with("Acme: not enrolled\nAcme \u{b7} OK"),
            "{}",
            m.tooltip
        );
        assert_eq!(
            colour_of(&s),
            Colour::Ok,
            "with no account the line is judged by what it measures (2026-12-25)"
        );
        // Enrolled but never uploaded: still grey; the first upload turns it on.
        let mut e = snap("ok");
        e.last_upload_ts = None;
        assert_eq!(colour_of(&e), Colour::NoData);
        let m = model(&e, "Acme", "0.1.0", PLAIN);
        assert_eq!(m.items[0].action, Action::Experience);
        assert!(
            !m.items[0].label.starts_with("Not enrolled"),
            "enrolled: the real experience line"
        );
        assert!(!m.tooltip.contains("not enrolled"));
        e.last_upload_ts = Some(1);
        assert_eq!(colour_of(&e), Colour::Ok);
        assert_eq!(Action::from_id("experience"), Some(Action::Experience));
        assert_eq!(Action::from_id("enrol"), Some(Action::Enrol));
        assert_eq!(Action::from_id(Action::Enrol.id()), Some(Action::Enrol));
        assert_eq!(Action::from_id(Action::Panel.id()), Some(Action::Panel));
        // The separator goes between the last line and the first command.
        for a in [
            Action::Experience,
            Action::HopNear,
            Action::HopIsp,
            Action::HopInternet,
            Action::RoundTrip,
            Action::Spark,
            Action::Score,
        ] {
            assert!(!a.is_command(), "{a:?} is a line, not a control");
        }
        for a in [
            Action::Enrol,
            Action::Panel,
            Action::DownloadReport,
            Action::OpenDashboard,
            Action::Pause,
            Action::Resume,
            Action::Update,
            Action::Quit,
        ] {
            assert!(a.is_command());
        }
    }

    /// A computer the sink removed (2026-10-09) used to say only "not
    /// enrolled", which a person who never asked to leave could not
    /// explain: the tooltip leads with why, the menu's line says it short,
    /// and an enrolment takes both back.
    #[test]
    fn a_removed_computer_says_why_instead_of_not_enrolled() {
        use hopsense_core::leave::{Removal, RemovalReason};
        let mut s = snap("ok");
        s.enrolled = false;
        s.last_upload_ts = None;
        s.dashboard_url = None;
        s.tenant = None;
        s.device_id = None;
        for (reason, said) in [
            (
                RemovalReason::Silent,
                "Removed from Example ISP after a long time without contact. Connect it again with a new code.",
            ),
            (
                RemovalReason::Owner,
                "Removed from its home by the home's owner. Connect it again with a new code.",
            ),
            (
                RemovalReason::Operator,
                "Removed by your provider. Connect it again with a new code.",
            ),
            (
                RemovalReason::Unknown,
                "Removed from Example ISP. Connect it again with a new code.",
            ),
        ] {
            s.removed = Some(Removal {
                at: 1,
                reason,
                service: "Example ISP".into(),
            });
            let m = model(&s, "Acme", "0.1.0", PLAIN);
            assert!(
                m.tooltip
                    .starts_with(&format!("Acme: {said}\nAcme \u{b7} OK")),
                "{}",
                m.tooltip
            );
            assert!(!m.tooltip.contains("not enrolled"), "{}", m.tooltip);
            assert!(
                m.tooltip.lines().next().unwrap().chars().count() <= 128,
                "Windows keeps the first 128 characters: {}",
                m.tooltip
            );
            assert_eq!(m.items[0].label, "Removed from service");
            assert!(m.items[0].label.chars().count() <= verdict::spec().menu_budget.max_chars);
            assert_eq!(
                colour_of(&s),
                Colour::Ok,
                "judged by what it measures, as unenrolled"
            );
        }
        // Enrolled again: whatever is left in the snapshot says nothing.
        let mut e = snap("ok");
        e.removed = s.removed.clone();
        let m = model(&e, "Acme", "0.1.0", PLAIN);
        assert!(!m.tooltip.contains("Removed"), "{}", m.tooltip);
        assert_ne!(m.items[0].label, "Removed from service");
        // And the dialog's enrolment takes it out of the published snapshot
        // at once.
        let shared = crate::control::Shared::new();
        shared.publish(s.clone());
        shared.mark_enrolled("d_new", "https://sink.example", "Example ISP", None);
        assert_eq!(shared.snapshot().removed, None);
    }

    /// The fault this fixes: on macOS an unenrolled agent showed a "not
    /// enrolled" line and offered no way to enrol, so the only path in
    /// was a terminal command naming a binary inside an app bundle. The
    /// item is offered exactly while it can be acted on.
    #[test]
    fn the_enrolment_item_is_offered_only_while_there_is_something_to_enrol() {
        let mut unenrolled = snap("ok");
        unenrolled.enrolled = false;
        unenrolled.tenant = None;
        unenrolled.device_id = None;
        unenrolled.dashboard_url = None;

        let item = enrol_item(&unenrolled, true).expect("an unenrolled agent is offered the item");
        assert_eq!(item.action, Action::Enrol);
        assert_eq!(item.label, "Enter link or code");
        assert!(item.enabled, "it is the one thing that will work");

        assert_eq!(
            enrol_item(&snap("ok"), true),
            None,
            "an enrolled agent must not be invited to enrol again: a second \
             enrolment would strand the device it already has"
        );
        assert_eq!(
            enrol_item(&unenrolled, false),
            None,
            "and a build with no dialog must not offer an item that does nothing"
        );

        // And the model follows that rule, on this platform and on the
        // other one: `Caps` is an input, so both answers are asserted here
        // rather than only the one this laptop happens to be.
        let with_dialog = model(
            &unenrolled,
            "Acme",
            "0.1.0",
            Caps {
                rich_menu: false,
                updater: false,
                enrol_dialog: true,
                confirm_dialog: false,
                panel: false,
                about_window: false,
                local_network: false,
                wide_menu: false,
            },
        );
        assert_eq!(
            commands_of(&with_dialog),
            vec![
                // It comes first among the commands: it is the only one
                // that matters until the agent is enrolled.
                Action::Enrol,
                Action::DownloadReport,
                Action::OpenDashboard,
                Action::Pause,
                Action::Quit
            ]
        );
        let without = model(&unenrolled, "Acme", "0.1.0", PLAIN);
        assert!(
            !without.items.iter().any(|i| i.action == Action::Enrol),
            "and a build with no dialog offers nothing to click"
        );
        // Without a dialog but with a panel, the item opens the panel's
        // Connect (2026-10-24): Windows and Linux had no way in but a
        // terminal once installed without a link.
        for caps in [Caps::LINUX, Caps::WINDOWS] {
            let m = model(&unenrolled, "Acme", "0.1.0", caps);
            assert_eq!(commands_of(&m).first(), Some(&Action::Enrol), "{caps:?}");
        }
        // The compiled-in answer is still wired to the item, so a platform
        // that grows a dialog does not also need this remembering.
        let detected = Caps::detect();
        let here = model(&unenrolled, "Acme", "0.1.0", detected);
        assert_eq!(
            here.items.iter().any(|i| i.action == Action::Enrol),
            ENROL_DIALOG || detected.panel,
            "the menu offers the item where a dialog or the panel's Connect exists"
        );
        let enrolled = model(&snap("ok"), "Acme", "0.1.0", Caps::ALL);
        assert!(
            !enrolled.items.iter().any(|i| i.action == Action::Enrol),
            "no enrolment item once enrolled"
        );
    }

    /// Opening the app answers with the window the menu leads with: the
    /// dialog that enrols while nothing is enrolled, the details once it is.
    #[test]
    fn opening_the_app_shows_what_the_menu_leads_with() {
        let mut unenrolled = snap("ok");
        unenrolled.enrolled = false;
        let both = Caps {
            enrol_dialog: true,
            panel: true,
            ..PLAIN
        };
        assert_eq!(opened_action(&unenrolled, both), Some(Action::Enrol));
        assert_eq!(opened_action(&snap("ok"), both), Some(Action::Panel));
        // Not enrolled and no dialog to ask with: the details still say
        // what this computer measures.
        let panel_only = Caps {
            panel: true,
            ..PLAIN
        };
        assert_eq!(opened_action(&unenrolled, panel_only), Some(Action::Panel));
        // An enrolled computer is never asked for a code again, even
        // where there is no panel to open instead.
        let dialog_only = Caps {
            enrol_dialog: true,
            ..PLAIN
        };
        assert_eq!(opened_action(&snap("ok"), dialog_only), None);
        assert_eq!(opened_action(&unenrolled, PLAIN), None);
        // Each answer is an item of that same menu, so the window is one
        // a click on the icon would have opened.
        for (s, caps) in [(&unenrolled, both), (&snap("ok"), both)] {
            let action = opened_action(s, caps).unwrap();
            assert!(
                model(s, "Acme", "0.1.0", caps)
                    .items
                    .iter()
                    .any(|i| i.action == action && i.enabled),
                "{action:?} is in the menu"
            );
        }
    }

    /// "Leave this service" (2026-09-14): only for an enrolled computer, only
    /// where the tray can ask in a dialog of its own, near the bottom of the
    /// commands, and greyed while a leave is under way. Linux has no dialog,
    /// and since 2026-10-12 its menu leaves the item to the panel's Settings
    /// rather than opening the panel at the question. `Caps` is an input, so
    /// each build's answer is asserted here whatever this machine is.
    #[test]
    fn the_leave_item_is_offered_to_an_enrolled_computer_where_it_can_be_confirmed() {
        let enrolled = snap("ok");
        let mut unenrolled = snap("ok");
        unenrolled.enrolled = false;

        assert!(leave_in_menu(Caps::MAC));
        assert!(leave_in_menu(Caps::WINDOWS));
        assert!(
            !leave_in_menu(Caps::LINUX),
            "no dialog on Linux: Leave is in the panel's Settings"
        );
        assert!(!leave_in_menu(Caps::NONE));
        let linux_without_panel = Caps {
            panel: false,
            ..Caps::LINUX
        };
        let windows_without_panel = Caps {
            panel: false,
            ..Caps::WINDOWS
        };
        assert!(
            leave_in_menu(windows_without_panel),
            "a Windows with no WebView2 still leaves from its tray"
        );

        for caps in [Caps::MAC, Caps::WINDOWS, windows_without_panel] {
            let m = model(&enrolled, "HopSense", "0.1.0", caps);
            let item = item_of(&m, Action::Leave);
            assert_eq!(item.label, "Leave this service");
            assert!(item.enabled);
            let commands = commands_of(&m);
            let at = commands.iter().position(|a| *a == Action::Leave).unwrap();
            let after: Vec<Action> = commands[at + 1..].to_vec();
            assert!(
                after
                    .iter()
                    .all(|a| matches!(a, Action::About | Action::Quit)),
                "only the way out of the app is below it: {commands:?}"
            );
            assert!(
                at > commands.iter().position(|a| *a == Action::Pause).unwrap(),
                "below the everyday commands: {commands:?}"
            );
            assert!(
                !model(&unenrolled, "HopSense", "0.1.0", caps)
                    .items
                    .iter()
                    .any(|i| i.action == Action::Leave),
                "nothing to leave before enrolment"
            );
        }
        for caps in [Caps::NONE, Caps::LINUX, linux_without_panel] {
            assert!(
                !model(&enrolled, "HopSense", "0.1.0", caps)
                    .items
                    .iter()
                    .any(|i| i.action == Action::Leave),
                "no item without a dialog to ask in"
            );
        }
        assert_eq!(
            commands_of(&model(&enrolled, "HopSense", "0.1.0", Caps::MAC)),
            vec![
                Action::Panel,
                Action::DownloadReport,
                Action::OpenDashboard,
                Action::Pause,
                Action::Leave,
                Action::Quit
            ]
        );

        let mut leaving = snap("ok");
        leaving.leaving = true;
        let m = model(&leaving, "HopSense", "0.1.0", Caps::MAC);
        assert!(!item_of(&m, Action::Leave).enabled, "greyed while leaving");
        assert_eq!(Action::from_id(Action::Leave.id()), Some(Action::Leave));
        assert!(Action::Leave.is_command());
        assert_eq!(
            Caps::detect().confirm_dialog,
            cfg!(any(windows, target_os = "macos"))
        );
    }

    /// "Updated to …" for a day after an update rides on the version's row
    /// rather than taking one of its own (2026-10-12): Quit's where there is
    /// no About, About's on Windows. The live lines keep it.
    #[test]
    fn the_updated_line_rides_on_the_version_row() {
        let mut s = snap("ok");
        s.updated = Some("Updated to 0.1.64".into());
        assert!(
            info_lines(&s, false)
                .iter()
                .any(|(a, _)| *a == Action::Updated),
            "still a live line, for live.json"
        );
        for caps in [Caps::MAC, Caps::LINUX, Caps::WINDOWS] {
            let m = model(&s, "HopSense", "0.1.64", caps);
            assert!(
                !m.items.iter().any(|i| i.action == Action::Updated),
                "no row of its own: {:?}",
                m.items
            );
        }
        let linux = model(&s, "HopSense", "0.1.64", Caps::LINUX);
        assert_eq!(
            item_of(&linux, Action::Quit).label,
            "Quit (0.1.64, updated)"
        );
        assert!(item_of(&linux, Action::Quit).enabled);
        let windows = model(&s, "HopSense", "0.1.64", Caps::WINDOWS);
        assert_eq!(item_of(&windows, Action::About).label, "Updated to 0.1.64");
        assert_eq!(item_of(&windows, Action::Quit).label, "Quit");
        s.updated = None;
        let linux = model(&s, "HopSense", "0.1.64", Caps::LINUX);
        assert_eq!(item_of(&linux, Action::Quit).label, "Quit (0.1.64)");
        let windows = model(&s, "HopSense", "0.1.64", Caps::WINDOWS);
        assert_eq!(item_of(&windows, Action::About).label, "HopSense 0.1.64");
    }

    /// Omarchy's shell draws a tray menu in at most 420 px, a row 30 px and
    /// a rule 11 px, and scrolls the rest out of sight with no scrollbar
    /// until it is scrolled (`plugins/bar/widgets/Tray.qml`, 2026-10-12).
    /// Quit was the row it hid, a day after every update. The Linux menu
    /// leaves room for two of the rows that come and go: an update just
    /// installed, a speed check under way, a third hop.
    #[test]
    fn the_linux_menu_fits_omarchys_tray_menu_with_quit_on_screen() {
        let height = |m: &Model| {
            let rules = rules_above(&m.items).iter().filter(|r| **r).count();
            m.items.len() * 30 + rules * 11
        };
        let mut s = snap("ok");
        let usual = model(&s, "HopSense", "0.1.64", Caps::LINUX);
        assert!(height(&usual) + 2 * 30 <= 420, "{} px", height(&usual));
        s.updated = Some("Updated to 0.1.64".into());
        s.checking = true;
        let busy = model(&s, "HopSense", "0.1.64", Caps::LINUX);
        assert!(
            height(&busy) <= 420,
            "{} px: {:?}",
            height(&busy),
            busy.items
        );
        assert_eq!(busy.items.last().unwrap().action, Action::Quit);
        // Unenrolled, with "Enter link or code" (2026-10-24).
        s.enrolled = false;
        s.tenant = None;
        s.device_id = None;
        s.dashboard_url = None;
        let unenrolled = model(&s, "HopSense", "0.1.64", Caps::LINUX);
        assert!(unenrolled.items.iter().any(|i| i.action == Action::Enrol));
        assert!(
            height(&unenrolled) <= 420,
            "{} px: {:?}",
            height(&unenrolled),
            unenrolled.items
        );
        assert_eq!(unenrolled.items.last().unwrap().action, Action::Quit);
        // An official build with no account checks the brand's feed
        // (2026-12-24): "Check for updates" as well, still on screen.
        s.update_origin = Some("https://updates.example".into());
        let checks = Caps {
            updater: true,
            ..Caps::LINUX
        };
        let unenrolled = model(&s, "HopSense", "0.1.64", checks);
        assert!(unenrolled.items.iter().any(|i| i.action == Action::Update));
        assert!(
            !unenrolled
                .items
                .iter()
                .any(|i| i.action == Action::OpenDashboard),
            "the row that can never open anything gave its place"
        );
        let mac = model(
            &s,
            "HopSense",
            "0.1.64",
            Caps {
                wide_menu: true,
                ..checks
            },
        );
        assert!(mac.items.iter().any(|i| i.action == Action::OpenDashboard));
        assert!(
            height(&unenrolled) <= 420,
            "{} px: {:?}",
            height(&unenrolled),
            unenrolled.items
        );
        assert_eq!(unenrolled.items.last().unwrap().action, Action::Quit);
    }

    #[test]
    fn the_leave_confirmation_says_what_stops_what_stays_and_how_to_come_back() {
        let (title, words) = leave_confirmation(&snap("ok"));
        assert_eq!(title, "Leave Example ISP?");
        assert!(
            words.contains("Example ISP will stop receiving measurements"),
            "{words}"
        );
        assert!(
            words.contains("Local history stays on this computer"),
            "{words}"
        );
        assert!(words.contains("new enrolment link or code"), "{words}");
        // With no provider name, the sink's host, never its full address.
        let mut s = snap("ok");
        s.tenant = None;
        s.sink = Some("https://sink.example/some/path".into());
        assert_eq!(leave_confirmation(&s).0, "Leave sink.example?");
    }

    /// The fault this fixes: there was no way to open the panel at all,
    /// and the window a subscriber is meant to look at could only be
    /// started from a terminal.
    #[test]
    fn the_panel_item_is_offered_exactly_where_a_panel_is_installed() {
        let item = panel_item(true).expect("an install with a panel offers the item");
        assert_eq!(item.action, Action::Panel);
        assert_eq!(item.label, "Show details");
        assert!(item.enabled, "it works enrolled or not, online or not");
        assert_eq!(
            panel_item(false),
            None,
            "an install with no panel binary must not offer an item that does nothing"
        );

        // Where it sits: first among the commands, because the seven lines
        // above it are the same figures cramped into a menu.
        let m = model(&snap("ok"), "HopSense", "0.1.0", Caps::ALL);
        assert_eq!(
            commands_of(&m),
            vec![
                Action::Panel,
                Action::DownloadReport,
                Action::OpenDashboard,
                Action::Pause,
                Action::Leave,
                Action::Quit
            ],
            "enrolled: nothing to enrol, so the panel leads"
        );

        // Unenrolled, with both: enrolment still leads. Until the agent is
        // enrolled it is the only item that changes anything.
        let mut un = snap("ok");
        un.enrolled = false;
        un.tenant = None;
        un.device_id = None;
        un.dashboard_url = None;
        let m = model(&un, "HopSense", "0.1.0", Caps::ALL);
        assert_eq!(
            commands_of(&m),
            vec![
                Action::Enrol,
                Action::Panel,
                Action::DownloadReport,
                Action::OpenDashboard,
                Action::Pause,
                Action::Quit
            ]
        );

        // And beside "Open dashboard", never instead of it: the dashboard
        // is the provider's page in a browser and needs enrolment and a
        // working network; the panel is this machine's own state and needs
        // neither. In local-only mode — the shipped default — the
        // dashboard is greyed and the panel is the only face there is.
        assert!(!item_of(&m, Action::OpenDashboard).enabled);
        assert!(item_of(&m, Action::Panel).enabled);
    }

    /// `live.json` must say the same thing on every install: the tooltip
    /// is what the daemon copies into it, and it carries no item.
    #[test]
    fn the_tooltip_does_not_depend_on_what_the_build_can_do() {
        for (_, s) in every_state() {
            let plain = model(&s, "HopSense", "0.1.0", Caps::NONE);
            for caps in every_caps() {
                assert_eq!(
                    model(&s, "HopSense", "0.1.0", caps).tooltip,
                    plain.tooltip,
                    "{caps:?}"
                );
            }
        }
    }

    #[test]
    fn tooltip_says_when_the_sink_has_been_unreachable() {
        let mut s = snap("ok");
        s.unreachable = Some("sink unreachable since 18:48 UTC (5 failed uploads)".into());
        let m = model(&s, "HopSense", "0.1.0", PLAIN);
        assert!(
            m.tooltip.starts_with(
                "HopSense \u{b7} OK \u{b7} sink unreachable since 18:48 UTC (5 failed uploads)\n"
            ),
            "{}",
            m.tooltip
        );
        assert_eq!(
            colour_of(&s),
            Colour::Ok,
            "measuring is fine; the queue holds"
        );
    }

    #[test]
    fn about_text_names_the_sink_host_not_the_url_and_never_the_key() {
        let mut s = snap("ok");
        s.sink = Some("https://sink.example:8443/some/path?x=1".into());
        let t = about_text(&s, "HopSense", "0.1.0");
        assert_eq!(
            t,
            format!(
                "HopSense 0.1.0\nprotocol 1, spec {}\n\nProvider: Example ISP\nSink: sink.example:8443\nDevice: \u{2026}EFGHIJ",
                hopsense_core::SPEC_VERSION
            )
        );
        assert!(!t.contains("/some/path"));
        let bare = about_text(&Snapshot::default(), "Acme", "0.1.0");
        assert!(bare.contains("Sink: not enrolled"));
        assert!(bare.contains("Device: none"));
    }

    /// The model, the mark and the verdict are pure: they must build and
    /// run with no tray backend at all, which is what the default Linux
    /// build has. If this module ever reaches for `platform`, the default
    /// build breaks here rather than on someone's headless server.
    #[test]
    fn the_pure_model_needs_no_platform_layer() {
        let s = snap("ok");
        let m = model(&s, "HopSense", "0.1.0", PLAIN);
        assert!(!m.items.is_empty());
        assert!(!icon::render(mark_of(&s, s.t), 32, icon::Appearance::Dark).is_empty());
        assert!(!verdict::verdict_line(&s).is_empty());
    }

    #[test]
    fn the_palette_is_one_palette_with_the_marks() {
        assert_eq!(Colour::Ok.rgb(), icon::OK);
        assert_eq!(Colour::Degraded.rgb(), icon::WARN);
        assert_eq!(Colour::Outage.rgb(), icon::BAD);
        assert_eq!(Colour::NoData.rgb(), icon::IDLE);
    }

    #[test]
    fn the_status_item_is_built_inside_the_event_loop() {
        // The macOS rule that cost three Macs and two log-reading sessions
        // (2026-09-09): a status item created on the main thread before the
        // event loop has started is accepted, reports itself as created,
        // and never appears in the menu bar. Windows and the Linux backend
        // do not care, so nothing but this test notices when the
        // construction moves back out.
        //
        // A source check, because the failure is a platform's runtime
        // behaviour rather than a value we can assert: what is testable is
        // the order of the two calls in the file that makes them.
        let src = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/tray/platform/tao_loop.rs"),
        )
        .expect("the tao loop is where the item is built");
        let run_at = src
            .find("event_loop.run(")
            .expect("the loop still starts here");
        let build_at = src.find("Ui::new(").expect("the item is still built here");
        assert!(
            build_at > run_at,
            "Ui::new is called before event_loop.run: on macOS that builds a status item nothing will show. Build it in the closure, on StartCause::Init."
        );
        assert!(
            src.contains("StartCause::Init"),
            "the first-event arm the item is built on is gone"
        );
        // And the loop must survive an item that could not be built, or a
        // machine with no desktop stops measuring.
        assert!(
            src.contains("running headless"),
            "a failed item must leave the loop alive and headless"
        );
    }

    /// While this computer refuses every probe to the internet and the
    /// router answers (verdict.json 1.21.0): the state line says the
    /// internet is not measured rather than "OK", the icon is grey and not
    /// the score's, and nothing is offered that a router refusal offers.
    #[test]
    fn an_internet_this_computer_refuses_is_grey_and_said() {
        let mut s = snap("ok");
        s.index = None;
        s.internet_blocked = Some("Operation not permitted (os error 1)".into());
        assert_eq!(state_text(&s), "Internet not measured");
        assert_eq!(colour_of(&s), Colour::NoData);
        assert_eq!(mark_of(&s, s.t).state, IconState::Idle);
        assert_eq!(experience_line(&s), "Internet not measured");
        assert_eq!(
            experience_sentence(&s),
            "The internet is not measured: this computer blocks the probes to it"
        );
        let mac = model(&s, "HopSense", "0.1.0", Caps::MAC);
        assert!(!commands_of(&mac).contains(&Action::AllowRouter));
        assert!(
            mac.tooltip
                .starts_with("HopSense \u{b7} Internet not measured"),
            "{}",
            mac.tooltip
        );
        // An outage still says itself first.
        let mut down = s.clone();
        down.state = "local-down".into();
        assert_eq!(state_text(&down), "Router unreachable");
        assert_eq!(colour_of(&down), Colour::Outage);
    }
}
