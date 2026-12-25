//! The verdict sentence and the hour's sparkline, both from
//! `spec/verdict.json` so the sink's device page says the same words about
//! the same legs rather than keeping a second copy of the rule.
//!
//! The honesty rules are the model's throughout: a hop is named only when
//! it holds enough of the round trip to be the answer, an ambiguous split
//! says the connection is fine rather than guessing, and a bucket with no
//! measurement is a space, never a zero.

use hopsense_core::figures::quote;
use serde::Deserialize;

use crate::control::Snapshot;

/// The hand-written spec, compiled in. Not `behavior-spec.json`: that one
/// is generated from the reference implementation, and a sentence is a
/// product decision rather than a measured constant.
const SPEC: &str = include_str!("../../../spec/verdict.json");

#[derive(Debug, Deserialize)]
pub struct VerdictSpec {
    pub dominance: Dominance,
    pub menu_budget: MenuBudget,
    pub sentences: Sentences,
    pub sentences_short: ShortSentences,
    pub route: RouteTemplates,
    pub healthy_suffix: String,
    pub sparkline: SparkSpec,
    pub checks_paused: ChecksPaused,
    pub lookups: LookupWords,
    pub captive: CaptiveWords,
    pub part: PartWords,
    pub notices: NoticeWords,
    pub own_traffic: OwnTrafficWords,
}

/// This computer's own traffic beside the line (verdict.json 1.16.0,
/// `crate::own_traffic`): the two numbers that decide a sentence, and the
/// words the tooltip and the panel say it in.
#[derive(Debug, Deserialize)]
pub struct OwnTrafficWords {
    pub most_share: f64,
    pub sustained_s: f64,
    pub most: String,
    pub most_tether: String,
    pub down: String,
    pub up: String,
    pub tooltip: String,
    pub tooltip_most: String,
}

/// The desktop's quality alerts (verdict.json 1.15.0, `crate::notices`):
/// one form per place the trouble can be, each said when it begins and
/// when it is over.
#[derive(Debug, Deserialize)]
pub struct NoticeWords {
    pub wifi: NoticeForm,
    pub wifi_wired: NoticeForm,
    pub wifi_tether: NoticeForm,
    pub internet: NoticeForm,
    pub internet_wired: NoticeForm,
    pub internet_tether: NoticeForm,
    pub internet_vpn: NoticeForm,
    pub speed: NoticeForm,
    pub websites: NoticeForm,
    /// Part of the internet not answering (1.23.0), on Wi-Fi or a hotspot.
    pub part: NoticeForm,
    /// The same on a cable.
    pub part_wired: NoticeForm,
}

/// A notification's title and body, for the alert and for its end.
#[derive(Debug, Deserialize)]
pub struct NoticeForm {
    pub alert: (String, String),
    pub recovered: (String, String),
}

/// A sign-in page answering for the internet (verdict.json 1.6.0,
/// `design/sign-in-pages.md`). The panel reads the same block for
/// its notice and the withheld reason; the sink for its page.
#[derive(Debug, Deserialize)]
pub struct CaptiveWords {
    /// The `captive` event's detail, as the wire carries it.
    pub event: String,
}

/// Part of the internet not answering while the rest does (verdict.json
/// 1.23.0, `hopsense_core::partial`). The panel reads the same block for
/// its note under the path; the sink holds its row's sentence equal to
/// `event`.
#[derive(Debug, Deserialize)]
pub struct PartWords {
    /// The `part-unreachable` event's detail, as the wire carries it.
    pub event: String,
}

/// What the tooltip's speed line says while checks are skipped on a
/// metered link.
#[derive(Debug, Deserialize)]
pub struct ChecksPaused {
    pub tether: String,
    pub metered: String,
}

#[derive(Debug, Deserialize)]
pub struct MenuBudget {
    pub max_chars: usize,
}

/// The menu's forms, one per case. The long `sentences` stay for the
/// tooltip and the dashboard.
#[derive(Debug, Deserialize)]
pub struct ShortSentences {
    pub local: String,
    pub local_wired: String,
    pub isp: String,
    pub beyond: String,
    pub beyond_no_edge: String,
    pub local_outage: String,
    pub wan_outage: String,
    pub wan_outage_unknown: String,
    pub tether_local: String,
    pub tether: String,
    pub tether_local_outage: String,
    pub local_loss: String,
    pub local_loss_wired: String,
    pub tether_local_loss: String,
    pub tunnel_outage: String,
    pub lookups_failing: String,
    pub captive: String,
    pub healthy: String,
    pub degraded: String,
    pub degraded_unsplit: String,
    pub degraded_unprobed: String,
    pub degraded_withheld: String,
    pub speed_low: String,
    pub unreliable: String,
    pub busy: String,
    pub no_network: String,
    /// This computer refuses every probe to the internet (1.21.0).
    pub internet_blocked: String,
    /// Part of the internet not answering (1.23.0).
    pub part_unreachable: String,
    pub unknown: String,
    pub not_enrolled: String,
    /// In place of `not_enrolled` once the sink removed this computer
    /// (1.17.0); the tooltip and the panel carry the whole sentence.
    pub removed: String,
    pub no_data: String,
    pub paused: String,
}

#[derive(Debug, Deserialize)]
pub struct RouteTemplates {
    pub wifi: String,
    pub wired: String,
    pub isp: String,
    pub internet: String,
    pub phone: String,
    pub past_phone: String,
    pub past_router: String,
    pub wifi_silent: String,
    pub wired_silent: String,
    pub wifi_unprobed: String,
    pub wired_unprobed: String,
    pub round_trip: String,
    pub vpn: String,
    pub vpn_partial: String,
}

#[derive(Debug, Deserialize)]
pub struct Dominance {
    pub blame_below_index: i64,
    pub min_share_of_total: f64,
}

#[derive(Debug, Deserialize)]
pub struct Sentences {
    pub local: String,
    pub local_wired: String,
    pub isp: String,
    pub beyond: String,
    pub beyond_no_edge: String,
    pub local_outage: String,
    pub wan_outage: String,
    pub wan_outage_unknown: String,
    pub tether_local: String,
    pub tether: String,
    pub tether_local_outage: String,
    pub local_loss: String,
    pub local_loss_wired: String,
    pub tether_local_loss: String,
    pub tunnel_outage: String,
    pub lookups_failing: String,
    pub lookups_failing_unknown: String,
    pub captive: String,
    pub captive_unknown: String,
    pub healthy: String,
    pub degraded: String,
    pub degraded_unsplit: String,
    pub degraded_unprobed: String,
    pub degraded_withheld: String,
    pub speed_low: String,
    pub speed_low_usual: String,
    pub speed_low_band: String,
    pub unreliable: String,
    pub busy: String,
    pub busy_tether: String,
    pub no_network: String,
    /// This computer refuses every probe to the internet (1.21.0).
    pub internet_blocked: String,
    /// Part of the internet not answering (1.23.0).
    pub part_unreachable: String,
    pub unknown: String,
}

/// Name lookups failing while the legs answer (verdict.json 1.5.0). The
/// panel reads the same block for its notice.
#[derive(Debug, Deserialize)]
pub struct LookupWords {
    /// The `dns-failing` event's detail, as the wire carries it.
    pub event: String,
}

#[derive(Debug, Deserialize)]
pub struct SparkSpec {
    pub flat_within: f64,
    pub buckets: usize,
    pub minutes_per_bucket: i64,
    pub blocks: Vec<String>,
    pub empty_bucket: String,
    pub caption: String,
    pub caption_with_event: String,
    pub event_words: EventWords,
}

#[derive(Debug, Deserialize)]
pub struct EventWords {
    pub one_drop: String,
    pub drops: String,
    pub one_outage: String,
    pub outages: String,
}

/// The spec, parsed once.
pub fn spec() -> &'static VerdictSpec {
    use std::sync::OnceLock;
    static SPEC_ONCE: OnceLock<VerdictSpec> = OnceLock::new();
    SPEC_ONCE.get_or_init(|| serde_json::from_str(SPEC).expect("spec/verdict.json is valid"))
}

/// Which hop the sentence names, if any.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Case {
    /// The index is below the blame floor and no single hop accounts for
    /// it (2026-09-19), for the reason `Unnamed` gives.
    Degraded(Unnamed),
    /// Below the blame floor with delay fine, and Speed the lowest of the
    /// pillars the index was built from (2026-09-23).
    SpeedLow,
    /// The same, with Reliability the lowest: outages or drops.
    Unreliable,
    /// The delay made the index low and this computer has been using most
    /// of the line for the minute that delay was read from
    /// (design/own-traffic.md): its own download explains
    /// the slowdown better than any hop does.
    Busy,
    Local,
    Isp,
    Beyond,
    LocalOutage,
    WanOutage,
    /// The internet side down through a VPN: the tunnel's, never the ISP's.
    TunnelOutage,
    /// Both legs answer and fresh names do not resolve.
    LookupsFailing,
    /// Something answers the probes and nothing proves it is the internet:
    /// a sign-in page. Outranks every other case, because it explains them.
    Captive,
    /// The near leg lost enough packets over the last ten minutes to be
    /// amber (verdict.json 1.19.0, design/wifi-loss.md): said in
    /// place of "fine" with the index healthy, and below it when that loss
    /// is more than half of the Lag the index was scored from (1.22.0),
    /// before any hop is chosen by the delay.
    LocalLoss,
    /// The state `no-route`: no route at all, or nothing this machine sends
    /// gets out and no Wi-Fi is associated (verdict.json 1.11.0,
    /// design/blocked-and-no-network.md). Outranks everything: with no way out
    /// there is no leg to judge and no page to be signed in to.
    NoNetwork,
    /// This computer refuses every probe to the internet while its router
    /// answers (verdict.json 1.21.0): a firewall that filters by app. The
    /// internet leg has no sample and the index is withheld, so neither
    /// "fine" nor "measuring" is true; said below everything that explains
    /// more and above any blame.
    InternetBlocked,
    /// Every destination of one network the agent asks stopped answering
    /// while another answers (verdict.json 1.23.0,
    /// `hopsense_core::partial`): the line is up and part of the internet
    /// is not. Below everything above it, and above any blame and
    /// `Healthy`: the loss it causes is no hop's, and once the bench has
    /// seated around it the line reads fine while that part is still gone.
    PartUnreachable,
    Healthy,
}

/// Why a degraded line names no hop. Each reason has its own words,
/// because the sentence says why, and a wrong reason is a wrong sentence:
/// a MacBook Air's panel said "the router does not answer pings" beside a
/// router answering in 55.7 ms (2026-09-26).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unnamed {
    /// Both legs are known and no single hop holds enough of the trip.
    NoSingleHop,
    /// The router answers no ping, so there is no near leg to split off.
    RouterSilent,
    /// The router is not asked (its address routes into a tunnel, 1.18.0),
    /// so there is no near leg either, and it is not silent.
    RouterUnprobed,
    /// The router answers and the leg past it is withheld: the router's
    /// median came out above the internet's, or the paired leg had too few
    /// pairs. The split cannot be made, and the router is not silent.
    FarWithheld,
}

