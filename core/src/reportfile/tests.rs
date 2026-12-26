//! The report file's tests: one per fault branch, built from small minute
//! sets; the words (plurals, conditions, numbers, durations and times, the
//! evidence cap); what the file leaves out; the caps and the parser; and
//! the collector over a real state directory.

use super::*;
use crate::wire::{BlockedProbe, Network, TestRecord};
use proptest::prelude::*;

const FROM: i64 = 1_790_596_380; // 2026-09-28 17:23 IST, a minute's start
const EXPORTED: i64 = 1_790_599_997; // 18:23:17 IST: the window is 17:23-18:23
const TZ: i32 = 19_800;
const HOME: &str = "5d1f0c2a9b7e4411";
const GATEWAY: &str = "192.168.1.1";

fn at(minute: i64, second: i64) -> i64 {
    FROM + 60 * minute + second
}

fn stats(p50: f64, p95: f64, loss: f64) -> Stats {
    Stats {
        count: 120,
        loss: Some(loss),
        p50: Some(p50),
        p75: Some((p50 + p95) / 2.0),
        p95: Some(p95),
        jitter: Some(1.0),
        last: Some(p50),
        max: Some(p95 + 5.0),
    }
}

/// Minute `i` of the window on the home Wi-Fi, healthy and quiet.
fn row(i: i64) -> MinuteRow {
    MinuteRow {
        observed: Default::default(),
        kind: "minute".into(),
        ts: at(i, 0),
        local: stats(3.0, 6.0, 0.0),
        edge: None,
        internet: stats(15.0, 22.0, 0.0),
        wan: Some(stats(12.0, 16.0, 0.0)),
        pairs: None,
        instruments: vec!["icmp-anchor".into(), "tcp-cf".into()],
        lag_icmp: Some(15.0),
        lag_idle: Some(15.0),
        lag_loaded: None,
        drain_ms: None,
        drain_settled: None,
        drain_source: None,
        drain_unresolved: None,
        rx_bps: Some(42_000.0),
        tx_bps: Some(9_000.0),
        rx_pps: None,
        tx_pps: None,
        traffic: None,
        load: "idle".into(),
        link: Link {
            rssi_dbm: Some(-55),
            band_mhz: Some(5180),
            tx_rate_mbps: Some(866),
            ..Link::of_kind("wifi")
        },
        network: Some(Network {
            fingerprint: HOME.into(),
            kind: NetworkKind::Private,
            gateway: Some(GATEWAY.into()),
            public: None,
        }),
        metered: false,
        tz_offset_s: Some(TZ),
        vpn: None,
        blocked: Vec::new(),
        captive: false,
        outage: None,
    }
}

fn hour() -> Vec<MinuteRow> {
    (0..60).map(row).collect()
}

/// A busy minute whose round trip is `near` ms to the router and `far` ms
/// past it at the 95th percentile, no edge.
fn slow(mut m: MinuteRow, near: f64, far: f64) -> MinuteRow {
    m.load = "mixed".into();
    m.local = stats(near / 2.0, near, 0.0);
    m.wan = Some(stats(far / 2.0, far, 0.0));
    m.internet = stats((near + far) / 2.0, near + far, 0.0);
    m
}

/// A busy minute with an ISP edge seated: `near` to the router, `isp` from
/// it to the edge, `beyond` past the edge, at the 95th percentile.
fn slow_edge(mut m: MinuteRow, near: f64, isp: f64, beyond: f64) -> MinuteRow {
    m.load = "mixed".into();
    m.local = stats(near / 2.0, near, 0.0);
    m.edge = Some(stats((near + isp) / 2.0, near + isp, 0.0));
    m.internet = stats((near + isp + beyond) / 2.0, near + isp + beyond, 0.0);
    m.wan = Some(stats((isp + beyond) / 2.0, isp + beyond, 0.0));
    m
}

fn event(kind: &str, leg: &str, ts: i64, ended: Option<i64>) -> ReportEvent {
    ReportEvent {
        ts,
        ended_ts: ended,
        kind: kind.into(),
        severity: "warn".into(),
        leg: leg.into(),
        detail: "d".into(),
    }
}

fn check(ts: i64, down: f64, up: f64) -> TestRecord {
    TestRecord {
        kind_tag: "test".into(),
        kind: "content".into(),
        ts,
        engine: "cloudflare".into(),
        down_mbps: Some(down),
        up_mbps: Some(up),
        ping_idle: Some(12.0),
        ping_loaded: Some(40.0),
        jitter: Some(2.0),
        bytes: Some(21_000_000),
        ok: true,
        network: Network {
            fingerprint: HOME.into(),
            kind: NetworkKind::Private,
            gateway: Some(GATEWAY.into()),
            public: Some(PublicAddr {
                ip: "203.0.113.45".into(),
                country: Some("IN".into()),
                colo: Some("BOM".into()),
            }),
        },
        dns_ms: None,
        connect_ms: None,
        tls_ms: None,
        wait_ms: None,
        ttfb_ms: None,
        vpn: None,
        quiet_s: None,
        awake_s: None,
        asked: false,
        failure: None,
        band_mhz: None,
    }
}

fn inputs(minutes: Vec<MinuteRow>) -> Inputs {
    Inputs {
        id: format!("rp_{}1", "0".repeat(31)),
        exported_at: EXPORTED,
        tz_offset_s: TZ,
        hours: 1,
        agent: AgentInfo {
            version: "0.1.46".into(),
            protocol: 1,
            spec: "1.3.4".into(),
            brand: "HopSense".into(),
        },
        platform: PlatformInfo {
            os: "linux".into(),
            os_version: "6.17".into(),
            arch: "x86_64".into(),
        },
        enrolment: None,
        support: None,
        now: now_from_live(None, EXPORTED as f64, None),
        minutes,
        earlier_minutes: Vec::new(),
        events: Vec::new(),
        tests: Vec::new(),
        recent: None,
    }
}

fn with_events(mut i: Inputs, events: Vec<ReportEvent>) -> Inputs {
    i.events = events;
    i
}

fn fault_of(i: &Inputs) -> Fault {
    build(i).summary.fault
}

// ---------------------------------------------------------- the faults

#[test]
fn a_window_with_too_little_measured_is_unknown_not_a_verdict() {
    // One hour: six minutes is a tenth of it, and five the floor.
    assert_eq!(fault_of(&inputs((0..5).map(row).collect())), Fault::Unknown);
    assert_eq!(fault_of(&inputs((0..6).map(row).collect())), Fault::None);
    // A day: a tenth is 144 minutes.
    let mut day = inputs((0..143).map(|i| row(i - 1380)).collect());
    day.hours = 24;
    assert_eq!(fault_of(&day), Fault::Unknown);
    day.minutes.push(row(-1237));
    assert_eq!(fault_of(&day), Fault::None);
    let r = build(&inputs(Vec::new()));
    assert_eq!(r.summary.fault, Fault::Unknown);
    assert_eq!(r.summary.network, None, "no minute, no network to read");
    assert_eq!(
        r.summary.headline,
        "Too little was measured in this window to read the connection: 0 of 60 minutes."
    );
    assert!(r.summary.evidence.is_empty() && r.summary.check.is_empty());
}

#[test]
fn a_phones_hotspot_is_the_mobile_network_not_the_line() {
    let tether = |mut m: MinuteRow| {
        m.network.as_mut().unwrap().kind = NetworkKind::Tether;
        m
    };
    let mut minutes = hour();
    for m in minutes.iter_mut().take(30) {
        *m = tether(m.clone());
    }
    // A router outage too: the hotspot decides first (rule 2 before 5).
    let i = with_events(
        inputs(minutes.clone()),
        vec![event("outage", "local", at(40, 0), Some(at(42, 0)))],
    );
    let r = build(&i);
    assert_eq!(r.summary.fault, Fault::Phone);
    assert_eq!(
        r.summary.headline,
        "Measured through a phone's hotspot for 30 of 60 minutes: the mobile network, not a fixed line. Nothing here is the fixed line's."
    );
    // Under half, it is a caveat and the line is read.
    minutes[29] = row(29);
    let r = build(&inputs(minutes));
    assert_eq!(r.summary.fault, Fault::None);
    assert!(
        r.summary
            .caveats
            .contains(&"29 minutes were through a phone's hotspot.".to_string()),
        "{:?}",
        r.summary.caveats
    );
}

