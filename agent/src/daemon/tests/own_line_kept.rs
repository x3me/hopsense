//! The line this computer's traffic is compared with, through a transfer
//! that outlasts it (design/own-traffic.md,
//! design/speed-check.md): no scheduled check runs
//! over this computer's own traffic, so during a long backup no newer
//! check replaces the last one and it goes stale. The own-traffic rule
//! keeps that line while the computer has been busy without a break since
//! before it went stale and a check was put off for it; Speed never counts
//! it. And, below, the Lag the tray judges the near leg's loss against.

use super::*;
use crate::own_traffic::Level;
use crate::tray::verdict::{Case, case_of};

/// The line queued behind this computer's own download: 4 ms to the
/// router, 150 to the internet.
fn queued(key: &str) -> Option<f64> {
    Some(match key {
        "local" => 4.0,
        "pair" => 146.0,
        _ => 150.0,
    })
}

/// This computer moving 20 MB/s down (160 Mbps, 80 % of the fake check's
/// 200 Mbps line) for `seconds`, with the line queued behind it.
fn transfer(h: &mut Harness, seconds: f64) {
    for _ in 0..(seconds / TICK_S).round() as usize {
        h.net.add_bytes(10_000_000, 50_000);
        h.run_for(TICK_S, queued);
    }
}

/// The same transfer until the clock reads `at`.
fn transfer_until(h: &mut Harness, at: f64) {
    let seconds = at - h.now();
    transfer(h, seconds);
}

/// The first check, on a quiet machine: when it ran.
fn first_check(h: &mut Harness) -> f64 {
    h.run_for(CONTENT_AFTER_NETWORK_CHANGE_S + 30.0, replies);
    assert_eq!(h.content.count(), 1, "the first check ran");
    h.d.content.last_test
}

/// What the tray is told now.
fn published(h: &Harness) -> crate::control::Snapshot {
    let live = h.d.compose_live(h.now());
    h.d.publish_snapshot(&live);
    h.shared.snapshot()
}

/// A backup running for three and a half hours after the last check: the
/// checks it put off every half hour never ran, and the one from before it
/// is past Speed's three hours. The slowdown is still this computer's own,
/// said as such, never a hop's.
#[test]
fn a_transfer_that_outlasts_its_speed_check_is_still_this_computers_traffic() {
    let mut h = harness(false);
    let check = first_check(&mut h);
    transfer(&mut h, 2.5 * 3600.0);
    let s = published(&h);
    assert_eq!(case_of(&s), Case::Busy, "while the check is fresh");

    let stale_at = check + hopsense_core::score::SPEED_FRESH_S;
    transfer_until(&mut h, stale_at + 1800.0);
    assert!(h.now() - check >= 3.5 * 3600.0 - 1.0, "{}", h.now() - check);
    assert_eq!(h.content.count(), 1, "no check ran over the transfer");
    let s = published(&h);
    let own = s.own.expect("a reading");
    assert_eq!(own.level, Level::Most, "{own:?}");
    assert_eq!(own.line_down_mbps, Some(200.0));
    assert_eq!(own.line_at, Some(check.floor()), "the check before it");
    assert!(own.most_sustained(h.now()));
    assert_eq!(case_of(&s), Case::Busy, "{s:?}");
    // The kept line is the own-traffic rule's only: Speed counts no check
    // older than its three hours.
    assert_eq!(s.speed.score, None);
    assert!(!s.speed.scored);
}