/// The dominant hop, or `Healthy` when nothing needs explaining. The legs
/// are the three the minute row carries; a hop is named by its share of
/// the round trip at p95, taken from the same minute the delay that made
/// the index low is scored from, by the per-app verdicts' rule
/// (`apps::blame`) on this spec's threshold, while the figures a person
/// reads stay the live window's medians. A leg that is not measured cannot
/// be blamed, and a split that cannot be made names nothing.
pub fn case_of(s: &Snapshot) -> Case {
    // No way out at all. Without this the case fell through to `Healthy`
    // with no index, and the panel said "Your connection is fine" while
    // nothing could leave the machine (a MacBook Air, 2026-09-28).
    if s.state == "no-route" {
        return Case::NoNetwork;
    }
    // A sign-in page explains the leg verdicts (a gateway refusing pings, a
    // proxy answering for the anchor), so it is said before any of them.
    if s.state == "captive" || s.captive_since.is_some() {
        return Case::Captive;
    }
    match s.state.as_str() {
        "local-down" => return Case::LocalOutage,
        "wan-down" => return Case::WanOutage,
        "tunnel-down" => return Case::TunnelOutage,
        _ => {}
    }
    // Router probe refused while internet probes are sent and all lost for at
    // least `OUTAGE_AFTER_S`: say `wan_outage_unknown` ("No internet") with no
    // event, no leg, no charge, and no "since" (DIAGS-6, 2026-12-05).
    if s.internet_silent_unjudged {
        return Case::WanOutage;
    }
    // Both legs answer and fresh names do not resolve: the line reads
    // healthy and most websites will not open. Outranks any blame, and
    // only a confirmed outage outranks it.
    if s.lookups_failing_since.is_some() {
        return Case::LookupsFailing;
    }
    // This computer refuses every probe to the internet: nothing past the
    // router is measured, so there is no hop to blame and no index to call
    // fine, and "measuring" would wait for a firewall nobody is changing.
    if s.internet_blocked.is_some() {
        return Case::InternetBlocked;
    }
    // Part of the internet not answering while the rest does: the loss it
    // causes is no hop's, so nothing below may blame one for it, and "fine"
    // after the bench has seated around it would be wrong. The index is
    // whatever it is.
    if s.part_unreachable_since.is_some() {
        return Case::PartUnreachable;
    }
    // Nothing to explain, nothing to blame: on a healthy line the leg
    // beyond the router holds most of a small round trip by nature, and
    // naming it would tell a person with a fine connection otherwise.
    if s.index
        .is_none_or(|i| i >= spec().dominance.blame_below_index)
    {
        // A link dropping one packet in thirty slows nothing down, so the
        // index and the hop split can both be fine while calls break up:
        // two Macs lost 2 to 4 % all night beside "Your connection is fine"
        // (2026-10-14). Said in place of fine only; a line still measuring
        // says that instead.
        if s.index.is_some() && s.local_loss.as_ref().is_some_and(|l| l.band != "ok") {
            return Case::LocalLoss;
        }
        return Case::Healthy;
    }
    // A low index is not a latency verdict. Blame is apportioned by each
    // hop's share of the round trip, so it may only be reached when the
    // round trip is what made the index low. A line slow only in Speed, or
    // charged for an outage, was being told which hop was slow; on a fine
    // 4 ms / 8 ms path that meant "everything past your router" by nature
    // of the far leg holding most of a small trip (2026-09-23). The
    // dashboard makes the same call a different way: it apportions only a
    // stretch whose round trip was itself bad.
    let latency_bad = s
        .responsiveness
        .is_some_and(|r| r < spec().dominance.blame_below_index as f64);
    if !latency_bad {
        return pillar_case(s);
    }
    // The delay rose and this computer has been filling the line for the
    // minute it was read from: the slowdown is its own download, and a hop
    // named now would blame the Wi-Fi or the ISP for it. Only on a line
    // with a measured speed (no line, no share, no `most`), and never above
    // an outage, a sign-in page or failing names, which are returned above.
    if s.own.is_some_and(|o| o.most_sustained(s.t)) {
        return Case::Busy;
    }
    // The near leg's own loss is most of the Lag the index was scored
    // from: the Wi-Fi's, before any hop is chosen by the delay. A lost
    // packet is in no percentile, so the split below handed a Wi-Fi losing
    // 4 % to the leg past it ("Everything past your router is slow") beside
    // a near leg drawn red for that loss, while at 1 % the same line said
    // the loss (2026-11-15). Only with the loss amber or worse, and only
    // its share of this Lag: loss past the router stays the far leg's.
    if s.local_loss.as_ref().is_some_and(|l| {
        l.band != "ok"
            && s.scored_lag_parts
                .as_ref()
                .is_some_and(|p| hopsense_core::score::local_loss_owns_lag(p, l.loss))
    }) {
        return Case::LocalLoss;
    }
    let threshold = spec().dominance.min_share_of_total;
    // Without the near leg there is no split to reason about.
    if s.legs.local_ms.is_none() {
        return Case::Degraded(if s.legs.router_unprobed {
            Unnamed::RouterUnprobed
        } else {
            Unnamed::RouterSilent
        });
    }
    // Nor without the far one. It is withheld when the router answers more
    // slowly than the internet behind it (an inversion), and reading that
    // as zero handed the Wi-Fi the whole trip: "Your Wi-Fi is the problem"
    // for what is a slow router reply (2026-09-23). The router did answer,
    // so the words say the split failed, never that the router is silent
    // (2026-09-27).
    if s.legs.internet_ms.is_none() {
        return Case::Degraded(Unnamed::FarWithheld);
    }
    // The hop is chosen by each leg's share of the round trip at p95 in the
    // window the delay was scored from (the gate above reads that minute
    // too), by the per-app rule (`apps::blame`, held to the same answer by
    // a test), as the device page chooses it. The delay that made the index
    // low is the tail: a Wi-Fi that retries keeps a 4 ms median under a
    // 60 ms tail, and the median's split named the 16 ms past the router
    // for it while the page, from the same minutes, said the Wi-Fi. Each
    // leg in the median's split needs its
    // tail; a leg whose median is known and whose tail is withheld (the
    // subtraction inverted at p95) leaves the split unmade, said as the
    // far leg withheld, never read off the medians instead.
    let (Some(near), Some(beyond)) = (s.legs.local_p95, s.legs.internet_p95) else {
        return Case::Degraded(Unnamed::FarWithheld);
    };
    let isp = match (s.legs.isp_ms, s.legs.isp_p95) {
        (Some(_), Some(t)) => Some(t),
        (Some(_), None) => return Case::Degraded(Unnamed::FarWithheld),
        (None, _) => None,
    };
    let total = near + isp.unwrap_or(0.0) + beyond;
    if !total.is_finite() || total <= 0.0 {
        return Case::Degraded(Unnamed::NoSingleHop);
    }
    // Every hop that reaches the threshold. Two can (45/45/10), and then
    // naming either would be a coin flip: the honest answer is that the
    // split does not single anything out.
    let named: Vec<Case> = [
        (Some(near), Case::Local),
        (isp, Case::Isp),
        (Some(beyond), Case::Beyond),
    ]
    .into_iter()
    .filter_map(|(v, case)| v.filter(|v| v / total >= threshold).map(|_| case))
    .collect();
    // Degraded, and nothing to name: said as such, never as healthy (the
    // menu read "Your connection is fine" beside Score 29 at an airport).
    match named.as_slice() {
        [only] => *only,
        _ => Case::Degraded(Unnamed::NoSingleHop),
    }
}

/// Which pillar pulled a low index down when delay did not: the lowest of
/// those the index was built from. "No single hop accounts for it" pointed
/// at the path when the path was fine: a MacBook Air read 27 with Wi-Fi at
/// 3.6 ms and 2.7 ms past the router, pulled down by Speed alone
/// (2026-09-23).
fn pillar_case(s: &Snapshot) -> Case {
    let speed = s.speed.score.filter(|_| s.speed.scored);
    let lowest = [
        (s.responsiveness, Case::Degraded(Unnamed::NoSingleHop)),
        (s.reliability, Case::Unreliable),
        (speed, Case::SpeedLow),
    ]
    .into_iter()
    .filter_map(|(v, c)| v.map(|v| (v, c)))
    .min_by(|a, b| a.0.total_cmp(&b.0));
    match lowest {
        Some((_, case)) => case,
        None => Case::Degraded(Unnamed::NoSingleHop),
    }
}

/// `HH:MM` from a wall-clock timestamp and the device's UTC offset.
pub fn clock(ts: f64, tz_offset_s: i32) -> String {
    let local = ts as i64 + tz_offset_s as i64;
    let secs = local.rem_euclid(86400);
    format!("{:02}:{:02}", secs / 3600, (secs % 3600) / 60)
}

/// The menu's verdict: the short form, no index (the icon carries it, and
/// on macOS the bar title does too).
pub fn verdict_short(s: &Snapshot) -> String {
    let sp = spec();
    let short = &sp.sentences_short;
    if !s.enrolled {
        return if s.removed.is_some() {
            short.removed.clone()
        } else {
            short.not_enrolled.clone()
        };
    }
    if s.paused {
        return short.paused.clone();
    }
    // `has_data` is the live window's: a pause and a lost network send
    // nothing, so half a minute into either it is empty. The state says
    // what is wrong then, and "no data" is for a loop that has measured
    // nothing yet.
    let case = case_of(s);
    if !s.has_data
        && !matches!(
            case,
            Case::NoNetwork | Case::LocalOutage | Case::WanOutage | Case::TunnelOutage
        )
    {
        return short.no_data.clone();
    }
    // On a phone hotspot the near stop is the phone and everything past it
    // is one leg nobody on the device can split: never "your ISP".
    // Through a VPN, or without an ISP-edge instrument, everything past the
    // router is one leg: never "your ISP", never "beyond your ISP".
    match case {
        Case::Local if s.legs.tether => short.tether_local.clone(),
        Case::Isp | Case::Beyond if s.legs.tether => short.tether.clone(),
        Case::LocalOutage if s.legs.tether => short.tether_local_outage.clone(),
        Case::TunnelOutage => short.tunnel_outage.clone(),
        Case::NoNetwork => short.no_network.clone(),
        Case::InternetBlocked => short.internet_blocked.clone(),
        Case::PartUnreachable => short.part_unreachable.clone(),
        Case::Captive => short.captive.clone(),
        Case::LookupsFailing => short.lookups_failing.clone(),
        Case::Local => {
            if s.legs.wireless {
                short.local.clone()
            } else {
                short.local_wired.clone()
            }
        }
        Case::Isp | Case::Beyond if s.legs.vpn || s.legs.isp_ms.is_none() => {
            short.beyond_no_edge.clone()
        }
        Case::Isp => short.isp.clone(),
        Case::Beyond => short.beyond.clone(),
        Case::LocalOutage => short.local_outage.clone(),
        Case::WanOutage => match s.outage_since.filter(|_| !s.internet_silent_unjudged) {
            Some(since) => short
                .wan_outage
                .replace("{since}", &clock(since, s.tz_offset_s)),
            None => short.wan_outage_unknown.clone(),
        },
        Case::Degraded(Unnamed::RouterSilent) => short.degraded_unsplit.clone(),
        Case::Degraded(Unnamed::RouterUnprobed) => short.degraded_unprobed.clone(),
        Case::Degraded(Unnamed::FarWithheld) => short.degraded_withheld.clone(),
        Case::Degraded(Unnamed::NoSingleHop) => short.degraded.clone(),
        // No figure: no menu row carries a speed result (2026-09-14). The
        // tooltip's sentence and the panel's headline carry it.
        Case::SpeedLow => short.speed_low.clone(),
        Case::Unreliable => short.unreliable.clone(),
        Case::Busy => short.busy.clone(),
        // No figure in the menu, as for Speed: the tooltip and the panel's
        // headline carry it.
        Case::LocalLoss if s.legs.tether => short.tether_local_loss.clone(),
        Case::LocalLoss if s.legs.wireless => short.local_loss.clone(),
        Case::LocalLoss => short.local_loss_wired.clone(),
        Case::Healthy => {
            if s.index.is_some() {
                short.healthy.clone()
            } else {
                short.unknown.clone()
            }
        }
    }
}