#[test]
fn minutes_through_a_vpn_are_the_tunnels_not_the_lines() {
    let mut minutes = hour();
    for m in minutes.iter_mut().skip(20) {
        m.vpn = Some(crate::wire::Vpn {
            iface: "wg0".into(),
            kind: crate::vpn::TunnelType::Wireguard,
            scope: crate::vpn::Scope::Full,
            via: vec!["icmp-anchor".into()],
            probed: 1,
            since: at(20, 0),
        });
    }
    let r = build(&inputs(minutes));
    assert_eq!(r.summary.fault, Fault::Tunnel);
    assert!(
        r.summary
            .headline
            .starts_with("Measured through a VPN for 40 of 60 minutes")
    );
    assert!(
        !r.summary
            .caveats
            .iter()
            .any(|c| c.contains("through a VPN")),
        "the minutes that decided the fault are not a caveat as well"
    );
}

#[test]
fn a_router_probe_this_machine_refused_is_the_machines() {
    let mut minutes = hour();
    for m in minutes.iter_mut().take(31) {
        m.local = Stats::default();
        m.blocked = vec![BlockedProbe {
            leg: "local".into(),
            instrument: "gateway".into(),
            reason: "No route to host".into(),
            since: FROM,
        }];
    }
    let r = build(&inputs(minutes.clone()));
    assert_eq!(r.summary.fault, Fault::Machine);
    assert_eq!(r.summary.figures.minutes.blocked, 31);
    // A probe the machine refused on another leg is not the router's.
    for m in minutes.iter_mut() {
        for b in m.blocked.iter_mut() {
            b.leg = "internet".into();
        }
    }
    assert_ne!(fault_of(&inputs(minutes)), Fault::Machine);
}

#[test]
fn the_router_silent_for_a_minute_or_more_is_the_router() {
    let outage = |secs: i64| {
        with_events(
            inputs(hour()),
            vec![event(
                "outage",
                "local",
                at(27, 14),
                Some(at(27, 14) + secs),
            )],
        )
    };
    // The threshold is `outage_min_s`, at least 60 s in the window.
    assert_eq!(fault_of(&outage(59)), Fault::None);
    let r = build(&outage(60));
    assert_eq!(r.summary.fault, Fault::Router);
    assert_eq!(
        r.summary.customer,
        "Your router stopped answering 1 time, for 1 min in total."
    );
    assert_eq!(
        r.summary.headline,
        "The customer's router stopped answering: 1 outage, 1 min in total (17:50\u{2013}17:51)."
    );
    assert_eq!(
        r.summary.check,
        [
            "The line and the ONT at 17:50\u{2013}17:51: a power cut or a router restart takes the line down too; a router that hung does not."
        ]
    );
    // Two outages add up, and the words count them.
    let two = with_events(
        inputs(hour()),
        vec![
            event("outage", "local", at(10, 0), Some(at(10, 40))),
            event("outage", "local", at(30, 0), Some(at(30, 40))),
        ],
    );
    let r = build(&two);
    assert_eq!(r.summary.fault, Fault::Router);
    assert_eq!(
        r.summary.customer,
        "Your router stopped answering 2 times, for 1 min 20 s in total."
    );
}

#[test]
fn a_router_outage_the_wifi_drops_explain_is_the_wifi() {
    let outage = event("outage", "local", at(27, 0), Some(at(28, 30)));
    // The drop covers 60 of the outage's 90 s: at least half.
    let covered = with_events(
        inputs(hour()),
        vec![
            outage.clone(),
            event("disassociate", "local", at(26, 50), Some(at(28, 0))),
        ],
    );
    let r = build(&covered);
    assert_eq!(r.summary.fault, Fault::HomeWifi);
    assert!(
        r.summary
            .evidence
            .contains(&"The Wi-Fi dropped 1 time.".to_string())
    );
    // 44 of 90 s is less than half: the router's own.
    let partly = with_events(
        inputs(hour()),
        vec![
            outage,
            event("disassociate", "local", at(26, 50), Some(at(27, 44))),
        ],
    );
    assert_eq!(fault_of(&partly), Fault::Router);
}

#[test]
fn nothing_answering_past_the_router_is_past_the_router_never_the_isp() {
    let i = with_events(
        inputs(hour()),
        vec![event("outage", "wan", at(40, 0), Some(at(42, 0)))],
    );
    let r = build(&i);
    assert_eq!(r.summary.fault, Fault::PastRouter);
    assert_eq!(
        r.summary.headline,
        "The problem is past the customer's router: the router answered but nothing beyond it did, 1 time, 2 min in total (18:03\u{2013}18:05)."
    );
    assert_eq!(r.summary.check.len(), 2, "the two outage lines");
    assert_eq!(
        r.summary.ask,
        ["Nothing to change at home: the router answered throughout."]
    );
    assert!(
        r.summary
            .caveats
            .iter()
            .any(|c| c.starts_with("Without an ISP-edge target")),
        "{:?}",
        r.summary.caveats
    );
}

#[test]
fn with_an_edge_an_outage_is_named_on_its_own_side_of_the_edge() {
    let edged = || -> Vec<MinuteRow> {
        (0..60)
            .map(|i| {
                let mut m = row(i);
                m.edge = Some(stats(8.0, 11.0, 0.0));
                m
            })
            .collect()
    };
    let on = |leg: &str| {
        with_events(
            inputs(edged()),
            vec![event("outage", leg, at(40, 0), Some(at(42, 0)))],
        )
    };
    let r = build(&on("isp"));
    assert_eq!(r.summary.fault, Fault::Isp);
    assert!(r.summary.headline.contains("1 outage, 2 min in total"));
    assert_eq!(fault_of(&on("beyond")), Fault::BeyondIsp);
    // Without an edge there is no ISP leg to charge.
    let bare = with_events(
        inputs(hour()),
        vec![event("outage", "isp", at(40, 0), Some(at(42, 0)))],
    );
    let r = build(&bare);
    assert_eq!(r.summary.fault, Fault::None);
    assert_eq!(r.summary.figures.outages.isp, None);
}

/// Forty quiet healthy minutes and twenty busy slow ones.
fn slow_hour(make: impl Fn(MinuteRow) -> MinuteRow) -> Vec<MinuteRow> {
    (0..60)
        .map(|i| if i < 20 { make(row(i)) } else { row(i) })
        .collect()
}

#[test]
fn a_slow_wifi_is_the_home_wifi_and_a_slow_cable_the_home_network() {
    let r = build(&inputs(slow_hour(|m| slow(m, 150.0, 10.0))));
    assert_eq!(r.summary.fault, Fault::HomeWifi);
    let calls = r
        .summary
        .figures
        .apps
        .iter()
        .find(|v| v.profile == "video-calls")
        .expect("twenty busy minutes answer the calls");
    assert_eq!(calls.blame, Some(Leg::Local));
    let wired = slow_hour(|m| {
        let mut m = slow(m, 150.0, 10.0);
        m.link = Link::of_kind("ethernet");
        m
    })
    .into_iter()
    .map(|mut m| {
        m.link = Link::of_kind("ethernet");
        m
    })
    .collect();
    let r = build(&inputs(wired));
    assert_eq!(r.summary.fault, Fault::HomeNetwork);
    assert_eq!(r.summary.figures.wifi, None, "no Wi-Fi figures off Wi-Fi");
    assert!(
        r.summary.evidence[0].starts_with("Home network, computer to router:"),
        "{:?}",
        r.summary.evidence
    );
}

#[test]
fn slow_past_the_router_without_an_edge_is_past_the_router() {
    let r = build(&inputs(slow_hour(|m| slow(m, 5.0, 150.0))));
    assert_eq!(r.summary.fault, Fault::PastRouter);
    assert!(
        r.summary
            .headline
            .starts_with("The delay is past the customer's router:"),
        "the slow headline, not the outage one: {}",
        r.summary.headline
    );
    assert_eq!(
        r.summary.check,
        ["Congestion or loss on the access network and its uplinks during the window."]
    );
}

