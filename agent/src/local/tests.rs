//! The local read interface's tests: the conformance fixtures each
//! document is held to (`spec/conformance/local-v1/`, written with
//! `HOPSENSE_WRITE_CONFORMANCE=1`), the list of every key path and the
//! contract naming each, the stream's lines only on change, its marks, the
//! bounded door, and the history read beside a writer.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use hopsense_core::minute::MinuteRow;
use hopsense_core::series::Stats;
use hopsense_core::store::Store;
use hopsense_core::wire::{Link, Network, NetworkKind, PublicAddr, TestRecord};
use serde_json::{Value, json};

use super::history::{self, Ctx, Resolution};
use super::stream::{self, Key, Marks, Stream, Wait, Wake};
use super::{Found, V};

/// 2026-10-05 21:26:16 on a computer in India, as the MCP tests have it.
const NOW: f64 = 1_791_215_776.0;
const TZ: i32 = 19_800;
const HOME: &str = "5d1f0c2a9b7e4411";
const CAFE: &str = "a3c4a782b0596708";

fn conformance_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../spec/conformance/local-v1")
}

fn contract() -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../spec/local-v1.md");
    std::fs::read_to_string(path)
        .expect("spec/local-v1.md")
        .replace("\r\n", "\n")
}

/// Write the fixture in write mode; otherwise it must be what the code
/// gives now.
fn fixture(name: &str, text: &str) {
    let path = conformance_dir().join(name);
    if std::env::var_os("HOPSENSE_WRITE_CONFORMANCE").is_some() {
        std::fs::create_dir_all(conformance_dir()).unwrap();
        std::fs::write(&path, text).unwrap();
        return;
    }
    let on_disk = std::fs::read_to_string(&path)
        .unwrap_or_else(|_| {
            panic!(
                "{} missing: run with HOPSENSE_WRITE_CONFORMANCE=1",
                path.display()
            )
        })
        .replace("\r\n", "\n");
    assert_eq!(
        on_disk, text,
        "{name} differs from what the code gives: a key removed or renamed is version 2 \
         (spec/local-v1.md); an added one, regenerate with HOPSENSE_WRITE_CONFORMANCE=1 \
         and commit with the change"
    );
}

fn pretty(v: &impl serde::Serialize) -> String {
    format!("{}\n", serde_json::to_string_pretty(v).unwrap())
}

// ------------------------------------------------------------ inputs

fn stats(p50: f64, p95: f64, loss: f64) -> Stats {
    Stats {
        count: 120,
        loss: Some(loss),
        p50: Some(p50),
        p75: Some((p50 + p95) / 2.0),
        p95: Some(p95),
        jitter: Some(1.5),
        last: Some(p50),
        max: Some(p95 + 5.0),
    }
}

