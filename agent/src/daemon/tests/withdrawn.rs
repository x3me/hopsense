//! A row withdrawn because its leg went unsampled while the agent ran
//! says why, and ends as every withdrawn row does, so whoever reads it
//! (the store, the MCP, the reports, the sink) knows its end was not seen.
//! The timing is the withdrawal's own: where the row ends, what is
//! announced and what Reliability charges do not move with the words.

use super::*;

/// What every withdrawn row's detail ends with, written out: the rows
/// already stored end with these words.
const TAIL: &str = ", so when it ended is not known";

fn outages_on(h: &Harness, on: &str) -> Vec<hopsense_core::store::Event> {
    h.connection_events()
        .into_iter()
        .filter(|e| e.kind == "outage" && e.leg == on)
        .collect()
}

/// The one row on `on`, which must say its end was not seen, and must not
/// say the agent stopped: in every case here the loop ran every half second.
fn the_withdrawn_row(h: &Harness, on: &str) -> hopsense_core::store::Event {
    assert!(
        h.away_events().is_empty(),
        "no seam: the loop never stopped"
    );
    let rows = outages_on(h, on);
    assert_eq!(rows.len(), 1, "{rows:?}");
    let row = rows.into_iter().next().unwrap();
    assert!(row.detail.ends_with(TAIL), "its end was not seen: {row:?}");
    assert!(leg::end_unseen(&row.detail), "{row:?}");
    assert!(
        !row.detail.contains("the agent stopped measuring"),
        "the agent measured every second: {row:?}"
    );
    row
}

/// The router stops answering, its outage opens, and then the route goes
/// and every send is refused as unreachable (a mesh moving the laptop off
/// its node with the Wi-Fi gone, a cable pulled): the router's leg is
/// unknown and its row is withdrawn where it was last sampled. The loop ran
/// every half second throughout, so the row must not say the agent stopped.
#[test]
fn a_router_outage_whose_sends_are_refused_does_not_say_the_agent_stopped() {
    let mut h = harness(false);
    h.run_for(30.0, replies);
    h.run_for(10.0, |_| None);
    assert_eq!(h.d.state(), "local-down");
    let last_sampled = h.now();
    h.run_refusing(60.0, "Network is unreachable (os error 101)");
    let row = the_withdrawn_row(&h, "local");
    assert_eq!(
        row.detail,
        format!("{}{}", LOCAL.outage_detail, leg::ENDED_REFUSED)
    );
    // Where it ends is the withdrawal's, exactly as before the words named
    // a reason: the last sampled moment (1000080 here, before and after).
    assert_eq!(row.ts, 1_000_070);
    assert_eq!(row.ended_ts, Some(1_000_080));
    assert!(row.ended_ts.unwrap() as f64 <= last_sampled + 1.0);
    assert!(
        h.d.notifications
            .iter()
            .all(|n| n.summary != LOCAL.recovered.0),
        "nothing was seen to recover"
    );
}

/// An internet outage open, then the router stops answering as well: the
/// internet side is no longer judged (nothing past an unanswering router
/// can be told apart from it), and its row is withdrawn where the internet
/// was last judged, saying the router went too.
#[test]
fn an_internet_outage_the_routers_own_outage_took_over_says_so() {
    let mut h = harness(false);
    h.run_for(10.0, replies);
    h.run_for(8.0, internet_lost);
    assert_eq!(h.d.state(), "wan-down");
    let judged_until = h.now();
    h.run_for(20.0, |_| None);
    assert_eq!(h.d.state(), "local-down");
    let row = the_withdrawn_row(&h, "wan");
    assert_eq!(
        row.detail,
        format!("{}{}", leg::WAN.outage_detail, leg::ENDED_ROUTER_SILENT)
    );
    assert_eq!(row.ended_ts, Some(1_000_058), "as before the words changed");
    assert!(row.ended_ts.unwrap() as f64 <= judged_until + 1.0);
    // The router's own outage is watched and open, as it was.
    let local = outages_on(&h, "local");
    assert_eq!(local.len(), 1, "{local:?}");
    assert!(local[0].ended_ts.is_none(), "{local:?}");
    assert!(
        h.d.notifications
            .iter()
            .all(|n| n.summary != leg::WAN.recovered.0),
        "nothing past the router was seen to recover"
    );
}

