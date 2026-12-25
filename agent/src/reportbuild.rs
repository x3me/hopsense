//! Assembling the plain-text report, what `hopsense-agent report --text`
//! prints, from the store alone, so a second process builds it without
//! touching the measurement loop.
//!
//! Responsiveness describes the window, not the instant: it comes from the
//! window's own minutes rather than the live series, which is what lets
//! this run read-only. Reliability and Speed are what the tray and the
//! panel score, the day watched on this network and the last three hours'
//! checks, whatever the window, and the text says so beside each.

use hopsense_core::identity::Identity;
use hopsense_core::report::{ReportInputs, report};
use hopsense_core::score;
use hopsense_core::store::Store;

use crate::daemon::{AGENT_VERSION, META_TENANT};

/// The mean of the window's per-minute Lag figures, which is what the
/// window's Responsiveness is scored from. `None` with nothing measured.
fn window_lag(rows: &[hopsense_core::minute::MinuteRow]) -> Option<f64> {
    let lags: Vec<f64> = rows.iter().filter_map(|r| r.lag()).collect();
    if lags.is_empty() {
        return None;
    }
    Some(lags.iter().sum::<f64>() / lags.len() as f64)
}

/// The report text for a window ending now.
pub fn report_from_store(
    store: &Store,
    identity: &Identity,
    now: f64,
    window_s: f64,
    tz_offset_s: i32,
) -> String {
    let brand = crate::config::brand();
    let minutes = store
        .minutes_since((now - window_s) as i64)
        .unwrap_or_default();
    let events = store.events(window_s, 200, now).unwrap_or_default();
    // The network the last row was taken on: a figure from another network
    // says nothing about this one.
    let fingerprint = minutes
        .last()
        .and_then(|r| r.network.as_ref())
        .map(|n| n.fingerprint.clone());
    // The checks listed are the window's own, newest first. They used to be
    // the last five on this network at any age, printed as bare times under
    // a "window 24 h" header, so a fortnight-old check read as today's.
    let tests: Vec<_> = fingerprint
        .as_deref()
        .and_then(|fp| store.tests_on(fp, None, "content", 50, now).ok())
        .unwrap_or_default()
        .into_iter()
        .filter(|t| t.ts as f64 >= now - window_s)
        .collect();
    let lag = window_lag(&minutes);
    let responsiveness = lag.map(|l| score::responsiveness(Some(l)));
    // The day watched on this network, whatever the report's window, as
    // the tray, the panel and the sink score it (spec 1.2.0 and
    // design/reliability-per-network.md). Minutes with the router
    // probe refused or under a sign-in page are not watched ones.
    let watched = store.reliability(now).ok();
    // Speed by the one rule the agent and the sink share
    // (`score::speed_from_history`): the median of the last three checks,
    // judged against this line's own normal. The report kept its own copy,
    // a median of five with no baseline, which is the fault behind the
    // 2026-09-22 incident still alive in the text support reads.
    let history = fingerprint
        .as_deref()
        .and_then(|fp| store.speed_history(fp, None, now).ok())
        .unwrap_or_default();
    let link_since = store.last_event_ts("band-change", now).ok().flatten();
    // The band the link is on, as the newest minute carries it: a check
    // made on it counts whatever band changes came in between.
    let band_now = minutes.last().and_then(|r| r.link.band_mhz);
    let pick = score::speed_from_history(&history, &history, now, None, link_since, band_now);
    let speed_for_index = if pick.scored { pick.score } else { None };
    // Withheld for the same reasons the tray and the panel withhold, read
    // off the latest minute: nothing measured there was the line's.
    let withheld = minutes.last().and_then(|r| {
        if r.captive {
            Some("withheld: a sign-in page answered our probes, not the internet")
        } else if r.blocked.iter().any(|b| b.leg == "local") {
            Some("withheld: the router probe is refused")
        } else {
            None
        }
    });
    let (index, reliability) = if withheld.is_some() {
        (None, None)
    } else {
        (
            score::index(
                responsiveness,
                watched.and_then(|r| r.score),
                speed_for_index,
            ),
            watched.and_then(|r| r.score),
        )
    };
    let tenant = store.meta_get(META_TENANT).ok().flatten();
    report(ReportInputs {
        brand: &brand.name,
        agent_version: AGENT_VERSION,
        spec_version: hopsense_core::SPEC_VERSION,
        now,
        tz_offset_s,
        window_s,
        enrolled: identity.enrolled(),
        device_id: identity.device_id.as_deref(),
        tenant: tenant.as_deref(),
        minutes: &minutes,
        events: &events,
        tests: &tests,
        index,
        responsiveness,
        reliability,
        reliability_watched_s: watched.map(|r| r.watched_s),
        reliability_dropouts: watched.map_or(0, |r| r.stats.outages + r.stats.disruptions),
        speed: pick.score,
        speed_checks: pick.samples,
        speed_counted: pick.scored,
        withheld,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use hopsense_core::minute::MinuteRow;
    use hopsense_core::series::Stats;
    use hopsense_core::wire::{Link, Network, NetworkKind, TestRecord};

    const FP: &str = "3f9a1c0e7b2d4a61";

    fn network() -> Network {
        Network {
            fingerprint: FP.into(),
            kind: NetworkKind::Private,
            gateway: None,
            public: None,
        }
    }

    fn stats(p50: f64) -> Stats {
        Stats {
            count: 120,
            loss: Some(0.0),
            p50: Some(p50),
            p75: Some(p50 + 0.5),
            p95: Some(p50 + 3.0),
            max: Some(p50 + 10.0),
            jitter: Some(0.4),
            last: Some(p50),
        }
    }

    fn minute(ts: i64) -> MinuteRow {
        MinuteRow {
            observed: Default::default(),
            kind: "minute".into(),
            ts,
            local: stats(4.3),
            edge: None,
            internet: stats(12.0),
            wan: None,
            pairs: None,
            instruments: vec!["icmp-anchor".into(), "tcp-anchor".into()],
            lag_icmp: Some(12.4),
            lag_idle: Some(11.9),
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
            link: Link {
                kind: "wifi".into(),
                rssi_dbm: Some(-53),
                noise_dbm: None,
                band_mhz: Some(5745),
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
            },
            network: Some(network()),
            metered: false,
            tz_offset_s: Some(0),
            vpn: None,
            blocked: Vec::new(),
            captive: false,
            outage: None,
        }
    }

    fn check(ts: i64, down: f64) -> TestRecord {
        TestRecord {
            kind_tag: "test".into(),
            kind: "content".into(),
            ts,
            engine: "cloudflare".into(),
            down_mbps: Some(down),
            up_mbps: Some(down / 4.0),
            ping_idle: Some(7.8),
            ping_loaded: Some(41.0),
            jitter: Some(1.2),
            bytes: Some(14_000_000),
            ok: true,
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
            network: network(),
        }
    }

    /// A day whose early checks were slow and whose last three hours' were
    /// good. Speed is the last three hours' and Reliability the day watched
    /// on this network whatever the window, so the 24 h report must not
    /// say its figures are the day's, and the 1 h and 24 h reports must say
    /// the same span for the two figures they share.
    #[test]
    fn the_report_says_what_each_figure_was_taken_over() {
        let now = 1_788_900_600.0;
        let store = Store::open_in_memory().unwrap();
        for i in 0..1440 {
            store
                .put_minute(&minute(now as i64 - 86_400 + i * 60))
                .unwrap();
        }
        for (ago_h, down) in [
            (20.0, 8.0),
            (19.0, 9.0),
            (18.0, 7.0),
            (2.0, 240.0),
            (1.0, 250.0),
            (0.5, 245.0),
        ] {
            store
                .put_test(&check((now - ago_h * 3600.0) as i64, down))
                .unwrap();
        }
        let dir = tempfile::tempdir().unwrap();
        let identity = Identity::load_or_create(dir.path()).unwrap();
        let day = report_from_store(&store, &identity, now, 86_400.0, 0);
        let hour = report_from_store(&store, &identity, now, 3600.0, 0);
        assert!(
            !day.contains("over 24 h:"),
            "the headline claims the day for figures not taken over it:\n{day}"
        );
        let line = |text: &str, starts: &str| {
            text.lines()
                .find(|l| l.starts_with(starts))
                .unwrap_or_else(|| panic!("no line starting {starts:?}:\n{text}"))
                .to_string()
        };
        assert_eq!(
            line(&day, "  Responsiveness "),
            "  Responsiveness 98.4 \u{b7} over 24 h"
        );
        assert_eq!(
            line(&hour, "  Responsiveness "),
            "  Responsiveness 98.4 \u{b7} over 1 h"
        );
        let speed = line(&day, "  Speed ");
        assert!(speed.ends_with("3 checks in the last 3 h"), "{day}");
        assert_eq!(speed, line(&hour, "  Speed "));
        let reliability = line(&day, "  Reliability ");
        assert!(reliability.ends_with("watched 24 of 24 h"), "{day}");
        assert_eq!(reliability, line(&hour, "  Reliability "));
    }

    /// The text report's Speed is the tray's: back on the Wi-Fi band its
    /// checks were made on, they count again, through a round trip to
    /// 2.4 GHz (2026-11-15); a check without a band is cut at the newest
    /// band change, as before.
    #[test]
    fn the_report_counts_the_checks_made_on_the_band_the_link_is_on() {
        let now = 1_788_900_600.0;
        let report = |banded: bool| {
            let store = Store::open_in_memory().unwrap();
            for i in 0..60 {
                store
                    .put_minute(&minute(now as i64 - 3600 + i * 60))
                    .unwrap();
            }
            for (ago_h, down) in [(1.0, 250.0), (0.5, 245.0)] {
                let rec = TestRecord {
                    band_mhz: banded.then_some(5180),
                    ..check((now - ago_h * 3600.0) as i64, down)
                };
                store.put_test(&rec).unwrap();
            }
            for ago in [300, 200] {
                store
                    .open_event(now as i64 - ago, "band-change", "info", "local", "Moved")
                    .unwrap();
            }
            let dir = tempfile::tempdir().unwrap();
            let identity = Identity::load_or_create(dir.path()).unwrap();
            let text = report_from_store(&store, &identity, now, 3600.0, 0);
            text.lines()
                .find(|l| l.starts_with("  Speed "))
                .unwrap_or_else(|| panic!("no Speed line:\n{text}"))
                .to_string()
        };
        let back = report(true);
        assert!(back.ends_with("2 checks in the last 3 h"), "{back}");
        let cut = report(false);
        assert!(!cut.contains("2 checks"), "{cut}");
    }
}