#[test]
fn slow_with_an_edge_is_named_on_its_own_side_of_the_edge() {
    let isp = build(&inputs(slow_hour(|m| slow_edge(m, 5.0, 150.0, 5.0))));
    assert_eq!(isp.summary.fault, Fault::Isp);
    assert!(
        isp.summary
            .headline
            .starts_with("The delay is in the ISP's network")
    );
    let beyond = build(&inputs(slow_hour(|m| slow_edge(m, 5.0, 5.0, 150.0))));
    assert_eq!(beyond.summary.fault, Fault::BeyondIsp);
    assert!(
        beyond
            .summary
            .headline
            .starts_with("The delay is past the ISP's edge")
    );
    assert!(
        !beyond
            .summary
            .caveats
            .iter()
            .any(|c| c.starts_with("Without an ISP-edge target")),
        "an edge is seated"
    );
}

#[test]
fn slow_with_no_hop_standing_out_is_spread() {
    // An even split names no hop.
    let r = build(&inputs(slow_hour(|m| slow(m, 50.0, 50.0))));
    assert_eq!(r.summary.fault, Fault::Spread);
    // A tie between hops is no hop either: gaming (busy) blames the Wi-Fi,
    // browsing (quiet) blames past the router, calls stay good.
    let tie: Vec<MinuteRow> = (0..60)
        .map(|i| {
            if i < 20 {
                slow(row(i), 45.0, 10.0)
            } else {
                let mut m = row(i);
                m.local = stats(5.0, 10.0, 0.0);
                m.wan = Some(stats(150.0, 340.0, 0.0));
                m.internet = stats(155.0, 350.0, 0.0);
                m
            }
        })
        .collect();
    let r = build(&inputs(tie));
    let blamed: Vec<(String, Option<Leg>)> = r
        .summary
        .figures
        .apps
        .iter()
        .filter(|v| v.level != Level::Good)
        .map(|v| (v.profile.clone(), v.blame))
        .collect();
    assert_eq!(
        blamed,
        [
            ("competitive-gaming".to_string(), Some(Leg::Local)),
            ("web-browsing".to_string(), Some(Leg::Beyond)),
        ]
    );
    assert_eq!(r.summary.fault, Fault::Spread);
}

#[test]
fn a_healthy_hour_is_none_and_says_so() {
    let mut i = inputs(hour());
    i.tests = vec![check(at(45, 0), 92.4, 38.1)];
    let r = build(&i);
    assert_eq!(r.summary.fault, Fault::None);
    assert_eq!(
        r.summary.customer,
        "No problem was measured with your connection in this window."
    );
    assert_eq!(
        r.summary.evidence.last().map(String::as_str),
        Some("Speed: 92 Mbps down and 38 Mbps up over 1 check.")
    );
    // "Past the router" is one leg without an edge, and the file says so.
    assert_eq!(
        r.summary.caveats,
        [
            "Without an ISP-edge target, everything past the router is one leg: the ISP's network and the internet together."
        ]
    );
}

/// The rules in their order: each branch holds only where the ones before
/// it do not, so the fixture that makes a later branch true must not be
/// taken by an earlier one.
#[test]
fn the_first_rule_that_holds_decides() {
    let mut minutes = slow_hour(|m| slow(m, 150.0, 10.0));
    let outage = vec![event("outage", "local", at(40, 0), Some(at(42, 0)))];
    // Slow Wi-Fi and a router outage: the outage (rule 5) decides.
    assert_eq!(
        fault_of(&with_events(inputs(minutes.clone()), outage.clone())),
        Fault::Router
    );
    // ... and a VPN on most minutes decides before both (rule 3).
    for m in minutes.iter_mut().skip(10) {
        m.vpn = Some(crate::wire::Vpn {
            iface: "wg0".into(),
            kind: crate::vpn::TunnelType::Wireguard,
            scope: crate::vpn::Scope::Full,
            via: vec!["icmp-anchor".into()],
            probed: 1,
            since: FROM,
        });
    }
    assert_eq!(
        fault_of(&with_events(inputs(minutes), outage)),
        Fault::Tunnel
    );
}

#[test]
fn the_summary_reads_the_network_with_the_most_minutes_only() {
    let cafe = |mut m: MinuteRow| {
        m.network.as_mut().unwrap().fingerprint = "cafe00000000cafe".into();
        m.local = stats(80.0, 400.0, 0.2);
        m
    };
    let minutes: Vec<MinuteRow> = (0..60)
        .map(|i| if i < 25 { cafe(row(i)) } else { row(i) })
        .collect();
    let r = build(&inputs(minutes));
    assert_eq!(r.networks.len(), 2);
    assert_eq!(r.networks[0].fingerprint, HOME);
    assert_eq!(r.networks[0].id, "n1");
    assert_eq!(r.summary.network.as_deref(), Some("n1"));
    let m = &r.summary.figures.minutes;
    assert_eq!((m.measured, m.read, m.other_networks), (60, 35, 25));
    assert_eq!(
        r.summary.figures.latency.local.unwrap().p95,
        Some(6.0),
        "the café's slow minutes are not mixed into home's"
    );
    assert!(r.summary.caveats.contains(
        &"25 of 60 measured minutes were on other networks and are not read here.".to_string()
    ));
}

// ----------------------------------------------------- figures and mapping

#[test]
fn a_network_is_named_from_its_newest_public_address_or_the_day_before() {
    let public = |ip: &str| PublicAddr {
        ip: ip.into(),
        country: Some("IN".into()),
        colo: Some("BOM".into()),
    };
    let mut minutes = hour();
    minutes[10].network.as_mut().unwrap().public = Some(public("203.0.113.10"));
    minutes[40].network.as_mut().unwrap().public = Some(public("203.0.113.40"));
    let r = build(&inputs(minutes));
    let p = r.networks[0].public.clone().unwrap();
    assert_eq!((p.ip.as_str(), p.seen_at), ("203.0.113.40", at(40, 0)));
    // None in the window: the newest of the day before it.
    let mut i = inputs(hour());
    let mut early = row(-600);
    early.network.as_mut().unwrap().public = Some(public("198.51.100.7"));
    let mut too_early = row(-1500);
    too_early.network.as_mut().unwrap().public = Some(public("198.51.100.1"));
    i.earlier_minutes = vec![too_early, early];
    let p = build(&i).networks[0].public.clone().unwrap();
    assert_eq!((p.ip.as_str(), p.seen_at), ("198.51.100.7", at(-600, 0)));
    // Never read on this network: null.
    assert_eq!(build(&inputs(hour())).networks[0].public, None);
}

#[test]
fn a_minute_is_mapped_for_the_verdicts_as_the_sink_maps_it() {
    // The paired probe's leg when the row has one.
    let m = row(0);
    let f = minute_figures(&[], &m);
    assert_eq!(f.wan_p95, Some(16.0));
    assert_eq!((f.local_p95, f.internet_p95), (Some(6.0), Some(22.0)));
    assert_eq!((f.isp_p95, f.beyond_p95), (None, None));
    assert_eq!(f.state, "ok");
    // Without it, internet minus local, by `wan_from`.
    let mut bare = row(0);
    bare.wan = None;
    assert_eq!(minute_figures(&[], &bare).wan_p95, Some(16.0));
    // With an edge: edge minus local, internet minus edge.
    let e = slow_edge(row(0), 5.0, 20.0, 30.0);
    let f = minute_figures(&[], &e);
    assert_eq!((f.isp_p95, f.beyond_p95), (Some(20.0), Some(30.0)));
    // The state: a local outage outranks a wan one; the row's own flag
    // counts when no event does.
    let events = [
        event("outage", "wan", at(0, 10), Some(at(0, 50))),
        event("outage", "local", at(0, 20), Some(at(0, 30))),
    ];
    assert_eq!(minute_figures(&events, &m).state, "local-down");
    assert_eq!(minute_figures(&events[..1], &m).state, "wan-down");
    let ended_before = [event("outage", "wan", at(-1, 0), Some(at(0, 0)))];
    assert_eq!(minute_figures(&ended_before, &m).state, "ok");
    let mut open = row(0);
    open.outage = Some("tunnel".into());
    assert_eq!(minute_figures(&[], &open).state, "tunnel-down");
}