/// When the transfer ends the kept line lapses as soon as the machine is
/// quiet (the deferral's own `CONTENT_QUIET_S`), and the next check runs
/// when it is due, as before.
#[test]
fn the_kept_line_lapses_when_the_transfer_ends() {
    let mut h = harness(false);
    let check = first_check(&mut h);
    transfer_until(&mut h, check + 3.25 * 3600.0);
    assert_eq!(
        h.d.own.expect("a reading").line_down_mbps,
        Some(200.0),
        "kept"
    );
    // The load tag's three-second window and a publication late.
    h.run_for(CONTENT_QUIET_S + 6.0, replies);
    let own = h.d.own.expect("a reading");
    assert_eq!(own.level, Level::Quiet);
    assert_eq!(own.line_down_mbps, None, "the stale check lapsed: {own:?}");
    assert_eq!(own.line_at, None);
    // The next check is scheduled as before: the deferral gave up at
    // half-hour steps, so it is due an hour after the last give-up.
    let due = h.d.content.last_test + 3600.0;
    assert!(due > h.now(), "not due yet");
    h.run_for(due - h.now() + 60.0, replies);
    assert_eq!(h.content.count(), 2, "the next check ran when due");
    let own = h.d.own.expect("a reading");
    assert_eq!(own.line_at.map(|t| t >= due.floor()), Some(true), "{own:?}");
}

/// A hole in watching inside the transfer is a break: the stretch that
/// follows began after the check went stale, so it keeps nothing, and the
/// rising delay is not said to be this computer's.
#[test]
fn a_hole_in_the_transfer_ends_the_kept_line() {
    let mut h = harness(false);
    let check = first_check(&mut h);
    transfer_until(&mut h, check + 3.0 * 3600.0 + 300.0);
    assert_eq!(h.d.own.unwrap().line_down_mbps, Some(200.0), "kept");
    // Twenty seconds unwatched, shorter than the deferral's quiet time, so
    // only the hole itself can end the stretch (a longer one also reads as
    // the machine gone quiet).
    h.clock.advance(20.0);
    transfer(&mut h, 20.0 * 60.0);
    let s = published(&h);
    let own = s.own.expect("a reading");
    assert_eq!(own.level, Level::Busy, "no line, only the figure: {own:?}");
    assert_eq!(own.line_down_mbps, None);
    assert_ne!(case_of(&s), Case::Busy);
}

/// A pause inside the transfer is a break too: nothing is looked at while
/// it lasts, even with the bytes still moving, so the stretch after it
/// began once the check was stale and keeps nothing.
#[test]
fn a_pause_in_the_transfer_ends_the_kept_line() {
    let mut h = harness(false);
    let check = first_check(&mut h);
    transfer_until(&mut h, check + 3.0 * 3600.0 + 300.0);
    assert_eq!(h.d.own.unwrap().line_down_mbps, Some(200.0), "kept");
    h.shared.pause_for(h.now(), 10.0);
    transfer(&mut h, 15.0);
    h.shared.resume();
    transfer(&mut h, 20.0 * 60.0);
    let own = h.d.own.expect("a reading");
    assert_eq!(own.line_down_mbps, None, "{own:?}");
}

// ------------------------------------------- the Lag the tray reads

/// The tray decides whether the near leg's loss is most of the Lag from
/// the Lag the index was scored from, taken apart: before the first minute
/// the live window's, then the flushed minute's (`scored_from`), never a
/// second fold of other figures.
#[test]
fn the_tray_reads_the_lag_the_index_was_scored_from() {
    let mut h = harness(false);
    h.run_for(20.0, replies);
    let live = h.d.compose_live(h.now());
    h.d.publish_snapshot(&live);
    let from = live.scored_from.as_ref().expect("scored from");
    assert_eq!(from.window_s, LIVE_STATS_WINDOW_S);
    let parts = h.shared.snapshot().scored_lag_parts.expect("parts");
    assert_eq!(Some(parts), score::lag_parts(&from.internet));
    assert_eq!(
        Some(score::responsiveness(Some(parts.lag))),
        h.shared.snapshot().responsiveness
    );
    h.run_for(90.0, |k| if k == "local" { Some(4.0) } else { Some(30.0) });
    let live = h.d.compose_live(h.now());
    h.d.publish_snapshot(&live);
    let from = live.scored_from.as_ref().expect("scored from");
    assert_eq!(from.window_s, MINUTE_STATS_WINDOW_S, "a flushed minute");
    assert_eq!(
        h.shared.snapshot().scored_lag_parts,
        score::lag_parts(&from.internet)
    );
}
