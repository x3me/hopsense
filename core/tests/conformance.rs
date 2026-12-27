//! Wire conformance fixtures (`spec/conformance/`), the agent's side.
//!
//! - `records.ndjson`: every record type and variant this agent serialises,
//!   written deterministically in write mode (`HOPSENSE_WRITE_CONFORMANCE=1`)
//!   and compared byte for byte in verify mode. The sink validates each line.
//! - `signing.json`: cases the sink's tests wrote; our signer must reproduce
//!   every signature and our verifier must reject every negative.
//! - `errors.json`: every error code the protocol document names; the client
//!   must have a row for each.

use std::path::PathBuf;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use ed25519_dalek::{Signer, SigningKey};
use hopsense_core::away::{self, Departure};
use hopsense_core::minute::MinuteRow;
use hopsense_core::probe::dns_server::Whose;
use hopsense_core::series::Stats;
use hopsense_core::wire::{
    self, Direction, Envelope, EventRecord, Link, ModuleRecord, Network, NetworkKind, TestRecord,
};
use hopsense_core::{PROTOCOL_VERSION, SPEC_VERSION};
use serde_json::Value;

/// Read a fixture as LF text whatever the checkout did to its line endings
/// (a Windows runner once rewrote `records.ndjson` with CRLF). The writer
/// always emits LF.
fn read_lf(path: impl AsRef<std::path::Path>) -> std::io::Result<String> {
    std::fs::read_to_string(path).map(|s| s.replace("\r\n", "\n"))
}

fn conformance_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../spec/conformance")
}

fn stats(base: f64) -> Stats {
    Stats {
        count: 120,
        loss: Some(0.0),
        p50: Some(base),
        p75: Some(base + 0.5),
        p95: Some(base + 3.0),
        jitter: Some(0.4),
        last: Some(base + 0.1),
        max: Some(base + 12.25),
    }
}

fn lost() -> Stats {
    Stats {
        count: 120,
        loss: Some(1.0),
        ..Stats::default()
    }
}

fn network() -> Network {
    Network {
        fingerprint: "3f9a1c0e7b2d4a61".into(),
        kind: NetworkKind::Private,
        gateway: None,
        public: None,
    }
}

fn minute(ts: i64, edge: Option<Stats>, link: Link, nulls: bool) -> MinuteRow {
    if nulls {
        return MinuteRow {
            observed: Default::default(),
            kind: "minute".into(),
            ts,
            local: Stats::default(),
            edge: None,
            internet: lost(),
            wan: None,
            pairs: None,
            instruments: vec!["icmp-anchor".into(), "tcp-anchor".into()],
            lag_icmp: None,
            lag_idle: None,
            lag_loaded: None,
            drain_ms: None,
            drain_settled: None,
            drain_source: None,
            drain_unresolved: None,
            rx_bps: None,
            tx_bps: None,
            rx_pps: None,
            tx_pps: None,
            traffic: None,
            load: "idle".into(),
            link: Link::other(),
            network: None,
            metered: false,
            tz_offset_s: None,
            vpn: None,
            blocked: Vec::new(),
            captive: false,
            outage: None,
        };
    }
    MinuteRow {
        kind: "minute".into(),
        ts,
        local: stats(2.1),
        edge,
        internet: stats(9.7),
        wan: None,
        pairs: None,
        instruments: vec!["icmp-anchor".into(), "tcp-anchor".into()],
        lag_icmp: Some(12.4),
        lag_idle: Some(11.9),
        lag_loaded: Some(48.2),
        drain_ms: Some(1400.0),
        drain_settled: Some(true),
        drain_source: Some("icmp-anchor".into()),
        // An observed instrument, since 2026-09-12: the same statistic as a
        // leg, keyed, and folded into nothing.
        // Since 2026-09-13 a `dns` entry reads the same way, and an `http`
        // entry adds its phases beside its flat total.
        observed: std::collections::BTreeMap::from([
            (
                "quic-google".to_string(),
                hopsense_core::minute::ObservedStats {
                    stats: stats(11.2),
                    phases: Default::default(),
                    whose: None,
                    changed: false,
                    resolver: None,
                },
            ),
            (
                "dns-resolver".to_string(),
                hopsense_core::minute::ObservedStats {
                    stats: stats(24.0),
                    phases: Default::default(),
                    whose: None,
                    changed: false,
                    resolver: None,
                },
            ),
            (
                "http-trace".to_string(),
                hopsense_core::minute::ObservedStats {
                    stats: stats(96.0),
                    phases: std::collections::BTreeMap::from([
                        ("connect".to_string(), stats(9.5)),
                        ("tls".to_string(), stats(31.0)),
                        ("wait".to_string(), stats(55.5)),
                    ]),
                    whose: None,
                    changed: false,
                    resolver: None,
                },
            ),
        ]),
        drain_unresolved: None,
        rx_bps: Some(184000.0),
        tx_bps: Some(22000.0),
        rx_pps: None,
        tx_pps: None,
        traffic: Some(hopsense_core::traffic::MinuteTraffic {
            span_s: 59.5,
            rx_bytes: 11_340_000,
            tx_bytes: 1_250_000,
            rx_packets: 9_100,
            tx_packets: 1_900,
            rx_mean_bps: 11_340_000.0 / 59.5,
            tx_mean_bps: 1_250_000.0 / 59.5,
            rx_peak_bps: Some(1_420_000.0),
            tx_peak_bps: Some(88_000.0),
            rx_mean_pps: 9_100.0 / 59.5,
            tx_mean_pps: 1_900.0 / 59.5,
            rx_peak_pps: Some(1_180.0),
            tx_peak_pps: None,
        }),
        load: "mixed".into(),
        link,
        network: Some(network()),
        metered: false,
        tz_offset_s: Some(19800),
        vpn: None,
        blocked: Vec::new(),
        captive: false,
        outage: None,
    }
}