/// A `live.json` as the agent writes it, every field it has filled: the
/// agent's own type, so a field the agent renames fails to build here or
/// changes the fixture.
fn agent_live(through_vpn: bool) -> crate::live::Live {
    use crate::live::*;
    use hopsense_core::bench::{InstrumentView, Kind};
    use hopsense_core::probe::dns_check::{Cause, Finding, Whose};
    use hopsense_core::score::{EdgeLegs, LagBand, LocalLoss, Pressure};
    let instrument = |key: &str, kind: Kind, active: bool| InstrumentView {
        key: key.into(),
        kind,
        target: "198.51.100.7".into(),
        active,
        quarantined: !active,
        p50: Some(8.2),
        p95: Some(12.1),
        jitter: Some(1.1),
        loss: Some(0.005),
        count: 118,
    };
    Live {
        t: NOW - 1.0,
        agent_version: "0.1.95".into(),
        spec_version: hopsense_core::SPEC_VERSION.into(),
        state: "ok".into(),
        route: Some(LiveRoute {
            iface: "wlan0".into(),
            kind: "wifi".into(),
            gateway: Some("192.168.1.1".into()),
            fingerprint: Some(HOME.into()),
            network_kind: Some("private".into()),
        }),
        vpn: through_vpn.then(|| LiveVpn {
            vpn: hopsense_core::wire::Vpn {
                iface: "wg0".into(),
                kind: hopsense_core::vpn::TunnelType::Wireguard,
                scope: hopsense_core::vpn::Scope::Partial,
                via: vec!["icmp-anchor".into()],
                probed: 2,
                since: NOW as i64 - 600,
            },
            country: Some("DE".into()),
            exit: Some("FRA".into()),
        }),
        local: stats(2.4, 9.2, 0.0),
        local_loss: Some(LocalLoss {
            loss: 0.0042,
            band: "ok".into(),
            minutes: 10,
            router: 0.0042,
            anchor: 0.0051,
        }),
        edge: Some(stats(5.0, 8.0, 0.0)),
        internet: stats(8.2, 12.1, 0.01),
        wan: stats(4.1, 6.6, 0.0),
        edge_legs: Some(EdgeLegs {
            isp: stats(2.6, 3.1, 0.0),
            beyond: stats(3.2, 4.4, 0.01),
        }),
        lag: Some(11.9),
        scored_lag: Some(14.1),
        scored_from: Some(ScoredFrom {
            window_s: 60.0,
            internet: stats(8.2, 12.1, 0.01),
        }),
        lag_band: LagBand {
            best: Some(9.0),
            typical: Some(12.0),
            worst: Some(30.0),
        },
        lag_icmp: Some(11.0),
        responsiveness: Some(96.0),
        reliability: Some(100.0),
        pressure: Pressure {
            state: Some("clear".into()),
            queue_ms: Some(1.2),
            source: Some("probes".into()),
        },
        inflation: Some(1.1),
        instruments: vec![
            instrument("icmp-anchor", Kind::Icmp, true),
            instrument("tcp-google", Kind::Tcp, false),
        ],
        observed: BTreeMap::from([("quic-anchor".to_string(), stats(9.0, 14.0, 0.0))]),
        blocked: vec![LiveBlocked {
            key: "icmp-google".into(),
            target: "198.51.100.8".into(),
            reason: "Operation not permitted".into(),
            since: NOW - 300.0,
        }],
        reach: Some(crate::captive::ReachView {
            verdict: "open".into(),
            captive: false,
            checked_ts: NOW as i64 - 120,
        }),
        rates: (Some(125_000.0), Some(12_500.0)),
        packet_rates: (Some(90.0), Some(40.0)),
        own_traffic: None,
        loaded: false,
        link: Link {
            rssi_dbm: Some(-58),
            noise_dbm: Some(-92),
            band_mhz: Some(5180),
            width_mhz: Some(80),
            tx_rate_mbps: Some(866),
            rx_rate_mbps: Some(780),
            phy: Some("802.11ax".into()),
            retry_pct: Some(2.5),
            ..Link::of_kind("wifi")
        },
        link_names: Some(crate::live::LinkNames {
            ssid: Some("HomeNet-5G".into()),
            ap_name: Some("Upstairs hallway".into()),
        }),
        public: Some(LivePublic {
            ip: "203.0.113.45".into(),
            family: "v4".into(),
            country: Some("BG".into()),
        }),
        load: Some(LiveLoad {
            window_s: 300.0,
            idle_samples: 412,
            loaded_samples: 96,
            idle_p50: Some(8.4),
            loaded_p50: Some(21.7),
            loaded_p95: Some(48.2),
            drain_ms: Some(1500.0),
            drain_settled: Some(true),
        }),
        station: Some(LiveStation {
            read_ts: NOW - 40.0,
            tx_packets: Some(1_204_311),
            tx_retries: Some(61_877),
            tx_failed: Some(214),
            beacon_loss: Some(3),
        }),
        settings: crate::settings::Published {
            chosen: crate::settings::LocalSettings {
                plan_down_mbps: Some(300.0),
                plan_up_mbps: Some(50.0),
                check_interval_min: Some(180),
                metered_checks: false,
                tray_icon: Some(crate::settings::IconChoice::Nexthop),
            },
            tray_icon_offered: true,
            check_every_min: 180,
            check_max_bytes: 44_000_000,
        },
        paused: false,
        update: Some(crate::version::UpdateNotice {
            latest: "0.1.96".into(),
            download_url: None,
            sha256: None,
            notes_url: None,
            min_supported: None,
            checked_ts: NOW as i64 - 3600,
        }),
        content: LiveContent {
            last_ts: Some(NOW as i64 - 1800),
            last_down_mbps: Some(290.0),
            last_up_mbps: Some(48.0),
            last_failure: Some("up:timeout".into()),
            score: Some(93.0),
            samples: 3,
            scored: true,
            score_at: Some(NOW - 1800.0),
            baseline_down_mbps: Some(300.0),
            last_ping_idle_ms: Some(8.0),
            last_ping_loaded_ms: Some(30.0),
            running: true,
            waiting_since: None,
            boost_at: None,
            running_since: Some(NOW - 4.0),
            phase: Some("download".into()),
            asked: Some(NOW - 10.0),
            waiting_for: Some("settling".into()),
            outcome: Some(CheckOutcome {
                asked: NOW - 7200.0,
                at: NOW - 7190.0,
                result: "ok".into(),
            }),
        },
        probe_config_version: 3,
        tray: LiveTray {
            enrolled: true,
            device_id: Some("d_SECRET".into()),
            index: Some(91),
            band: Some("excellent".into()),
            verdict: "Your connection is fine".into(),
            verdict_long: "Your connection is fine \u{b7} 91".into(),
            outage_since: Some(NOW - 30.0),
            lookups_failing_since: Some(NOW - 90.0),
            lookups_cause: Some(Finding {
                cause: Cause::Silent,
                whose: Whose::Router,
                resolver: "192.168.1.1".parse().unwrap(),
                public: vec![],
                tunnel: Some("wg0".into()),
                at: NOW - 60.0,
            }),
            part_unreachable_since: Some(NOW - 120.0),
            captive_since: Some(NOW - 150.0),
            router_blocked: Some("The router's probe is refused".into()),
            internet_blocked: Some("Every internet probe is refused".into()),
            router_unprobed: true,
            updated: Some("Updated to 0.1.95".into()),
            ..LiveTray::default()
        },
        notifications: vec!["Your speed is low".into()],
        notices: crate::notices::NoticeSettings {
            wifi: false,
            ..Default::default()
        },
        tray_display: None,
        modules: LiveModules {
            peak: Some(hopsense_core::peak::Live {
                running: true,
                phase: Some("upload".into()),
                asked: Some(NOW as i64 - 15),
                waiting_for: None,
                last_ts: Some(NOW as i64 - 3600),
                last_down_mbps: Some(243.6),
                last_up_mbps: Some(38.2),
                last_failure: None,
                last_lag: Some(press_lag()),
                outcome: Some(hopsense_core::peak::Outcome {
                    id: "0123456789abcdef".into(),
                    asked: NOW as i64 - 3620,
                    at: NOW as i64 - 3598,
                    result: "ok".into(),
                    cap: String::new(),
                    message: "Peak: 244 Mbit/s down \u{b7} 38.2 up".into(),
                }),
            }),
            apps: Some(hopsense_core::sockets::Apps {
                t: Some(NOW - 1.0),
                interval_s: Some(3.0),
                since: Some(NOW - 600.0),
                top: vec![
                    hopsense_core::sockets::App {
                        name: Some("firefox".into()),
                        other_user: false,
                        down_bytes_per_s: Some(1_250_000.0),
                        up_bytes_per_s: Some(31_000.0),
                        conns: 14,
                        down_total_bytes: 412_000_000,
                        up_total_bytes: 9_800_000,
                        rtt_ms: Some(23.4),
                        queue_ms: Some(3.1),
                        hist: vec![
                            [NOW - 4.0, 900_000.0, 20_000.0],
                            [NOW - 1.0, 1_250_000.0, 31_000.0],
                        ],
                    },
                    hopsense_core::sockets::App {
                        name: None,
                        other_user: true,
                        down_bytes_per_s: Some(0.0),
                        up_bytes_per_s: Some(0.0),
                        conns: 2,
                        down_total_bytes: 51_000,
                        up_total_bytes: 12_000,
                        rtt_ms: None,
                        queue_ms: None,
                        hist: vec![[NOW - 4.0, 0.0, 0.0], [NOW - 1.0, 0.0, 0.0]],
                    },
                ],
                other: Some(hopsense_core::sockets::Rates {
                    down_bytes_per_s: 340_000.0,
                    up_bytes_per_s: 12_000.0,
                }),
                truncated: false,
            }),
            sockets: Some(hopsense_core::sockets::Timing {
                t: Some(NOW - 1.0),
                sockets: 11,
                rejected: 2,
                rtt_p50_ms: Some(24.1),
                rtt_p95_ms: Some(182.5),
                floor_p50_ms: Some(19.8),
                queue_p50_ms: Some(2.9),
                queue_p95_ms: Some(31.0),
                resent_sockets: 3,
            }),
        },
        upload: LiveUpload {
            enrolled: true,
            device_id: Some("d_SECRET".into()),
            sink: None,
            queue_len: 0,
            last_upload_ts: None,
            last_error: None,
            revoked: false,
            too_old: false,
            failures: 0,
            failing_since: None,
            unreachable: None,
            dropped_lines: 0,
            removed: None,
        },
    }
}

fn found_live(through_vpn: bool) -> Found {
    Found::Read(serde_json::to_value(agent_live(through_vpn)).unwrap())
}

