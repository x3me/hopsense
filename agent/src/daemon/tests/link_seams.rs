//! The link watch at a route change and at a pause: what it holds open is
//! closed rather than forgotten, and nothing is compared across the pause
//! (design/unwatched-time.md).

use super::*;
use hopsense_core::platform::IfaceKind;

/// Longer than the upload cadence the harness's enrolment gets.
const UPLOAD_WAIT_S: f64 = 70.0;

fn disassociations(h: &Harness) -> Vec<hopsense_core::store::Event> {
    tunnel_events(h, "disassociate")
}

/// On Wi-Fi with the link read for a minute, then gone long enough for the
/// gap rule to open a disconnection.
fn wifi_gone() -> (Harness, f64) {
    let mut h = harness(true);
    h.net.set_route("wlan0", "10.0.0.1", "aa:bb:cc:dd:ee:02");
    h.net.set_link(Some(wifi_link("02:00:00:00:00:01", 400.0)));
    h.run_for(66.0, replies);
    h.net.set_link(None);
    h.run_for(f64::from(crate::linkwatch::GAP_SAMPLES) + 2.0, replies);
    assert!(h.d.link_watch.gap_open(), "the gap rule's five empty reads");
    let drops = disassociations(&h);
    assert_eq!(drops.len(), 1, "{drops:?}");
    // Opened where the link was last seen.
    let last_seen = drops[0].ts as f64;
    assert!(h.now() - last_seen < 10.0);
    (h, last_seen)
}

/// The Wi-Fi drops and the machine comes up on another network without
/// sleeping (the phone's hotspot when the home line dies): the link came
/// back, on another network, so the disconnection ends at the change with
/// the length that was measured, and reaches the upload like any other.
#[test]
fn a_disconnection_open_at_a_route_change_to_another_wifi_network_is_closed_and_sent() {
    let (mut h, last_seen) = wifi_gone();
    h.net.set_route("wlan0", "172.20.10.1", "aa:bb:cc:dd:ee:03");
    h.net.set_link(Some(wifi_link("02:00:00:00:00:09", 300.0)));
    let changed = h.now();
    h.run_for(5.0, replies);
    let drops = disassociations(&h);
    assert_eq!(drops.len(), 1, "{drops:?}");
    let e = &drops[0];
    assert_eq!(e.ts, last_seen as i64, "{e:?}");
    let end = e.ended_ts.expect("closed, not left open");
    assert!(
        (changed as i64..=changed as i64 + 1).contains(&end),
        "ends at the change: {e:?} ({changed})"
    );
    assert_eq!(
        e.detail,
        format!(
            "Disconnected \u{b7} {}",
            crate::linkwatch::short_duration(end as f64 - last_seen)
        )
    );
    // The next upload carries it.
    h.run_for(UPLOAD_WAIT_S, replies);
    assert!(
        h.uploaded_lines()
            .iter()
            .any(|l| l.contains("\"kind\":\"disassociate\"")),
        "uploaded"
    );
    let link_events: Vec<_> = h
        .events()
        .into_iter()
        .filter(|e| matches!(e.kind.as_str(), "disassociate" | "rate-drop" | "roam"))
        .collect();
    assert!(
        link_events
            .iter()
            .all(|e| e.kind != "roam" && e.ended_ts.is_some()),
        "nothing the link watch opened is left open, and no roam to the new network: \
         {link_events:?}"
    );
}

/// The same with a cable plugged in: nothing says the Wi-Fi came back, so
/// the end is said to be unknown rather than given a length.
#[test]
fn a_disconnection_open_when_the_cable_takes_over_ends_in_words() {
    let (mut h, last_seen) = wifi_gone();
    h.net
        .set_route_on("eth0", IfaceKind::Ethernet, "10.0.0.1", "aa:bb:cc:dd:ee:02");
    let changed = h.now();
    h.run_for(5.0, replies);
    let drops = disassociations(&h);
    assert_eq!(drops.len(), 1, "{drops:?}");
    let e = &drops[0];
    assert_eq!(e.ts, last_seen as i64);
    assert!(
        e.ended_ts
            .is_some_and(|t| (changed as i64..=changed as i64 + 1).contains(&t)),
        "{e:?} ({changed})"
    );
    assert_eq!(
        e.detail,
        "Disconnected \u{b7} the agent stopped watching before it came back, so how \
         long is not known"
    );
    // The next upload carries it.
    h.run_for(UPLOAD_WAIT_S, replies);
    assert!(
        h.uploaded_lines()
            .iter()
            .any(|l| l.contains("\"kind\":\"disassociate\"")),
        "uploaded"
    );
}

/// A pause across a move to another access point is no roam: the first
/// reading after it is a first sighting.
#[test]
fn a_pause_across_a_change_of_access_point_is_no_roam() {
    let mut h = harness(false);
    h.net.set_route("wlan0", "10.0.0.1", "aa:bb:cc:dd:ee:02");
    h.net.set_link(Some(wifi_link("02:00:00:00:00:01", 400.0)));
    h.run_for(66.0, replies);
    h.shared.pause_for(h.now(), 600.0);
    h.run_blank(300.0);
    h.net.set_link(Some(wifi_link("02:00:00:00:00:02", 400.0)));
    h.shared.resume();
    h.run_for(10.0, replies);
    let roams = tunnel_events(&h, "roam");
    assert!(roams.is_empty(), "{roams:?}");
    // Watching again, a move is a roam as before.
    h.net.set_link(Some(wifi_link("02:00:00:00:00:03", 400.0)));
    h.run_for(5.0, replies);
    assert_eq!(tunnel_events(&h, "roam").len(), 1);
}

/// A disconnection open when the pause began ends where it did and says
/// its end was not seen, rather than taking the pause into its length.
#[test]
fn a_disconnection_open_at_a_pause_does_not_take_the_pause_into_its_length() {
    let (mut h, last_seen) = wifi_gone();
    let paused_at = h.now();
    h.shared.pause_for(paused_at, 600.0);
    h.run_blank(300.0);
    h.net.set_link(Some(wifi_link("02:00:00:00:00:01", 400.0)));
    h.shared.resume();
    h.run_for(10.0, replies);
    let drops = disassociations(&h);
    assert_eq!(drops.len(), 1, "{drops:?}");
    let e = &drops[0];
    assert_eq!(e.ts, last_seen as i64);
    assert!(
        e.ended_ts.is_some_and(|t| t as f64 <= paused_at + 1.0),
        "ends where the pause began: {e:?} ({paused_at})"
    );
    assert_eq!(
        e.detail,
        "Disconnected \u{b7} the agent stopped watching before it came back, so how \
         long is not known"
    );
    assert!(
        h.events().iter().all(|e| e.kind != "associate"),
        "the link after the pause is a first sighting: {:?}",
        h.events()
    );
}