/// The records, in a fixed order, with fixed values.
fn records() -> Vec<String> {
    let mut out = Vec::new();
    let envelope = Envelope {
        kind_tag: "envelope".into(),
        protocol_version: PROTOCOL_VERSION,
        device_id: "d_conformance".into(),
        agent_version: "0.1.0".into(),
        spec_version: SPEC_VERSION.into(),
        probe_config_version: 3,
        sent_at: 1757300123,
        can_update: Some("unattended".into()),
        // An agent answering a sink that replaced its dashboard link: the
        // hash of `dashboard-link.json`'s first token.
        dashboard_token_hash: Some(hopsense_core::dashlink::hash(
            "0123456789abcdef0123456789abcdef",
        )),
        modules: None,
        modules_said: None,
    };
    out.push(serde_json::to_string(&envelope).unwrap());

    let wifi = Link {
        kind: "wifi".into(),
        rssi_dbm: Some(-57),
        noise_dbm: None,
        band_mhz: Some(5180),
        width_mhz: Some(80),
        tx_rate_mbps: Some(866),
        rx_rate_mbps: Some(866),
        phy: Some("ax".into()),
        retry_pct: None,
        ack_failure_pct: None,
        fcs_error_pct: None,
        ap_load_pct: None,
        ap_stations: None,
        co_channel_aps: None,
        co_channel_best_pct: None,
    };
    // The macOS shape, measured on a Mac Studio (empirical check 1): a
    // noise floor and no receive rate, which no other platform reports.
    let wifi_macos = Link {
        kind: "wifi".into(),
        rssi_dbm: Some(-53),
        noise_dbm: Some(-95),
        band_mhz: Some(5745),
        width_mhz: Some(80),
        tx_rate_mbps: Some(680),
        rx_rate_mbps: None,
        phy: Some("ax".into()),
        retry_pct: None,
        ack_failure_pct: None,
        fcs_error_pct: None,
        ap_load_pct: None,
        ap_stations: None,
        co_channel_aps: None,
        co_channel_best_pct: None,
    };
    // The Windows shape: both rates, and the airtime counters as a window
    // of percentages. No noise floor there.
    let wifi_windows = Link {
        kind: "wifi".into(),
        rssi_dbm: Some(-61),
        noise_dbm: None,
        band_mhz: Some(2437),
        width_mhz: Some(40),
        tx_rate_mbps: Some(144),
        rx_rate_mbps: Some(144),
        phy: Some("n".into()),
        retry_pct: Some(12.0),
        ack_failure_pct: Some(3.0),
        fcs_error_pct: Some(0.5),
        ap_load_pct: None,
        ap_stations: None,
        co_channel_aps: None,
        co_channel_best_pct: None,
    };
    // Appended, never inserted: the fixture's order is its identity.
    let rows = [
        minute(1757300100, Some(stats(5.8)), wifi, false),
        minute(1757300160, None, Link::of_kind("ethernet"), false),
        minute(1757300220, None, Link::other(), false),
        minute(1757300280, None, Link::other(), true),
        minute(1757300340, Some(stats(5.8)), wifi_macos, false),
        minute(1757300400, Some(stats(5.8)), wifi_windows, false),
        // The two labels beside the identity (2026-09-09): the LAN gateway
        // and what the internet saw of us. Appended as its own variant so
        // every earlier line still proves they are optional.
        {
            let mut r = minute(1757300460, None, Link::of_kind("ethernet"), false);
            r.network = Some(Network {
                fingerprint: "3f9a1c0e7b2d4a61".into(),
                kind: NetworkKind::Private,
                gateway: Some("192.168.1.1".into()),
                public: Some(wire::PublicAddr {
                    ip: "203.0.113.9".into(),
                    country: Some("IN".into()),
                    colo: Some("BOM".into()),
                }),
            });
            r
        },
        // The drain (2026-09-09): how long the queue took to empty after
        // the last burst. Two variants, because the pair means different
        // things: one that reached the baseline, and one that had not yet
        // when the window closed, whose time is a floor and not a recovery.
        {
            let mut r = minute(1757300520, None, Link::of_kind("ethernet"), false);
            r.drain_ms = Some(4200.0);
            r.drain_settled = Some(false);
            r
        },
        {
            let mut r = minute(1757300580, None, Link::other(), false);
            r.drain_ms = None;
            r.drain_settled = None;
            r.drain_unresolved = Some(true);
            r
        },
        {
            // Legacy agents remain accepted, but their duration is not
            // relabelled as an observed bound by the new presentation.
            let mut r = minute(1757300640, None, Link::other(), false);
            r.drain_source = None;
            r
        },
    ];
    for r in &rows {
        out.push(serde_json::to_string(r).unwrap());
    }

    let kinds = [
        "outage",
        "disruption",
        "gateway-quiet",
        "icmp-quiet",
        "rate-drop",
        "reassociate",
        "associate",
        "info",
    ];
    let legs = ["local", "edge", "wan"];
    let severity = |k: &str| match k {
        "outage" => "critical",
        "associate" | "info" => "ok",
        _ => "warn",
    };
    for k in kinds {
        for l in legs {
            let open = EventRecord::new(k, l, 1757300161, None, severity(k), "conformance");
            let closed = EventRecord::new(
                k,
                l,
                1757300161,
                Some(1757300228),
                severity(k),
                "conformance",
            );
            out.push(serde_json::to_string(&open).unwrap());
            out.push(serde_json::to_string(&closed).unwrap());
        }
    }

    // The Wi-Fi link vocabulary on leg `local`, with the details the agent
    // writes verbatim: the sink prints them and never composes a figure of
    // its own, so the exact strings are part of the wire. The roam and the
    // disconnection carry the transitions added 2026-09-09 — a channel pair
    // and a signal pair, each present only when both of its ends were read.
    let link_events = [
        ("roam", "Roamed to another access point"),
        (
            "roam",
            "Roamed to another access point \u{b7} 5 s gap \u{b7} channel 149 \u{2192} 161 \u{b7} \u{2212}43 \u{2192} \u{2212}53 dBm",
        ),
        (
            "disassociate",
            "Disconnected \u{b7} 12 s \u{b7} \u{2212}48 \u{2192} \u{2212}50 dBm",
        ),
        ("band-change", "Moved to 2.4 GHz from 5 GHz"),
        ("channel-change", "Changed channel \u{b7} 149 \u{2192} 36"),
        // A different network, not a roam between access points of one.
        // The name of the network is never on the wire, so the detail says
        // which way the machine moved between the cable and Wi-Fi, or only
        // that the network changed, and a tether when it is one.
        ("network-change", "Joined a different network"),
        (
            "network-change",
            "Joined a different network \u{b7} tethered",
        ),
        ("network-change", "Moved from the cable to Wi-Fi"),
        (
            "network-change",
            "Moved from Wi-Fi to the cable \u{b7} tethered",
        ),
    ];
    for (kind, detail) in link_events {
        let severity = if kind == "disassociate" {
            "warn"
        } else {
            "info"
        };
        out.push(
            serde_json::to_string(&EventRecord::new(
                kind,
                "local",
                1757300161,
                Some(1757300228),
                severity,
                detail,
            ))
            .unwrap(),
        );
    }

    // The two halves of an absence (2026-09-09), appended last so every
    // earlier line still proves `reason` is optional and `leg` is only
    // absent where an event is about no leg. The pair shares one `(kind,
    // ts)` key on purpose: the return closes the gasp rather than doubling
    // it. `unknown` is the return that found no gasp to close.
    for reason in away::REASONS {
        let detail = match Departure::parse(reason) {
            Some(d) => d.detail(),
            None => away::UNKNOWN_DETAIL,
        };
        out.push(
            serde_json::to_string(&EventRecord::away(1757300161, None, reason, detail)).unwrap(),
        );
        out.push(
            serde_json::to_string(&EventRecord::away(
                1757300161,
                Some(1757328961),
                reason,
                detail,
            ))
            .unwrap(),
        );
    }

    // A departure the machine did not act on (2026-09-12): the gasp's own
    // `(kind, ts)` closed at its own instant. Zero length, the announced
    // reason kept, and a detail that says what happened; the sink removes
    // the open row it voids rather than store an absence of no length.
    for reason in ["sleep", "shutdown", "agent-stop"] {
        let d = Departure::parse(reason).unwrap();
        out.push(
            serde_json::to_string(&away::withdrawal_record(away::Departed {
                at: 1757300161.0,
                why: d,
            }))
            .unwrap(),
        );
    }

    for kind in ["content", "peak"] {
        let t = TestRecord {
            kind_tag: "test".into(),
            kind: kind.into(),
            ts: 1757301000,
            engine: "cloudflare".into(),
            down_mbps: Some(212.4),
            up_mbps: Some(38.1),
            ping_idle: Some(9.6),
            ping_loaded: Some(41.0),
            jitter: Some(1.2),
            bytes: Some(14_000_000),
            ok: true,
            network: network(),
            // The first request by phase, since 2026-09-13.
            dns_ms: Some(18.4),
            connect_ms: Some(9.1),
            tls_ms: Some(24.0),
            wait_ms: Some(38.5),
            ttfb_ms: Some(71.6),
            vpn: None,
            quiet_s: None,
            awake_s: None,
            asked: false,
            failure: None,
            band_mhz: None,
        };
        out.push(serde_json::to_string(&t).unwrap());
        let failed = TestRecord {
            down_mbps: None,
            up_mbps: None,
            ping_idle: None,
            ping_loaded: None,
            jitter: None,
            bytes: None,
            ok: false,
            dns_ms: None,
            connect_ms: None,
            tls_ms: None,
            wait_ms: None,
            ttfb_ms: None,
            ..t
        };
        out.push(serde_json::to_string(&failed).unwrap());
    }

    // A minute on a phone hotspot (2026-09-13), appended last so no earlier
    // line moves: `kind: "tether"` and `metered: true` together, which is
    // what the agent sends on a tether whatever the platform said.
    let mut tethered = minute(1757300400, None, Link::of_kind("wifi"), false);
    tethered.network = Some(Network {
        kind: NetworkKind::Tether,
        gateway: Some("172.20.10.1".into()),
        ..network()
    });
    tethered.metered = true;
    out.push(serde_json::to_string(&tethered).unwrap());

    // Measured through a VPN (2026-09-13, design/vpn.md), appended
    // last: the minute's `vpn` object, full and split; a check through the
    // tunnel keyed by its identity; the `vpn` and `tether` intervals; and
    // the internet side's events on leg `tunnel`, never `wan`.
    let vpn = hopsense_core::vpn::strings();
    for (ts, iface, kind, scope, via) in [
        (
            1757300700,
            "wg0",
            hopsense_core::vpn::TunnelType::Wireguard,
            hopsense_core::vpn::Scope::Full,
            vec!["icmp-anchor", "tcp-anchor"],
        ),
        (
            1757300760,
            "ppp0",
            hopsense_core::vpn::TunnelType::Ppp,
            hopsense_core::vpn::Scope::Partial,
            vec!["icmp-anchor"],
        ),
    ] {
        let mut r = minute(ts, None, Link::of_kind("wifi"), false);
        r.vpn = Some(wire::Vpn {
            iface: iface.into(),
            kind,
            scope,
            probed: 2,
            via: via.into_iter().map(String::from).collect(),
            since: 1757300161,
        });
        out.push(serde_json::to_string(&r).unwrap());
    }
    let through = TestRecord {
        kind_tag: "test".into(),
        kind: "content".into(),
        ts: 1757302000,
        engine: "cloudflare".into(),
        down_mbps: Some(88.0),
        up_mbps: Some(21.5),
        ping_idle: Some(152.0),
        ping_loaded: Some(171.0),
        jitter: Some(3.1),
        bytes: Some(14_000_000),
        ok: true,
        network: network(),
        dns_ms: None,
        connect_ms: None,
        tls_ms: None,
        wait_ms: None,
        ttfb_ms: None,
        vpn: Some("wg0@AMS".into()),
        quiet_s: None,
        awake_s: None,
        asked: false,
        failure: None,
        band_mhz: None,
    };
    out.push(serde_json::to_string(&through).unwrap());
    let s = &vpn.strings;
    let intervals = [
        (
            "vpn",
            "tunnel",
            "info",
            s.event_vpn.replace("{iface}", "wg0"),
        ),
        (
            "vpn",
            "tunnel",
            "info",
            s.event_vpn_partial.replace("{iface}", "ppp0"),
        ),
        (
            "tether",
            "local",
            "info",
            s.event_tether.replace("{label}", "iPhone"),
        ),
        (
            "outage",
            "tunnel",
            "critical",
            s.event_tunnel_outage_detail.clone(),
        ),
        (
            "icmp-quiet",
            "tunnel",
            "warn",
            hopsense_core::leg::TUNNEL.quiet_detail.to_string(),
        ),
    ];
    for (kind, leg, severity, detail) in &intervals {
        for ended in [None, Some(1757303761)] {
            out.push(
                serde_json::to_string(&EventRecord::new(
                    kind, leg, 1757300161, ended, severity, detail,
                ))
                .unwrap(),
            );
        }
    }
    out.push(
        serde_json::to_string(&EventRecord::new(
            "disruption",
            "tunnel",
            1757300161,
            Some(1757300164),
            "warn",
            &s.event_tunnel_disruption_detail,
        ))
        .unwrap(),
    );
    // A probe this machine refused to send (2026-09-18,
    // design/blocked-and-no-network.md), appended last: the router's leg
    // empty, the refusal named in the operating system's words.
    let mut blocked = minute(1757300820, None, Link::of_kind("wifi"), false);
    blocked.local = Stats::default();
    blocked.blocked = vec![wire::BlockedProbe {
        leg: "local".into(),
        instrument: "local".into(),
        reason: wire::blocked_reason("No route to host (os error 65)"),
        since: 1757300700,
    }];
    out.push(serde_json::to_string(&blocked).unwrap());
    // A sign-in page answering for the internet (2026-09-19,
    // design/sign-in-pages.md), appended after it: the minute's
    // flag, then the interval on no leg with the spec's own words.
    let captive_words: Value = serde_json::from_str(include_str!("../../spec/verdict.json"))
        .expect("spec/verdict.json is valid");
    let captive_detail = captive_words["captive"]["event"]
        .as_str()
        .expect("verdict.json names the captive event");
    let mut captive = minute(1757300880, None, Link::of_kind("wifi"), false);
    captive.local = Stats::default();
    captive.captive = true;
    out.push(serde_json::to_string(&captive).unwrap());
    out.push(
        serde_json::to_string(&EventRecord::new(
            "captive",
            "",
            1757300850,
            Some(1757301190),
            "warn",
            captive_detail,
        ))
        .unwrap(),
    );
    // How the machine stood when a check started (2026-09-23,
    // design/speed-check.md), appended last: a
    // scheduled check on a machine quiet for half an hour and awake for an
    // hour or more, then one the person asked for under their own traffic,
    // seconds after a wake.
    let scheduled = TestRecord {
        quiet_s: Some(1800),
        awake_s: Some(wire::CHECK_CONTEXT_MAX_S),
        asked: false,
        failure: None,
        ts: 1757304000,
        ..through.clone()
    };
    out.push(serde_json::to_string(&scheduled).unwrap());
    let asked = TestRecord {
        quiet_s: Some(4),
        awake_s: Some(20),
        asked: true,
        failure: None,
        ts: 1757304600,
        vpn: None,
        ..through
    };
    out.push(serde_json::to_string(&asked).unwrap());
    // The air around a Wi-Fi link (2026-09-24), appended last: the access
    // point's load report, the neighbours on our channel, and a Linux retry
    // figure above 100 % (mac80211 counts per attempt).
    let mut air = minute(1757304660, None, Link::of_kind("wifi"), false);
    air.link.rssi_dbm = Some(-46);
    air.link.ap_load_pct = Some(37.6);
    air.link.ap_stations = Some(10);
    air.link.co_channel_aps = Some(2);
    air.link.co_channel_best_pct = Some(72);
    air.link.retry_pct = Some(140.0);
    air.link.ack_failure_pct = Some(0.1);
    out.push(serde_json::to_string(&air).unwrap());
    // The paired far leg (2026-09-26, design/paired-legs.md),
    // appended last: a minute on a ragged Wi-Fi whose two legs' medians
    // invert, with the paired probe's own statistic beside them, then one
    // where the probe ran with too few pairs to say anything.
    let mut paired = minute(1757304720, None, Link::of_kind("wifi"), false);
    (
        paired.local.p50,
        paired.local.p75,
        paired.local.p95,
        paired.local.max,
    ) = (Some(80.0), Some(120.0), Some(229.0), Some(300.0));
    (
        paired.internet.p50,
        paired.internet.p75,
        paired.internet.p95,
        paired.internet.max,
    ) = (Some(60.0), Some(110.0), Some(241.0), Some(310.0));
    paired.wan = Some(Stats {
        count: 118,
        loss: Some(0.0),
        p50: Some(4.5),
        p75: Some(5.2),
        p95: Some(9.8),
        jitter: Some(1.1),
        last: Some(4.4),
        max: Some(16.0),
    });
    // Every pair's two outcomes beside it (2026-10-14,
    // design/wifi-loss.md).
    paired.pairs = Some(hopsense_core::minute::PairCounts {
        count: 120,
        router_lost: 1,
        anchor_lost: 2,
    });
    out.push(serde_json::to_string(&paired).unwrap());
    let mut thin = minute(1757304780, None, Link::of_kind("wifi"), false);
    thin.wan = Some(Stats {
        count: 6,
        ..Stats::default()
    });
    out.push(serde_json::to_string(&thin).unwrap());
    // Why a check has no figure (2026-09-25,
    // design/speed-check.md), appended last: a check the
    // endpoint refused on its quota, kept with `ok` false and no figures,
    // then a measured one whose uploads were refused.
    let refused = TestRecord {
        ts: 1757308200,
        down_mbps: None,
        up_mbps: None,
        ping_idle: None,
        ping_loaded: None,
        jitter: None,
        bytes: Some(0),
        ok: false,
        dns_ms: None,
        connect_ms: None,
        tls_ms: None,
        wait_ms: None,
        ttfb_ms: None,
        asked: false,
        failure: Some("down:http-429".into()),
        ..asked.clone()
    };
    out.push(serde_json::to_string(&refused).unwrap());
    let up_refused = TestRecord {
        ts: 1757311800,
        up_mbps: None,
        asked: false,
        failure: Some("up:http-429".into()),
        ..asked
    };
    out.push(serde_json::to_string(&up_refused).unwrap());
    // A minute this agent's own speed check ran in (2026-10-14,
    // `minute::LOAD_CHECK`), appended last: neither quiet nor busy.
    let mut checked = minute(1757311860, None, Link::of_kind("wifi"), false);
    checked.load = hopsense_core::minute::LOAD_CHECK.into();
    out.push(serde_json::to_string(&checked).unwrap());
    // The default route gone off Wi-Fi (2026-11-15), appended last: the
    // interval on no leg with the agent's own detail (`NO_ROUTE_DETAIL` in
    // `agent/src/daemon.rs`, held equal to this line by a test there), then
    // the same closed where watching stopped.
    let no_route = "No network \u{b7} this computer had no connection to a router";
    out.push(
        serde_json::to_string(&EventRecord::new(
            "no-route",
            "",
            1757312000,
            Some(1757312600),
            "warn",
            no_route,
        ))
        .unwrap(),
    );
    out.push(
        serde_json::to_string(&EventRecord::new(
            "no-route",
            "",
            1757313000,
            Some(1757313060),
            "warn",
            &format!("{no_route}{}", hopsense_core::leg::ENDED_UNKNOWN),
        ))
        .unwrap(),
    );
    // The Wi-Fi band a check ran on (2026-11-15), appended after them:
    // Speed counts it while the link is on that band again.
    let on_band = TestRecord {
        ts: 1757311900,
        failure: None,
        band_mhz: Some(5180),
        ..up_refused
    };
    out.push(serde_json::to_string(&on_band).unwrap());
    // Part of the internet not answering while the rest does (2026-11-15),
    // appended last: the interval on no leg with the spec's own detail,
    // then the same closed where watching stopped.
    let part = captive_words["part"]["event"]
        .as_str()
        .expect("verdict.json names the part-unreachable event");
    out.push(
        serde_json::to_string(&EventRecord::new(
            "part-unreachable",
            "",
            1757314000,
            Some(1757314900),
            "warn",
            part,
        ))
        .unwrap(),
    );
    out.push(
        serde_json::to_string(&EventRecord::new(
            "part-unreachable",
            "",
            1757315000,
            Some(1757315120),
            "warn",
            &format!("{part}{}", hopsense_core::leg::ENDED_UNKNOWN),
        ))
        .unwrap(),
    );
    // Measurement modules (2026-12-09), appended last: an envelope that
    // advertises the modules this agent runs, then two `module` records of
    // `capacity`, an upload measured on Linux with the kernel's
    // retransmissions and round trip, and one refused on the endpoint's
    // quota with no figure.
    let advertising = Envelope {
        sent_at: 1757316000,
        can_update: None,
        dashboard_token_hash: None,
        modules: Some(
            wire::MODULES_SUPPORTED
                .iter()
                .map(|m| m.to_string())
                .collect(),
        ),
        ..envelope
    };
    out.push(serde_json::to_string(&advertising).unwrap());
    let capacity = ModuleRecord {
        kind_tag: "module".into(),
        kind: "capacity".into(),
        ts: 1757316060,
        ok: true,
        target: "cloudflare".into(),
        network: network(),
        direction: Some(Direction::Up),
        streams: Some(1),
        seconds: Some(10.0),
        mbps: Some(71.4),
        bytes: Some(89_000_000),
        retrans_pct: Some(0.14),
        rtt_ms: Some(4.8),
        ooo_pct: None,
        dest: None,
        reached: None,
        hops: None,
        changed: None,
        changed_ttl: None,
        changed_from: None,
        failure: None,
        vpn: None,
        band_mhz: None,
        once: None,
        lag: None,
    };
    out.push(serde_json::to_string(&capacity).unwrap());
    let capacity_refused = ModuleRecord {
        ts: 1757316080,
        ok: false,
        streams: Some(4),
        seconds: None,
        mbps: None,
        bytes: Some(0),
        retrans_pct: None,
        rtt_ms: None,
        failure: Some("up:http-429".into()),
        ..capacity.clone()
    };
    out.push(serde_json::to_string(&capacity_refused).unwrap());
    // Which DNS server each DNS instrument asked (2026-12-10,
    // design/dns.md), appended last: a minute on an
    // ISP's sink, whose configuration says `address`, where `dns-common`
    // moved from a public resolver to the ISP's own within the minute and
    // the system resolver's first configured server is the router; then
    // the same minute as a hosted home sends it, `whose` alone.
    let isp_minute = {
        let mut m = minute(1757316120, None, Link::of_kind("ethernet"), false);
        let said = |p50: f64, whose: Whose, changed: bool, resolver: Option<std::net::IpAddr>| {
            hopsense_core::minute::ObservedStats {
                stats: stats(p50),
                phases: Default::default(),
                whose: Some(whose),
                changed,
                resolver,
            }
        };
        m.observed = std::collections::BTreeMap::from([
            (
                "dns-common".to_string(),
                said(
                    0.3,
                    Whose::Server,
                    true,
                    Some(std::net::Ipv4Addr::new(198, 51, 100, 53).into()),
                ),
            ),
            (
                "dns-resolver".to_string(),
                said(
                    8.1,
                    Whose::Router,
                    false,
                    Some(std::net::Ipv4Addr::new(192, 168, 1, 1).into()),
                ),
            ),
        ]);
        m
    };
    out.push(serde_json::to_string(&isp_minute).unwrap());
    let mut home_minute = isp_minute.clone();
    home_minute.ts += 60;
    for o in home_minute.observed.values_mut() {
        o.resolver = None;
    }
    home_minute.observed.get_mut("dns-common").unwrap().whose = Some(Whose::Public);
    out.push(serde_json::to_string(&home_minute).unwrap());
    // A download part with its out-of-order share (2026-12-11), appended
    // last: the receiver's figure only, no resent share or round trip.
    let capacity_down = ModuleRecord {
        ts: 1757316240,
        direction: Some(Direction::Down),
        seconds: Some(10.0),
        mbps: Some(331.3),
        bytes: Some(414_000_000),
        retrans_pct: None,
        rtt_ms: None,
        ooo_pct: Some(0.42),
        ..capacity
    };
    out.push(serde_json::to_string(&capacity_down).unwrap());
    // Traces (`trace@1`, 2026-12-13), appended last: a first trace to the
    // anchor, a baseline with a split hop and a silent one; the path to
    // it moved at the third hop; Google's kept again unchanged after six
    // hours, short of its destination; and one this machine refused.
    let hop = |ttl: u8, addr: Option<&str>, ms: Option<f64>| wire::TraceHop {
        ttl,
        addr: addr.map(str::to_string),
        ms,
        others: vec![],
    };
    let trace_first = ModuleRecord {
        kind: "trace".into(),
        ts: 1757316300,
        direction: None,
        streams: None,
        seconds: None,
        mbps: None,
        bytes: None,
        retrans_pct: None,
        rtt_ms: None,
        ooo_pct: None,
        dest: Some("1.1.1.1".into()),
        reached: Some(true),
        hops: Some(vec![
            hop(1, Some("198.51.100.1"), Some(0.6)),
            wire::TraceHop {
                others: vec!["198.51.100.50".into()],
                ..hop(2, Some("198.51.100.49"), Some(3.8))
            },
            hop(3, Some("198.51.100.24"), Some(4.6)),
            hop(4, None, None),
            hop(5, Some("1.1.1.1"), Some(4.8)),
        ]),
        ..capacity_down.clone()
    };
    out.push(serde_json::to_string(&trace_first).unwrap());
    let trace_moved = ModuleRecord {
        ts: 1757316900,
        hops: Some(vec![
            hop(1, Some("198.51.100.1"), Some(0.6)),
            hop(2, Some("198.51.100.49"), Some(3.8)),
            hop(3, Some("203.0.113.24"), Some(5.7)),
            hop(4, None, None),
            hop(5, Some("1.1.1.1"), Some(6.0)),
        ]),
        changed: Some(true),
        changed_ttl: Some(3),
        changed_from: Some("198.51.100.24".into()),
        ..trace_first.clone()
    };
    out.push(serde_json::to_string(&trace_moved).unwrap());
    let trace_kept_again = ModuleRecord {
        ts: 1757316901,
        target: "google".into(),
        dest: Some("8.8.8.8".into()),
        reached: Some(false),
        hops: Some(vec![hop(1, Some("198.51.100.1"), Some(0.7))]),
        changed: Some(false),
        changed_ttl: None,
        changed_from: None,
        ..trace_first.clone()
    };
    out.push(serde_json::to_string(&trace_kept_again).unwrap());
    let trace_refused = ModuleRecord {
        ts: 1757317500,
        ok: false,
        reached: None,
        hops: None,
        failure: Some("refused".into()),
        ..trace_first
    };
    out.push(serde_json::to_string(&trace_refused).unwrap());
    // The person's answer for each module the sink serves (2026-12-25,
    // design/modules.md), appended last: a server whose person turned the
    // capacity test off while its trace runs.
    let said = Envelope {
        sent_at: 1757317560,
        modules_said: Some(std::collections::BTreeMap::from([
            ("capacity".to_string(), "off".to_string()),
            ("trace".to_string(), "on".to_string()),
        ])),
        ..advertising
    };
    out.push(serde_json::to_string(&said).unwrap());
    // Why the Wi-Fi dropped (`kicks@1`, 2026-12-25, design/wifi-drops.md),
    // appended last: past the upload gate a roam and a disconnection carry
    // their `cause`, the detail staying the plain sentence; a code with no
    // words carries none.
    let caused =
        |kind: &str, ts: i64, ended: i64, detail: &str, cause: hopsense_core::kicks::Cause| {
            let mut e = EventRecord::new(
                kind,
                "local",
                ts,
                Some(ended),
                if kind == "roam" { "info" } else { "warn" },
                detail,
            );
            e.cause = Some(cause);
            serde_json::to_string(&e).unwrap()
        };
    use hopsense_core::kicks::{By, Cause};
    out.push(caused(
        "roam",
        1757317600,
        1757317600,
        "Roamed to another access point \u{b7} channel 36 \u{2192} 149",
        Cause {
            by: By::Ap,
            reason: 4,
            reason_text: Some("inactivity".into()),
        },
    ));
    out.push(caused(
        "roam",
        1757317601,
        1757317601,
        "Roamed to another access point",
        Cause {
            by: By::ThisComputer,
            reason: 3,
            reason_text: Some("leaving".into()),
        },
    ));
    out.push(caused(
        "disassociate",
        1757317602,
        1757317614,
        "Disconnected \u{b7} 12 s \u{b7} \u{2212}61 \u{2192} \u{2212}70 dBm",
        Cause {
            by: By::Link,
            reason: 4,
            reason_text: Some("beacon loss".into()),
        },
    ));
    out.push(caused(
        "disassociate",
        1757317620,
        1757317623,
        "Disconnected \u{b7} 3 s",
        Cause {
            by: By::Ap,
            reason: 77,
            reason_text: None,
        },
    ));
    // The peak test (`peak@1`, 2026-12-25, design/modules.md), appended
    // last: one press, its download on four connections and its upload,
    // through a tunnel on 5 GHz Wi-Fi; then a press whose download the
    // per-address quota refused, on no tunnel, and its upload measured.
    let peak_down = ModuleRecord {
        kind_tag: "module".into(),
        kind: "peak".into(),
        ts: 1757317700,
        ok: true,
        target: "cloudflare".into(),
        network: network(),
        direction: Some(Direction::Down),
        streams: Some(4),
        seconds: Some(10.0),
        mbps: Some(243.6),
        bytes: Some(304_500_000),
        retrans_pct: None,
        rtt_ms: None,
        ooo_pct: Some(0.08),
        dest: None,
        reached: None,
        hops: None,
        changed: None,
        changed_ttl: None,
        changed_from: None,
        failure: None,
        vpn: Some("wg0@AMS".into()),
        band_mhz: Some(5180),
        once: None,
        lag: None,
    };
    out.push(serde_json::to_string(&peak_down).unwrap());
    let peak_up = ModuleRecord {
        ts: 1757317711,
        direction: Some(Direction::Up),
        mbps: Some(38.2),
        bytes: Some(47_750_000),
        retrans_pct: Some(0.31),
        rtt_ms: Some(21.4),
        ooo_pct: None,
        ..peak_down.clone()
    };
    out.push(serde_json::to_string(&peak_up).unwrap());
    let peak_refused = ModuleRecord {
        ts: 1757318000,
        ok: false,
        seconds: None,
        mbps: None,
        bytes: Some(0),
        ooo_pct: None,
        failure: Some("down:http-429".into()),
        vpn: None,
        ..peak_down.clone()
    };
    out.push(serde_json::to_string(&peak_refused).unwrap());
    let peak_up_after = ModuleRecord {
        ts: 1757318003,
        vpn: None,
        ..peak_up
    };
    out.push(serde_json::to_string(&peak_up_after).unwrap());
    // A test request's one-shot (`capacity@3`, 2026-12-25,
    // design/modules.md), appended last: both parts of the run it started
    // carry its id, one of them cut off by a guard.
    let once_down = ModuleRecord {
        ts: 1757318100,
        once: Some("7f3a9c2e5b1d4068".into()),
        ..capacity_down
    };
    out.push(serde_json::to_string(&once_down).unwrap());
    let once_stopped = ModuleRecord {
        ts: 1757318111,
        ok: false,
        streams: Some(4),
        seconds: None,
        mbps: None,
        bytes: Some(1_200_000),
        ooo_pct: None,
        failure: Some("down:network-changed".into()),
        ..once_down.clone()
    };
    out.push(serde_json::to_string(&once_stopped).unwrap());
    // A press's round trips (`lag`, 2026-12-26, design/modules.md),
    // appended last: its download with the queue past the router, its
    // upload with the queue in the Wi-Fi's and a pairs' median a little
    // under the idle one, kept as measured; then a press made while this
    // computer moved traffic, its loaded side withheld. The probes each
    // side lost beside the answered ones (2026-12-27): a few under load
    // each way, one at rest.
    use hopsense_core::wire::{LegLag, PeakLag};
    let leg = |idle: (u32, f64, Option<f64>),
               loaded: (u32, Option<f64>, Option<f64>),
               rise: Option<f64>| LegLag {
        idle_n: idle.0,
        idle_p50_ms: Some(idle.1),
        idle_p95_ms: idle.2,
        loaded_n: loaded.0,
        loaded_p50_ms: loaded.1,
        loaded_p95_ms: loaded.2,
        rise_ms: rise,
        ..LegLag::default()
    };
    let lost = |g: LegLag, idle_lost: u32, loaded_lost: u32| LegLag {
        idle_lost,
        loaded_lost,
        ..g
    };
    let lag_down = ModuleRecord {
        ts: 1757318200,
        vpn: None,
        lag: Some(PeakLag {
            idle_s: 30.0,
            loaded_s: 9.0,
            withheld: None,
            local: leg((60, 2.1, Some(4.0)), (18, Some(2.6), None), Some(0.5)),
            wan: lost(
                leg((58, 6.9, Some(9.8)), (17, Some(35.2), None), Some(28.3)),
                0,
                1,
            ),
            internet: lost(
                leg(
                    (89, 9.6, Some(14.2)),
                    (26, Some(38.4), Some(61.0)),
                    Some(28.8),
                ),
                1,
                4,
            ),
        }),
        ..peak_down.clone()
    };
    out.push(serde_json::to_string(&lag_down).unwrap());
    let lag_up = ModuleRecord {
        ts: 1757318211,
        vpn: None,
        lag: Some(PeakLag {
            idle_s: 30.0,
            loaded_s: 9.5,
            withheld: None,
            local: lost(
                leg((60, 2.1, Some(4.0)), (18, Some(24.8), None), Some(22.7)),
                0,
                1,
            ),
            wan: leg((58, 6.9, Some(9.8)), (19, Some(6.4), None), Some(-0.5)),
            internet: lost(
                leg(
                    (89, 9.6, Some(14.2)),
                    (28, Some(31.2), Some(48.5)),
                    Some(21.6),
                ),
                1,
                0,
            ),
        }),
        ..peak_up_after.clone()
    };
    out.push(serde_json::to_string(&lag_up).unwrap());
    let withheld = |idle_n: u32, loaded_n: u32| LegLag {
        idle_n,
        loaded_n,
        ..LegLag::default()
    };
    let lag_busy = ModuleRecord {
        ts: 1757318500,
        vpn: None,
        lag: Some(PeakLag {
            idle_s: 30.0,
            loaded_s: 9.0,
            withheld: Some("idle-busy".into()),
            local: withheld(24, 18),
            wan: withheld(23, 18),
            internet: lost(withheld(35, 27), 0, 2),
        }),
        ..peak_down.clone()
    };
    out.push(serde_json::to_string(&lag_busy).unwrap());
    out
}