/// One hop per line: what the menu shows in place of the old path line.
/// The ISP hop is absent when that leg is not measured at all, and a
/// withheld hop is an em dash rather than a number.
pub fn route_lines(s: &Snapshot) -> Vec<String> {
    let r = &spec().route;
    let ms = |v: Option<f64>| match v {
        Some(v) => quote(v),
        None => "\u{2014}".into(),
    };
    // Through a VPN the last line is the tunnel and all behind it, with no
    // ISP line: an edge instrument is reached through the tunnel too.
    let tunnel = s.vpn.as_ref().filter(|_| s.legs.vpn).map(|v| {
        let template = if v.via < v.probed {
            &r.vpn_partial
        } else {
            &r.vpn
        };
        template.replace("{ms}", &ms(s.legs.internet_ms))
    });
    if s.legs.tether {
        // The phone, then everything past it: no ISP line whatever edge
        // instrument is configured, because that edge is reached through
        // the phone's mobile network.
        let near = if s.legs.wireless { &r.wifi } else { &r.phone };
        return vec![
            near.replace("{ms}", &ms(s.legs.local_ms)),
            tunnel.unwrap_or_else(|| r.past_phone.replace("{ms}", &ms(s.legs.internet_ms))),
        ];
    }
    // A router answering no ping is said, not dashed: the figure is
    // withheld because the router is silent, and the line says so. One
    // never asked is not silent: it is not measured (1.18.0).
    let silent = s.legs.local_ms.is_none();
    let near = match (s.legs.wireless, silent, s.legs.router_unprobed) {
        (true, false, _) => &r.wifi,
        (false, false, _) => &r.wired,
        (true, true, false) => &r.wifi_silent,
        (false, true, false) => &r.wired_silent,
        (true, true, true) => &r.wifi_unprobed,
        (false, true, true) => &r.wired_unprobed,
    };
    let mut out = vec![near.replace("{ms}", &ms(s.legs.local_ms))];
    if let Some(t) = tunnel {
        out.push(t);
        return out;
    }
    if s.legs.isp_ms.is_some() {
        out.push(r.isp.replace("{ms}", &ms(s.legs.isp_ms)));
        out.push(r.internet.replace("{ms}", &ms(s.legs.internet_ms)));
    } else {
        // Without an edge instrument the leg past the router is the ISP and
        // the internet together; "Internet" alone would read as the part
        // past the ISP.
        match (silent, s.legs.total_ms) {
            // Without the near leg there is no split, but the whole trip
            // was measured: a number, named for what it is.
            (true, Some(total)) => out.push(r.round_trip.replace("{ms}", &ms(Some(total)))),
            _ => out.push(r.past_router.replace("{ms}", &ms(s.legs.internet_ms))),
        }
    }
    out
}

/// Line 1 of the tooltip and of the dashboard: the full sentence, with
/// `spec/vpn.json`'s band suffix while the probes measure through a VPN.
pub fn verdict_line(s: &Snapshot) -> String {
    let line = verdict_sentence(s);
    // No band suffix where nothing is measured through anything, nor on
    // the near leg's loss, which is the LAN's and not the tunnel's.
    if s.legs.vpn
        && !s.internet_silent_unjudged
        && !matches!(
            case_of(s),
            Case::TunnelOutage | Case::NoNetwork | Case::LocalLoss | Case::InternetBlocked
        )
    {
        format!(
            "{line}{}",
            hopsense_core::vpn::strings().strings.band_suffix
        )
    } else {
        line
    }
}

fn verdict_sentence(s: &Snapshot) -> String {
    let sp = spec();
    match case_of(s) {
        Case::Local if s.legs.tether => sp.sentences.tether_local.clone(),
        Case::Isp | Case::Beyond if s.legs.tether => sp.sentences.tether.clone(),
        Case::LocalOutage if s.legs.tether => sp.sentences.tether_local_outage.clone(),
        Case::TunnelOutage => sp.sentences.tunnel_outage.clone(),
        Case::NoNetwork => sp.sentences.no_network.clone(),
        Case::InternetBlocked => sp.sentences.internet_blocked.clone(),
        Case::PartUnreachable => sp.sentences.part_unreachable.clone(),
        Case::Captive => match s.captive_since {
            Some(since) => sp
                .sentences
                .captive
                .replace("{since}", &clock(since, s.tz_offset_s)),
            None => sp.sentences.captive_unknown.clone(),
        },
        Case::LookupsFailing => match s.lookups_failing_since {
            // Whose server it is, once a check has settled it.
            _ if s.lookups_cause.is_some() => s
                .lookups_cause
                .as_ref()
                .map(|f| f.sentence())
                .unwrap_or_default(),
            Some(since) => sp
                .sentences
                .lookups_failing
                .replace("{since}", &clock(since, s.tz_offset_s)),
            None => sp.sentences.lookups_failing_unknown.clone(),
        },
        Case::Local => {
            if s.legs.wireless {
                sp.sentences.local.clone()
            } else {
                sp.sentences.local_wired.clone()
            }
        }
        Case::Isp | Case::Beyond if s.legs.vpn || s.legs.isp_ms.is_none() => {
            sp.sentences.beyond_no_edge.clone()
        }
        Case::Isp => sp.sentences.isp.clone(),
        Case::Beyond => sp.sentences.beyond.clone(),
        Case::LocalOutage => sp.sentences.local_outage.clone(),
        Case::WanOutage => match s.outage_since.filter(|_| !s.internet_silent_unjudged) {
            Some(since) => sp
                .sentences
                .wan_outage
                .replace("{since}", &clock(since, s.tz_offset_s)),
            None => sp.sentences.wan_outage_unknown.clone(),
        },
        Case::Degraded(Unnamed::RouterSilent) => sp.sentences.degraded_unsplit.clone(),
        Case::Degraded(Unnamed::RouterUnprobed) => sp.sentences.degraded_unprobed.clone(),
        Case::Degraded(Unnamed::FarWithheld) => sp.sentences.degraded_withheld.clone(),
        Case::Degraded(Unnamed::NoSingleHop) => sp.sentences.degraded.clone(),
        Case::SpeedLow => {
            let w = &sp.sentences;
            match (
                s.speed.down_mbps,
                s.speed.baseline_down,
                s.wifi_band.as_deref(),
            ) {
                (None, _, _) => w.degraded.clone(),
                (Some(down), None, _) => w.speed_low.replace("{down}", &quote(down)),
                (Some(down), Some(usual), None) => w
                    .speed_low_usual
                    .replace("{down}", &quote(down))
                    .replace("{usual}", &quote(usual)),
                (Some(down), Some(usual), Some(band)) => w
                    .speed_low_band
                    .replace("{wifi_band}", band)
                    .replace("{down}", &quote(down))
                    .replace("{usual}", &quote(usual)),
            }
        }
        Case::Unreliable => sp.sentences.unreliable.clone(),
        // On a phone hotspot the line is the phone's connection.
        Case::Busy if s.legs.tether => sp.sentences.busy_tether.clone(),
        Case::Busy => sp.sentences.busy.clone(),
        Case::LocalLoss => {
            let w = &sp.sentences;
            let form = if s.legs.tether {
                &w.tether_local_loss
            } else if s.legs.wireless {
                &w.local_loss
            } else {
                &w.local_loss_wired
            };
            let loss = s.local_loss.as_ref().map_or(0.0, |l| l.loss);
            form.replace("{loss}", &format!("{:.1}%", loss * 100.0))
        }
        Case::Healthy => {
            let base = if s.index.is_some() {
                sp.sentences.healthy.clone()
            } else {
                sp.sentences.unknown.clone()
            };
            match s.index {
                Some(i) => format!(
                    "{base}{}",
                    sp.healthy_suffix.replace("{index}", &i.to_string())
                ),
                None => base,
            }
        }
    }
}

/// One bucket of the hour: its highest round trip (the minute rows'
/// internet medians, 2026-10-13), or `None` for a bucket with no minute
/// row at all.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bucket {
    pub worst_ms: Option<f64>,
}

/// The blocks for a window. The tallest block is the highest round trip in
/// the window, so the shape is relative to the hour it draws; an unmonitored
/// bucket is a space, because unmonitored is not zero.
pub fn sparkline(buckets: &[Bucket]) -> String {
    let sp = &spec().sparkline;
    let worst = buckets
        .iter()
        .filter_map(|b| b.worst_ms)
        .fold(f64::NEG_INFINITY, f64::max);
    if !worst.is_finite() {
        // Nothing measured in the whole window.
        return sp.empty_bucket.repeat(buckets.len());
    }
    let levels = sp.blocks.len();
    // A window with no shape to show is drawn flat at the floor: a steady
    // hour must not read as a wall of full bars, and a 10-to-12 ms drift
    // must not read as a climb. The absolute level is on the lag line.
    let best = buckets
        .iter()
        .filter_map(|b| b.worst_ms)
        .fold(f64::INFINITY, f64::min);
    let flat = worst <= 0.0 || (worst - best) <= worst * sp.flat_within;
    buckets
        .iter()
        .map(|b| match b.worst_ms {
            None => sp.empty_bucket.clone(),
            Some(_) if flat => sp.blocks[0].clone(),
            Some(v) => {
                let share = (v / worst).clamp(0.0, 1.0);
                let idx = ((share * levels as f64).ceil() as usize).clamp(1, levels) - 1;
                sp.blocks[idx].clone()
            }
        })
        .collect()
}