fn agent_recent() -> hopsense_core::recent::RecentFile {
    use hopsense_core::recent::{RecentFile, RecentPoint};
    let t0 = NOW - NOW.rem_euclid(5.0) - 15.0;
    RecentFile {
        v: hopsense_core::recent::RECENT_VERSION,
        t: NOW - 2.0,
        bucket_s: 5.0,
        points: vec![
            RecentPoint {
                t: t0,
                local: Some(2.1),
                total: Some(9.4),
                wan: Some(7.3),
                loss: Some(0.0),
                vpn: false,
                isp: Some(3.0),
                beyond: Some(4.3),
                local_loss: Some(0.0),
                total_loss: Some(0.0),
                sig: Some(-57),
                rx_bps: Some(1_250_000),
                tx_bps: Some(62_500),
            },
            // Sent and nothing came back: down, not a gap.
            RecentPoint {
                t: t0 + 5.0,
                local: Some(2.3),
                total: None,
                wan: None,
                loss: Some(0.5),
                vpn: true,
                isp: None,
                beyond: None,
                local_loss: Some(0.0),
                total_loss: Some(1.0),
                sig: None,
                rx_bps: None,
                tx_bps: None,
            },
            // Nothing sent: a gap.
            RecentPoint {
                t: t0 + 10.0,
                ..RecentPoint::default()
            },
        ],
    }
}

fn network(fingerprint: &str) -> Network {
    Network {
        fingerprint: fingerprint.into(),
        kind: NetworkKind::Private,
        gateway: Some("192.168.1.1".into()),
        public: Some(PublicAddr {
            ip: "203.0.113.45".into(),
            country: Some("IN".into()),
            colo: Some("BOM".into()),
        }),
    }
}

/// A healthy minute on the home Wi-Fi.
fn minute(ts: i64) -> MinuteRow {
    MinuteRow {
        observed: Default::default(),
        kind: "minute".into(),
        ts,
        local: stats(3.0, 6.0, 0.0),
        edge: None,
        internet: stats(15.0, 22.0, 0.0),
        wan: Some(stats(12.0, 16.0, 0.0)),
        pairs: None,
        instruments: vec!["icmp-anchor".into()],
        lag_icmp: Some(15.0),
        lag_idle: Some(15.0),
        lag_loaded: None,
        drain_ms: None,
        drain_settled: None,
        drain_source: None,
        drain_unresolved: None,
        rx_bps: None,
        tx_bps: None,
        rx_pps: None,
        tx_pps: None,
        traffic: Some(hopsense_core::traffic::MinuteTraffic {
            span_s: 60.0,
            rx_bytes: 75_000_000,
            tx_bytes: 7_500_000,
            rx_packets: 50_000,
            tx_packets: 20_000,
            rx_mean_bps: 1_250_000.0,
            tx_mean_bps: 125_000.0,
            rx_peak_bps: None,
            tx_peak_bps: None,
            rx_mean_pps: 833.0,
            tx_mean_pps: 333.0,
            rx_peak_pps: None,
            tx_peak_pps: None,
        }),
        load: "idle".into(),
        link: Link {
            rssi_dbm: Some(-58),
            ..Link::of_kind("wifi")
        },
        network: Some(network(HOME)),
        metered: false,
        tz_offset_s: Some(TZ),
        vpn: None,
        blocked: Vec::new(),
        captive: false,
        outage: None,
    }
}

fn check(ts: i64, down: Option<f64>, failure: Option<&str>, vpn: Option<&str>) -> TestRecord {
    TestRecord {
        kind_tag: "test".into(),
        kind: "content".into(),
        ts,
        engine: "cloudflare".into(),
        down_mbps: down,
        up_mbps: down.map(|d| d / 5.0),
        ping_idle: Some(8.0),
        ping_loaded: Some(30.0),
        jitter: Some(1.0),
        bytes: Some(20_000_000),
        ok: down.is_some(),
        network: network(HOME),
        dns_ms: None,
        connect_ms: None,
        tls_ms: None,
        wait_ms: None,
        ttfb_ms: None,
        vpn: vpn.map(str::to_string),
        quiet_s: None,
        awake_s: None,
        asked: vpn.is_some(),
        failure: failure.map(str::to_string),
        band_mhz: down.map(|_| 5180),
    }
}

/// The minute `NOW` is in starts here; rows end a minute before it.
fn last_minute() -> i64 {
    let now = NOW as i64;
    now - now.rem_euclid(60) - 60
}

/// A history across an hour on this computer's clock: forty minutes at
/// home (in the last twenty one through a tunnel, one under a sign-in
/// page, one in an outage, three with an edge instrument, one with the
/// router's probe refused), five at a café before, events of every end,
/// and checks.
fn history_dir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("history.db")).unwrap();
    let last = last_minute();
    let first = last - 39 * 60;
    for i in 0..5 {
        let mut m = minute(first - 600 + 60 * i);
        m.network = Some(Network {
            kind: NetworkKind::Public,
            gateway: None,
            ..network(CAFE)
        });
        // Minutes an agent before 0.1.97 wrote: no index kept.
        store.put_minute(&m).unwrap();
    }
    for i in 0..40 {
        let ts = first + 60 * i;
        let mut m = minute(ts);
        match i {
            25 => {
                m.vpn = Some(hopsense_core::wire::Vpn {
                    iface: "wg0".into(),
                    kind: hopsense_core::vpn::TunnelType::Wireguard,
                    scope: hopsense_core::vpn::Scope::Full,
                    via: vec!["icmp-anchor".into()],
                    probed: 1,
                    since: ts,
                })
            }
            27 => m.captive = true,
            29 => {
                m.outage = Some("wan".into());
                m.internet = Stats {
                    count: 120,
                    loss: Some(1.0),
                    ..Stats::default()
                };
                m.wan = None;
            }
            31..=33 => m.edge = Some(stats(7.0, 10.0, 0.0)),
            // A minute the router probe was refused: no reading on the leg.
            35 => m.local = Stats::default(),
            _ => {}
        }
        // The index each minute was scored at as it closed; none under the
        // sign-in page, in the outage or with the router's probe refused,
        // where the agent withholds it.
        let index = (!matches!(i, 27 | 29 | 35)).then_some(84 + i % 9);
        store.put_scored_minute(&m, index, true).unwrap();
    }
    let closed = store
        .open_event(
            first + 420,
            "outage",
            "error",
            "wan",
            "No internet for 1 min",
        )
        .unwrap();
    store.close_event(closed, first + 480).unwrap();
    let unseen = store
        .open_event(
            first + 900,
            "disruption",
            "warn",
            "local",
            &format!(
                "The router stopped answering{}",
                hopsense_core::leg::ENDED_TAIL
            ),
        )
        .unwrap();
    store.close_event(unseen, first + 960).unwrap();
    // A roam the `kicks` module explained: the access point ended it, from
    // an access point the person named to one they did not.
    let kicked = store
        .put_caused_instant(
            first + 1500,
            "roam",
            "info",
            "local",
            "Kicked by the access point (reason 4: inactivity) \u{b7} rejoined another access point",
            "Roamed to another access point",
            &hopsense_core::kicks::Cause {
                by: hopsense_core::kicks::By::Ap,
                reason: 4,
                reason_text: Some("inactivity".into()),
            },
            false,
        )
        .unwrap();
    store
        .set_event_ap(
            kicked,
            &hopsense_core::wifinames::ApPair {
                from: Some("Upstairs hallway".into()),
                to: None,
            },
        )
        .unwrap();
    store
        .open_event(
            last - 30,
            "rate-drop",
            "warn",
            "local",
            "Tx rate dropped to 272 Mbps",
        )
        .unwrap();
    store
        .put_test(&check(first + 60, Some(290.0), None, None))
        .unwrap();
    store
        .put_test(&check(first + 1200, None, Some("down:http-429"), None))
        .unwrap();
    store
        .put_test(&check(first + 2000, Some(120.0), None, Some("wg0@FRA")))
        .unwrap();
    // A peak test someone pressed for (design/modules.md): its download
    // and its upload, kept as module results and listed as one test.
    let part = |ts: i64, direction, mbps: f64, bytes: u64| hopsense_core::wire::ModuleRecord {
        kind_tag: "module".into(),
        kind: "peak".into(),
        ts,
        ok: true,
        target: "cloudflare".into(),
        network: network(HOME),
        direction: Some(direction),
        streams: Some(4),
        seconds: Some(10.0),
        mbps: Some(mbps),
        bytes: Some(bytes),
        retrans_pct: None,
        rtt_ms: None,
        ooo_pct: None,
        dest: None,
        reached: None,
        hops: None,
        changed: None,
        changed_ttl: None,
        changed_from: None,
        failure: None,
        vpn: None,
        band_mhz: Some(5180),
        once: None,
        lag: Some(part_lag(direction)),
    };
    use hopsense_core::wire::Direction;
    store
        .put_module_unsent(&part(first + 1600, Direction::Down, 243.6, 304_500_000))
        .unwrap();
    store
        .put_module_unsent(&part(first + 1611, Direction::Up, 38.2, 47_750_000))
        .unwrap();
    dir
}