#[test]
fn one_check_is_shown_but_judges_no_verdict() {
    // Speed's own gate: two checks before a figure may set anything.
    let mut i = inputs(slow_hour(|m| slow(m, 5.0, 5.0)));
    i.tests = vec![check(at(30, 0), 92.4, 38.1)];
    let r = build(&i);
    assert_eq!(r.summary.figures.speed.as_ref().map(|s| s.checks), Some(1));
    assert!(
        !r.summary
            .figures
            .apps
            .iter()
            .any(|v| v.profile == "video-streaming")
    );
    i.tests.push(check(at(50, 0), 20.0, 5.0));
    let r = build(&i);
    let s = r.summary.figures.speed.clone().unwrap();
    assert_eq!(
        (s.checks, s.down_mbps, s.up_mbps),
        (2, Some(20.0), Some(5.0)),
        "of two, the lower middle: never the better reading"
    );
    assert!(
        r.summary
            .figures
            .apps
            .iter()
            .any(|v| v.profile == "video-streaming")
    );
}

#[test]
fn figures_speed_leaves_out_checks_through_a_vpn() {
    let mut tunnel = check(at(20, 0), 12.0, 4.0);
    tunnel.vpn = Some("wg0@AMS".into());
    let plain = check(at(40, 0), 92.4, 38.1);

    let mut i = inputs(slow_hour(|m| slow(m, 5.0, 5.0)));
    i.tests = vec![tunnel.clone(), plain];
    let r = build(&i);
    let s = r.summary.figures.speed.expect("plain check kept");
    assert_eq!(
        (s.checks, s.down_mbps, s.up_mbps),
        (1, Some(92.4), Some(38.1)),
        "VPN check must not enter summary speed figures"
    );

    // Only a tunnel check in the window: figures.speed is absent, matching verdict_speed.
    let mut only_vpn = inputs(slow_hour(|m| slow(m, 5.0, 5.0)));
    only_vpn.tests = vec![tunnel];
    assert!(build(&only_vpn).summary.figures.speed.is_none());
}

/// The Speed the report's verdicts read is the pillar's own rule: back on
/// the band its checks were made on, they count again, through a round
/// trip to 2.4 GHz (2026-11-15); checks that do not say their band are cut
/// at the newest band change, as before. A Speed that may not set the index
/// sets no streaming verdict.
#[test]
fn back_on_the_band_its_checks_were_made_on_they_count_again() {
    let mut i = inputs(slow_hour(|m| slow(m, 5.0, 5.0)));
    i.events = vec![
        event("band-change", "local", at(55, 0), None),
        event("band-change", "local", at(56, 30), None),
    ];
    let on_5 = |ts: i64, down: f64| TestRecord {
        band_mhz: Some(5180),
        ..check(ts, down, 40.0)
    };
    let streams = |i: &Inputs| {
        build(i)
            .summary
            .figures
            .apps
            .iter()
            .any(|v| v.profile == "video-streaming")
    };
    i.tests = vec![on_5(at(10, 0), 210.0), on_5(at(30, 0), 220.0)];
    assert!(streams(&i), "back on 5 GHz the two checks decide");
    i.tests = vec![check(at(10, 0), 210.0, 40.0), check(at(30, 0), 220.0, 40.0)];
    assert!(
        !streams(&i),
        "without a band they are cut at the band change"
    );
}

#[test]
fn the_wifi_figures_use_the_panels_zones() {
    let mut minutes = hour();
    let levels = [-76, -75, -68, -67, -50];
    for (m, level) in minutes.iter_mut().zip(levels) {
        m.link.rssi_dbm = Some(level);
    }
    minutes[10].link.band_mhz = Some(2437);
    let i = with_events(
        inputs(minutes),
        vec![
            event("roam", "local", at(5, 0), Some(at(5, 0))),
            event("roam", "local", at(6, 0), Some(at(6, 0))),
            event("disassociate", "local", at(7, 0), None),
        ],
    );
    let w = build(&i).summary.figures.wifi.unwrap();
    assert_eq!(w.weak, 1, "below -75 only");
    assert_eq!(w.fair, 2, "-75 up to, not including, -67");
    assert_eq!((w.roams, w.drops, w.band_24), (2, 1, 1));
    assert_eq!(w.minutes, 60);
    assert_eq!(w.rssi_p50, Some(-55));
}

#[test]
fn the_latency_figures_are_the_median_of_p50s_and_the_mean_of_p95s() {
    let mut minutes = hour();
    for (i, m) in minutes.iter_mut().enumerate() {
        m.local = stats(
            if i < 31 { 2.0 } else { 20.0 },
            if i < 30 { 4.0 } else { 40.0 },
            0.01,
        );
    }
    let r = build(&inputs(minutes));
    let l = r.summary.figures.latency.local.unwrap();
    assert_eq!(l.p50, Some(2.0), "the median of the p50s");
    assert_eq!(l.p95, Some(22.0), "the mean of the p95s");
    assert_eq!(r.summary.figures.loss_pct.local, Some(1.0));
    // Invariant: never a median above the largest p50, never a mean p95
    // below the smallest.
    assert!(l.p50.unwrap() <= 20.0 && l.p95.unwrap() >= 4.0);
}

// ------------------------------------------------------------- the words

#[test]
fn the_words_file_is_one_the_builder_knows_all_of() {
    let w = words();
    for fault in Fault::ALL {
        assert!(
            w.faults.contains_key(fault.as_str()),
            "no words for {fault:?}"
        );
    }
    assert_eq!(
        w.faults.len(),
        Fault::ALL.len(),
        "words for a fault the builder never picks"
    );
    let slow: Vec<&str> = w
        .faults
        .iter()
        .filter(|(_, f)| f.headline_slow.is_some())
        .map(|(k, _)| k.as_str())
        .collect();
    assert_eq!(slow, ["beyond-isp", "isp", "past-router"]);
    let caveats: Vec<&str> = w.caveats.iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(
        caveats,
        [
            "gaps",
            "other_networks",
            "no_edge",
            "captive",
            "tether_part",
            "vpn_part",
            "blocked_part"
        ],
        "in the file's order, which is the order they are said in"
    );
    // Every condition, placeholder and noun a line names is one the
    // builder fills; one it does not know would quietly never hold.
    let mut lines: Vec<&Line> = w.evidence.values().collect();
    lines.extend(w.caveats.iter().map(|(_, l)| l));
    let mut texts: Vec<&str> = lines.iter().map(|l| l.text.as_str()).collect();
    for f in w.faults.values() {
        for key in &f.evidence {
            assert!(w.evidence.contains_key(key), "evidence {key} has no words");
        }
        lines.extend(f.check.iter().chain(f.ask.iter()));
        texts.extend([f.customer.as_str(), f.headline.as_str()]);
        texts.extend(f.headline_slow.as_deref());
        texts.extend(f.check.iter().chain(f.ask.iter()).map(|l| l.text.as_str()));
    }
    for l in &lines {
        if let Some(when) = &l.when {
            assert!(
                CONDITIONS.contains(&when.as_str()),
                "unknown condition {when}"
            );
        }
    }
    for t in texts {
        let mut rest = t;
        while let Some(open) = rest.find('{') {
            let close = rest[open..].find('}').expect("a closed placeholder") + open;
            let token = &rest[open + 1..close];
            let (noun, name) = token
                .split_once(':')
                .map_or((None, token), |(n, v)| (Some(n), v));
            assert!(
                PLACEHOLDERS.contains(&name),
                "unknown placeholder {name} in {t}"
            );
            if let Some(noun) = noun {
                assert_eq!(w.plurals.get(noun).map(Vec::len), Some(2), "noun {noun}");
            }
            rest = &rest[close + 1..];
        }
    }
    assert_eq!(w.rules.evidence_max, 6);
}

#[test]
fn numbers_read_the_way_the_words_note_says() {
    assert_eq!(fmt_ms(4.14), "4.1");
    assert_eq!(fmt_ms(0.04), "0.0");
    assert_eq!(fmt_ms(9.94), "9.9");
    assert_eq!(fmt_ms(9.96), "10", "decided after rounding, never 10.0");
    assert_eq!(fmt_ms(10.4), "10");
    assert_eq!(fmt_ms(48.0), "48");
    assert_eq!(fmt_ms(123.6), "124");
    assert_eq!(fmt_pct(0.32), "0.3");
    assert_eq!(fmt_pct(12.0), "12.0");
    assert_eq!(fmt_dbm(-68), "\u{2212}68", "a real minus sign");
    assert_eq!(fmt_mbps(92.4), "92");
    assert_eq!(fmt_duration(44), "44 s");
    assert_eq!(fmt_duration(130), "2 min 10 s");
    assert_eq!(fmt_duration(120), "2 min");
    assert_eq!(fmt_duration(3900), "1 h 5 min");
    assert_eq!(fmt_duration(3600), "1 h");
    assert_eq!(fmt_duration(-5), "0 s");
}