/// An internet outage open, then this machine refuses the probe to its
/// router (a permission taken away, say) while the internet stays dead:
/// the internet side stands down for want of a router leg, and its row
/// says why.
#[test]
fn an_internet_outage_unjudged_because_the_router_probe_was_refused_says_so() {
    let mut h = harness(false);
    h.run_for(10.0, replies);
    h.run_for(8.0, internet_lost);
    assert_eq!(h.d.state(), "wan-down");
    h.refuse("local");
    h.run_for_except(15.0, "local", |_| None);
    let row = the_withdrawn_row(&h, "wan");
    assert_eq!(
        row.detail,
        format!("{}{}", leg::WAN.outage_detail, leg::ENDED_REFUSED)
    );
}

/// The router answers and every internet instrument's sends are refused
/// (a firewall on the machine, a VPN's kill switch): the internet side has
/// nothing readable, and its open row says this computer could not send.
#[test]
fn an_internet_outage_whose_sends_are_refused_says_so() {
    let mut h = harness(false);
    h.run_for(10.0, replies);
    h.run_for(8.0, internet_lost);
    assert_eq!(h.d.state(), "wan-down");
    h.run_refusing_but(30.0, "Permission denied (os error 13)", &["local"]);
    let row = the_withdrawn_row(&h, "wan");
    assert_eq!(
        row.detail,
        format!("{}{}", leg::WAN.outage_detail, leg::ENDED_REFUSED)
    );
}

/// The router's probe produces nothing at all while the loop runs (its
/// thread stalled; nothing refused, nothing lost): the row cannot say a
/// send was refused, and it does not say the agent stopped either.
#[test]
fn a_router_outage_whose_probe_went_silent_says_its_probes_stopped_reporting() {
    let mut h = harness(false);
    h.run_for(30.0, replies);
    h.run_for(10.0, |_| None);
    assert_eq!(h.d.state(), "local-down");
    h.run_for_except(30.0, "local", |_| None);
    let row = the_withdrawn_row(&h, "local");
    assert_eq!(
        row.detail,
        format!("{}{}", LOCAL.outage_detail, leg::ENDED_UNPROBED)
    );
    assert_eq!(row.ended_ts, Some(1_000_086), "as before the words changed");
}

/// A row open at a seam keeps today's sentence, word for word: the agent
/// did stop watching (a pause, here).
#[test]
fn a_row_open_at_a_seam_still_says_the_agent_stopped_measuring() {
    let mut h = harness(false);
    h.run_for(5.0, replies);
    h.run_for(8.0, |_| None);
    assert_eq!(h.d.state(), "local-down");
    h.shared.pause_for(h.now(), 600.0);
    h.run_blank(600.0);
    h.shared.resume();
    h.run_for(10.0, replies);
    let rows = outages_on(&h, "local");
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(
        rows[0].detail,
        "router unreachable · the agent stopped measuring while this was open, so when it \
         ended is not known"
    );
    assert_eq!(
        rows[0].detail,
        format!("{}{}", LOCAL.outage_detail, leg::ENDED_UNKNOWN)
    );
}

/// The nearest case that must keep its answer: a router outage watched to
/// its end closes on the reply, with its own words and no tail.
#[test]
fn a_router_outage_watched_to_its_end_says_nothing_about_an_unseen_end() {
    let mut h = harness(false);
    h.run_for(30.0, replies);
    h.run_for(10.0, |_| None);
    h.run_for(10.0, replies);
    let rows = outages_on(&h, "local");
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].detail, LOCAL.outage_detail);
    assert!(!leg::end_unseen(&rows[0].detail));
    assert!(rows[0].ended_ts.is_some());
}
