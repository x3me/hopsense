//! This machine refusing every probe to the internet while its router
//! answers: a firewall that filters by app, with a rule for internet
//! destinations and none for the LAN. A refused send records no sample
//! (design/blocked-and-no-network.md), so the internet leg has none and
//! there is no Response; an index built from Speed and Reliability alone
//! would be a figure about a connection nobody measured, the shape 0.1.75
//! withheld for no route (design/blocked-and-no-network.md, *Amended
//! 2026-11-08*).

use super::*;

/// What a firewall that filters by app says when it refuses a send.
const FIREWALL: &str = "Operation not permitted (os error 1)";

/// An enrolled machine watched for an hour on its network, with three
/// passed speed checks: everything an index is built from but Response.
fn measured_for_an_hour() -> Harness {
    let mut h = harness(true);
    h.run_calm_for(3700.0, 2.0, replies);
    let net = h.d.network().unwrap().fingerprint;
    for i in 0..3 {
        h.d.store
            .put_test(&recorded_check(
                h.now() as i64 - 3000 + i * 900,
                &net,
                240.0,
                60.0,
            ))
            .unwrap();
    }
    h.run_for(5.0, replies);
    let snap = h.shared.snapshot();
    assert!(snap.speed.scored, "three checks set Speed");
    assert!(
        snap.reliability.is_some(),
        "an hour watched sets Reliability"
    );
    assert!(snap.index.is_some(), "measuring: an index");
    h
}

/// The keys of the internet instruments the bench has seated.
fn seated(h: &Harness) -> Vec<String> {
    h.d.seated_keys()
}

fn words() -> &'static crate::tray::verdict::Sentences {
    &crate::tray::verdict::spec().sentences
}

/// A firewall that filters by app refuses every probe to the internet and
/// lets the router's through. The index was 0.92 × Speed + 0.08 ×
/// Reliability and the tray said "Your connection is fine · 93".
#[test]
fn every_internet_probe_refused_while_the_router_answers_states_no_index() {
    let mut h = measured_for_an_hour();
    h.run_refusing_but(150.0, FIREWALL, &["local"]);
    let snap = h.shared.snapshot();
    assert_eq!(snap.state, "ok", "no outage: nothing was lost");
    assert_eq!(snap.router_blocked, None, "the router answers");
    assert_eq!(
        snap.index, None,
        "Speed and Reliability alone are not an index"
    );
    assert!(
        snap.reliability.is_some(),
        "Reliability stands: the router answered"
    );
    let sentence = crate::tray::experience_sentence(&snap);
    assert!(!sentence.starts_with(&words().healthy), "{sentence}");
    assert_ne!(
        sentence,
        words().unknown,
        "not measuring: the firewall stands"
    );
    assert_eq!(sentence, words().internet_blocked);
    assert_eq!(snap.internet_blocked.as_deref(), Some(FIREWALL));
    // It reaches `live.json`'s tray block, which the panel and the
    // assistant read.
    h.d.last_live = 0.0;
    h.run_refusing_but(0.5, FIREWALL, &["local"]);
    let live = live_json(&h);
    assert_eq!(
        live["tray"]["internet_blocked"], FIREWALL,
        "{}",
        live["tray"]
    );
    assert_eq!(
        live["tray"]["verdict_long"],
        words().internet_blocked.as_str()
    );
    assert_eq!(live["tray"]["index"], serde_json::Value::Null);
    // The minute row carries the refusals, as the sink reads them.
    let line = h.minute_lines().last().cloned().expect("a minute");
    let row: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert!(
        row["blocked"]
            .as_array()
            .is_some_and(|b| b.iter().any(|e| e["leg"] == "internet")),
        "{line}"
    );
    assert_eq!(row["internet"]["count"].as_u64().unwrap_or(0), 0, "{line}");
    // The firewall lets the probes out again: an index as before.
    h.transmit_all();
    h.run_for(90.0, replies);
    let snap = h.shared.snapshot();
    assert_eq!(snap.internet_blocked, None);
    assert!(snap.index.is_some(), "measured again: {snap:?}");
}

/// Refused in an unreachable's words, the refusal is this machine's only
/// with the router answering since it began; it is, so it is said. The
/// index is withheld either way: the internet leg has no sample.
#[test]
fn refused_as_unreachable_with_the_router_answering_is_said_too() {
    let mut h = measured_for_an_hour();
    h.run_refusing_but(40.0, "No route to host (os error 65)", &["local"]);
    let snap = h.shared.snapshot();
    assert_eq!(snap.index, None);
    assert_eq!(
        snap.internet_blocked.as_deref(),
        Some("No route to host (os error 65)")
    );
}