/// A part's round trips as a press on a busy evening keeps them: the
/// internet 9.6 ms at rest, 38 under the download and 61 under the upload,
/// the queue past the router on the download and in the Wi-Fi's on the
/// upload, and a few probes lost each way, one of them at rest.
fn part_lag(direction: hopsense_core::wire::Direction) -> hopsense_core::wire::PeakLag {
    use hopsense_core::wire::{Direction, LegLag, PeakLag};
    let leg = |idle: (u32, u32, f64, f64), loaded: (u32, u32, f64, Option<f64>)| LegLag {
        idle_n: idle.0,
        idle_lost: idle.1,
        idle_p50_ms: Some(idle.2),
        idle_p95_ms: Some(idle.3),
        loaded_n: loaded.0,
        loaded_lost: loaded.1,
        loaded_p50_ms: Some(loaded.2),
        loaded_p95_ms: loaded.3,
        rise_ms: Some(((loaded.2 - idle.2) * 100.0).round() / 100.0),
    };
    let down = direction == Direction::Down;
    PeakLag {
        idle_s: 30.0,
        loaded_s: if down { 9.0 } else { 9.5 },
        withheld: None,
        local: if down {
            leg((60, 0, 2.1, 4.0), (18, 0, 2.6, None))
        } else {
            leg((60, 0, 2.1, 4.0), (18, 1, 24.8, None))
        },
        wan: if down {
            leg((58, 0, 6.9, 9.8), (17, 1, 35.2, None))
        } else {
            leg((58, 0, 6.9, 9.8), (19, 0, 7.3, None))
        },
        internet: if down {
            leg((89, 1, 9.6, 14.2), (26, 4, 38.4, Some(61.0)))
        } else {
            leg((89, 1, 9.6, 14.2), (28, 0, 61.2, Some(88.5)))
        },
    }
}

fn press_lag() -> hopsense_core::peak::lag::PressLag {
    use hopsense_core::wire::Direction;
    hopsense_core::peak::lag::PressLag {
        down: Some(part_lag(Direction::Down)),
        up: Some(part_lag(Direction::Up)),
    }
}

fn ctx(dir: &Path) -> Ctx<'_> {
    Ctx {
        state_dir: dir,
        now: NOW as i64,
        tz_offset_s: TZ,
    }
}

// ------------------------------------------------------------ the contract

/// The objects keyed by the agent's own names (instrument keys): `live`'s
/// `observed`. Matched by parts, since a dotted string reads as a host to
/// the egress gate.
fn is_map(at: &str) -> bool {
    at.split('.').eq(["live", "observed"])
}

/// Every key path in a document: objects by key, arrays as `[]` over all
/// their elements, a map keyed by the agent's own names as `*`.
fn paths(v: &Value, at: &str, out: &mut BTreeSet<String>) {
    match v {
        Value::Object(o) if is_map(at) => {
            for child in o.values() {
                paths(child, &format!("{at}.*"), out);
            }
            out.insert(format!("{at}.*"));
        }
        Value::Object(o) => {
            for (k, child) in o {
                let here = format!("{at}.{k}");
                out.insert(here.clone());
                paths(child, &here, out);
            }
        }
        Value::Array(a) => {
            for child in a {
                paths(child, &format!("{at}[]"), out);
            }
        }
        _ => {}
    }
}

/// The documents the fixtures hold, by name.
fn documents() -> Vec<(&'static str, Value)> {
    let dir = history_dir();
    let c = ctx(dir.path());
    let doc = |v: &dyn AsValue| v.value();
    vec![
        ("live", doc(&super::live(&found_live(false), NOW))),
        ("live-vpn", doc(&super::live(&found_live(true), NOW))),
        ("live-absent", doc(&super::live(&Found::Missing, NOW))),
        ("recent", {
            let r = Found::Read(serde_json::to_value(agent_recent()).unwrap());
            doc(&super::recent(&r))
        }),
        ("recent-absent", doc(&super::recent(&Found::Refused))),
        ("apps", doc(&super::apps_stream(&found_live(false), NOW))),
        (
            "apps-absent",
            doc(&super::apps_stream(&Found::Missing, NOW)),
        ),
        (
            "query-minute",
            doc(&history::query(&c, 20 * 60, Resolution::Minute).unwrap()),
        ),
        (
            "query-hour",
            doc(&history::query(&c, 6 * 3600, Resolution::Hour).unwrap()),
        ),
        ("query-year", doc(&kept_hours_query())),
        ("events", doc(&history::events(&c, 86_400).unwrap())),
        ("tests", doc(&history::tests(&c, 24).unwrap())),
        ("modules", doc(&modules_doc())),
    ]
}

/// `query --window 31d --resolution hour` a month on, the minutes pruned:
/// every row a kept hour (spec/local-v1.md, 2026-12-25).
fn kept_hours_query() -> history::Query {
    let dir = history_dir();
    let store = Store::open(&dir.path().join("history.db")).unwrap();
    store.fold_hours(NOW as i64, i64::from(TZ)).unwrap();
    let later = NOW as i64 + 30 * 86_400;
    store.prune(7, 7, later as f64).unwrap();
    drop(store);
    let month = Ctx {
        now: later,
        ..ctx(dir.path())
    };
    history::query(&month, 31 * 86_400, Resolution::Hour).unwrap()
}

