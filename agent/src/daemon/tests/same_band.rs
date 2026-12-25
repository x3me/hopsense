//! A speed check carries the Wi-Fi band it ran on, and Speed counts it
//! again once the link is back on that band (2026-11-15). A house's mesh
//! moved a laptop from 5 GHz to 2.4 GHz and back within two minutes eight
//! times in a week; cut at the newest band change, the 5 GHz checks of
//! minutes before were dropped although they describe the link it was back
//! on, Speed was withheld for 15 to 70 minutes and the index rose by about
//! ten points straight after each Wi-Fi failure.

use super::*;

fn on_5() -> LinkInfo {
    wifi_link("02:00:00:00:00:01", 400.0)
}

fn on_24() -> LinkInfo {
    LinkInfo {
        freq_mhz: Some(2437),
        width_mhz: Some(20),
        ..wifi_link("02:00:00:00:00:01", 130.0)
    }
}

/// A laptop on 5 GHz with two passed checks behind it, the second half an
/// hour after the first, and nothing due for most of an hour.
fn two_checks_on_5() -> Harness {
    let mut h = harness(false);
    h.net.set_route("wlan0", "10.0.0.1", "aa:bb:cc:dd:ee:02");
    h.net.set_link(Some(on_5()));
    h.run_for(61.0, replies);
    h.run_for(CONTENT_AFTER_NETWORK_CHANGE_S + 5.0, replies);
    assert_eq!(h.content.count(), 1, "the network's first check");
    h.run_for(1800.0, replies);
    h.d.content.last_test = h.now() - 3601.0;
    h.run_for(CONTENT_QUIET_S + 5.0, replies);
    assert_eq!(h.content.count(), 2, "the hourly check");
    assert_eq!(
        last_test_record(&h)["band_mhz"],
        5180,
        "stamped with its band"
    );
    let speed = h.d.shared.snapshot().speed;
    assert_eq!((speed.samples, speed.scored), (2, true), "{speed:?}");
    h
}

/// Speed as the tray and the panel have it now, a snapshot later.
fn speed_after(h: &mut Harness, seconds: f64) -> crate::control::Speed {
    h.run_for(seconds, replies);
    h.run_for(LIVE_EVERY_S + 0.5, replies);
    h.d.shared.snapshot().speed
}

#[test]
fn back_on_the_same_band_its_checks_count_again() {
    let mut h = two_checks_on_5();
    h.net.set_link(Some(on_24()));
    h.run_for(60.0, replies);
    h.net.set_link(Some(on_5()));
    let speed = speed_after(&mut h, 300.0);
    assert_eq!(h.content.count(), 2, "no check ran in between");
    assert!(
        h.d.store
            .last_event_ts("band-change", h.now())
            .unwrap()
            .is_some(),
        "the round trip was two band changes"
    );
    assert_eq!(
        (speed.samples, speed.scored, speed.down_mbps),
        (2, true, Some(200.0)),
        "the 5 GHz checks describe the link it is back on: {speed:?}"
    );
}

/// Twice in that week the way back to 5 GHz was a disconnection, which is no
/// band change, so the newest band change still named 2.4 GHz.
#[test]
fn back_through_a_disconnection_its_checks_count_again() {
    let mut h = two_checks_on_5();
    h.net.set_link(Some(on_24()));
    h.run_for(30.0, replies);
    h.net.set_link(None);
    h.run_for(10.0, replies);
    h.net.set_link(Some(on_5()));
    let speed = speed_after(&mut h, 300.0);
    let events = h.d.store.events(3600.0, 50, h.now()).unwrap();
    let kinds: Vec<&str> = events.iter().map(|e| e.kind.as_str()).collect();
    assert_eq!(
        kinds.iter().filter(|k| **k == "band-change").count(),
        1,
        "only the move to 2.4 GHz was a band change: {kinds:?}"
    );
    assert_eq!((speed.samples, speed.scored), (2, true), "{speed:?}");
}

/// What the band does not give back: on 2.4 GHz the 5 GHz checks never
/// count, and the check made there does not count once back on 5 GHz.
#[test]
fn a_check_from_the_other_band_never_counts() {
    let mut h = two_checks_on_5();
    h.net.set_link(Some(on_24()));
    h.run_for(30.0, replies);
    h.content.push(FakeContent::ok(40.0, 10.0, h.now()));
    h.d.content.last_test = h.now() - 3601.0;
    h.run_for(CONTENT_QUIET_S + 5.0, replies);
    assert_eq!(h.content.count(), 3, "a check on 2.4 GHz");
    assert_eq!(last_test_record(&h)["band_mhz"], 2437);
    let stayed = speed_after(&mut h, 60.0);
    assert_eq!(
        (stayed.samples, stayed.scored, stayed.down_mbps),
        (1, false, Some(40.0)),
        "on 2.4 GHz only its own check: {stayed:?}"
    );
    h.net.set_link(Some(on_5()));
    let back = speed_after(&mut h, 120.0);
    assert_eq!(
        (back.samples, back.scored, back.down_mbps),
        (2, true, Some(200.0)),
        "back on 5 GHz the 2.4 GHz check is left out: {back:?}"
    );
}

/// A check that straddled two bands is said to have none, so it falls under
/// the newest band change as every check did before checks carried one.
#[test]
fn a_check_the_band_moved_under_carries_no_band() {
    let mut h = two_checks_on_5();
    h.content.hold_next.set(true);
    h.d.content.last_test = h.now() - 3601.0;
    h.run_for(CONTENT_QUIET_S + 5.0, replies);
    assert_eq!(h.content.count(), 3, "started on 5 GHz");
    let started = h.now() - 1.0;
    h.net.set_link(Some(on_24()));
    h.run_for(20.0, replies);
    h.net.set_link(Some(on_5()));
    h.run_for(20.0, replies);
    let (tx, _) = h.content.held.borrow_mut().take().expect("held");
    tx.send(FakeContent::ok(90.0, 20.0, started)).unwrap();
    h.run_for(2.0, replies);
    let rec = last_test_record(&h);
    assert_eq!(rec["down_mbps"], 90.0, "{rec}");
    assert!(rec.get("band_mhz").is_none(), "{rec}");
}

/// Off Wi-Fi a check carries no band, and Speed there is the old rule.
#[test]
fn a_check_on_a_cable_carries_no_band() {
    let mut h = harness(false);
    h.run_for(CONTENT_AFTER_NETWORK_CHANGE_S + 5.0, replies);
    assert_eq!(h.content.count(), 1);
    let rec = last_test_record(&h);
    assert!(rec.get("band_mhz").is_none(), "{rec}");
}