#[test]
fn times_are_the_machines_clock_at_most_five_then_how_many_more() {
    assert_eq!(clock(1_790_598_014, TZ), "17:50");
    assert_eq!(clock(1_790_598_014, -18_000), "07:20");
    assert_eq!(
        fmt_times(&[(1_790_598_014, 1_790_598_072)], TZ).unwrap(),
        "17:50\u{2013}17:51"
    );
    assert_eq!(
        fmt_times(&[(at(0, 5), at(0, 50))], TZ).unwrap(),
        "17:23",
        "one minute is one time"
    );
    let seven: Vec<(i64, i64)> = (0..7).map(|i| (at(i * 5, 0), at(i * 5 + 1, 0))).collect();
    assert_eq!(
        fmt_times(&seven, TZ).unwrap(),
        "17:23\u{2013}17:24, 17:28\u{2013}17:29, 17:33\u{2013}17:34, 17:38\u{2013}17:39, 17:43\u{2013}17:44 and 2 more"
    );
    assert_eq!(fmt_times(&[], TZ), None);
    assert_eq!(
        file_name(EXPORTED, TZ),
        "hopsense-report-2026-09-28-1823.json.gz"
    );
    assert_eq!(
        file_name(951_782_400, 0),
        "hopsense-report-2000-02-29-0000.json.gz",
        "a leap day"
    );
}

#[test]
fn a_placeholder_fills_and_a_noun_agrees_with_its_figure() {
    let mut v = Values::default();
    v.count("drops", 1);
    v.count("roams", 2);
    let plurals = &words().plurals;
    let one = fill("{drops} {time:drops}, {roams} {time:roams}", &v, plurals);
    assert_eq!(one.text, "1 time, 2 times");
    assert!(!one.missing);
    let missing = fill("{local_p95} ms", &v, plurals);
    assert_eq!(missing.text, "\u{2014} ms");
    assert!(missing.missing);
    assert!(fill("{wan_p95}", &v, plurals).past_router);
    assert_eq!(fill("no {brace", &v, plurals).text, "no {brace");
}

#[test]
fn an_evidence_line_with_a_missing_figure_is_left_out_and_a_headline_is_not() {
    // The router refuses pings: its leg has no percentile and no loss, so
    // neither the latency line nor the loss line can be said, while the
    // spread headline says so with a dash rather than inventing a figure.
    let minutes: Vec<MinuteRow> = (0..60)
        .map(|i| {
            let mut m = if i < 20 {
                slow(row(i), 5.0, 150.0)
            } else {
                row(i)
            };
            m.local = Stats {
                count: 120,
                loss: None,
                ..Stats::default()
            };
            m.wan = None;
            m
        })
        .collect();
    let r = build(&inputs(minutes));
    assert_eq!(r.summary.fault, Fault::Spread);
    assert_eq!(
        r.summary.headline,
        "The connection was slow, but no single part of the path held enough of the delay to name: \u{2014} ms inside the home and \u{2014} ms past the router, at the 95th percentile."
    );
    assert!(
        !r.summary
            .evidence
            .iter()
            .any(|e| e.contains("computer to router") || e.starts_with("Packet loss")),
        "{:?}",
        r.summary.evidence
    );
}

#[test]
fn no_more_than_six_evidence_lines_in_the_words_order() {
    // Everything the Wi-Fi's words can say is true at once.
    let mut minutes = slow_hour(|m| slow(m, 150.0, 10.0));
    for m in minutes.iter_mut().take(30) {
        m.link.rssi_dbm = Some(-80);
        m.link.band_mhz = Some(2412);
    }
    let i = with_events(
        inputs(minutes),
        vec![
            event("disassociate", "local", at(3, 0), Some(at(3, 20))),
            event("roam", "local", at(4, 0), Some(at(4, 0))),
            event("outage", "local", at(8, 0), Some(at(8, 30))),
        ],
    );
    let r = build(&i);
    assert_eq!(r.summary.fault, Fault::HomeWifi);
    let e = &r.summary.evidence;
    assert_eq!(e.len(), 6, "{e:?}");
    assert!(e[0].starts_with("Wi-Fi, computer to router"));
    assert!(e[1].starts_with("The Wi-Fi signal was weak"));
    assert_eq!(e[2], "The Wi-Fi dropped 1 time.");
    assert_eq!(
        e[3],
        "The computer moved between Wi-Fi access points 1 time."
    );
    assert_eq!(e[4], "On 2.4 GHz for 30 of 60 minutes.");
    assert_eq!(e[5], "Router outages: 1, 30 s in total (17:31).");
    // The ask follows the conditions: weak signal, 2.4 GHz, drops.
    assert_eq!(r.summary.ask.len(), 4, "{:?}", r.summary.ask);
}

#[test]
fn the_signal_is_weak_or_never_weak_never_both() {
    let r = build(&inputs(hour()));
    assert!(
        r.summary
            .evidence
            .contains(&"The Wi-Fi signal was never weak; typically \u{2212}55 dBm.".to_string()),
        "{:?}",
        r.summary.evidence
    );
    assert!(!r.summary.evidence.iter().any(|e| e.contains("was weak")));
}

#[test]
fn the_caveats_are_said_in_order_under_their_own_conditions() {
    let mut minutes: Vec<MinuteRow> = (0..50).map(row).collect();
    minutes[3].captive = true;
    minutes[4].captive = true;
    minutes[5].blocked = vec![BlockedProbe {
        leg: "local".into(),
        instrument: "gateway".into(),
        reason: "denied".into(),
        since: FROM,
    }];
    let mut other = row(55);
    other.network.as_mut().unwrap().fingerprint = "0000000000000001".into();
    minutes.push(other);
    let r = build(&inputs(minutes));
    assert_eq!(
        r.summary.caveats,
        [
            "9 of 60 minutes were not measured: the computer was asleep, off or not running HopSense.",
            "1 of 51 measured minutes were on other networks and are not read here.",
            "Without an ISP-edge target, everything past the router is one leg: the ISP's network and the internet together.",
            "2 minutes were behind a sign-in page.",
            "For 1 minute the computer refused the probe to its router.",
        ]
    );
}

// -------------------------------------------------- what stays out

/// Every dotted quad in a text.
fn ipv4s(text: &str) -> Vec<String> {
    text.split(|c: char| !(c.is_ascii_digit() || c == '.'))
        .filter(|w| {
            let parts: Vec<&str> = w.split('.').collect();
            parts.len() == 4
                && parts
                    .iter()
                    .all(|p| !p.is_empty() && p.parse::<u8>().is_ok())
        })
        .map(str::to_string)
        .collect()
}

fn keys(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::Object(map) => {
            for (k, v) in map {
                out.push(k.clone());
                keys(v, out);
            }
        }
        Value::Array(items) => items.iter().for_each(|v| keys(v, out)),
        _ => {}
    }
}

#[test]
fn the_lan_gateways_address_never_reaches_the_file() {
    let mut i = inputs(hour());
    i.minutes[30].network.as_mut().unwrap().public = Some(PublicAddr {
        ip: "203.0.113.45".into(),
        country: None,
        colo: None,
    });
    i.tests = vec![check(at(40, 0), 90.0, 30.0)];
    let r = build(&i);
    validate(&r).unwrap();
    let text = serde_json::to_string(&r).unwrap();
    assert!(
        !text.contains(GATEWAY),
        "the gateway's address is in the file"
    );
    let mut all = Vec::new();
    keys(&serde_json::to_value(&r).unwrap(), &mut all);
    assert!(
        !all.iter().any(|k| k == "gateway"),
        "a `gateway` key is in the file"
    );
    // The only addresses are the public ones the internet saw.
    for ip in ipv4s(&text) {
        assert_eq!(ip, "203.0.113.45", "an address that is not public: {ip}");
    }
}