/// `modules --json` on a server whose sink serves the capacity test and
/// traces, whose person turned traces off, and where the Nexthop plugin's
/// defaults ran: the same on every platform, since the install is named.
fn modules_doc() -> hopsense_core::modules::Doc {
    use hopsense_core::modules::{self as m, Here};
    use hopsense_core::wire::{CapacityCfg, Direction, Modules, ProbeConfig, TraceCfg};
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("history.db")).unwrap();
    let cfg = ProbeConfig {
        modules: Modules {
            capacity: Some(CapacityCfg {
                enabled: true,
                every_min: 60,
                window: None,
                direction: vec![Direction::Down, Direction::Up],
                streams: vec![4],
                seconds: 10.0,
                run_mb: 1000,
                daily_mb: 10_000,
                targets: vec!["cloudflare".into()],
                once: None,
            }),
            trace: Some(TraceCfg {
                enabled: true,
                every_min: 10,
                targets: vec!["cloudflare".into(), "google".into()],
            }),
            ..Modules::default()
        },
        ..ProbeConfig::default()
    };
    store
        .meta_set(
            crate::daemon::META_PROBE_CONFIG,
            &serde_json::to_string(&cfg).unwrap(),
        )
        .unwrap();
    let here = Here {
        os: "linux",
        server: true,
    };
    m::set_choice(&store, here, "trace", false).unwrap();
    m::defaults_nexthop(&store, here, NOW as i64 - 3600).unwrap();
    m::doc(Some(&store), here, true, V)
}

/// Serialize anything the documents are, behind one type.
trait AsValue {
    fn value(&self) -> Value;
}

impl<T: serde::Serialize> AsValue for T {
    fn value(&self) -> Value {
        serde_json::to_value(self).unwrap()
    }
}

/// The documents as the commands print them, one fixture each; and the
/// list of every key path in them, which says in one diff what a change
/// adds (fine within version 1) or takes away (version 2).
#[test]
fn every_document_is_what_the_contract_fixture_holds() {
    let mut all = BTreeSet::new();
    for (name, v) in documents() {
        assert_eq!(v["v"], json!(V), "{name} carries its version");
        fixture(&format!("{name}.json"), &pretty(&v));
        let root = name.split('-').next().unwrap();
        paths(&v, root, &mut all);
    }
    let mut text = String::from(
        "# Every key path of the local read interface's documents (spec/local-v1.md),\n\
         # written by `cargo test -p hopsense-agent local::tests` with\n\
         # HOPSENSE_WRITE_CONFORMANCE=1. Within version 1 lines are only added.\n",
    );
    for p in &all {
        text.push_str(p);
        text.push('\n');
    }
    fixture("fields.txt", &text);
}

/// Each key a document carries is named in the contract, so a field
/// cannot reach a reader without a sentence saying what it is.
#[test]
fn the_contract_names_every_key() {
    let doc = contract();
    let mut missing = BTreeSet::new();
    for (name, v) in documents() {
        let mut all = BTreeSet::new();
        paths(&v, name.split('-').next().unwrap(), &mut all);
        for p in all {
            let key = p
                .rsplit(['.', '['])
                .next()
                .unwrap()
                .trim_end_matches(']')
                .to_string();
            if key != "*" && !key.is_empty() && !doc.contains(&format!("`{key}`")) {
                missing.insert(key);
            }
        }
    }
    assert!(
        missing.is_empty(),
        "spec/local-v1.md does not name {missing:?}"
    );
}

// ------------------------------------------------------------ live, recent

#[test]
fn the_documents_carry_internet_not_total_and_loss_in_percent() {
    let live = super::live(&found_live(false), NOW);
    assert_eq!(live.legs.internet.p50_ms, Some(8.2));
    assert_eq!(live.legs.internet.loss_pct, Some(1.0), "0.01 is 1 %");
    assert_eq!(live.legs.isp.as_ref().unwrap().p50_ms, Some(2.6));
    let r = super::recent(&Found::Read(serde_json::to_value(agent_recent()).unwrap()));
    assert_eq!(r.points[0].internet_ms, Some(9.4), "`total` is `internet`");
    assert_eq!(r.points[1].internet_loss_pct, Some(100.0));
    assert_eq!(
        r.points[1].internet_ms, None,
        "sent and lost: down, no figure"
    );
    let gap = &r.points[2];
    assert!(gap.loss_pct.is_none() && gap.internet_ms.is_none(), "a gap");
}

/// The edge split says nothing about the provider through a tunnel or a
/// phone, and the tray drops it then: so does the document.
#[test]
fn the_provider_split_is_withheld_through_a_vpn_or_a_hotspot() {
    let live = super::live(&found_live(true), NOW);
    assert!(live.vpn.is_some());
    assert!(live.legs.isp.is_none() && live.legs.beyond.is_none());
    let mut tether = serde_json::to_value(agent_live(false)).unwrap();
    tether["route"]["network_kind"] = json!("tether");
    let live = super::live(&Found::Read(tether), NOW);
    assert!(live.legs.isp.is_none() && live.legs.beyond.is_none());
    assert!(live.legs.edge.is_some(), "the raw edge leg stays");
}

#[test]
fn a_reading_twenty_seconds_old_is_not_running() {
    let found = found_live(false);
    assert!(super::live(&found, NOW).running);
    assert!(super::live(&found, NOW - 1.0 + 20.0).running);
    assert!(!super::live(&found, NOW - 1.0 + 20.5).running);
    assert!(!super::live(&Found::Missing, NOW).running);
}

#[test]
fn an_update_is_available_only_when_it_is_newer() {
    let mut l = serde_json::to_value(agent_live(false)).unwrap();
    assert!(super::live(&Found::Read(l.clone()), NOW).update.available);
    l["update"]["latest"] = json!("0.1.95");
    assert!(!super::live(&Found::Read(l.clone()), NOW).update.available);
    l["update"]["latest"] = json!("0.1.9");
    assert!(!super::live(&Found::Read(l), NOW).update.available);
}

/// An older agent's file, missing keys this build knows, or one whose
/// values are the wrong type, is read as far as it goes: never a panic,
/// never a document without its version.
#[test]
fn an_older_or_odd_live_file_still_gives_a_document() {
    for v in [
        json!({}),
        json!({ "t": "soon", "local": 3, "instruments": {}, "rates": [null, "x"] }),
        json!({ "t": NOW, "state": "ok", "tray": null, "content": [] }),
    ] {
        let d = super::live(&Found::Read(v), NOW);
        assert_eq!(d.v, V);
        assert_eq!(d.legs.local, super::Leg::default());
    }
}

