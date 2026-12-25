//! A computer off Wi-Fi whose default route goes: a cable pulled, a switch
//! or a dock unplugged. With no route every probe is refused, so there are
//! no samples, no minute rows and no event: afterwards the stretch was a
//! hole that nothing explained, on the page and in the agent's own history
//! (design/blocked-and-no-network.md, *What changed* item 3, promised "the
//! link's own Disconnected event", which exists only for Wi-Fi). The
//! `no-route` interval says it, on no leg, charged to nothing.

use super::*;

/// What a Linux kernel says to a send with no route.
const UNREACHABLE: &str = "Network is unreachable (os error 101)";

fn no_route_events(h: &Harness) -> Vec<hopsense_core::store::Event> {
    h.events()
        .into_iter()
        .filter(|e| e.kind == NO_ROUTE_KIND)
        .collect()
}

/// The machine's route as the fake holds it now, to put back later: the
/// same route is the same network, so nothing is rebuilt.
fn route_of(h: &Harness) -> Option<hopsense_core::platform::Route> {
    h.net.route.borrow().clone()
}

/// The cable comes out for ten minutes and goes back in: one event covers
/// the stretch, from the tick the route was seen gone to the tick it was
/// seen back.
#[test]
fn a_cable_pulled_for_ten_minutes_leaves_an_event_covering_the_stretch() {
    let mut h = served_harness();
    h.run_for(30.0, replies);
    let route = route_of(&h);
    h.net.drop_route();
    let gone = h.now();
    h.run_refusing(600.0, UNREACHABLE);
    assert_eq!(h.d.state(), "no-route", "the tray's No network");
    *h.net.route.borrow_mut() = route;
    h.transmit_all();
    let back = h.now();
    h.run_for(30.0, replies);

    let rows = no_route_events(&h);
    assert_eq!(rows.len(), 1, "{:?}", h.events());
    let row = &rows[0];
    assert!(
        (gone as i64..=gone as i64 + 1).contains(&row.ts),
        "dated where the route was seen gone: {} vs {gone}",
        row.ts
    );
    let ended = row.ended_ts.expect("closed when the route came back");
    assert!(
        (back as i64..=back as i64 + 1).contains(&ended),
        "closed where the route was seen back: {ended} vs {back}"
    );
    assert_eq!(row.leg, "", "on no leg");
    assert_eq!(row.severity, "warn");
    assert!(
        !hopsense_core::leg::end_unseen(&row.detail),
        "its end was seen: {}",
        row.detail
    );
}