#[test]
fn nothing_beyond_the_contracts_allowlist_is_in_the_file() {
    let r = build(&inputs(hour()));
    let v = serde_json::to_value(&r).unwrap();
    let top: Vec<&str> = v.as_object().unwrap().keys().map(String::as_str).collect();
    let mut want = vec![
        "type",
        "v",
        "id",
        "exported_at",
        "tz_offset_s",
        "window",
        "agent",
        "platform",
        "enrolment",
        "support",
        "summary",
        "now",
        "networks",
        "minutes",
        "events",
        "tests",
        "recent",
    ];
    want.sort_unstable();
    assert_eq!(top, want);
    // A minute carries the protocol's fields and nothing else: exactly
    // what the stored row serialises to, less the gateway.
    let mut stored = serde_json::to_value(row(0)).unwrap();
    stored["network"].as_object_mut().unwrap().remove("gateway");
    assert_eq!(v["minutes"][0], stored);
    // No identity, key, token or link anywhere.
    let mut all = Vec::new();
    keys(&v, &mut all);
    for forbidden in [
        "device_id",
        "private_key",
        "public_key",
        "sink_url",
        "dashboard_url",
        "token",
        "ssid",
        "bssid",
        "gateway",
        "identity",
    ] {
        assert!(
            !all.iter().any(|k| k == forbidden),
            "{forbidden} is in the file"
        );
    }
}

// --------------------------------------------------- the file and its caps

fn valid() -> Report {
    let mut i = inputs(hour());
    i.tests = vec![check(at(40, 0), 90.0, 30.0)];
    i.recent = Some(RecentIn {
        bucket_s: 5.0,
        points: vec![RecentPoint {
            t: at(59, 55) as f64,
            local: Some(3.0),
            ..RecentPoint::default()
        }],
    });
    build(&i)
}

#[test]
fn a_file_round_trips_through_gzip_and_the_parser() {
    let r = valid();
    let gz = encode(&r).unwrap();
    assert_eq!(&gz[..2], &[0x1f, 0x8b]);
    let back = parse(&gz).unwrap();
    assert_eq!(
        serde_json::to_value(&back).unwrap(),
        serde_json::to_value(&r).unwrap()
    );
    let plain = serde_json::to_vec(&r).unwrap();
    assert!(
        parse(&plain).is_ok(),
        "a reader takes the JSON uncompressed too"
    );
}

/// A change that spoils a valid document.
type Spoil = Box<dyn Fn(&mut Report)>;

#[test]
fn the_validator_refuses_what_this_app_did_not_write() {
    let broken: Vec<(&str, Spoil)> = vec![
        ("type", Box::new(|r| r.kind = "hopsense-support".into())),
        ("v", Box::new(|r| r.v = 2)),
        (
            "uppercase id",
            Box::new(|r| r.id = format!("rp_{}", "A".repeat(32))),
        ),
        ("short id", Box::new(|r| r.id = "rp_0123".into())),
        (
            "prefix",
            Box::new(|r| r.id = format!("sr_{}", "0".repeat(32))),
        ),
        ("hours", Box::new(|r| r.window.hours = 2)),
        ("span", Box::new(|r| r.window.from += 60)),
        ("export", Box::new(|r| r.exported_at = r.window.to + 60)),
        (
            "export early",
            Box::new(|r| r.exported_at = r.window.to - 1),
        ),
        ("zone", Box::new(|r| r.tz_offset_s = 15 * 3600)),
        (
            "network",
            Box::new(|r| r.summary.network = Some("n9".into())),
        ),
        ("no network", Box::new(|r| r.summary.network = None)),
        ("minute", Box::new(|r| r.minutes[0].ts = r.window.to)),
        ("check", Box::new(|r| r.tests[0].ts = r.window.from - 1)),
        (
            "gateway",
            Box::new(|r| r.minutes[0].network.as_mut().unwrap().gateway = Some(GATEWAY.into())),
        ),
        (
            "point",
            Box::new(|r| r.recent.as_mut().unwrap().points[0].t = r.window.to as f64),
        ),
    ];
    assert!(validate(&valid()).is_ok());
    for (what, spoil) in broken {
        let mut r = valid();
        spoil(&mut r);
        assert!(validate(&r).is_err(), "{what} was accepted");
        assert!(encode(&r).is_err(), "{what} was written");
    }
}