proptest::proptest! {
    /// Whatever bytes sit in the state files, the documents are built and
    /// written: the door refuses what is not JSON, and the mapping takes
    /// what is.
    #[test]
    fn any_bytes_in_the_state_files_give_a_document(bytes in proptest::collection::vec(proptest::num::u8::ANY, 0..2048)) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("live.json"), &bytes).unwrap();
        std::fs::write(dir.path().join("recent.json"), &bytes).unwrap();
        let mut s = Stream::new(dir.path(), &[]);
        let mut out = Vec::new();
        s.look(NOW, &mut out).unwrap();
        let text = String::from_utf8(out).unwrap();
        proptest::prop_assert_eq!(text.lines().count(), 2);
        for line in text.lines() {
            let (_, json) = line.split_once(' ').unwrap();
            let v: Value = serde_json::from_str(json).unwrap();
            proptest::prop_assert_eq!(&v["v"], &json!(V));
        }
    }

    /// JSON of any shape under the keys the mapping reads.
    #[test]
    fn any_json_under_the_keys_gives_a_document(
        t in proptest::option::of(proptest::num::f64::ANY),
        n in proptest::num::i64::ANY,
        s in ".{0,400}",
    ) {
        let odd = json!({
            "t": t, "state": s, "local": { "count": n, "p50": t, "loss": t },
            "tray": { "index": n, "verdict": s, "lookups_cause": { "cause": n } },
            "link": { "rssi_dbm": t, "band_mhz": n }, "rates": [t, n],
            "observed": { s.clone(): { "count": n } }, "instruments": [{ "count": t }],
        });
        let d = super::live(&Found::Read(odd), NOW);
        proptest::prop_assert!(serde_json::to_string(&d).is_ok());
        proptest::prop_assert!(d.verdict.as_deref().is_none_or(|v| v.chars().count() <= 301));
    }
}

// ------------------------------------------------------------ the stream

fn write_live(dir: &Path, t: f64) {
    let mut l = agent_live(false);
    l.t = t;
    std::fs::write(dir.join("live.json"), serde_json::to_vec(&l).unwrap()).unwrap();
}

fn lines(out: &mut Vec<u8>) -> Vec<String> {
    let text = String::from_utf8(std::mem::take(out)).unwrap();
    text.lines().map(str::to_string).collect()
}

#[test]
fn the_stream_writes_a_line_only_when_its_document_changed() {
    let dir = tempfile::tempdir().unwrap();
    write_live(dir.path(), NOW - 1.0);
    let mut s = Stream::new(dir.path(), &[Key::Live]);
    let mut out = Vec::new();
    s.look(NOW, &mut out).unwrap();
    let first = lines(&mut out);
    assert_eq!(first.len(), 1);
    assert!(first[0].starts_with("live {\"v\":1,"), "{}", first[0]);

    s.look(NOW + 0.5, &mut out).unwrap();
    assert!(lines(&mut out).is_empty(), "nothing changed: no line");

    // Rewritten with the same reading (the agent's ten-second write of an
    // unchanged composition does not happen, but a copy might): no line.
    write_live(dir.path(), NOW - 1.0);
    s.look(NOW + 1.0, &mut out).unwrap();
    assert!(lines(&mut out).is_empty(), "the same document: no line");

    write_live(dir.path(), NOW + 1.0);
    s.look(NOW + 1.5, &mut out).unwrap();
    assert_eq!(lines(&mut out).len(), 1, "a new reading: a line");

    // The agent stops writing: one line when the reading goes stale.
    s.look(NOW + 15.0, &mut out).unwrap();
    assert!(lines(&mut out).is_empty());
    s.look(NOW + 25.0, &mut out).unwrap();
    let stale = lines(&mut out);
    assert_eq!(stale.len(), 1);
    assert!(stale[0].contains("\"running\":false"));
    s.look(NOW + 30.0, &mut out).unwrap();
    assert!(lines(&mut out).is_empty());

    // It stops and takes its file away: one line saying so.
    std::fs::remove_file(dir.path().join("live.json")).unwrap();
    s.look(NOW + 31.0, &mut out).unwrap();
    let gone = lines(&mut out);
    assert_eq!(gone.len(), 1);
    assert!(gone[0].contains("\"absent\":\"missing\""), "{}", gone[0]);
}

#[test]
fn both_keys_by_default_live_first() {
    assert_eq!(stream::keys_of(&[]), [Key::Live, Key::Recent]);
    assert_eq!(
        stream::keys_of(&[Key::Recent, Key::Live, Key::Recent]),
        [Key::Live, Key::Recent]
    );
    let dir = tempfile::tempdir().unwrap();
    let mut s = Stream::new(dir.path(), &[]);
    let mut out = Vec::new();
    s.look(NOW, &mut out).unwrap();
    let l = lines(&mut out);
    assert!(
        l[0].starts_with("live ") && l[1].starts_with("recent "),
        "{l:?}"
    );
}

/// A `live.json` past the cap, or a link in its place, is refused, never
/// read whole or followed.
#[test]
fn an_oversized_or_linked_state_file_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("live.json");
    let mut big = serde_json::to_vec(&agent_live(false)).unwrap();
    big.truncate(big.len() - 1);
    big.extend(std::iter::repeat_n(b' ', super::LIVE_MAX_BYTES));
    big.push(b'}');
    std::fs::write(&path, &big).unwrap();
    assert_eq!(
        Found::read(dir.path(), "live.json", super::LIVE_MAX_BYTES),
        Found::Refused
    );
    let doc = super::live(
        &Found::read(dir.path(), "live.json", super::LIVE_MAX_BYTES),
        NOW,
    );
    assert_eq!(doc.absent, Some("refused"));
    #[cfg(unix)]
    {
        let elsewhere = dir.path().join("elsewhere.json");
        std::fs::write(&elsewhere, serde_json::to_vec(&agent_live(false)).unwrap()).unwrap();
        std::fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &path).unwrap();
        assert_eq!(
            Found::read(dir.path(), "live.json", super::LIVE_MAX_BYTES),
            Found::Refused
        );
    }
}

/// A writer whose reader went away.
struct Gone;

impl Write for Gone {
    fn write(&mut self, _: &[u8]) -> io::Result<usize> {
        Err(io::ErrorKind::BrokenPipe.into())
    }
    fn flush(&mut self) -> io::Result<()> {
        Err(io::ErrorKind::BrokenPipe.into())
    }
}

/// Wakes `n` times, then says the reader went away.
struct Times(usize);

impl Wait for Times {
    fn wait(&mut self) -> Wake {
        if self.0 == 0 {
            return Wake::Closed;
        }
        self.0 -= 1;
        Wake::Look
    }
}

