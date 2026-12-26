//! What the loop already held and the local read interface now carries
//! (2026-12-25): the public address on this network, latency under load,
//! the Wi-Fi station's counters, each point's traffic, and the person's own
//! settings, which only ever make the speed check rarer and keep it off a
//! metered link unless turned on.
//!
//! `live.json` is written every 10 s while nobody reads it, so a test
//! that reads it after a change runs past one write.

use super::*;

fn live_json(h: &Harness) -> crate::live::Live {
    serde_json::from_str(&std::fs::read_to_string(h.d.state_dir.join("live.json")).unwrap())
        .unwrap()
}

fn recent_json(h: &Harness) -> hopsense_core::recent::RecentFile {
    serde_json::from_str(&std::fs::read_to_string(h.d.state_dir.join("recent.json")).unwrap())
        .unwrap()
}

/// A setting saved as `hopsense-agent settings set` saves it: from a
/// connection of its own.
fn set_from_a_terminal(h: &Harness, s: crate::settings::LocalSettings) {
    let other = Store::open(&h.d.state_dir.join("history.db")).unwrap();
    s.save(&other).unwrap();
}

#[test]
fn the_public_address_is_this_networks_and_never_newly_uploaded() {
    let mut h = harness(true);
    h.content.push(traced(T0 + CONTENT_AFTER_NETWORK_CHANGE_S));
    h.run_for(CONTENT_AFTER_NETWORK_CHANGE_S + 30.0, replies);
    let public = live_json(&h).public.expect("published after the check");
    assert_eq!(
        public,
        crate::live::LivePublic {
            ip: "203.0.113.9".into(),
            family: "v4".into(),
            country: Some("IN".into()),
        }
    );
    // The wire carries what it always carried: the minute row's network
    // label, and nothing new.
    h.run_for(120.0, replies);
    for line in h.uploaded_lines() {
        assert!(!line.contains("\"family\""), "{line}");
    }
    // Another network: not this network's address.
    h.net.set_route("wlan0", "10.0.0.1", "aa:bb:cc:dd:ee:02");
    h.run_for(121.0, replies);
    assert_eq!(live_json(&h).public, None);
}

#[test]
fn latency_under_load_is_published_from_the_window_inflation_uses() {
    let mut h = harness(false);
    h.run_for(120.0, replies);
    let load = live_json(&h).load.expect("always published");
    assert_eq!(load.window_s, load::BUFFERBLOAT_WINDOW_S);
    assert!(load.idle_samples > 0);
    assert_eq!(load.loaded_samples, 0, "nothing carried traffic");
    assert_eq!(load.loaded_p50, None, "withheld below the sample floor");
    assert!(load.idle_p50.is_some());
}

#[test]
fn the_station_counters_are_published_on_wifi_only() {
    let mut h = harness(false);
    h.net.set_route("wlan0", "10.0.0.1", "aa:bb:cc:dd:ee:02");
    h.net.set_link(Some(wifi_link("02:00:00:00:00:01", 400.0)));
    let station = hopsense_core::wifi::StationInfo {
        tx_packets: Some(10_000),
        tx_retries: Some(420),
        tx_failed: Some(7),
        beacon_loss: Some(2),
        ..Default::default()
    };
    h.net.set_air(Some(hopsense_core::wifi::AirReport {
        station: Some(station.clone()),
        ..Default::default()
    }));
    h.run_for(125.0, replies);
    let st = live_json(&h).station.expect("read at the minute");
    assert_eq!(
        (st.tx_packets, st.tx_retries, st.tx_failed, st.beacon_loss),
        (Some(10_000), Some(420), Some(7), Some(2))
    );
    assert!(st.read_ts > T0 && st.read_ts <= h.now());
    // A driver that keeps no retries says zero for good: not a count.
    h.net.set_air(Some(hopsense_core::wifi::AirReport {
        station: Some(hopsense_core::wifi::StationInfo {
            tx_packets: Some(2_000_000),
            tx_retries: Some(0),
            ..station
        }),
        ..Default::default()
    }));
    h.run_for(65.0, replies);
    let st = live_json(&h).station.unwrap();
    assert_eq!((st.tx_packets, st.tx_retries), (Some(2_000_000), None));
    // On a cable there is no station.
    h.net.set_route_on(
        "eth0",
        platform::IfaceKind::Ethernet,
        "10.0.0.1",
        "aa:bb:cc:dd:ee:02",
    );
    h.run_for(125.0, replies);
    assert_eq!(live_json(&h).station, None);
}