#[test]
fn a_reader_refuses_more_than_the_caps_before_parsing() {
    // A gzip bomb: 40 MiB of spaces is a few kilobytes compressed.
    let bomb = wire::gzip(&vec![b' '; 40 * 1024 * 1024]).unwrap();
    assert!(bomb.len() < MAX_COMPRESSED_BYTES);
    let err = parse(&bomb).unwrap_err();
    assert!(err.contains("32 MiB"), "{err}");
    // Too large compressed, refused on its size alone.
    let mut big = vec![0x1f, 0x8b];
    big.resize(MAX_COMPRESSED_BYTES + 1, 0);
    assert!(parse(&big).unwrap_err().contains("8 MiB"));
    let plain = vec![b' '; MAX_BYTES + 1];
    assert!(parse(&plain).unwrap_err().contains("32 MiB"));
    // A truncated file is damaged, not a panic.
    let gz = encode(&valid()).unwrap();
    assert!(parse(&gz[..gz.len() / 2]).is_err());
    // Another document, another version.
    assert!(
        parse(br#"{"type":"minute"}"#)
            .unwrap_err()
            .contains("not a HopSense report")
    );
    assert!(
        parse(br#"{"type":"hopsense-report","v":2}"#)
            .unwrap_err()
            .contains("another version")
    );
}

#[test]
fn a_report_too_large_for_the_file_is_refused_when_written() {
    let mut r = valid();
    let long = "x".repeat(4096);
    r.events = (0..9_000)
        .map(|i| ReportEvent {
            detail: long.clone(),
            ..event("roam", "local", at(i % 60, 0), Some(at(i % 60, 0)))
        })
        .collect();
    assert!(encode(&r).unwrap_err().contains("32 MiB"));
}

#[test]
fn a_saved_file_never_replaces_another() {
    let dir = tempfile::tempdir().unwrap();
    let r = valid();
    let first = save_in(&r, dir.path()).unwrap();
    assert_eq!(
        first.file_name().unwrap(),
        "hopsense-report-2026-09-28-1823.json.gz"
    );
    let second = save_in(&r, dir.path()).unwrap();
    assert_eq!(
        second.file_name().unwrap(),
        "hopsense-report-2026-09-28-1823-2.json.gz"
    );
    assert!(
        write_gz(&r, &first).is_err(),
        "an explicit path is never overwritten"
    );
    let back = parse(&std::fs::read(&first).unwrap()).unwrap();
    assert_eq!(back.id, r.id);
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    /// The parser over arbitrary bytes, and over arbitrary bytes gzipped:
    /// never a panic, and a document only when it validates.
    #[test]
    fn arbitrary_bytes_never_panic_or_pass_unvalidated(
        raw in prop::collection::vec(any::<u8>(), 0..4096),
        zipped in any::<bool>(),
    ) {
        let bytes = if zipped { wire::gzip(&raw).unwrap() } else { raw };
        if let Ok(r) = parse(&bytes) {
            prop_assert!(validate(&r).is_ok());
        }
    }

    /// A valid file with one byte changed is either still valid or refused.
    #[test]
    fn a_changed_byte_is_valid_or_refused(at_byte in any::<prop::sample::Index>(), to in any::<u8>()) {
        let mut plain = serde_json::to_vec(&valid()).unwrap();
        let i = at_byte.index(plain.len());
        plain[i] = to;
        if let Ok(r) = parse(&plain) {
            prop_assert!(validate(&r).is_ok());
        }
    }
}

// ----------------------------------------------------------- gathering

fn live(t: f64) -> Value {
    serde_json::json!({
        "t": t,
        "agent_version": "0.1.46",
        "state": "ok",
        "paused": false,
        "lag": 20.0,
        "scored_lag": 18.0,
        "content": { "score": 83.4 },
        "link": { "kind": "wifi", "rssi_dbm": -60, "band_mhz": 5180, "tx_rate_mbps": 433, "phy": "ax" },
        "tray": {
            "enrolled": true,
            "tenant": "Example ISP",
            "index": 88,
            "band": "good",
            "verdict": "Your connection is fine",
            "verdict_long": "Your connection is fine \u{b7} 88"
        },
        "upload": { "enrolled": true, "device_id": "d_SECRET", "sink": "https://sink.example" }
    })
}

#[test]
fn now_is_what_the_panel_shows() {
    let now = EXPORTED as f64;
    let n = now_from_live(Some(&live(now - 2.0)), now, Some(97.2));
    assert_eq!(n.state, "ok");
    assert_eq!(n.headline, "Your connection is fine \u{b7} 88");
    assert_eq!((n.index, n.band.as_str()), (Some(88), "good"));
    let values: Vec<(&str, Option<i64>, &str)> = n
        .pillars
        .iter()
        .map(|p| (p.name.as_str(), p.value, p.band.as_str()))
        .collect();
    assert_eq!(
        values,
        [
            (
                "Responsiveness",
                Some(score::responsiveness(Some(18.0)).round() as i64),
                score::band(Some(score::responsiveness(Some(18.0)))),
            ),
            ("Reliability", Some(97), "excellent"),
            ("Speed", Some(83), "good"),
        ]
    );
    assert_eq!(
        n.link,
        Some(NowLink {
            kind: "wifi".into(),
            rssi_dbm: Some(-60),
            band_mhz: Some(5180),
            tx_rate_mbps: Some(433),
        })
    );
    // A snapshot older than the panel's twenty seconds is not the present.
    let stale = now_from_live(Some(&live(now - 60.0)), now, Some(97.2));
    assert_eq!(stale.headline, "The agent has stopped reporting");
    assert_eq!((stale.index, stale.link), (None, None));
    // A sign-in page, or a refused router probe: no index and no
    // Reliability, as the panel withholds them.
    let mut captive = live(now);
    captive["state"] = "captive".into();
    let c = now_from_live(Some(&captive), now, Some(97.2));
    assert_eq!((c.index, c.pillars[1].value), (None, None));
    let mut refused = live(now);
    refused["tray"]["router_blocked"] = "No route to host".into();
    assert_eq!(
        now_from_live(Some(&refused), now, Some(97.2)).pillars[1].value,
        None
    );
    // Through a VPN, a short verdict carries the band suffix.
    let mut vpn = live(now);
    vpn["tray"]["verdict_long"] = "".into();
    vpn["vpn"] = serde_json::json!({ "iface": "wg0" });
    assert_eq!(
        now_from_live(Some(&vpn), now, None).headline,
        format!(
            "Your connection is fine{}",
            crate::vpn::strings().strings.band_suffix
        )
    );
    let none = now_from_live(None, now, Some(97.2));
    assert_eq!(
        (
            none.state.as_str(),
            none.headline.as_str(),
            none.pillars.len()
        ),
        ("unknown", "The agent is not running on this machine", 0)
    );
}

#[test]
fn the_provider_is_named_and_nothing_else_about_the_enrolment() {
    let l = live(EXPORTED as f64);
    assert_eq!(
        enrolment_from_live(Some(&l)),
        Some(Enrolment {
            provider: "Example ISP".into()
        })
    );
    let mut not = l.clone();
    not["tray"]["enrolled"] = false.into();
    not["upload"]["enrolled"] = false.into();
    assert_eq!(enrolment_from_live(Some(&not)), None);
    let mut odd = l.clone();
    odd["tray"]["tenant"] = format!("  Home\u{7}{}", "x".repeat(500)).into();
    let p = enrolment_from_live(Some(&odd)).unwrap().provider;
    assert!(p.starts_with("Homex") && p.chars().count() <= 120, "{p}");
    let mut blank = l;
    blank["tray"]["tenant"] = " ".into();
    assert_eq!(enrolment_from_live(Some(&blank)), None);
}

#[test]
fn gathering_an_empty_state_dir_creates_nothing_and_reads_as_too_little() {
    let dir = tempfile::tempdir().unwrap();
    let absent = dir.path().join("not-created");
    let i = gather(&absent, 1, EXPORTED, TZ, "0.1.46", "HopSense", None).unwrap();
    assert!(!absent.exists());
    assert!(valid_id(&i.id));
    let r = build(&i);
    assert_eq!(r.summary.fault, Fault::Unknown);
    assert_eq!(r.now.state, "unknown");
    assert!(validate(&r).is_ok());
    assert!(gather(&absent, 2, EXPORTED, TZ, "0.1.46", "HopSense", None).is_err());
}

#[test]
fn gathering_reads_the_window_from_the_agents_own_files() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("history.db")).unwrap();
    for m in hour() {
        store.put_minute(&m).unwrap();
    }
    // Before the window: not read, except for its public address.
    let mut before = row(-30);
    before.network.as_mut().unwrap().public = Some(PublicAddr {
        ip: "203.0.113.45".into(),
        country: Some("IN".into()),
        colo: Some("BOM".into()),
    });
    store.put_minute(&before).unwrap();
    // The minute being written at export: not read.
    store.put_minute(&row(60)).unwrap();
    let id = store
        .open_event(
            at(27, 14),
            "outage",
            "critical",
            "local",
            "router unreachable",
        )
        .unwrap();
    store.close_event(id, at(28, 30)).unwrap();
    store.put_test(&check(at(45, 0), 92.4, 38.1)).unwrap();
    std::fs::write(
        dir.path().join("live.json"),
        serde_json::to_vec(&live(EXPORTED as f64 - 1.0)).unwrap(),
    )
    .unwrap();
    let recent = RecentFile {
        v: 1,
        t: EXPORTED as f64,
        bucket_s: 5.0,
        points: (0..400)
            .map(|k| RecentPoint {
                t: (at(60, 0) - 2000 + 5 * k) as f64,
                local: Some(3.0),
                ..RecentPoint::default()
            })
            .collect(),
    };
    std::fs::write(
        dir.path().join("recent.json"),
        serde_json::to_vec(&recent).unwrap(),
    )
    .unwrap();
    let i = gather(dir.path(), 1, EXPORTED, TZ, "0.1.46", "HopSense", None).unwrap();
    assert_eq!(i.minutes.len(), 60);
    assert_eq!(i.earlier_minutes.len(), 1);
    assert_eq!(i.events.len(), 1);
    assert_eq!(i.tests.len(), 1);
    assert_eq!(i.now.index, Some(88));
    assert_eq!(i.enrolment.as_ref().unwrap().provider, "Example ISP");
    let r = build(&i);
    validate(&r).unwrap();
    assert_eq!(r.summary.fault, Fault::Router);
    assert_eq!(r.networks[0].public.as_ref().unwrap().ip, "203.0.113.45");
    let points = &r.recent.as_ref().unwrap().points;
    assert_eq!(points.len(), 360, "the last half hour of the window");
    assert!(
        points
            .iter()
            .all(|p| p.t >= (at(60, 0) - 1800) as f64 && p.t < at(60, 0) as f64)
    );
    let text = serde_json::to_string(&r).unwrap();
    for secret in ["d_SECRET", "sink.example", GATEWAY] {
        assert!(!text.contains(secret), "{secret} reached the file");
    }
}

#[cfg(unix)]
#[test]
fn gathering_follows_no_link() {
    let dir = tempfile::tempdir().unwrap();
    let elsewhere = dir.path().join("elsewhere");
    std::fs::create_dir(&elsewhere).unwrap();
    Store::open(&elsewhere.join("history.db")).unwrap();
    std::fs::write(
        elsewhere.join("live.json"),
        serde_json::to_vec(&live(EXPORTED as f64)).unwrap(),
    )
    .unwrap();
    let state = dir.path().join("state");
    std::fs::create_dir(&state).unwrap();
    std::os::unix::fs::symlink(elsewhere.join("live.json"), state.join("live.json")).unwrap();
    // A linked live.json is not read: the file says the agent is not seen.
    let i = gather(&state, 1, EXPORTED, TZ, "0.1.46", "HopSense", None).unwrap();
    assert_eq!(i.now.state, "unknown");
    assert_eq!(i.enrolment, None);
    // A linked history.db is refused outright.
    std::os::unix::fs::symlink(elsewhere.join("history.db"), state.join("history.db")).unwrap();
    assert!(gather(&state, 1, EXPORTED, TZ, "0.1.46", "HopSense", None).is_err());
}