/// The marks are kept while the stream runs and taken away when its
/// reader goes, whichever way it went: the pipe broke on a write, or the
/// wait saw it closed.
#[test]
fn the_marks_last_as_long_as_the_stream() {
    let dir = tempfile::tempdir().unwrap();
    write_live(dir.path(), NOW - 1.0);
    let live_mark = dir.path().join(hopsense_core::recent::READER_LIVE_FILE);
    let recent_mark = dir.path().join(hopsense_core::recent::READER_RECENT_FILE);

    // A broken pipe at the first line: code 0, marks gone.
    let mut s = Stream::new(dir.path(), &[Key::Live]);
    let mut marks = Marks::new(dir.path(), &[Key::Live]);
    let code = stream::serve(&mut s, &mut marks, &mut Times(5), &mut Gone, &mut || NOW);
    assert_eq!(code, 0, "a reader that went away is not a failure");
    assert!(!live_mark.exists() && !recent_mark.exists());

    // Marks written at the first look, rewritten every four seconds, and
    // only for the keys streamed.
    struct Check<'a> {
        mark: &'a Path,
        seen: Vec<String>,
        left: usize,
    }
    impl Wait for Check<'_> {
        fn wait(&mut self) -> Wake {
            self.seen
                .push(std::fs::read_to_string(self.mark).unwrap_or_default());
            if self.left == 0 {
                return Wake::Closed;
            }
            self.left -= 1;
            Wake::Look
        }
    }
    let mut s = Stream::new(dir.path(), &[Key::Recent]);
    let mut marks = Marks::new(dir.path(), &[Key::Recent]);
    let mut check = Check {
        mark: &recent_mark,
        seen: Vec::new(),
        left: 9,
    };
    let mut t = NOW;
    let mut clock = || {
        t += 1.0;
        t
    };
    let mut out = Vec::new();
    assert_eq!(
        stream::serve(&mut s, &mut marks, &mut check, &mut out, &mut clock),
        0
    );
    let seen: Vec<f64> = check.seen.iter().map(|x| x.parse().unwrap()).collect();
    assert_eq!(
        seen,
        [1.0, 1.0, 1.0, 1.0, 5.0, 5.0, 5.0, 5.0, 9.0, 9.0].map(|d| NOW + d),
        "written at once, then every {} s",
        stream::MARK_EVERY_S
    );
    assert!(!live_mark.exists(), "no mark for a key not streamed");
    assert!(!recent_mark.exists(), "taken away at the end");
}

/// The `apps` key, asked for by name only: the modules' readings out of
/// `live.json`, and its own mark, which has the agent read the system's
/// table every 3 s, and no other.
#[test]
fn the_apps_key_reads_the_modules_and_keeps_its_own_mark() {
    assert_eq!(
        stream::keys_of(&[Key::Apps, Key::Live]),
        [Key::Live, Key::Apps]
    );
    let dir = tempfile::tempdir().unwrap();
    write_live(dir.path(), NOW - 1.0);
    let mut s = Stream::new(dir.path(), &[Key::Apps]);
    let mut out = Vec::new();
    s.look(NOW, &mut out).unwrap();
    let l = lines(&mut out);
    assert_eq!(l.len(), 1);
    let doc: Value = serde_json::from_str(l[0].strip_prefix("apps ").unwrap()).unwrap();
    assert_eq!(
        (doc["v"].clone(), doc["running"].clone()),
        (json!(1), json!(true))
    );
    assert_eq!(doc["apps"]["top"][0]["name"], "firefox");
    assert_eq!(doc["sockets"]["sockets"], 11);
    let mut marks = Marks::new(dir.path(), &[Key::Apps]);
    marks.refresh(NOW);
    assert!(
        dir.path()
            .join(hopsense_core::recent::READER_APPS_FILE)
            .exists()
    );
    assert!(
        !dir.path()
            .join(hopsense_core::recent::READER_LIVE_FILE)
            .exists()
    );
    marks.remove();
    assert!(
        !dir.path()
            .join(hopsense_core::recent::READER_APPS_FILE)
            .exists()
    );
}

/// A state folder that is not there gets no mark, and is not made: with
/// no agent there is nobody to tell.
#[test]
fn a_missing_state_folder_is_not_made_for_a_mark() {
    let dir = tempfile::tempdir().unwrap();
    let absent = dir.path().join("never-ran");
    let mut marks = Marks::new(&absent, &[Key::Live]);
    marks.refresh(NOW);
    assert!(!absent.exists());
}

/// A mark that is a link is not written through, and not taken away.
#[cfg(unix)]
#[test]
fn a_mark_is_never_written_through_a_link() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("precious");
    std::fs::write(&target, "keep").unwrap();
    let mark = dir.path().join(hopsense_core::recent::READER_LIVE_FILE);
    std::os::unix::fs::symlink(&target, &mark).unwrap();
    let mut marks = Marks::new(dir.path(), &[Key::Live]);
    marks.refresh(NOW);
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "keep");
    marks.remove();
    assert!(
        std::fs::symlink_metadata(&mark).is_ok(),
        "not ours to remove"
    );
}

// ------------------------------------------------------------ the history

#[test]
fn a_window_is_a_span_within_what_the_agent_keeps() {
    use history::{MAX_WINDOW_S, parse_window};
    assert_eq!(parse_window("90m", MAX_WINDOW_S), Ok(5400));
    assert_eq!(parse_window("7d", MAX_WINDOW_S), Ok(7 * 86_400));
    assert_eq!(parse_window("1h30m", MAX_WINDOW_S), Ok(5400));
    for bad in [
        "",
        "0m",
        "-1h",
        "8d",
        "2w",
        "abc",
        "1x",
        "h",
        "1.5h",
        "99999999999999999999d",
    ] {
        assert!(parse_window(bad, MAX_WINDOW_S).is_err(), "{bad:?} taken");
    }
    let dir = tempfile::tempdir().unwrap();
    let c = ctx(dir.path());
    assert!(history::query(&c, 86_400, Resolution::Minute).is_ok());
    let (code, why) = history::query(&c, 86_460, Resolution::Minute).unwrap_err();
    assert_eq!(code, 2);
    assert!(why.contains("--resolution hour"), "{why}");
    assert!(history::query(&c, 7 * 86_400, Resolution::Hour).is_ok());
    assert_eq!(history::query(&c, 30, Resolution::Hour).unwrap_err().0, 2);
    assert_eq!(history::events(&c, 8 * 86_400).unwrap_err().0, 2);
    assert_eq!(history::tests(&c, 0).unwrap_err().0, 2);
    assert_eq!(history::tests(&c, 201).unwrap_err().0, 2);
}

/// A state folder with no agent in it is an empty history, not an error,
/// and nothing is made in it.
#[test]
fn no_history_is_an_empty_document_and_nothing_is_made() {
    let dir = tempfile::tempdir().unwrap();
    let absent = dir.path().join("never-ran");
    let c = ctx(&absent);
    assert!(
        history::query(&c, 3600, Resolution::Minute)
            .unwrap()
            .rows
            .is_empty()
    );
    assert!(history::events(&c, 3600).unwrap().events.is_empty());
    assert!(history::tests(&c, 5).unwrap().tests.is_empty());
    assert!(!absent.exists());
}