/// The caption under the blocks: what happened in the hour, if anything.
pub fn spark_caption(drops: usize, outages: usize, first_event_at: Option<(f64, i32)>) -> String {
    let sp = &spec().sparkline;
    let Some((at, tz)) = first_event_at else {
        return sp.caption.clone();
    };
    let words = if outages > 0 {
        if outages == 1 {
            sp.event_words.one_outage.clone()
        } else {
            sp.event_words.outages.replace("{n}", &outages.to_string())
        }
    } else if drops == 1 {
        sp.event_words.one_drop.clone()
    } else if drops > 1 {
        sp.event_words.drops.replace("{n}", &drops.to_string())
    } else {
        return sp.caption.clone();
    };
    sp.caption_with_event
        .replace("{events}", &words)
        .replace("{at}", &clock(at, tz))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control::{Legs, Snapshot};

    /// A line degraded by its latency: only then is there something to
    /// apportion. The latency pillar is set low as well as the index,
    /// because blame is only reached when the round trip is the reason.
    use crate::control::Speed;

    fn legs(local: Option<f64>, isp: Option<f64>, beyond: Option<f64>, wireless: bool) -> Snapshot {
        Snapshot {
            state: "ok".into(),
            index: Some(54),
            responsiveness: Some(54.0),
            has_data: true,
            enrolled: true,
            legs: Legs {
                local_ms: local,
                isp_ms: isp,
                internet_ms: beyond,
                total_ms: None,
                wireless,
                tether: false,
                vpn: false,
                router_unprobed: false,
                local_p95: local,
                isp_p95: isp,
                internet_p95: beyond,
            },
            ..Snapshot::default()
        }
    }

    /// A low index is not a latency verdict. On a fine 4 ms / 8 ms path
    /// with a poor Speed the far leg holds most of a small round trip by
    /// nature, and the tray used to say "everything past your router is
    /// slow" (2026-09-23). Nothing is blamed unless latency is the reason.
    #[test]
    fn a_low_index_with_good_latency_blames_no_hop() {
        let mut s = legs(Some(4.3), None, Some(7.7), true);
        s.index = Some(41);
        s.responsiveness = Some(99.0);
        assert_eq!(case_of(&s), Case::Degraded(Unnamed::NoSingleHop));
        // The same path, when its latency is what is low, is apportioned.
        s.responsiveness = Some(40.0);
        assert_eq!(case_of(&s), Case::Beyond);
    }

    /// A MacBook Air, 2026-09-23: Score 27 beside "no single hop accounts
    /// for it", Wi-Fi 3.6 ms and 2.7 ms past the router. Speed pulled it
    /// down, and the sentence now says so, with the figure, its normal and
    /// the band its checks ran on.
    #[test]
    fn a_low_index_names_the_pillar_that_pulled_it_down() {
        let mut s = legs(Some(3.6), None, Some(2.7), true);
        s.index = Some(27);
        s.responsiveness = Some(97.0);
        s.reliability = Some(100.0);
        s.speed = Speed {
            down_mbps: Some(15.0),
            baseline_down: Some(196.0),
            scored: true,
            score: Some(21.4),
            ..Speed::default()
        };
        assert_eq!(case_of(&s), Case::SpeedLow);
        assert_eq!(verdict_line(&s), "Your speed is low: 15 Mbps, usually 196");
        assert_eq!(verdict_short(&s), "Low speed");
        s.wifi_band = Some("2.4 GHz".into());
        assert_eq!(
            verdict_line(&s),
            "Your speed is low on 2.4 GHz: 15 Mbps, usually 196"
        );
        s.speed.baseline_down = None;
        s.speed.down_mbps = Some(4.2);
        assert_eq!(verdict_line(&s), "Your speed is low: 4.2 Mbps");

        // A Speed that may not set the index cannot be what pulled it down.
        s.speed.scored = false;
        assert_eq!(case_of(&s), Case::Degraded(Unnamed::NoSingleHop));

        // Reliability lowest: outages, not the path and not the speed.
        s.reliability = Some(40.0);
        assert_eq!(case_of(&s), Case::Unreliable);
        assert_eq!(verdict_line(&s), "Your connection has been dropping out");
        assert_eq!(verdict_short(&s), "Dropping out");
    }

    /// A MacBook Air, 2026-09-28: its mesh router rebooting, then the agent
    /// reopened, and the panel said "Your connection is fine" with nothing
    /// measured (design/blocked-and-no-network.md). No way out is said as
    /// such, whatever the snapshot's figures, and through a VPN it gets no
    /// band suffix: nothing was measured through anything.
    #[test]
    fn no_network_is_said_and_never_fine() {
        let mut s = legs(None, None, None, true);
        s.state = "no-route".into();
        s.index = None;
        s.responsiveness = None;
        assert_eq!(case_of(&s), Case::NoNetwork);
        assert_eq!(
            verdict_line(&s),
            "No network: this computer can't reach the router or the internet"
        );
        assert_eq!(verdict_short(&s), "No network");
        s.legs.vpn = true;
        assert_eq!(
            verdict_line(&s),
            "No network: this computer can't reach the router or the internet"
        );
        // It outranks a sign-in page and a stale reliability figure alike.
        s.captive_since = Some(1.0);
        s.reliability = Some(100.0);
        assert_eq!(case_of(&s), Case::NoNetwork);
    }

    /// No index, nothing to blame: the agent has not measured enough to
    /// say anything, and says that rather than that all is well.
    #[test]
    fn no_index_says_measuring_not_fine() {
        let mut s = legs(None, None, None, true);
        s.index = None;
        s.responsiveness = None;
        s.reliability = Some(100.0);
        assert_eq!(case_of(&s), Case::Healthy);
        assert_eq!(verdict_line(&s), "Measuring your connection");
        assert_eq!(verdict_short(&s), "Measuring");
        // With an index the healthy words stand, and say the figure.
        s.index = Some(94);
        assert_eq!(verdict_line(&s), "Your connection is fine \u{b7} 94");
        assert_eq!(verdict_short(&s), "Your connection is fine");
    }

    /// A far leg withheld as an inversion (the router answering more
    /// slowly than the internet behind it) is unknown, not zero. Read as
    /// zero it handed the whole trip to the Wi-Fi (2026-09-23).
    #[test]
    fn a_withheld_far_leg_does_not_blame_the_wi_fi() {
        let s = legs(Some(40.0), None, None, true);
        assert_eq!(case_of(&s), Case::Degraded(Unnamed::FarWithheld));
    }

    /// The router answered and the leg past it was withheld: a MacBook Air's
    /// panel on 2026-09-26, a bad Wi-Fi evening, said "the router does not
    /// answer pings" beside a router answering in 55.7 ms, because this
    /// case borrowed the silent router's words. The split failed; the
    /// router did not go quiet, and nothing may say it did.
    #[test]
    fn a_router_that_answers_is_never_called_silent() {
        let mut s = legs(Some(55.7), None, None, true);
        s.legs.total_ms = Some(51.2);
        s.index = Some(38);
        s.responsiveness = Some(38.0);
        assert_eq!(case_of(&s), Case::Degraded(Unnamed::FarWithheld));
        let line = verdict_line(&s);
        assert_eq!(
            line,
            "Your connection is degraded; the lag can't be split at the router, so which side is unknown"
        );
        assert!(!line.contains("does not answer"), "{line}");
        assert_eq!(verdict_short(&s), "Degraded, side unknown");
        // The route lines agree: the router's figure, and a dash past it
        // (never "router silent", and never the round trip in its place).
        assert_eq!(
            route_lines(&s),
            vec!["Wi-Fi 56 ms", "Past router \u{2014} ms"]
        );
        // On a wire the words are the same: they name the router, not the
        // radio.
        s.legs.wireless = false;
        assert_eq!(verdict_line(&s), line);
        assert_eq!(route_lines(&s)[0], "Router 56 ms");
        // The same machine with the paired leg (0.1.43) has the leg past
        // the router, 3.4 ms through the same Wi-Fi, and the Wi-Fi is named.
        s.legs.wireless = true;
        s.legs.internet_ms = Some(3.4);
        s.legs.internet_p95 = Some(3.4);
        assert_eq!(verdict_line(&s), "Your Wi-Fi is the problem");
    }

    /// With the far leg measured past the edge, a congested ISP is named.
    /// Before the daemon fed the right leg this case was unreachable.
    #[test]
    fn a_congested_isp_is_named_when_the_legs_are_the_right_ones() {
        let s = legs(Some(2.0), Some(50.0), Some(10.0), true);
        assert_eq!(case_of(&s), Case::Isp);
    }

    #[test]
    fn each_hop_gets_its_sentence_and_an_ambiguous_split_does_not_guess() {
        // The near leg holds most of the round trip.
        let s = legs(Some(60.0), Some(5.0), Some(10.0), true);
        assert_eq!(verdict_line(&s), "Your Wi-Fi is the problem");
        // The same split on a wire is not "Wi-Fi".
        let s = legs(Some(60.0), Some(5.0), Some(10.0), false);
        assert_eq!(verdict_line(&s), "Your home network is the problem");
        // The ISP's own leg.
        let s = legs(Some(5.0), Some(60.0), Some(10.0), true);
        assert_eq!(verdict_line(&s), "Your ISP's network is slow");
        // Beyond the ISP.
        let s = legs(Some(5.0), Some(10.0), Some(60.0), true);
        assert_eq!(verdict_line(&s), "The internet beyond your ISP is slow");
        // Three even legs name nothing: a verdict wrong about which hop is
        // worse than no verdict — but at 54 the line is not fine either
        // (an airport, 2026-09-19: "Score 29 · poor" beside "Your
        // connection is fine").
        let s = legs(Some(10.0), Some(10.0), Some(10.0), true);
        assert_eq!(
            verdict_line(&s),
            "Your connection is degraded; no single hop accounts for it"
        );
        assert_eq!(verdict_short(&s), "Connection degraded");
        // And a healthy line names nothing at all, whatever the split: the
        // leg beyond the router always holds most of a small round trip.
        let mut healthy = legs(Some(4.3), None, Some(7.7), true);
        healthy.index = Some(94);
        assert_eq!(
            case_of(&healthy),
            Case::Healthy,
            "64% of 12 ms is not a fault"
        );
        assert_eq!(verdict_line(&healthy), "Your connection is fine \u{b7} 94");
        // The boundary is the spec's `good` floor.
        let mut edge = legs(Some(4.3), None, Some(7.7), true);
        edge.index = Some(80);
        assert_eq!(
            case_of(&edge),
            Case::Healthy,
            "80 is good enough to say nothing"
        );
        edge.index = Some(79);
        assert_eq!(
            case_of(&edge),
            Case::Beyond,
            "below it the split is worth naming"
        );
        // Two hops both past the threshold: naming either would be a coin
        // flip, so nothing is named.
        let s = legs(Some(8.0), None, Some(8.0), true);
        assert_eq!(
            case_of(&s),
            Case::Degraded(Unnamed::NoSingleHop),
            "50/50 is not an answer"
        );
        let s = legs(Some(45.0), Some(45.0), Some(10.0), true);
        assert_eq!(
            case_of(&s),
            Case::Degraded(Unnamed::NoSingleHop),
            "45/45/10 names neither"
        );
        // A leg we do not have cannot be blamed, and there is no split at
        // all: the router answers no ping. Said so, with the whole trip.
        let mut s = legs(None, None, Some(60.0), true);
        s.legs.total_ms = Some(533.4);
        s.index = Some(29);
        assert_eq!(case_of(&s), Case::Degraded(Unnamed::RouterSilent));
        assert_eq!(
            verdict_line(&s),
            "Your connection is degraded; the router does not answer pings, so which side is unknown"
        );
        assert_eq!(verdict_short(&s), "Degraded, side unknown");
        assert_eq!(
            route_lines(&s),
            vec!["Wi-Fi \u{b7} router silent", "Round trip 533 ms"]
        );
        // On a wire the silent near hop is the router itself.
        s.legs.wireless = false;
        assert_eq!(route_lines(&s)[0], "Router \u{b7} silent");
        // Above the blame floor the split is not reasoned about at all.
        s.index = Some(90);
        assert_eq!(case_of(&s), Case::Healthy);
    }

    /// A router never asked is not silent. The Zenbook on 2026-10-11 said
    /// "Wi-Fi · router silent" while the agent had not sent it one echo:
    /// its address was routed into a tunnel. The near line and the degraded
    /// sentence say it is not measured; a router asked and silent keeps its
    /// words, and a figure still in the window is shown as a figure.
    #[test]
    fn a_router_never_asked_is_not_measured_rather_than_silent() {
        let mut s = legs(None, None, Some(60.0), true);
        s.legs.total_ms = Some(533.4);
        s.legs.router_unprobed = true;
        s.index = Some(29);
        assert_eq!(case_of(&s), Case::Degraded(Unnamed::RouterUnprobed));
        assert_eq!(
            verdict_line(&s),
            "Your connection is degraded; the router is not measured, so which side is unknown"
        );
        assert_eq!(verdict_short(&s), "Degraded, side unknown");
        assert_eq!(
            route_lines(&s),
            vec!["Wi-Fi \u{b7} router not measured", "Round trip 533 ms"]
        );
        s.legs.wireless = false;
        assert_eq!(route_lines(&s)[0], "Router \u{b7} not measured");
        s.index = Some(90);
        assert_eq!(case_of(&s), Case::Healthy);
        assert_eq!(route_lines(&s)[0], "Router \u{b7} not measured");
        // Through a VPN the near line says the same before the tunnel's.
        s.legs.wireless = true;
        s.legs.vpn = true;
        s.vpn = Some(crate::control::VpnView {
            iface: "tailscale0".into(),
            via: 4,
            probed: 4,
        });
        assert_eq!(
            route_lines(&s),
            vec!["Wi-Fi \u{b7} router not measured", "Via VPN 60 ms"]
        );
        // The router asked and answering: its figure, whatever the flag.
        s.legs.local_ms = Some(2.7);
        assert_eq!(route_lines(&s)[0], "Wi-Fi 2.7 ms");
    }

    #[test]
    fn the_dominance_boundary_is_the_specs_45_percent() {
        let threshold = spec().dominance.min_share_of_total;
        assert_eq!(threshold, 0.45);
        // Exactly 45% of a 100 ms total: named.
        let at = legs(Some(45.0), Some(30.0), Some(25.0), true);
        assert_eq!(case_of(&at), Case::Local, "45% is the boundary and counts");
        // A hair under: not named.
        let under = legs(Some(44.9), Some(30.0), Some(25.1), true);
        assert_eq!(case_of(&under), Case::Degraded(Unnamed::NoSingleHop));
        // The same boundary for the ISP leg and the leg beyond it.
        let isp = legs(Some(30.0), Some(45.0), Some(25.0), true);
        assert_eq!(case_of(&isp), Case::Isp);
        let beyond = legs(Some(30.0), Some(25.0), Some(45.0), true);
        assert_eq!(case_of(&beyond), Case::Beyond);
    }

    #[test]
    fn an_outage_says_what_it_is_and_since_when() {
        let mut s = legs(Some(4.0), None, Some(8.0), true);
        s.state = "local-down".into();
        s.index = None;
        assert_eq!(verdict_line(&s), "Your router is unreachable");
        let mut s = legs(Some(4.0), None, Some(8.0), true);
        s.state = "wan-down".into();
        s.index = None;
        s.outage_since = Some(50_580.0); // 14:03 UTC
        s.tz_offset_s = 0;
        assert_eq!(verdict_line(&s), "No internet since 14:03");
        // The device's own clock: the same instant in India reads 19:33.
        s.tz_offset_s = 19800;
        assert_eq!(verdict_line(&s), "No internet since 19:33");
        // Without an onset there is no time to name, and none is invented.
        s.outage_since = None;
        assert_eq!(verdict_line(&s), "No internet");
    }

    /// A MacBook Air on 2026-09-13: no edge instrument, 207 ms past a 4.4 ms
    /// router, and the panel said "Beyond your ISP is slow". Without an edge
    /// the leg is everything past the router, as the device page says.
    #[test]
    fn without_an_edge_the_slow_leg_is_past_the_router_never_beyond_the_isp() {
        let s = legs(Some(4.4), None, Some(207.0), true);
        assert_eq!(case_of(&s), Case::Beyond);
        assert_eq!(verdict_line(&s), "Everything past your router is slow");
        assert_eq!(
            verdict_short(&Snapshot {
                enrolled: true,
                ..s.clone()
            }),
            "Past router is slow"
        );
        assert_eq!(route_lines(&s), ["Wi-Fi 4.4 ms", "Past router 207 ms"]);
        for line in [verdict_line(&s), verdict_short(&s)] {
            assert!(!line.contains("ISP"), "{line}");
        }
        // With an edge instrument the split exists and the words stay.
        let edged = legs(Some(4.4), Some(3.0), Some(207.0), true);
        assert_eq!(verdict_line(&edged), "The internet beyond your ISP is slow");
    }

    fn through_vpn(mut s: Snapshot, via: usize, probed: usize) -> Snapshot {
        s.legs.vpn = true;
        s.vpn = Some(crate::control::VpnView {
            iface: "ppp0".into(),
            via,
            probed,
        });
        s
    }

    /// Through a VPN nothing names the ISP: the slow leg is past the router,
    /// the long form says "via VPN", the menu route names the tunnel, and a
    /// silence past the router is the tunnel's.
    #[test]
    fn through_a_vpn_no_line_names_the_isp() {
        for isp in [None, Some(3.0), Some(150.0)] {
            let s = through_vpn(legs(Some(4.4), isp, Some(207.0), true), 4, 4);
            assert_eq!(
                verdict_line(&s),
                "Everything past your router is slow \u{b7} via VPN",
                "isp {isp:?}"
            );
            assert_eq!(verdict_short(&s), "Past router is slow");
            assert_eq!(route_lines(&s), ["Wi-Fi 4.4 ms", "Via VPN 207 ms"]);
            for line in [verdict_line(&s), verdict_short(&s)]
                .into_iter()
                .chain(route_lines(&s))
            {
                assert!(!line.contains("ISP"), "{line}");
            }
        }
        let split = through_vpn(legs(Some(4.4), None, Some(207.0), true), 2, 4);
        assert_eq!(route_lines(&split)[1], "Partly via VPN 207 ms");
        let mut healthy = through_vpn(legs(Some(4.4), None, Some(20.0), true), 4, 4);
        healthy.index = Some(92);
        assert_eq!(
            verdict_line(&healthy),
            "Your connection is fine \u{b7} 92 \u{b7} via VPN"
        );
        let mut down = through_vpn(legs(Some(4.4), None, None, true), 4, 4);
        down.state = "tunnel-down".into();
        down.index = None;
        assert_eq!(case_of(&down), Case::TunnelOutage);
        assert_eq!(verdict_line(&down), "VPN down \u{b7} router OK");
        assert_eq!(verdict_short(&down), "VPN down \u{b7} router OK");
        assert_eq!(
            spec().sentences.tunnel_outage,
            hopsense_core::vpn::strings().strings.state_tunnel_down,
            "verdict.json and vpn.json say it the same way"
        );
        // A VPN over a hotspot keeps the hotspot's words, with the suffix.
        let mut hotspot = through_vpn(legs(Some(4.4), None, Some(207.0), false), 4, 4);
        hotspot.legs.tether = true;
        assert_eq!(
            verdict_line(&hotspot),
            "The connection past your phone is slow \u{b7} via VPN"
        );
    }

    /// A sign-in page explains the leg verdicts, so it is said before any
    /// of them, and before failing names; dated when the confirmation is.
    #[test]
    fn a_sign_in_page_outranks_everything_and_is_dated() {
        let mut s = legs(Some(60.0), None, Some(10.0), true);
        s.state = "captive".into();
        s.index = None;
        s.captive_since = Some(50_580.0);
        assert_eq!(case_of(&s), Case::Captive);
        assert_eq!(verdict_short(&s), "Sign-in required");
        assert_eq!(
            verdict_line(&s),
            "Sign-in required since 14:03: this network answers for the internet"
        );
        s.captive_since = None;
        assert_eq!(
            verdict_line(&s),
            "Sign-in required: this network answers for the internet"
        );
        s.lookups_failing_since = Some(50_580.0);
        assert_eq!(
            case_of(&s),
            Case::Captive,
            "above failing names, which it explains"
        );
        let mut answering = s.clone();
        answering.state = "ok".into();
        answering.lookups_failing_since = None;
        answering.index = Some(54);
        assert_eq!(case_of(&answering), Case::Local);
    }

    #[test]
    fn failing_name_lookups_outrank_blame_and_a_confirmed_outage_outranks_them() {
        // A slow Wi-Fi would be named; names failing is the answer instead.
        let mut s = legs(Some(60.0), None, Some(10.0), true);
        s.index = Some(54);
        s.lookups_failing_since = Some(50_580.0);
        assert_eq!(case_of(&s), Case::LookupsFailing);
        assert_eq!(verdict_short(&s), "Name lookups failing");
        assert_eq!(
            verdict_line(&s),
            "Name lookups failing since 14:03: most websites won't open"
        );
        let mut answering = s.clone();
        answering.lookups_failing_since = None;
        assert_eq!(case_of(&answering), Case::Local);
        // No index suffix: "fine · 94" beside failing names would be the
        // contradiction this sentence replaces.
        let mut healthy = legs(Some(4.0), None, Some(8.0), true);
        healthy.index = Some(94);
        healthy.lookups_failing_since = Some(50_580.0);
        assert!(
            !verdict_line(&healthy).contains("94"),
            "{}",
            verdict_line(&healthy)
        );
        let mut down = s.clone();
        down.state = "wan-down".into();
        assert_eq!(case_of(&down), Case::WanOutage);
    }

    /// A withheld index is not a fine one: until 1.11.0 it read "Your
    /// connection is fine" with nothing measured (design/blocked-and-no-network.md).
    #[test]
    fn a_healthy_line_carries_the_index_and_a_withheld_one_does_not() {
        let mut s = legs(Some(10.0), Some(10.0), Some(10.0), true);
        s.index = Some(94);
        assert_eq!(verdict_line(&s), "Your connection is fine \u{b7} 94");
        let mut none = s.clone();
        none.index = None;
        assert_eq!(verdict_line(&none), "Measuring your connection");
    }

    fn lossy(band: &str, loss: f64) -> Option<hopsense_core::score::LocalLoss> {
        Some(hopsense_core::score::LocalLoss {
            loss,
            band: band.into(),
            minutes: 10,
            router: loss,
            anchor: loss,
        })
    }

    /// Two Macs lost 2 to 4 % on their Wi-Fi through a night beside "Your
    /// connection is fine" (2026-10-14, design/wifi-loss.md). A
    /// healthy index beside an amber near leg says the loss instead, with
    /// its window, in the place's own words, never above a degraded line's
    /// own case and never naming the ISP.
    #[test]
    fn a_lossy_near_leg_is_said_in_place_of_fine() {
        let mut s = legs(Some(3.0), None, Some(8.0), true);
        s.index = Some(92);
        s.responsiveness = Some(95.0);
        s.local_loss = lossy("bad", 0.0389);
        assert_eq!(case_of(&s), Case::LocalLoss);
        assert_eq!(
            verdict_line(&s),
            "Your Wi-Fi lost 3.9% of packets in the last 10 minutes"
        );
        assert_eq!(verdict_short(&s), "Wi-Fi packet loss");
        s.local_loss = lossy("warn", 0.0083);
        assert_eq!(
            verdict_line(&s),
            "Your Wi-Fi lost 0.8% of packets in the last 10 minutes"
        );
        let mut wired = s.clone();
        wired.legs.wireless = false;
        assert_eq!(
            verdict_line(&wired),
            "Your home network lost 0.8% of packets in the last 10 minutes"
        );
        assert_eq!(verdict_short(&wired), "Network packet loss");
        let mut phone = s.clone();
        phone.legs.tether = true;
        assert_eq!(
            verdict_line(&phone),
            "The link to your phone lost 0.8% of packets in the last 10 minutes"
        );
        assert_eq!(verdict_short(&phone), "Phone link packet loss");
        // Through a VPN the near leg is still the LAN's: no tunnel suffix.
        let mut vpn = s.clone();
        vpn.legs.vpn = true;
        assert_eq!(verdict_line(&vpn), verdict_line(&s));
        for x in [&s, &wired, &phone] {
            assert!(verdict_short(x).chars().count() <= spec().menu_budget.max_chars);
            assert!(!verdict_line(x).contains("ISP"), "{}", verdict_line(x));
        }
        // Under amber it is fine, and a line still measuring says that.
        s.local_loss = lossy("ok", 0.004);
        assert_eq!(case_of(&s), Case::Healthy);
        s.local_loss = lossy("bad", 0.05);
        s.index = None;
        assert_eq!(verdict_line(&s), "Measuring your connection");
        // A degraded line keeps its own case.
        let mut low = legs(Some(40.0), None, Some(8.0), true);
        low.local_loss = lossy("bad", 0.05);
        assert_eq!(case_of(&low), Case::Local);
        // An outage outranks it, as it outranks fine.
        let mut down = legs(Some(3.0), None, Some(8.0), true);
        down.index = Some(92);
        down.local_loss = lossy("bad", 0.05);
        down.state = "local-down".into();
        assert_eq!(case_of(&down), Case::LocalOutage);
    }

    /// The spec says the window and the thresholds and `score::local_loss`
    /// uses them: they may not differ, and the words name that window.
    #[test]
    fn the_loss_block_is_the_models() {
        use hopsense_core::score;
        // Read here only: the tray needs the words, the model the numbers.
        let raw: serde_json::Value = serde_json::from_str(SPEC).unwrap();
        let l = &raw["local_loss"];
        let window_minutes = l["window_minutes"].as_u64().unwrap();
        assert_eq!(window_minutes as f64 * 60.0, score::LOCAL_LOSS_WINDOW_S);
        assert_eq!(
            l["min_minutes"].as_u64(),
            Some(score::LOCAL_LOSS_MIN_MINUTES as u64)
        );
        assert_eq!(l["warn"].as_f64(), Some(score::LOCAL_LOSS_WARN));
        assert_eq!(l["bad"].as_f64(), Some(score::LOCAL_LOSS_BAD));
        let w = &spec().sentences;
        for form in [&w.local_loss, &w.local_loss_wired, &w.tether_local_loss] {
            assert!(
                form.contains(&format!("last {window_minutes} minutes")),
                "{form}"
            );
        }
    }

    #[test]
    fn the_sparkline_scales_to_its_own_window_and_leaves_gaps_blank() {
        let n = spec().sparkline.buckets;
        let blocks = &spec().sparkline.blocks;
        // Empty window: all spaces, never a flat floor of blocks.
        let empty: Vec<Bucket> = vec![Bucket { worst_ms: None }; n];
        assert_eq!(sparkline(&empty), " ".repeat(n));
        // Flat window: no shape to show, so the floor rather than a wall
        // of full bars.
        let flat: Vec<Bucket> = vec![
            Bucket {
                worst_ms: Some(12.0)
            };
            n
        ];
        assert_eq!(sparkline(&flat), blocks[0].repeat(n));
        // A drift inside the flat band is still flat: 10 to 11 ms is not a
        // climb worth drawing.
        let mut drift = flat.clone();
        drift[10] = Bucket {
            worst_ms: Some(12.9),
        };
        assert_eq!(
            sparkline(&drift),
            blocks[0].repeat(n),
            "a 7% drift has no shape"
        );
        // A single spike: one full block, the rest at the floor.
        let mut spike = flat.clone();
        spike[7] = Bucket {
            worst_ms: Some(240.0),
        };
        let line = sparkline(&spike);
        let chars: Vec<char> = line.chars().collect();
        assert_eq!(chars.len(), n);
        assert_eq!(chars[7].to_string(), blocks[blocks.len() - 1]);
        assert_eq!(chars[0].to_string(), blocks[0]);
        // Gaps: the unmonitored buckets are spaces, the rest still scale.
        let mut gaps = spike.clone();
        gaps[0] = Bucket { worst_ms: None };
        gaps[1] = Bucket { worst_ms: None };
        let chars: Vec<char> = sparkline(&gaps).chars().collect();
        assert_eq!(chars[0], ' ');
        assert_eq!(chars[1], ' ');
        assert_eq!(chars[7].to_string(), blocks[blocks.len() - 1]);
        // A middling value lands in the middle of the scale.
        let mut mid = flat.clone();
        mid[3] = Bucket {
            worst_ms: Some(24.0),
        };
        mid[4] = Bucket {
            worst_ms: Some(48.0),
        };
        let chars: Vec<char> = sparkline(&mid).chars().collect();
        assert_eq!(
            chars[4].to_string(),
            blocks[blocks.len() - 1],
            "the worst is full"
        );
        assert!(
            blocks
                .iter()
                .position(|b| *b == chars[3].to_string())
                .unwrap()
                < blocks.len() - 1,
            "half the worst is not a full block"
        );
    }

    #[test]
    fn the_caption_names_what_happened_or_says_nothing_extra() {
        assert_eq!(spark_caption(0, 0, None), "last hour");
        assert_eq!(
            spark_caption(1, 0, Some((seven_twelve(), 0))),
            "last hour \u{b7} one drop at 07:12"
        );
        assert_eq!(
            spark_caption(3, 0, Some((seven_twelve(), 0))),
            "last hour \u{b7} 3 drops at 07:12"
        );
        assert_eq!(
            spark_caption(0, 1, Some((seven_twelve(), 0))),
            "last hour \u{b7} one outage at 07:12"
        );
        assert_eq!(
            spark_caption(2, 2, Some((seven_twelve(), 0))),
            "last hour \u{b7} 2 outages at 07:12",
            "an outage outranks a drop"
        );
        // A time with no event is still just the hour.
        assert_eq!(spark_caption(0, 0, Some((seven_twelve(), 0))), "last hour");
    }

    /// On a phone hotspot the hop past the phone is the phone's mobile
    /// connection and the internet behind it; nothing on the device can
    /// split them, so no case may name the subscriber's ISP.
    #[test]
    fn a_tether_never_names_the_isp_and_its_route_is_the_phone() {
        let tethered = |local, isp, beyond, wireless| {
            let mut s = legs(local, isp, beyond, wireless);
            s.legs.tether = true;
            s
        };
        let cases = [
            tethered(Some(60.0), Some(5.0), Some(10.0), true),
            tethered(Some(60.0), None, Some(10.0), false),
            tethered(Some(5.0), Some(60.0), Some(10.0), true),
            tethered(Some(5.0), Some(10.0), Some(60.0), false),
            tethered(Some(5.0), None, Some(60.0), true),
        ];
        for s in &cases {
            for line in [verdict_line(s), verdict_short(s)] {
                assert!(!line.contains("ISP"), "{line:?} names the ISP on a tether");
                assert!(!line.contains("outer"), "{line:?} calls the phone a router");
            }
            assert!(verdict_short(s).chars().count() <= spec().menu_budget.max_chars);
            for line in route_lines(s) {
                assert!(!line.starts_with("ISP"), "{line:?} on a tether");
                assert!(line.chars().count() <= spec().menu_budget.max_chars);
            }
        }
        assert_eq!(
            verdict_line(&cases[0]),
            "The link to your phone is the problem"
        );
        assert_eq!(verdict_short(&cases[0]), "Link to phone is slow");
        assert_eq!(
            verdict_line(&cases[2]),
            "The connection past your phone is slow"
        );
        assert_eq!(
            verdict_line(&cases[3]),
            "The connection past your phone is slow"
        );
        assert_eq!(verdict_short(&cases[4]), "Past your phone is slow");
        // Wireless hotspot: the near hop is still Wi-Fi; on a wire it is the
        // phone. Two lines, whatever edge instrument is configured.
        assert_eq!(
            route_lines(&cases[2]),
            vec!["Wi-Fi 5.0 ms", "Past phone 10 ms"]
        );
        assert_eq!(
            route_lines(&cases[1]),
            vec!["Phone 60 ms", "Past phone 10 ms"]
        );
        let mut down = tethered(None, None, None, true);
        down.state = "local-down".into();
        assert_eq!(verdict_line(&down), "Your phone is unreachable");
        assert_eq!(verdict_short(&down), "Phone unreachable");
        // The same splits off a tether keep their words: the gate is the
        // kind, not a change to the rule.
        let mut home = cases[2].clone();
        home.legs.tether = false;
        assert_eq!(verdict_line(&home), "Your ISP's network is slow");
    }

    /// This computer using most of its line, held since `since`, judged at
    /// `t` (design/own-traffic.md).
    fn filling(mut s: Snapshot, t: f64, since: f64) -> Snapshot {
        s.t = t;
        s.own = Some(crate::own_traffic::Reading {
            down_mbps: 170.0,
            line_down_mbps: Some(200.0),
            down_share: Some(0.85),
            down_busy: true,
            level: crate::own_traffic::Level::Most,
            most_since: Some(since),
            ..Default::default()
        });
        s
    }

    /// The delay rose and this computer has been using most of the line for
    /// the minute the delay was read from: the tray names this computer,
    /// not the hop the download made slow.
    #[test]
    fn this_computer_is_named_when_the_delay_rose_and_it_fills_the_line() {
        let t = 10_000.0;
        // The Wi-Fi holds the trip: without the download it would be Local.
        let wifi = legs(Some(80.0), None, Some(20.0), true);
        assert_eq!(case_of(&wifi), Case::Local);
        let busy = filling(wifi.clone(), t, t - 60.0);
        assert_eq!(case_of(&busy), Case::Busy);
        assert_eq!(
            verdict_line(&busy),
            "Slow because this computer is using most of your line"
        );
        assert_eq!(verdict_short(&busy), "This computer is busy");
        assert!(verdict_short(&busy).chars().count() <= spec().menu_budget.max_chars);
        // Above every hop and the degraded forms.
        for s in [
            legs(Some(3.0), None, Some(97.0), true),
            legs(Some(5.0), Some(60.0), Some(10.0), true),
            legs(None, None, Some(60.0), true),
            legs(Some(40.0), None, None, true),
            legs(Some(45.0), Some(45.0), Some(10.0), true),
        ] {
            assert_ne!(case_of(&s), Case::Busy);
            assert_eq!(case_of(&filling(s, t, t - 90.0)), Case::Busy);
        }
        // Not yet the minute: the hop is still named.
        assert_eq!(case_of(&filling(wifi.clone(), t, t - 30.0)), Case::Local);
        // Some of the line, however long, is not the cause.
        let mut some = filling(wifi.clone(), t, t - 600.0);
        some.own.as_mut().unwrap().level = crate::own_traffic::Level::Busy;
        assert_eq!(case_of(&some), Case::Local);
        // No line, no share, no most: never the case.
        let mut no_line = filling(wifi.clone(), t, t - 600.0);
        let o = no_line.own.as_mut().unwrap();
        (o.line_down_mbps, o.down_share, o.most_since) = (None, None, None);
        o.level = crate::own_traffic::Level::Busy;
        assert_eq!(case_of(&no_line), Case::Local);
    }

    /// The gate is the one that lets the tray blame a hop: an index below
    /// the blame floor, made low by its delay. Above the case sit only the
    /// cases that explain more than a download can.
    #[test]
    fn the_busy_case_keeps_its_place_in_the_order() {
        let t = 10_000.0;
        let busy = filling(legs(Some(80.0), None, Some(20.0), true), t, t - 120.0);
        // A healthy index: the tooltip and the panel say it, the case does not.
        let mut healthy = busy.clone();
        healthy.index = Some(85);
        assert_eq!(case_of(&healthy), Case::Healthy);
        // Delay fine, the index low for another pillar: that pillar.
        let mut speed = busy.clone();
        speed.responsiveness = Some(95.0);
        speed.reliability = Some(100.0);
        speed.speed = Speed {
            down_mbps: Some(15.0),
            scored: true,
            score: Some(20.0),
            ..Speed::default()
        };
        assert_eq!(case_of(&speed), Case::SpeedLow);
        let mut dropping = speed.clone();
        dropping.speed = Speed::default();
        dropping.reliability = Some(30.0);
        assert_eq!(case_of(&dropping), Case::Unreliable);
        // Everything above it outranks it.
        let mut names = busy.clone();
        names.lookups_failing_since = Some(t - 300.0);
        assert_eq!(case_of(&names), Case::LookupsFailing);
        for (state, case) in [
            ("wan-down", Case::WanOutage),
            ("local-down", Case::LocalOutage),
            ("tunnel-down", Case::TunnelOutage),
            ("captive", Case::Captive),
            ("no-route", Case::NoNetwork),
        ] {
            let mut s = busy.clone();
            s.state = state.into();
            assert_eq!(case_of(&s), case, "{state}");
        }
        // A sentence, not a re-score: the mark keeps the index's band.
        let mark = crate::tray::mark_of(&busy, t);
        assert_eq!(
            mark.state,
            crate::tray::icon::IconState::Scored(54),
            "the index's own mark"
        );
    }

    /// On a phone hotspot the line is the phone's connection, and through a
    /// VPN the band suffix says the figures are the tunnel's; neither names
    /// the ISP, and no form speaks for anyone but this computer.
    #[test]
    fn the_busy_words_never_name_the_isp_or_the_household() {
        let t = 10_000.0;
        let home = filling(legs(Some(80.0), None, Some(20.0), true), t, t - 60.0);
        let mut phone = home.clone();
        phone.legs.tether = true;
        assert_eq!(case_of(&phone), Case::Busy);
        assert_eq!(
            verdict_line(&phone),
            "Slow because this computer is using most of the phone's connection"
        );
        let mut tunnel = home.clone();
        tunnel.legs.vpn = true;
        assert_eq!(case_of(&tunnel), Case::Busy);
        assert_eq!(
            verdict_line(&tunnel),
            format!(
                "Slow because this computer is using most of your line{}",
                hopsense_core::vpn::strings().strings.band_suffix
            )
        );
        for s in [&home, &phone, &tunnel] {
            for line in [verdict_line(s), verdict_short(s)] {
                assert!(!line.contains("ISP"), "{line:?}");
                for word in ["household", "home", "family", "devices"] {
                    assert!(!line.to_lowercase().contains(word), "{line:?}");
                }
                assert!(line.to_lowercase().contains("this computer"), "{line:?}");
            }
        }
    }

    /// The words are the spec's: every form the tray says about this
    /// computer is read from verdict.json, and the two numbers that decide
    /// the case are the spec's too.
    #[test]
    fn the_busy_words_are_the_specs() {
        let raw: serde_json::Value = serde_json::from_str(SPEC).unwrap();
        let w = &spec().own_traffic;
        let o = &raw["own_traffic"];
        assert_eq!(
            spec().sentences.busy,
            raw["sentences"]["busy"].as_str().unwrap()
        );
        assert_eq!(
            spec().sentences.busy_tether,
            raw["sentences"]["busy_tether"].as_str().unwrap()
        );
        assert_eq!(
            spec().sentences_short.busy,
            raw["sentences_short"]["busy"].as_str().unwrap()
        );
        for (code, key) in [
            (&w.most, "most"),
            (&w.most_tether, "most_tether"),
            (&w.down, "down"),
            (&w.up, "up"),
            (&w.tooltip, "tooltip"),
            (&w.tooltip_most, "tooltip_most"),
        ] {
            assert_eq!(code, o[key].as_str().unwrap(), "{key}");
        }
        assert_eq!(w.most_share, 0.7);
        assert_eq!(
            w.sustained_s, 60.0,
            "the minute the index's delay is read from"
        );
        // The panel's words are in the same block.
        for key in ["rate", "tip_rates", "tip_share", "tip_line", "tip_no_line"] {
            assert!(o[key].as_str().is_some_and(|v| !v.is_empty()), "{key}");
        }
    }

    /// 07:12 UTC, as seconds into a day.
    fn seven_twelve() -> f64 {
        (7 * 3600 + 12 * 60) as f64
    }

    /// A degraded line whose medians and tails are given apart: near and
    /// far as (p50, p95), the ISP's too when an edge is seated.
    fn tails(near: (f64, f64), isp: Option<(f64, f64)>, far: (f64, f64)) -> Snapshot {
        let mut s = legs(Some(near.0), isp.map(|i| i.0), Some(far.0), true);
        s.legs.local_p95 = Some(near.1);
        s.legs.isp_p95 = isp.map(|i| i.1);
        s.legs.internet_p95 = Some(far.1);
        s
    }

    /// A Wi-Fi that retries: its median steady at 4 ms, its tail at 60, and
    /// 16 ms past the router at the median (22 at the tail). The index is 78
    /// because of the delay, which is the tail, and the median's split said
    /// "Everything past your router is slow" while the device page, from
    /// the same minutes, said the slow tail was in the Wi-Fi.
    #[test]
    fn a_wi_fi_that_retries_is_named_by_its_tail_not_the_far_legs_median() {
        let mut s = tails((4.0, 60.0), None, (16.0, 22.0));
        s.index = Some(78);
        s.responsiveness = Some(76.8);
        assert_eq!(case_of(&s), Case::Local);
        assert_eq!(verdict_line(&s), "Your Wi-Fi is the problem");
        // The figures a person reads are still the medians.
        assert_eq!(route_lines(&s), vec!["Wi-Fi 4.0 ms", "Past router 16 ms"]);
        // And the reverse: a far leg slow at the tail behind a Wi-Fi whose
        // median is the larger share is the far leg's.
        let s = tails((12.0, 14.0), None, (8.0, 90.0));
        assert_eq!(case_of(&s), Case::Beyond);
    }

    /// The tray's split is the per-app rule's (`apps::blame`), which the
    /// device page and the per-app verdicts name a hop by: the same figures
    /// give the same hop, or none, on either, with an edge seated or not,
    /// across the boundary and the ties. The threshold is one number in two
    /// specs, held equal here so the two cannot drift on it.
    #[test]
    fn the_trays_split_is_the_per_app_blame_rule() {
        let apps = hopsense_core::apps::spec();
        assert_eq!(
            spec().dominance.min_share_of_total,
            apps.blame.min_share_of_total
        );
        let values = [
            0.0, 0.5, 2.0, 4.5, 5.0, 10.0, 20.0, 22.0, 44.9, 45.0, 55.0, 60.0, 100.0,
        ];
        let mut cases = 0;
        for near in values {
            for beyond in values {
                for isp in std::iter::once(None).chain(values.iter().copied().map(Some)) {
                    let s = tails((1.0, near), isp.map(|i| (1.0, i)), (1.0, beyond));
                    let figures = hopsense_core::apps::BasisFigures {
                        near_p95: Some(near),
                        isp_p95: isp,
                        beyond_p95: Some(beyond),
                        ..Default::default()
                    };
                    let want = match hopsense_core::apps::blame(apps, &figures) {
                        Some(hopsense_core::apps::Leg::Local) => Case::Local,
                        Some(hopsense_core::apps::Leg::Isp) => Case::Isp,
                        Some(hopsense_core::apps::Leg::Beyond) => Case::Beyond,
                        None => Case::Degraded(Unnamed::NoSingleHop),
                    };
                    assert_eq!(case_of(&s), want, "near {near} isp {isp:?} beyond {beyond}");
                    cases += 1;
                }
            }
        }
        assert_eq!(cases, 13 * 13 * 14);
    }

    /// The boundaries of the split, restated at the tail, each with medians
    /// that would have said something else.
    #[test]
    fn the_dominance_boundary_is_the_specs_45_percent_of_the_tail() {
        // Exactly 45% of a 100 ms tail: named; the medians put the Wi-Fi
        // at 10%.
        let at = tails((2.0, 45.0), Some((8.0, 30.0)), (10.0, 25.0));
        assert_eq!(case_of(&at), Case::Local, "45% is the boundary and counts");
        // A hair under: not named, whatever the medians say.
        let under = tails((40.0, 44.9), Some((5.0, 30.0)), (5.0, 25.1));
        assert_eq!(case_of(&under), Case::Degraded(Unnamed::NoSingleHop));
        // A tie at the tail names nothing, though the medians single one out.
        let tie = tails((2.0, 50.0), None, (20.0, 50.0));
        assert_eq!(
            case_of(&tie),
            Case::Degraded(Unnamed::NoSingleHop),
            "50/50 is not an answer"
        );
        let tie = tails((2.0, 45.0), Some((2.0, 45.0)), (20.0, 10.0));
        assert_eq!(
            case_of(&tie),
            Case::Degraded(Unnamed::NoSingleHop),
            "45/45/10 names neither"
        );
        // With an edge seated, the ISP is named by its own tail; at the
        // median the leg beyond it held most of the trip.
        let isp = tails((3.0, 30.0), Some((5.0, 45.0)), (20.0, 25.0));
        assert_eq!(case_of(&isp), Case::Isp);
        assert_eq!(verdict_line(&isp), "Your ISP's network is slow");
        let beyond = tails((30.0, 30.0), Some((5.0, 25.0)), (10.0, 45.0));
        assert_eq!(case_of(&beyond), Case::Beyond);
        assert_eq!(
            verdict_line(&beyond),
            "The internet beyond your ISP is slow"
        );
    }

    /// A median known and a tail withheld (the subtraction inverted at
    /// p95): the split is not made, and it is never made on the medians
    /// instead. The far leg's median withheld keeps its own reason.
    #[test]
    fn a_withheld_tail_leaves_the_split_unmade_and_never_falls_back_to_the_median() {
        let mut s = tails((4.0, 60.0), None, (16.0, 22.0));
        s.legs.internet_p95 = None;
        assert_eq!(case_of(&s), Case::Degraded(Unnamed::FarWithheld));
        let mut s = tails((4.0, 60.0), None, (16.0, 22.0));
        s.legs.local_p95 = None;
        assert_eq!(case_of(&s), Case::Degraded(Unnamed::FarWithheld));
        // With an edge seated, the ISP's tail is needed as its median was.
        let mut s = tails((3.0, 30.0), Some((5.0, 45.0)), (20.0, 25.0));
        s.legs.isp_p95 = None;
        assert_eq!(case_of(&s), Case::Degraded(Unnamed::FarWithheld));
        // A tail with no median does not make a split either: the reasons
        // that come before the tails stand.
        let mut s = tails((4.0, 60.0), None, (16.0, 22.0));
        s.legs.internet_ms = None;
        assert_eq!(case_of(&s), Case::Degraded(Unnamed::FarWithheld));
        let mut s = tails((4.0, 60.0), None, (16.0, 22.0));
        s.legs.local_ms = None;
        assert_eq!(case_of(&s), Case::Degraded(Unnamed::RouterSilent));
        s.legs.router_unprobed = true;
        assert_eq!(case_of(&s), Case::Degraded(Unnamed::RouterUnprobed));
    }

    /// The gates come before the tails: a healthy 4 ms / 8 ms line names
    /// nothing whatever its tail, a low index with good latency names the
    /// pillar, and this computer's own download is said before any hop.
    #[test]
    fn the_gates_decide_before_the_tail_does() {
        let mut healthy = tails((4.0, 60.0), None, (8.0, 9.0));
        healthy.index = Some(92);
        healthy.responsiveness = Some(95.0);
        assert_eq!(case_of(&healthy), Case::Healthy);
        let mut slow = tails((4.0, 60.0), None, (8.0, 9.0));
        slow.index = Some(41);
        slow.responsiveness = Some(99.0);
        assert_eq!(case_of(&slow), Case::Degraded(Unnamed::NoSingleHop));
    }

    /// The hotspot and VPN forms are the same case's, whichever statistic
    /// chose it: the retrying link named by its tail says what a link
    /// slow at the median says.
    #[test]
    fn the_tether_and_vpn_words_are_unchanged_for_a_case_chosen_by_the_tail() {
        let by_tail = || tails((4.0, 60.0), None, (16.0, 22.0));
        let by_median = || legs(Some(60.0), None, Some(16.0), true);
        let mut t = by_tail();
        t.legs.tether = true;
        let mut m = by_median();
        m.legs.tether = true;
        assert_eq!(case_of(&t), Case::Local);
        assert_eq!(verdict_line(&t), "The link to your phone is the problem");
        assert_eq!(verdict_line(&t), verdict_line(&m));
        assert_eq!(verdict_short(&t), verdict_short(&m));
        let t = through_vpn(by_tail(), 4, 4);
        let m = through_vpn(by_median(), 4, 4);
        assert_eq!(case_of(&t), Case::Local);
        assert_eq!(verdict_line(&t), verdict_line(&m));
        assert_eq!(verdict_short(&t), verdict_short(&m));
        assert!(!verdict_line(&t).contains("ISP"), "{}", verdict_line(&t));
        // The far leg's tail on a hotspot and through a VPN.
        let mut t = tails((12.0, 14.0), None, (8.0, 90.0));
        t.legs.tether = true;
        assert_eq!(verdict_line(&t), "The connection past your phone is slow");
        let t = through_vpn(tails((12.0, 14.0), None, (8.0, 90.0)), 4, 4);
        assert_eq!(
            verdict_line(&t),
            "Everything past your router is slow \u{b7} via VPN"
        );
    }

    /// This computer refusing every probe to the internet while the router
    /// answers (verdict.json 1.21.0): neither "fine" nor "measuring", said
    /// below every case that explains more and above any blame, and with
    /// no VPN suffix, since nothing is measured through the tunnel either.
    #[test]
    fn an_internet_this_computer_refuses_is_not_measured_rather_than_fine() {
        let mut s = legs(Some(3.0), None, None, true);
        s.index = None;
        s.responsiveness = None;
        s.reliability = Some(100.0);
        s.internet_blocked = Some("Operation not permitted (os error 1)".into());
        assert_eq!(case_of(&s), Case::InternetBlocked);
        assert_eq!(
            verdict_line(&s),
            "The internet is not measured: this computer blocks the probes to it"
        );
        assert_eq!(verdict_short(&s), "Internet not measured");
        assert!(verdict_short(&s).chars().count() <= spec().menu_budget.max_chars);
        s.legs.vpn = true;
        assert_eq!(
            verdict_line(&s),
            "The internet is not measured: this computer blocks the probes to it"
        );
        s.legs.vpn = false;
        // Above any blame: a slow Wi-Fi beside it is not the answer.
        let mut slow = s.clone();
        slow.legs.local_ms = Some(80.0);
        slow.index = Some(40);
        slow.responsiveness = Some(40.0);
        assert_eq!(case_of(&slow), Case::InternetBlocked);
        // Below what explains more: no network, a sign-in page, an outage,
        // failing names.
        for (state, case) in [
            ("no-route", Case::NoNetwork),
            ("captive", Case::Captive),
            ("local-down", Case::LocalOutage),
            ("wan-down", Case::WanOutage),
            ("tunnel-down", Case::TunnelOutage),
        ] {
            let mut t = s.clone();
            t.state = state.into();
            assert_eq!(case_of(&t), case, "{state}");
        }
        let mut names = s.clone();
        names.lookups_failing_since = Some(50_580.0);
        assert_eq!(case_of(&names), Case::LookupsFailing);
        // Without it the same snapshot is the measuring line it was.
        s.internet_blocked = None;
        assert_eq!(case_of(&s), Case::Healthy);
        assert_eq!(verdict_line(&s), "Measuring your connection");
    }

    /// The new forms are the spec's, read from the file.
    #[test]
    fn the_internet_blocked_forms_are_the_specs() {
        let raw: serde_json::Value = serde_json::from_str(SPEC).unwrap();
        assert_eq!(
            spec().sentences.internet_blocked,
            raw["sentences"]["internet_blocked"].as_str().unwrap()
        );
        assert_eq!(
            spec().sentences_short.internet_blocked,
            raw["sentences_short"]["internet_blocked"].as_str().unwrap()
        );
    }

    /// Part of the internet not answering while the rest does (verdict.json
    /// 1.23.0): said in place of "fine" and of any hop's blame, below every
    /// case that keeps its own words, and the index is left as it is.
    #[test]
    fn part_of_the_internet_not_answering_is_said_below_what_explains_more() {
        let mut fine = legs(Some(3.0), None, Some(10.0), true);
        fine.index = Some(93);
        fine.responsiveness = Some(95.0);
        assert_eq!(case_of(&fine), Case::Healthy);
        let mut s = fine.clone();
        s.part_unreachable_since = Some(50_580.0);
        assert_eq!(case_of(&s), Case::PartUnreachable);
        assert_eq!(s.index, Some(93), "the index stands");
        assert_eq!(verdict_line(&s), "Part of the internet isn't answering");
        assert_eq!(verdict_short(&s), "Part of internet down");
        assert!(verdict_short(&s).chars().count() <= spec().menu_budget.max_chars);
        // Above any blame: the loss it costs is no hop's.
        for (local, beyond) in [(80.0, 10.0), (3.0, 90.0)] {
            let mut slow = s.clone();
            slow.legs.local_ms = Some(local);
            slow.legs.local_p95 = Some(local);
            slow.legs.internet_ms = Some(beyond);
            slow.legs.internet_p95 = Some(beyond);
            slow.index = Some(31);
            slow.responsiveness = Some(24.0);
            assert_eq!(case_of(&slow), Case::PartUnreachable, "{local} {beyond}");
            slow.part_unreachable_since = None;
            assert!(
                matches!(case_of(&slow), Case::Local | Case::Beyond),
                "without it, a hop: {:?}",
                case_of(&slow)
            );
        }
        // Below what explains more.
        for (state, case) in [
            ("no-route", Case::NoNetwork),
            ("captive", Case::Captive),
            ("local-down", Case::LocalOutage),
            ("wan-down", Case::WanOutage),
            ("tunnel-down", Case::TunnelOutage),
        ] {
            let mut t = s.clone();
            t.state = state.into();
            assert_eq!(case_of(&t), case, "{state}");
        }
        let mut names = s.clone();
        names.lookups_failing_since = Some(50_580.0);
        assert_eq!(case_of(&names), Case::LookupsFailing);
        let mut blocked = s.clone();
        blocked.internet_blocked = Some("Operation not permitted".into());
        assert_eq!(case_of(&blocked), Case::InternetBlocked);
        // Through a VPN the band suffix says where it was measured.
        let mut vpn = s.clone();
        vpn.legs.vpn = true;
        assert_eq!(
            verdict_line(&vpn),
            "Part of the internet isn't answering \u{b7} via VPN"
        );
    }

    /// Its forms are the spec's, read from the file.
    #[test]
    fn the_part_unreachable_forms_are_the_specs() {
        let raw: serde_json::Value = serde_json::from_str(SPEC).unwrap();
        assert_eq!(
            spec().sentences.part_unreachable,
            raw["sentences"]["part_unreachable"].as_str().unwrap()
        );
        assert_eq!(
            spec().sentences_short.part_unreachable,
            raw["sentences_short"]["part_unreachable"].as_str().unwrap()
        );
        assert_eq!(spec().part.event, raw["part"]["event"].as_str().unwrap());
    }

    /// The Lag a minute was scored from, taken apart: the internet leg's
    /// p75, jitter and loss.
    fn scored(p75: f64, jitter: f64, loss: f64) -> Option<hopsense_core::score::LagParts> {
        hopsense_core::score::lag_parts(&hopsense_core::series::Stats {
            count: 120,
            loss: Some(loss),
            p50: Some(p75 - 2.0),
            p75: Some(p75),
            p95: Some(p75 + 10.0),
            jitter: Some(jitter),
            last: Some(p75),
            max: Some(p75 + 20.0),
        })
    }

    /// A home's Wi-Fi losing 4 % of router and anchor echoes alike with
    /// no added delay: near 3 ms (6 at p95), far 15 (25), the internet's
    /// p75 20 ms with jitter 3 and the same 4 % lost. Lag 64.5 ms, 40 of it
    /// the loss; Responsiveness 76.9, the index 79.
    fn wifi_losing() -> Snapshot {
        let mut s = legs(Some(3.0), None, Some(15.0), true);
        s.legs.local_p95 = Some(6.0);
        s.legs.internet_p95 = Some(25.0);
        s.index = Some(79);
        s.responsiveness = Some(76.9);
        s.local_loss = lossy("bad", 0.04);
        s.scored_lag_parts = scored(20.0, 3.0, 0.04);
        s
    }

    /// Loss on the Wi-Fi heavy enough to pull the index under good was
    /// blamed by the delay's tail, which a lost packet does not enter: "Everything past
    /// your router is slow" beside a Wi-Fi leg drawn red for that loss, and
    /// at 1 % the same line said the Wi-Fi's loss. More loss turned the
    /// right answer into the wrong one (2026-11-15).
    #[test]
    fn wi_fi_loss_that_lowers_the_score_names_the_wi_fi_not_past_the_router() {
        let s = wifi_losing();
        assert_eq!(case_of(&s), Case::LocalLoss);
        assert_eq!(
            verdict_line(&s),
            "Your Wi-Fi lost 4.0% of packets in the last 10 minutes"
        );
        assert_eq!(verdict_short(&s), "Wi-Fi packet loss");
        let mut wired = s.clone();
        wired.legs.wireless = false;
        assert_eq!(
            verdict_line(&wired),
            "Your home network lost 4.0% of packets in the last 10 minutes"
        );
        legs_case_beyond(&s);
    }

    /// The same snapshot without the near leg's loss: what the tray said.
    fn legs_case_beyond(s: &Snapshot) -> Snapshot {
        let mut x = s.clone();
        x.local_loss = None;
        assert_eq!(case_of(&x), Case::Beyond);
        x
    }

    /// What must keep its answer beside the rule.
    #[test]
    fn wi_fi_loss_below_good_keeps_every_other_answer() {
        // A line slow past the router with the Wi-Fi amber at 0.6 %: 6 ms
        // of a 75.5 ms Lag.
        let mut slow = legs(Some(3.0), None, Some(60.0), true);
        slow.legs.local_p95 = Some(6.0);
        slow.legs.internet_p95 = Some(70.0);
        slow.index = Some(72);
        slow.responsiveness = Some(73.6);
        slow.local_loss = lossy("warn", 0.006);
        slow.scored_lag_parts = scored(65.0, 3.0, 0.006);
        assert_eq!(case_of(&slow), Case::Beyond);
        // The internet leg losing 4 % while the Wi-Fi loses 0.6 %: the loss
        // is past the router, and the answer is the one without the rule.
        let mut far_loss = wifi_losing();
        far_loss.local_loss = lossy("warn", 0.006);
        assert_eq!(case_of(&far_loss), case_of(&legs_case_beyond(&far_loss)));
        // A healthy line with 1 % on the Wi-Fi says the loss in place of
        // fine, as before.
        let mut healthy = legs(Some(3.0), None, Some(8.0), true);
        healthy.index = Some(90);
        healthy.responsiveness = Some(92.0);
        healthy.local_loss = lossy("warn", 0.01);
        healthy.scored_lag_parts = scored(12.0, 1.0, 0.01);
        assert_eq!(case_of(&healthy), Case::LocalLoss);
        assert_eq!(
            verdict_line(&healthy),
            "Your Wi-Fi lost 1.0% of packets in the last 10 minutes"
        );
        // A machine that cannot pair its probes has no near loss; an agent
        // with no scored minute has no Lag to share.
        legs_case_beyond(&wifi_losing());
        let mut no_lag = wifi_losing();
        no_lag.scored_lag_parts = None;
        assert_eq!(case_of(&no_lag), Case::Beyond);
        // Speed holding the index down with the delay fine: still Speed's.
        let mut speed = wifi_losing();
        speed.responsiveness = Some(85.0);
        speed.speed.score = Some(30.0);
        speed.speed.scored = true;
        speed.reliability = Some(100.0);
        assert_eq!(case_of(&speed), Case::SpeedLow);
    }

    /// Everything that outranks the hop's blame outranks the Wi-Fi's loss
    /// exactly as it did: this computer's own traffic, a sign-in page, an
    /// outage, failing lookups, a refused internet leg, no network.
    #[test]
    fn what_outranks_blame_outranks_the_wi_fis_loss() {
        let t = 10_000.0;
        let cases: Vec<(Snapshot, Case)> = vec![
            (filling(wifi_losing(), t, t - 60.0), Case::Busy),
            (
                Snapshot {
                    captive_since: Some(t - 60.0),
                    ..wifi_losing()
                },
                Case::Captive,
            ),
            (
                Snapshot {
                    state: "wan-down".into(),
                    ..wifi_losing()
                },
                Case::WanOutage,
            ),
            (
                Snapshot {
                    state: "local-down".into(),
                    ..wifi_losing()
                },
                Case::LocalOutage,
            ),
            (
                Snapshot {
                    lookups_failing_since: Some(t - 60.0),
                    ..wifi_losing()
                },
                Case::LookupsFailing,
            ),
            (
                Snapshot {
                    internet_blocked: Some("Operation not permitted".into()),
                    ..wifi_losing()
                },
                Case::InternetBlocked,
            ),
            (
                Snapshot {
                    state: "no-route".into(),
                    ..wifi_losing()
                },
                Case::NoNetwork,
            ),
        ];
        for (s, want) in cases {
            assert_eq!(case_of(&s), want, "{s:?}");
        }
    }

    /// On a phone hotspot the near leg is the link to the phone: the loss
    /// case's own form there, never the ISP.
    #[test]
    fn wi_fi_loss_on_a_hotspot_is_the_link_to_the_phone() {
        let mut s = wifi_losing();
        s.legs.tether = true;
        assert_eq!(case_of(&s), Case::LocalLoss);
        assert_eq!(
            verdict_line(&s),
            "The link to your phone lost 4.0% of packets in the last 10 minutes"
        );
        assert_eq!(verdict_short(&s), "Phone link packet loss");
        let mut vpn = wifi_losing();
        vpn.legs.vpn = true;
        assert_eq!(verdict_line(&vpn), verdict_line(&wifi_losing()));
    }
}