#[test]
fn records_fixture_matches_the_serializer() {
    let path = conformance_dir().join("records.ndjson");
    let mut text = records().join("\n");
    text.push('\n');
    if std::env::var("HOPSENSE_WRITE_CONFORMANCE").is_ok() {
        std::fs::create_dir_all(conformance_dir()).unwrap();
        std::fs::write(&path, &text).unwrap();
        eprintln!("wrote {}", path.display());
        return;
    }
    let on_disk = read_lf(&path).unwrap_or_else(|_| {
        panic!(
            "{} missing: run with HOPSENSE_WRITE_CONFORMANCE=1",
            path.display()
        )
    });
    if on_disk != text {
        let a: Vec<&str> = on_disk.lines().collect();
        let b: Vec<&str> = text.lines().collect();
        for (i, (x, y)) in a.iter().zip(&b).enumerate() {
            if x != y {
                panic!(
                    "records.ndjson line {} differs:\n fixture: {x}\n now:     {y}\nregenerate with HOPSENSE_WRITE_CONFORMANCE=1 and commit with the change",
                    i + 1
                );
            }
        }
        panic!(
            "records.ndjson has {} lines, the serializer produces {}",
            a.len(),
            b.len()
        );
    }
    // Every line is a JSON object with a `type`.
    for line in text.lines() {
        let v: Value = serde_json::from_str(line).unwrap();
        assert!(
            v.get("type").and_then(|t| t.as_str()).is_some(),
            "record without type: {line}"
        );
    }
}