/// An hour the history folded is the row its minutes give, and stays
/// served by the hour after its minutes are gone, up to a year back.
#[test]
fn a_kept_hour_is_the_row_its_minutes_gave() {
    let dir = history_dir();
    let c = ctx(dir.path());
    let before = history::query(&c, 6 * 3600, Resolution::Hour).unwrap();
    let store = Store::open(&dir.path().join("history.db")).unwrap();
    assert!(store.fold_hours(c.now, i64::from(TZ)).unwrap() >= 1);
    let after = history::query(&c, 6 * 3600, Resolution::Hour).unwrap();
    assert_eq!(after, before, "kept hours read as their minutes folded");
    // A month on, the minutes pruned: the hours are what is left.
    let later = c.now + 30 * 86_400;
    store.prune(7, 7, later as f64).unwrap();
    assert!(store.minutes_since(0).unwrap().is_empty());
    drop(store);
    let month = Ctx {
        now: later,
        ..ctx(dir.path())
    };
    let q = history::query(&month, 31 * 86_400, Resolution::Hour).unwrap();
    let whole: Vec<_> = before
        .rows
        .iter()
        .filter(|r| r.t >= q.from && r.t + 3600 <= c.now - (c.now + i64::from(TZ)).rem_euclid(3600))
        .cloned()
        .collect();
    assert!(!whole.is_empty());
    assert_eq!(q.rows, whole, "the finished hours, as they were");
    for n in &q.networks {
        assert!(q.rows.iter().any(|r| r.network == Some(n.n)));
    }
    assert!(history::query(&month, 370 * 86_400, Resolution::Hour).is_ok());
    assert_eq!(
        history::query(&month, 371 * 86_400, Resolution::Hour)
            .unwrap_err()
            .0,
        2
    );
}

#[test]
fn an_hour_is_the_minutes_on_this_computers_clock() {
    let dir = history_dir();
    let q = history::query(&ctx(dir.path()), 6 * 3600, Resolution::Hour).unwrap();
    assert_eq!(q.rows.iter().map(|r| r.minutes).sum::<usize>(), 45);
    for r in &q.rows {
        assert_eq!(
            (r.t + i64::from(TZ)).rem_euclid(3600),
            0,
            "on the local hour"
        );
    }
    let m = history::query(&ctx(dir.path()), 3 * 3600, Resolution::Minute).unwrap();
    assert_eq!(m.rows.len(), 45, "a row a minute, none filled in");
    let home = m.networks.iter().find(|n| n.fingerprint == HOME).unwrap();
    assert!(home.current);
    let cafe = m.networks.iter().find(|n| n.fingerprint == CAFE).unwrap();
    assert!(!cafe.current && cafe.n != home.n);
    let refused = m.rows.iter().find(|r| r.local.p50_ms.is_none()).unwrap();
    assert!(
        refused.internet.p50_ms.is_some(),
        "a leg with no reading is null"
    );
    assert_eq!(m.rows.iter().filter(|r| r.vpn).count(), 1);
    assert_eq!(m.rows.iter().filter(|r| r.isp.is_some()).count(), 3);
}

#[test]
fn an_event_says_how_it_ended() {
    let dir = history_dir();
    let e = history::events(&ctx(dir.path()), 86_400).unwrap();
    assert_eq!(e.events.len(), 4);
    // The roam the `kicks` module explained carries who and why, and no
    // other event carries a cause.
    let roam = e.events.iter().find(|x| x.kind == "roam").unwrap();
    assert_eq!(roam.cause.as_ref().map(|c| c.reason), Some(4));
    assert_eq!(e.events.iter().filter(|x| x.cause.is_some()).count(), 1);
    let by = |kind: &str| e.events.iter().find(|x| x.kind == kind).unwrap();
    let outage = by("outage");
    assert!(outage.ended_ts.is_some() && !outage.open && !outage.end_unseen);
    let unseen = by("disruption");
    assert!(unseen.ended_ts.is_none() && !unseen.open && unseen.end_unseen);
    let open = by("rate-drop");
    assert!(open.open && open.ended_ts.is_none());
    assert!(e.events.iter().all(|x| x.network.is_some()));
}

#[test]
fn tests_are_the_newest_first_within_the_limit() {
    let dir = history_dir();
    let t = history::tests(&ctx(dir.path()), 3).unwrap();
    assert_eq!(t.tests.len(), 3);
    assert!(t.tests[0].ts > t.tests[1].ts && t.tests[1].ts > t.tests[2].ts);
    assert_eq!(t.tests[0].vpn.as_deref(), Some("wg0@FRA"));
    // A peak test pressed for is one test of its own kind, both ways.
    let peak = &t.tests[1];
    assert_eq!(
        (peak.kind.as_str(), peak.ok, peak.asked),
        ("peak", true, true)
    );
    assert_eq!(
        (peak.down_mbps, peak.up_mbps, peak.bytes),
        (Some(243.6), Some(38.2), Some(352_250_000))
    );
    assert_eq!(peak.ping_idle_ms, None, "its round trips are in `lag`");
    assert_eq!(
        peak.lag.as_ref(),
        Some(&press_lag()),
        "both parts' round trips"
    );
    assert_eq!(
        peak.lag
            .as_ref()
            .and_then(|l| l.up.as_ref())
            .and_then(|u| u.internet.rise_ms),
        Some(51.6)
    );
    assert!(t.tests[0].lag.is_none(), "a speed check has none");
    assert_eq!(t.tests[2].failure.as_deref(), Some("down:http-429"));
    assert!(!t.tests[2].ok && t.tests[2].down_mbps.is_none());
    let two = history::tests(&ctx(dir.path()), 2).unwrap();
    assert_eq!(two.tests, t.tests[..2]);
}

/// `query` reads beside an agent that holds the history open and goes on
/// writing to it: it sees what was committed, takes no lock the writer
/// waits on, and changes nothing in the folder but the read mark SQLite
/// keeps in the shared index.
#[test]
fn the_history_is_read_beside_a_writer_that_holds_it() {
    let dir = history_dir();
    let writer = Store::open(&dir.path().join("history.db")).unwrap();
    let next = last_minute() + 60;
    let c = Ctx {
        now: next + 90,
        ..ctx(dir.path())
    };
    let before = history::query(&c, 3600, Resolution::Minute).unwrap();
    writer.put_minute(&minute(next)).unwrap();
    let after = history::query(&c, 3600, Resolution::Minute).unwrap();
    assert_eq!(
        after.rows.len(),
        before.rows.len() + 1,
        "the new minute is seen"
    );
    // The writer is not held up by the reader that ran.
    writer.put_minute(&minute(next + 60)).unwrap();
    let db = std::fs::read(dir.path().join("history.db")).unwrap();
    assert!(!db.is_empty());
    let names: BTreeSet<String> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        names.iter().all(|n| n.starts_with("history.db")),
        "nothing but the history: {names:?}"
    );
}