/// One seated instrument refused while another answers: the internet leg
/// is measured, and the index stands, as before.
#[test]
fn one_internet_instrument_refused_while_another_answers_keeps_the_index() {
    let mut h = measured_for_an_hour();
    let seats = seated(&h);
    assert!(seats.len() >= 2, "{seats:?}");
    h.run_refusing_but(130.0, FIREWALL, &["local", seats[0].as_str()]);
    let snap = h.shared.snapshot();
    assert_eq!(snap.internet_blocked, None);
    assert!(snap.index.is_some(), "the leg is measured: {snap:?}");
    assert!(
        crate::tray::experience_sentence(&snap).starts_with(&words().healthy),
        "{}",
        crate::tray::experience_sentence(&snap)
    );
}

/// Every internet probe lost and none refused is the internet's outage,
/// with its own words, as before: not this case.
#[test]
fn every_internet_probe_lost_and_none_refused_is_still_an_outage() {
    let mut h = measured_for_an_hour();
    h.run_for(90.0, internet_lost);
    let snap = h.shared.snapshot();
    assert_eq!(snap.state, "wan-down");
    assert_eq!(snap.internet_blocked, None);
    assert_eq!(snap.index, None);
    assert_eq!(
        crate::tray::verdict::case_of(&snap),
        crate::tray::verdict::Case::WanOutage
    );
}

/// The router refused while the internet answers keeps today's handling:
/// its own words and advice, and nothing about the internet.
#[test]
fn a_refused_router_keeps_its_own_words() {
    let mut h = measured_for_an_hour();
    h.run_refusing_but(
        40.0,
        FIREWALL,
        &["icmp-anchor", "tcp-anchor", "tcp-cf", "tcp-google"],
    );
    let snap = h.shared.snapshot();
    assert_eq!(snap.router_blocked.as_deref(), Some(FIREWALL));
    assert_eq!(snap.internet_blocked, None);
    assert_eq!(snap.index, None);
    assert_eq!(
        crate::tray::experience_line(&snap),
        crate::tray::router_refused_line(cfg!(target_os = "macos"))
    );
}

/// No route keeps today's `no-route`: "No network", and nothing about a
/// firewall, though the router stays on the link and its echoes go out.
#[test]
fn no_route_is_still_no_network_and_names_no_firewall() {
    let mut h = measured_for_an_hour();
    h.net.drop_route();
    h.run_refusing_but(40.0, "Network is unreachable (os error 101)", &["local"]);
    let snap = h.shared.snapshot();
    assert_eq!(snap.state, "no-route");
    assert_eq!(snap.internet_blocked, None, "no route is not a firewall");
    assert_eq!(snap.index, None);
    assert_eq!(
        crate::tray::verdict::case_of(&snap),
        crate::tray::verdict::Case::NoNetwork
    );
}

/// The firewall standing for twenty minutes raises no quality alert: it is
/// no fault of the Wi-Fi, the line or the names. What is said is the block
/// itself, once (2026-11-13, `tests/blocked_notice.rs`).
#[test]
fn an_internet_this_computer_refuses_raises_no_quality_alert() {
    let mut h = measured_for_an_hour();
    let before = h.d.notifications.len();
    h.run_refusing_but(1200.0, FIREWALL, &["local"]);
    assert_eq!(
        h.shared.snapshot().internet_blocked.as_deref(),
        Some(FIREWALL)
    );
    let block = crate::tray::internet_refused_notice().0;
    assert_eq!(h.notifier.titles(), [block], "{:?}", h.notifier.titles());
    assert_eq!(
        h.d.notifications.len(),
        before + 1,
        "{:?}",
        h.d.notifications
    );
}

/// Refused as unreachable with nothing on this side answering (a router
/// that answers no ping): nothing says the machine is the one refusing, so
/// no firewall is named; the internet leg still has no sample, so there is
/// still no index.
#[test]
fn refused_as_unreachable_with_nothing_answering_names_no_firewall_and_states_no_index() {
    let mut h = measured_for_an_hour();
    let reason = "No route to host (os error 65)";
    for _ in 0..80 {
        h.clock.advance(TICK_S);
        let t = h.now();
        for (key, _, c) in h.probes() {
            if key != "local" {
                c.refused(t, reason);
            }
        }
        h.d.tick(t);
    }
    let snap = h.shared.snapshot();
    assert_eq!(snap.router_blocked, None);
    assert_eq!(snap.internet_blocked, None, "no firewall is named");
    assert_eq!(snap.index, None, "and no index stated");
}