/// The interval reaches the sink once it has closed, on no leg, with the
/// agent's detail: the sink words the row itself.
#[test]
fn a_cable_pulled_reaches_the_sink_as_one_record_on_no_leg() {
    let mut h = served_harness();
    h.run_for(30.0, replies);
    let route = route_of(&h);
    h.net.drop_route();
    h.run_refusing(120.0, UNREACHABLE);
    *h.net.route.borrow_mut() = route;
    h.transmit_all();
    h.run_for(90.0, replies);
    let lines: Vec<String> = h
        .uploaded_lines()
        .into_iter()
        .filter(|l| l.contains(r#""kind":"no-route""#))
        .collect();
    assert_eq!(lines.len(), 1, "{lines:?}");
    let rec: serde_json::Value = serde_json::from_str(&lines[0]).unwrap();
    assert_eq!(rec["type"], "event");
    assert!(rec.get("leg").is_none(), "{}", lines[0]);
    assert_eq!(rec["severity"], "warn");
    assert_eq!(rec["detail"], NO_ROUTE_DETAIL);
    assert!(rec["ended_ts"].as_i64().unwrap() > rec["ts"].as_i64().unwrap());
}

/// A route gone for less than the outage watch's "long enough to say" is a
/// flap: nothing opens.
#[test]
fn a_route_gone_for_under_four_seconds_opens_nothing() {
    let mut h = served_harness();
    h.run_for(30.0, replies);
    let route = route_of(&h);
    h.net.drop_route();
    h.run_refusing(hopsense_core::leg::OUTAGE_AFTER_S - 1.0, UNREACHABLE);
    *h.net.route.borrow_mut() = route;
    h.transmit_all();
    h.run_for(30.0, replies);
    assert!(no_route_events(&h).is_empty(), "{:?}", h.events());
}

/// On Wi-Fi the link's own events say it: the Wi-Fi switched off is a
/// `disassociate`, and a route withdrawn under an associated Wi-Fi is the
/// router's outage (design/blocked-and-no-network.md). No second row.
#[test]
fn on_wifi_a_lost_route_opens_no_second_row() {
    // The Wi-Fi gone with the route.
    let mut h = served_harness();
    h.net.set_route("wlan0", "10.0.0.1", "aa:bb:cc:dd:ee:02");
    h.net.set_link(Some(wifi_link("02:00:00:00:00:01", 400.0)));
    h.run_for(30.0, replies);
    h.net.drop_route();
    h.net.set_link(None);
    h.run_refusing(600.0, UNREACHABLE);
    assert_eq!(h.d.state(), "no-route");
    assert!(no_route_events(&h).is_empty(), "{:?}", h.events());

    // The route withdrawn with the Wi-Fi still associated.
    let mut h = served_harness();
    h.net.set_route("wlan0", "10.0.0.1", "aa:bb:cc:dd:ee:02");
    h.net.set_link(Some(wifi_link("02:00:00:00:00:01", 400.0)));
    h.run_for(30.0, replies);
    h.net.drop_route();
    h.run_refusing(600.0, "No route to host (os error 65)");
    assert!(no_route_events(&h).is_empty(), "{:?}", h.events());
    assert!(
        h.events()
            .iter()
            .any(|e| e.kind == "outage" && e.leg == "local"),
        "the router's outage is the record: {:?}",
        h.events()
    );
}

/// A run that started with no route knows no link: it cannot tell a cable
/// out from the Wi-Fi off, and says nothing.
#[test]
fn a_run_started_without_a_route_opens_nothing() {
    let mut h = harness_with(true, T0, |_| {});
    *h.net.route.borrow_mut() = None;
    h.d.start();
    h.run_blank(600.0);
    assert_eq!(h.d.state(), "no-route");
    assert!(no_route_events(&h).is_empty(), "{:?}", h.events());
}

/// The machine sleeps with the cable out and wakes with it still out: the
/// row ends where watching did and says its end was not seen; the next one
/// opens only once the wake window is over, and none overlaps the away.
#[test]
fn a_sleep_with_the_cable_out_ends_the_row_unseen_and_the_next_opens_after_the_wake_window() {
    let mut h = served_harness();
    h.run_for(30.0, replies);
    let route = route_of(&h);
    h.net.drop_route();
    h.run_refusing(60.0, UNREACHABLE);
    let slept = h.now();
    h.away_for(away::AWAY_AFTER_S + 600.0);
    let woke = h.now();
    h.run_refusing(away::WAKE_SUPPRESS_S + 30.0, UNREACHABLE);
    *h.net.route.borrow_mut() = route;
    h.transmit_all();
    let back = h.now();
    h.run_for(30.0, replies);

    let rows = no_route_events(&h);
    assert_eq!(rows.len(), 2, "{rows:?}");
    // Newest first.
    let (after, before) = (&rows[0], &rows[1]);
    let ended = before.ended_ts.expect("closed at the seam");
    assert!(ended <= slept as i64, "{ended} after {slept}");
    assert!(
        hopsense_core::leg::end_unseen(&before.detail),
        "{}",
        before.detail
    );
    assert_eq!(
        before.detail,
        format!("{NO_ROUTE_DETAIL}{}", hopsense_core::leg::ENDED_UNKNOWN)
    );
    assert!(
        after.ts >= (woke + away::WAKE_SUPPRESS_S) as i64 - 1,
        "never dated inside the wake window: {} vs {woke}",
        after.ts
    );
    assert!(
        (back as i64..=back as i64 + 1).contains(&after.ended_ts.unwrap()),
        "seen back"
    );
    assert!(!hopsense_core::leg::end_unseen(&after.detail));
    let aways = h.away_events();
    assert_eq!(aways.len(), 1, "{aways:?}");
    let a = &aways[0];
    assert!(ended <= a.ts, "the first row ends before the away begins");
    assert!(
        after.ts >= a.ended_ts.unwrap(),
        "the second begins after it ends"
    );
}

/// A pause stops the watching: the row ends where it began and says so.
#[test]
fn a_pause_with_the_cable_out_ends_the_row_unseen() {
    let mut h = served_harness();
    h.run_for(30.0, replies);
    h.net.drop_route();
    h.run_refusing(60.0, UNREACHABLE);
    let paused = h.now();
    h.shared.pause_for(paused, 600.0);
    h.run_blank(30.0);
    let rows = no_route_events(&h);
    assert_eq!(rows.len(), 1, "{rows:?}");
    let ended = rows[0].ended_ts.expect("closed at the pause");
    assert!(
        (paused as i64..=paused as i64 + 1).contains(&ended),
        "{ended} vs {paused}"
    );
    assert!(hopsense_core::leg::end_unseen(&rows[0].detail));
}

/// The cable out and the machine moved to Wi-Fi: the row closes when the
/// new route appears, as for the same network coming back.
#[test]
fn a_route_back_on_another_network_closes_the_row() {
    let mut h = served_harness();
    h.run_for(30.0, replies);
    h.net.drop_route();
    h.run_refusing(60.0, UNREACHABLE);
    h.net.set_route("wlan0", "10.0.0.1", "aa:bb:cc:dd:ee:02");
    h.net.set_link(Some(wifi_link("02:00:00:00:00:01", 400.0)));
    let back = h.now();
    h.run_for(30.0, replies);
    let rows = no_route_events(&h);
    assert_eq!(rows.len(), 1, "{rows:?}");
    let ended = rows[0].ended_ts.expect("closed on the new route");
    assert!(
        (back as i64..=back as i64 + 1).contains(&ended),
        "{ended} vs {back}"
    );
    assert!(!hopsense_core::leg::end_unseen(&rows[0].detail));
}

/// It explains a gap and charges nothing: no outage, nothing in
/// Reliability's figures, no alert.
#[test]
fn a_cable_pulled_charges_nothing() {
    let mut h = served_harness();
    h.run_for(30.0, replies);
    let route = route_of(&h);
    h.net.drop_route();
    h.run_refusing(600.0, UNREACHABLE);
    *h.net.route.borrow_mut() = route;
    h.transmit_all();
    h.run_for(120.0, replies);
    assert_eq!(no_route_events(&h).len(), 1);
    assert!(
        h.connection_events().is_empty(),
        "{:?}",
        h.connection_events()
    );
    let rel = h.d.store.reliability(h.now()).unwrap();
    assert_eq!(rel.stats.outages, 0, "{:?}", rel.stats);
    assert_eq!(rel.stats.disruptions, 0, "{:?}", rel.stats);
    assert_eq!(rel.stats.outage_fraction, 0.0);
    assert!(h.notifier.titles().is_empty(), "{:?}", h.notifier.titles());
}

/// A sink that does not know the kind rejects that one record with reason
/// `kind`; the agent drops it and goes on, never retrying it or holding the
/// lines behind it.
#[test]
fn a_no_route_record_an_older_sink_rejects_is_dropped_and_the_rest_go() {
    let line = serde_json::to_string(&hopsense_core::wire::EventRecord::new(
        NO_ROUTE_KIND,
        "",
        TS - 600,
        Some(TS - 10),
        "warn",
        NO_ROUTE_DETAIL,
    ))
    .unwrap();
    let mut h = harness_with(true, T0, |s| {
        s.queue_push(TS - 600, &line).unwrap();
        s.queue_push(TS, "after").unwrap();
    });
    let mut resp = FakeSink::accepted(1);
    resp.rejected = vec![hopsense_core::wire::RejectedLine {
        line: 1,
        error: "kind".into(),
    }];
    h.sink.push(Ok(resp));
    h.d.start();
    h.run_for(0.5, replies);
    let first = h.sink.requests()[0].lines.clone();
    assert!(first.contains(&line), "{first:?}");
    assert!(first.iter().any(|l| l == "after"), "held back: {first:?}");
    h.run_for(180.0, replies);
    let resent: Vec<String> = h
        .sink
        .requests()
        .iter()
        .skip(1)
        .flat_map(|r| r.lines.clone())
        .collect();
    assert!(!resent.contains(&line), "retried: {resent:?}");
}

/// A row a previous run left open ends where that run was last alive, as
/// the other intervals do, and says its end was not seen.
#[test]
fn a_row_a_previous_run_left_open_ends_where_it_was_last_alive() {
    let h = harness_with(false, T0, |s| {
        s.open_event(TS - 600, NO_ROUTE_KIND, "warn", "", NO_ROUTE_DETAIL)
            .unwrap();
        s.meta_set(META_LAST_ALIVE, &(TS - 100).to_string())
            .unwrap();
    });
    let rows = no_route_events(&h);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].ended_ts, Some(TS - 100));
    assert!(hopsense_core::leg::end_unseen(&rows[0].detail));
}

/// The wire's conformance fixture carries the agent's own detail, so the
/// sink is checked against the words the agent sends.
#[test]
fn the_conformance_fixture_carries_the_agents_detail() {
    let fixture = include_str!("../../../../spec/conformance/records.ndjson");
    let details: Vec<String> = fixture
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .filter(|r| r["kind"] == NO_ROUTE_KIND)
        .filter_map(|r| r["detail"].as_str().map(str::to_string))
        .collect();
    assert_eq!(
        details,
        [
            NO_ROUTE_DETAIL.to_string(),
            format!("{NO_ROUTE_DETAIL}{}", hopsense_core::leg::ENDED_UNKNOWN)
        ]
    );
}