fn get_str<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(|x| x.as_str())
}

#[test]
fn signing_fixture_is_reproduced_byte_for_byte() {
    // The sink's tests write this fixture and it is committed: a missing
    // one fails here.
    let path = conformance_dir().join("signing.json");
    let text = read_lf(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let doc: Value = serde_json::from_str(&text).unwrap();
    let cases = doc
        .get("cases")
        .and_then(|c| c.as_array())
        .cloned()
        .unwrap_or_default();
    assert!(!cases.is_empty(), "signing.json has no cases");
    for c in &cases {
        let name = get_str(c, "name").unwrap_or("?");
        let seed = hex::decode(get_str(c, "seed_hex").expect("seed_hex")).unwrap();
        let seed: [u8; 32] = seed.try_into().expect("32-byte seed");
        let key = SigningKey::from_bytes(&seed);
        let method = get_str(c, "method").unwrap();
        let path_ = get_str(c, "path").unwrap();
        let ts = c["timestamp"].as_i64().unwrap();
        let body = B64.decode(get_str(c, "body_b64").unwrap_or("")).unwrap();
        let msg = wire::signing_message(method, path_, ts, &body);
        let expected = &c["expected"];
        if let Some(mh) = get_str(expected, "message_hex") {
            assert_eq!(hex::encode(&msg), mh, "{name}: signing message differs");
        }
        let sig = key.sign(&msg).to_bytes();
        let ours = format!("ed25519:{}", B64.encode(sig));
        let theirs = get_str(expected, "signature").expect("expected.signature");
        let theirs_norm = if theirs.starts_with("ed25519:") {
            theirs.to_string()
        } else {
            format!("ed25519:{theirs}")
        };
        assert_eq!(ours, theirs_norm, "{name}: signature differs");
        let pk = format!("ed25519:{}", B64.encode(key.verifying_key().to_bytes()));
        assert!(
            wire::verify_signature(&pk, method, path_, ts, &body, &ours),
            "{name}: our verifier rejects our own signature"
        );
    }
    let now = doc["now"].as_i64().unwrap_or(0);
    let max_skew = doc["max_skew_s"].as_i64().unwrap_or(wire::MAX_SKEW_S);
    assert_eq!(
        max_skew,
        wire::MAX_SKEW_S,
        "the two sides disagree about the skew window"
    );
    let negatives = doc
        .get("negatives")
        .and_then(|c| c.as_array())
        .cloned()
        .unwrap_or_default();
    assert!(!negatives.is_empty(), "signing.json has no negatives");
    for n in &negatives {
        let name = get_str(n, "name").unwrap_or("?");
        let pk = match get_str(n, "public_key") {
            Some(pk) => pk.to_string(),
            None => {
                let seed =
                    hex::decode(get_str(n, "seed_hex").expect("seed_hex or public_key")).unwrap();
                let seed: [u8; 32] = seed.try_into().unwrap();
                format!(
                    "ed25519:{}",
                    B64.encode(SigningKey::from_bytes(&seed).verifying_key().to_bytes())
                )
            }
        };
        let method = get_str(n, "method").unwrap();
        let path_ = get_str(n, "path").unwrap();
        let ts = n["timestamp"].as_i64().unwrap();
        let body = B64.decode(get_str(n, "body_b64").unwrap_or("")).unwrap();
        // Verbatim: a header without the `ed25519:` prefix is itself a
        // negative the verifier must reject.
        let sig = get_str(n, "signature").unwrap_or("").to_string();
        match get_str(n, "reject_by").unwrap_or("signature") {
            "signature" => {
                assert!(
                    !wire::verify_signature(&pk, method, path_, ts, &body, &sig),
                    "negative {name} verified"
                );
            }
            other => {
                // A skew negative carries a valid signature; the gate that
                // rejects it is the clock window, on both sides.
                assert!(
                    wire::verify_signature(&pk, method, path_, ts, &body, &sig),
                    "negative {name} (reject_by {other}) should carry a valid signature"
                );
                assert!(
                    !wire::timestamp_within_skew(now, ts, max_skew),
                    "negative {name} (reject_by {other}) is inside the skew window"
                );
            }
        }
    }
}

/// The protocol document's error codes, split by route family:
/// `(agent contract, sink-side pages)`.
///
/// The agent has a row for every error it can be handed, and it can only be
/// handed errors by the routes it calls (`/v1/...` and `GET /healthz`). The
/// sink also serves an operator console, whose codes are part of nobody's
/// agent contract; the document keeps them in their own section and this is
/// the only place that reads the split, so a code moves families by being
/// moved in the document, not by being named in a list here.
fn documented_error_codes() -> (Vec<String>, Vec<String>) {
    let doc =
        read_lf(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../spec/protocol-v1.md")).unwrap();
    let re =
        regex::Regex::new(r"`(\d{3}) ([a-z_]+)`|\{\x22error\x22:\s*\x22([a-z_]+)\x22").unwrap();
    let (mut agent, mut sink_side) = (Vec::new(), Vec::new());
    let mut outside_the_contract = false;
    for line in doc.lines() {
        if let Some(heading) = line.strip_prefix("## ") {
            outside_the_contract = heading.contains("not part of the agent contract");
        }
        for cap in re.captures_iter(line) {
            // `200 ok` is a success, not an error code.
            if cap.get(1).is_some_and(|st| st.as_str().starts_with('2')) {
                continue;
            }
            if let Some(c) = cap.get(2).or(cap.get(3)) {
                let out = if outside_the_contract {
                    &mut sink_side
                } else {
                    &mut agent
                };
                out.push(c.as_str().to_string());
            }
        }
    }
    for v in [&mut agent, &mut sink_side] {
        v.sort();
        v.dedup();
    }
    // A section renamed out of existence would quietly move every code into
    // the agent contract, which only makes the tests stricter. The reverse
    // \u{2014} the agent's own codes drifting into a section that excuses them
    // \u{2014} is the dangerous direction, so anchor both ends.
    assert!(
        agent.contains(&"signature_invalid".to_string()),
        "the agent contract parsed as {agent:?}"
    );
    assert!(
        !sink_side.contains(&"signature_invalid".to_string()),
        "an agent code is documented outside the agent contract: {sink_side:?}"
    );
    (agent, sink_side)
}

#[test]
fn every_documented_error_code_has_a_client_row() {
    // The sink's tests write this fixture and it is committed: a missing
    // one fails here.
    let path = conformance_dir().join("errors.json");
    let text = read_lf(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let doc: Value = serde_json::from_str(&text).unwrap();
    let mut codes: Vec<String> = Vec::new();
    // The sink writes `error_codes` as {code: status}; older shapes were
    // arrays. Accept both.
    if let Some(Value::Object(m)) = doc.get("error_codes") {
        codes.extend(m.keys().cloned());
    }
    fn collect(v: &Value, under_error_key: bool, out: &mut Vec<String>) {
        match v {
            Value::Array(items) => {
                for it in items {
                    match it {
                        Value::String(s) if under_error_key => out.push(s.clone()),
                        Value::Object(_) => {
                            if let Some(Value::String(c)) =
                                it.get("code").or_else(|| it.get("error"))
                            {
                                out.push(c.clone());
                            }
                        }
                        _ => collect(it, under_error_key, out),
                    }
                }
            }
            Value::Object(m) => {
                for (k, x) in m {
                    let is_err = k.contains("error") || k == "codes";
                    collect(x, is_err, out);
                }
            }
            _ => {}
        }
    }
    collect(&doc, false, &mut codes);
    codes.sort();
    codes.dedup();
    assert!(!codes.is_empty(), "errors.json names no error codes");
    let known = wire::known_error_codes();
    // `errors.json` is every code the sink can emit on any route, which is
    // more than the agent can be handed: the operator console is in there
    // too. A code without a client row is a failure unless the document
    // places it outside the agent contract.
    let (_, sink_side) = documented_error_codes();
    let missing: Vec<&String> = codes
        .iter()
        .filter(|c| !known.contains(&c.as_str()))
        .filter(|c| !sink_side.contains(c))
        .collect();
    assert!(
        missing.is_empty(),
        "error codes without a client row: {missing:?}. Either give each a row \
         in ERROR_TABLE, or, if the agent can never be handed it, document it \
         under a protocol-v1.md section marked \u{22}not part of the agent \
         contract\u{22} (known: {known:?}; excused as sink-side: {sink_side:?})"
    );
    // The excuse has to be earned: a code nobody documents is not sink-side.
    for c in &sink_side {
        assert!(
            codes.contains(c),
            "{c} is documented as a sink-side code but no sink route emits it"
        );
    }
}

#[test]
fn client_error_table_covers_the_protocol_document() {
    // Independent of the Go-written fixture: the codes the document names
    // on the routes the agent actually calls.
    let (codes, sink_side) = documented_error_codes();
    let known = wire::known_error_codes();
    let missing: Vec<&String> = codes
        .iter()
        .filter(|c| !known.contains(&c.as_str()))
        .collect();
    assert!(
        missing.is_empty(),
        "protocol-v1.md names error codes on agent routes that the client has \
         no row for: {missing:?}"
    );
    // The operator console's codes are documented and deliberately have no
    // row; if that section ever empties, this test says so rather than
    // quietly guarding nothing.
    assert!(
        !sink_side.is_empty(),
        "no codes are documented outside the agent contract any more: fold the \
         family split out of these tests rather than leaving it unexercised"
    );
    for c in &sink_side {
        assert!(
            !codes.contains(c),
            "{c} is documented both inside and outside the agent contract"
        );
    }
}

/// `dashboard-link.json`: how a dashboard token is hashed, written by the
/// sink, which looks a link up by the hash. The agent mints the token of a
/// replaced link and sends only this hash; a second recipe would register
/// a hash that no link opens.
#[test]
fn the_agent_hashes_a_dashboard_token_as_the_sink_does() {
    use hopsense_core::dashlink;

    let fixture: Value = serde_json::from_str(
        &read_lf(conformance_dir().join("dashboard-link.json"))
            .expect("spec/conformance/dashboard-link.json; regenerate it from the sink"),
    )
    .expect("dashboard-link.json is JSON");
    assert_eq!(
        fixture["hash_prefix"].as_str().unwrap(),
        dashlink::HASH_PREFIX
    );
    assert_eq!(
        fixture["token_length"].as_u64().unwrap() as usize,
        dashlink::TOKEN_LEN
    );
    assert_eq!(dashlink::mint().len(), dashlink::TOKEN_LEN);
    let cases = fixture["cases"].as_array().unwrap();
    assert!(!cases.is_empty());
    for c in cases {
        let token = c["token"].as_str().unwrap();
        let want = c["hash"].as_str().unwrap();
        assert_eq!(dashlink::hash(token), want, "{token}");
        assert_eq!(
            want.len(),
            2 * fixture["hash_bytes"].as_u64().unwrap() as usize
        );
    }
}

/// `codes.json`: the enrolment-code vocabulary, written by the sink,
/// which is the authority on what a valid code is.
///
/// Two notions of "a valid code" is how the person installing the agent
/// is told that their good code is bad, and the agent has three places
/// that could hold one
/// (the CLI, the installer's field, the tray dialog). They all go through
/// `enrolcode`, and this is what keeps `enrolcode` equal to the sink.
#[test]
fn the_agent_accepts_exactly_the_codes_the_sink_accepts() {
    use hopsense_core::enrolcode;

    let fixture: Value = serde_json::from_str(
        &read_lf(conformance_dir().join("codes.json"))
            .expect("spec/conformance/codes.json; regenerate it from the sink"),
    )
    .expect("codes.json is JSON");

    // The constants first: a divergence here would make every case below
    // pass for the wrong reason on some future alphabet.
    assert_eq!(
        fixture["alphabet"].as_str().unwrap(),
        enrolcode::ALPHABET,
        "the agent's alphabet is not the sink's"
    );
    assert_eq!(
        fixture["length"].as_u64().unwrap() as usize,
        enrolcode::LENGTH
    );
    assert_eq!(
        fixture["group"].as_u64().unwrap() as usize,
        enrolcode::GROUP
    );
    let seps: Vec<String> = fixture["separators_ignored"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect();
    let ours: Vec<String> = enrolcode::SEPARATORS
        .iter()
        .map(|c| c.to_string())
        .collect();
    assert_eq!(seps, ours, "the two sides ignore different separators");

    // And the alphabet must still hold no confusable pair. The sink has
    // this test too; it is here as well because this is the copy a person
    // reads a code into.
    for group in ["0O", "1Il", "5S", "2Z", "8B", "6G", "UV"] {
        let present: Vec<char> = group
            .chars()
            .filter(|c| enrolcode::ALPHABET.contains(*c))
            .collect();
        assert!(
            present.len() <= 1,
            "the alphabet carries {present:?}, which a person can misread for each other"
        );
    }

    let cases = fixture["cases"].as_array().expect("cases");
    assert!(cases.len() >= 20, "the fixture has stopped covering much");
    let mut accepted = 0;
    for c in cases {
        let input = c["input"].as_str().unwrap();
        let want_ok = c["accepted"].as_bool().unwrap();
        let why = c["why"].as_str().unwrap_or("");
        match (enrolcode::normalise(input), want_ok) {
            (Ok(got), true) => {
                assert_eq!(
                    got,
                    c["normalised"].as_str().unwrap(),
                    "{input:?} ({why}) normalises differently here"
                );
                accepted += 1;
                // What the sink accepts, the display form of it must too:
                // a page prints the grouped form and a person types that.
                assert_eq!(
                    enrolcode::normalise(&enrolcode::display(&got)).as_deref(),
                    Ok(got.as_str()),
                    "the display form of {got} is not accepted"
                );
            }
            (Err(e), false) => {
                // The agent may say *why* in more detail than the sink
                // does; what it may not do is disagree about whether this
                // is a code.
                let _ = e;
            }
            (Ok(got), false) => panic!(
                "the agent accepts {input:?} ({why}) as {got:?}; the sink refuses it, so a \
                 person would be enrolled with a code the sink never issued"
            ),
            (Err(e), true) => panic!(
                "the agent refuses {input:?} ({why}) with {e}; the sink accepts it, so a \
                 person would be told their good code is bad"
            ),
        }
    }
    assert!(accepted >= 5, "the fixture has no accepting cases left");
}

#[test]
fn support_conformance() {
    use hopsense_core::support::*;
    let now = 1_800_000_000;
    let mut report = Report {
        version: 1,
        id: format!("sr_{}", "a".repeat(32)),
        created_at: now,
        from: now - 3600,
        to: now,
        category: "app".into(),
        description: "The app stopped unexpectedly".into(),
        device_id: "d_ABC123".into(),
        agent: Some(Agent {
            version: "0.1.8".into(),
            spec_version: "1.1.0".into(),
            os: "windows".into(),
            arch: "x86_64".into(),
            live: Some(Live {
                ts: now,
                state: "ok".into(),
                fresh: true,
                paused: false,
                queue_len: 7,
                last_upload: Some(now - 120),
                upload_failures: 2,
                revoked: false,
                too_old: true,
                local_p50: Some(3.0),
                local_p95: Some(12.0),
                internet_p50: None,
                internet_p95: None,
            }),
            events: vec![Event {
                ts: now - 60,
                level: "warn".into(),
                component: "upload".into(),
                kind: "upload_failed".into(),
            }],
            files: vec![FileStatus {
                name: "logs".into(),
                status: "included".into(),
            }],
            panic: Some(Panic {
                ts: now - 30,
                component: "agent".into(),
                source: "daemon".into(),
                line: 42,
            }),
        }),
        browser: None,
    };
    let mut cases = vec![serde_json::json!({"name":"agent","valid":true,"report":report})];
    report.agent = None;
    report.browser = Some(Browser {
        build: "index-test".into(),
        page: "support".into(),
        errors: vec![BrowserError {
            ts: now - 10,
            kind: "request".into(),
            status: 503,
            request_id: "b".repeat(32),
        }],
    });
    cases.push(serde_json::json!({"name":"browser","valid":true,"report":report}));
    for (name, path, value) in [
        (
            "arbitrary_attachment",
            "/private_key",
            serde_json::json!("SECRET"),
        ),
        ("unsupported_version", "/version", serde_json::json!(2)),
        ("invalid_id", "/id", serde_json::json!("../report")),
        ("too_old", "/created_at", serde_json::json!(now - 8 * 86400)),
        ("oversized_window", "/from", serde_json::json!(now - 86401)),
        ("empty_description", "/description", serde_json::json!("")),
        (
            "arbitrary_browser_page",
            "/browser/page",
            serde_json::json!("https://secret.example"),
        ),
    ] {
        let mut v = serde_json::to_value(&report).unwrap();
        if path == "/private_key" {
            v["private_key"] = value;
        } else {
            *v.pointer_mut(path).unwrap() = value;
        }
        cases.push(serde_json::json!({"name":name,"valid":false,"report":v}));
    }
    let value = serde_json::json!({"now":now,"max_bytes":MAX_BYTES,"cases":cases});
    let raw = format!("{}\n", serde_json::to_string_pretty(&value).unwrap());
    let path = conformance_dir().join("support.json");
    if std::env::var_os("HOPSENSE_WRITE_CONFORMANCE").is_some() {
        std::fs::write(&path, &raw).unwrap();
    }
    assert_eq!(
        read_lf(path).unwrap(),
        raw,
        "regenerate support conformance"
    );
    for case in value["cases"].as_array().unwrap() {
        assert_eq!(
            Report::parse(&serde_json::to_vec(&case["report"]).unwrap(), now).is_ok(),
            case["valid"].as_bool().unwrap(),
            "{}",
            case["name"]
        );
    }
}

/// The pairing id the agent puts in the page's fragment is the one the
/// sink looks the secret up by (`POST /v1/pair`, 2026-10-24), and the two
/// refuse the same malformed secrets.
#[test]
fn the_agent_derives_the_pairing_id_the_sink_does() {
    use hopsense_core::pairing;

    let fixture: Value = serde_json::from_str(
        &read_lf(conformance_dir().join("pairing.json")).expect("spec/conformance/pairing.json"),
    )
    .expect("pairing.json is JSON");
    assert_eq!(
        fixture["hash_prefix"].as_str().unwrap(),
        pairing::HASH_PREFIX
    );
    let cases = fixture["cases"].as_array().unwrap();
    assert!(cases.len() >= 6, "too few cases to mean anything");
    for case in cases {
        let secret = case["secret"].as_str().unwrap();
        let why = case["why"].as_str().unwrap();
        if case["accepted"].as_bool().unwrap() {
            assert_eq!(pairing::id(secret).as_deref(), case["id"].as_str(), "{why}");
        } else {
            assert_eq!(pairing::id(secret), None, "{why}");
        }
    }
}

/// A test request's one-shot (`capacity@3`, 2026-12-25,
/// `design/modules.md`), against the sink's own fixture
/// (`spec/conformance/capacity-once.json`): what the sink serves each
/// capacity version while one is open is a configuration this agent takes,
/// the one-shot only at `@3` and live at the moment it was asked; every
/// one-shot the sink refuses, this agent refuses too; and the two bounds
/// are the same numbers on both sides.
#[test]
fn the_agent_takes_the_one_shot_as_the_sink_serves_it_and_refuses_what_it_refuses() {
    use hopsense_core::wire::{
        CAPACITY_ONCE_AHEAD_MAX_S, CAPACITY_ONCE_ID_MAX, Modules, ProbeConfig,
    };
    let fixture: Value = serde_json::from_str(
        &read_lf(conformance_dir().join("capacity-once.json"))
            .expect("spec/conformance/capacity-once.json; regenerate it from the sink"),
    )
    .expect("capacity-once.json is JSON");
    assert_eq!(fixture["id_max"], CAPACITY_ONCE_ID_MAX);
    assert_eq!(fixture["ahead_max_s"], CAPACITY_ONCE_AHEAD_MAX_S);
    let asked = fixture["asked_at"].as_f64().unwrap();
    let served = fixture["served"].as_object().unwrap();
    assert_eq!(served.len(), 3, "capacity@1 to @3");
    for (version, section) in served {
        let cfg = ProbeConfig {
            modules: serde_json::from_value::<Modules>(section.clone())
                .unwrap_or_else(|e| panic!("{version}: {e}")),
            ..ProbeConfig::default()
        };
        assert_eq!(cfg.validate(), Ok(()), "{version}");
        let cap = cfg.modules.capacity.as_ref().expect("capacity served");
        assert_eq!(cap.every_min, 180, "{version}: the stored schedule");
        match (version.as_str(), &cap.once) {
            ("capacity@3", Some(once)) => {
                assert!(wire::once_id_ok(&once.id), "{}", once.id);
                assert!(once.live(asked), "live when it was asked");
                assert!(once.live(asked + 1799.0));
                assert!(!once.live(asked + 1800.0), "not at its until");
            }
            ("capacity@3", None) => panic!("capacity@3 served no one-shot"),
            (_, None) => {}
            (v, Some(once)) => panic!("{v} served a one-shot: {once:?}"),
        }
    }
    let refused = fixture["refused"].as_array().unwrap();
    assert!(refused.len() >= 8, "{} cases", refused.len());
    for case in refused {
        let name = case["name"].as_str().unwrap();
        let taken = serde_json::from_value::<Modules>(case["modules"].clone())
            .map(|modules| ProbeConfig {
                modules,
                ..ProbeConfig::default()
            })
            .is_ok_and(|cfg| cfg.validate().is_ok());
        assert!(!taken, "{name}: the agent takes what the sink refuses");
    }
}

/// Which DNS server each DNS instrument asked (2026-12-10,
/// `design/dns.md`), against the sink's own fixture
/// (`spec/conformance/dns-server.json`): the agent reads the word each kind
/// of tenant is served out of a whole served configuration, sends only the
/// `whose` words the sink keeps, and calls `public` exactly the addresses
/// the sink names as a public operator's.
#[test]
fn the_agent_reads_the_dns_server_word_and_names_public_resolvers_as_the_sink_does() {
    use hopsense_core::probe::dns_server::{self, Say, Whose};
    let fixture: Value = serde_json::from_str(
        &read_lf(conformance_dir().join("dns-server.json"))
            .expect("spec/conformance/dns-server.json; regenerate it from the sink"),
    )
    .expect("dns-server.json is JSON");
    for (kind, say) in [("household", Say::Whose), ("isp", Say::Address)] {
        let cfg: hopsense_core::wire::ProbeConfig =
            serde_json::from_value(fixture["served"][kind].clone())
                .unwrap_or_else(|e| panic!("the {kind} configuration: {e}"));
        assert_eq!(cfg.validate(), Ok(()), "{kind}");
        assert_eq!(cfg.dns_server, Some(say), "{kind}");
    }
    let mut ours: Vec<&str> = Whose::ALL.iter().map(|w| w.wire_name()).collect();
    ours.sort();
    let theirs: Vec<&str> = fixture["whose"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(ours, theirs, "the whose words");
    let cases = fixture["public"].as_array().unwrap();
    assert!(cases.len() >= 12, "{} cases", cases.len());
    for case in cases {
        let addr: std::net::IpAddr = case["address"].as_str().unwrap().parse().unwrap();
        let operator = case["operator"].as_str().unwrap().to_ascii_lowercase();
        assert_eq!(
            dns_server::public_operator(addr).unwrap_or(""),
            operator,
            "{addr}"
        );
    }
}