/// A folder on the way that is a link is the machine's layout, not a
/// redirect: a Mac's temporary folder is one (`/var` is `/private/var`),
/// and the release's macOS job could not read the history it had just
/// written (2026-09-29). The file itself is still never a link.
#[cfg(unix)]
#[test]
fn gathering_reads_a_history_reached_through_a_linked_folder() {
    let dir = tempfile::tempdir().unwrap();
    let real = dir.path().join("real");
    std::fs::create_dir_all(real.join("state")).unwrap();
    let store = Store::open(&real.join("state").join("history.db")).unwrap();
    for m in hour() {
        store.put_minute(&m).unwrap();
    }
    drop(store);
    std::os::unix::fs::symlink(&real, dir.path().join("link")).unwrap();
    let state = dir.path().join("link").join("state");
    let i = gather(&state, 1, EXPORTED, TZ, "0.1.46", "HopSense", None)
        .expect("a linked folder on the way is read");
    assert!(!i.minutes.is_empty(), "the history was read");
}

/// A reader that names the profiles a file has no verdict for reads them
/// off the same minutes `build` decided the verdicts from: the verdicts it
/// gets back are the file's, and with the withheld ones they are every
/// profile once.
#[test]
fn the_measurement_behind_a_files_verdicts_gives_them_back_and_names_the_rest() {
    let mut healthy = inputs(hour());
    healthy.tests = vec![check(at(45, 0), 92.4, 38.1)];
    let windows = [
        healthy,
        inputs(slow_hour(|m| slow(m, 150.0, 10.0))),
        inputs(slow_hour(|m| slow_edge(m, 5.0, 150.0, 5.0))),
        inputs((0..8).map(row).collect()),
        inputs(Vec::new()),
    ];
    for i in &windows {
        let r = build(i);
        let measured = apps_measured(&r);
        assert_eq!(apps::verdicts(&measured), r.summary.figures.apps);
        let mut profiles: Vec<String> = apps::verdicts(&measured)
            .into_iter()
            .map(|v| v.profile)
            .chain(apps::withheld(&measured).into_iter().map(|w| w.profile))
            .collect();
        profiles.sort();
        let mut all: Vec<String> = apps::spec().profiles.iter().map(|p| p.id.clone()).collect();
        all.sort();
        assert_eq!(profiles, all, "each profile once, answered or withheld");
    }
    // An empty window answers nothing and says why for every profile.
    let empty = build(&inputs(Vec::new()));
    assert!(empty.summary.figures.apps.is_empty());
    assert_eq!(
        apps::withheld(&apps_measured(&empty)).len(),
        apps::spec().profiles.len()
    );
}

#[test]
fn captive_minutes_are_excluded_from_per_app_verdicts() {
    // An hour where every minute ran behind a sign-in page must produce zero
    // per-app verdicts, even though the proxy answered quickly on every probe.
    let all_captive: Vec<MinuteRow> = hour()
        .into_iter()
        .map(|mut m| {
            m.captive = true;
            m
        })
        .collect();
    let r = build(&inputs(all_captive));
    let m = apps_measured(&r);
    assert_eq!(m.any.minutes, 0, "captive minutes must not enter any basis");
    assert_eq!(m.quiet.minutes, 0);
    assert_eq!(m.busy.minutes, 0);
    assert!(
        r.summary.figures.apps.is_empty(),
        "no profile may answer from captive minutes: {:?}",
        r.summary.figures.apps
    );
    assert_eq!(
        apps::withheld(&m).len(),
        apps::spec().profiles.len(),
        "every profile withheld"
    );

    // Mixed window: 20 captive minutes with high delay beside 12 quiet normal
    // minutes count only the 12 normal minutes.
    let mut mixed: Vec<MinuteRow> = (0..12).map(row).collect();
    for i in 12..32 {
        let mut c = slow(row(i), 300.0, 10.0);
        c.captive = true;
        mixed.push(c);
    }
    let rm = build(&inputs(mixed));
    let mm = apps_measured(&rm);
    assert_eq!(mm.any.minutes, 12, "only the 12 non-captive minutes count");
    assert_eq!(mm.quiet.minutes, 12);
    assert_eq!(mm.busy.minutes, 0);
}

/// The same window gathered over a history opened read-only is the window
/// `gather` reads, and the folder is left exactly as it was.
#[test]
fn gathering_from_a_read_only_history_reads_what_gather_reads_and_changes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    {
        let store = Store::open(&dir.path().join("history.db")).unwrap();
        for m in hour() {
            store.put_minute(&m).unwrap();
        }
        let id = store
            .open_event(
                at(27, 14),
                "outage",
                "critical",
                "local",
                "router unreachable",
            )
            .unwrap();
        store.close_event(id, at(28, 30)).unwrap();
        store.put_test(&check(at(45, 0), 92.4, 38.1)).unwrap();
    }
    std::fs::write(
        dir.path().join("live.json"),
        serde_json::to_vec(&live(EXPORTED as f64 - 1.0)).unwrap(),
    )
    .unwrap();
    let files = |d: &Path| -> Vec<(std::ffi::OsString, Vec<u8>)> {
        let mut v: Vec<_> = std::fs::read_dir(d)
            .unwrap()
            .map(|e| {
                let e = e.unwrap();
                (e.file_name(), std::fs::read(e.path()).unwrap())
            })
            .collect();
        v.sort();
        v
    };
    let before = files(dir.path());
    let store = Store::open_read_only(&dir.path().join("history.db")).unwrap();
    let ro = gather_from(
        Some(&store),
        dir.path(),
        1,
        EXPORTED,
        TZ,
        "0.1.46",
        "HopSense",
        None,
    )
    .unwrap();
    drop(store);
    assert_eq!(files(dir.path()), before, "the read-only gather wrote");
    let rw = gather(dir.path(), 1, EXPORTED, TZ, "0.1.46", "HopSense", None).unwrap();
    assert_eq!(ro.minutes, rw.minutes);
    assert_eq!(ro.events, rw.events);
    assert_eq!(ro.tests, rw.tests);
    assert_eq!(ro.now, rw.now);
    assert_eq!(build(&ro).summary.fault, Fault::Router);
    assert!(
        gather_from(
            None,
            dir.path(),
            2,
            EXPORTED,
            TZ,
            "0.1.46",
            "HopSense",
            None
        )
        .is_err()
    );
}

/// "No snapshot" and "a snapshot that cannot be read" are different facts:
/// the first is an agent that is not running, the second is not.
#[test]
fn the_live_snapshot_missing_is_told_from_one_that_cannot_be_read() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(read_live(dir.path()), Ok(None));
    std::fs::write(dir.path().join("live.json"), b"{ not json").unwrap();
    assert!(
        read_live(dir.path())
            .unwrap_err()
            .contains("not valid JSON")
    );
    std::fs::write(
        dir.path().join("live.json"),
        serde_json::to_vec(&live(EXPORTED as f64)).unwrap(),
    )
    .unwrap();
    let v = read_live(dir.path()).unwrap().expect("a snapshot");
    assert_eq!(v["state"], "ok");
    // Larger than the agent ever writes: refused, not read in part.
    std::fs::write(dir.path().join("live.json"), vec![b' '; LIVE_MAX_BYTES + 1]).unwrap();
    assert!(read_live(dir.path()).is_err());
}

/// The Wi-Fi network's name and the person's access point names are this
/// computer's: in `live.json` and the history, never in the report file
/// (design/wifi-names.md).
#[test]
fn the_wifi_and_access_point_names_never_reach_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("history.db")).unwrap();
    for m in hour() {
        store.put_minute(&m).unwrap();
    }
    let id = store
        .open_event(
            at(30, 0),
            "roam",
            "info",
            "local",
            "Roamed to another access point",
        )
        .unwrap();
    store.close_event(id, at(30, 0)).unwrap();
    store
        .set_event_ap(
            id,
            &crate::wifinames::ApPair {
                from: Some("Kitchen".into()),
                to: Some("Upstairs hallway".into()),
            },
        )
        .unwrap();
    let mut l = live(EXPORTED as f64 - 1.0);
    l["link_names"] = serde_json::json!({"ssid": "HomeNet-5G", "ap_name": "Upstairs hallway"});
    std::fs::write(
        dir.path().join("live.json"),
        serde_json::to_vec(&l).unwrap(),
    )
    .unwrap();
    let i = gather(dir.path(), 1, EXPORTED, TZ, "0.1.46", "HopSense", None).unwrap();
    assert_eq!(i.events.len(), 1);
    let r = build(&i);
    validate(&r).unwrap();
    let text = serde_json::to_string(&r).unwrap();
    for secret in ["HomeNet", "Kitchen", "Upstairs", "ssid", "ap_name"] {
        assert!(!text.contains(secret), "{secret} in the report file");
    }
}