#[test]
fn each_point_carries_its_own_traffic_and_none_across_a_seam() {
    let mut h = harness(false);
    // 125 kB/s down and 12.5 kB/s up, every tick.
    let mut bytes = (0u64, 0u64);
    for _ in 0..(150.0 / TICK_S) as usize {
        bytes = (bytes.0 + 62_500, bytes.1 + 6_250);
        h.net.counters.set(Some(Counters {
            rx_bytes: bytes.0,
            tx_bytes: bytes.1,
            rx_packets: bytes.0 / 1000,
            tx_packets: bytes.1 / 1000,
        }));
        h.run_for(TICK_S, replies);
    }
    let file = recent_json(&h);
    let with: Vec<_> = file.points.iter().filter(|p| p.rx_bps.is_some()).collect();
    assert!(with.len() >= 10, "{} points with traffic", with.len());
    for p in &with {
        assert_eq!(p.rx_bps, Some(125_000), "{p:?}");
        assert_eq!(p.tx_bps, Some(12_500), "{p:?}");
    }
    assert!(
        file.points.iter().any(|p| p.rx_bps.is_none()),
        "before the counters there is no figure, never a zero"
    );
}

#[test]
fn a_chosen_interval_makes_checks_rarer_and_never_more_often() {
    let mut h = harness(false);
    h.run_for(CONTENT_AFTER_NETWORK_CHANGE_S + 30.0, replies);
    assert_eq!(h.content.count(), 1, "the network's first check");
    set_from_a_terminal(
        &h,
        crate::settings::LocalSettings {
            check_interval_min: Some(180),
            ..Default::default()
        },
    );
    h.run_for(12.0, replies);
    let live = live_json(&h);
    assert_eq!(live.settings.check_every_min, 180, "seen from the store");
    assert_eq!(live.settings.chosen.check_interval_min, Some(180));
    h.run_calm_for(170.0 * 60.0, 2.0, replies);
    assert_eq!(h.content.count(), 1, "not hourly any more");
    h.run_calm_for(15.0 * 60.0, 2.0, replies);
    assert_eq!(h.content.count(), 2, "every three hours");

    // A quicker choice than the service's is no faster.
    set_from_a_terminal(
        &h,
        crate::settings::LocalSettings {
            check_interval_min: Some(15),
            ..Default::default()
        },
    );
    h.run_for(12.0, replies);
    assert_eq!(live_json(&h).settings.check_every_min, 60);
    h.run_calm_for(40.0 * 60.0, 2.0, replies);
    assert_eq!(h.content.count(), 2, "never more often than the schedule");
}

#[test]
fn a_hotspot_gets_checks_only_when_the_person_turns_them_on() {
    let mut h = harness(false);
    h.net.set_route("wlan0", "172.20.10.1", "aa:bb:cc:dd:ee:03");
    h.run_for(61.0, replies);
    h.run_for(800.0, replies);
    assert_eq!(h.content.count(), 0, "off by default, as before");
    assert!(h.d.shared.snapshot().checks_paused);
    // The panel's request, as Settings leaves it.
    std::fs::write(
        h.d.state_dir.join(crate::settings::REQUEST),
        format!(
            r#"{{"kind":"settings","t":{},"plan_down_mbps":null,"plan_up_mbps":null,"check_interval_min":null,"metered_checks":true}}"#,
            h.now()
        ),
    )
    .unwrap();
    h.run_for(12.0, replies);
    let live = live_json(&h);
    assert!(live.settings.chosen.metered_checks);
    assert_eq!(live.settings.check_max_bytes, 44_000_000, "a person's caps");
    // The slot skipped as metered is not made up at once: the next one
    // runs on the hotspot.
    h.run_calm_for(62.0 * 60.0, 2.0, replies);
    assert!(h.content.count() >= 1, "a check on the hotspot");
    assert!(!h.d.shared.snapshot().checks_paused);
    assert_eq!(
        crate::settings::LocalSettings::load(&h.d.store),
        live.settings.chosen,
        "kept for the next start"
    );
}
