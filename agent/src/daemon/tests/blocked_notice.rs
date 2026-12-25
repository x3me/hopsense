//! This computer blocking the probes, said once on the desktop
//! (design/blocked-and-no-network.md, section 4; the rule is
//! `crate::blocked_notice`). The tray and the panel say a block while it
//! lasts; until 2026-11-13 nothing reached the desktop, and the router's
//! notice went only into `live.json`'s list, written before the agent
//! could show a notification.

use super::*;
use crate::blocked_notice::{BLOCKED_AFTER_S, Block, BlockWatch};

/// What a firewall that filters by app says when it refuses a send.
const FIREWALL: &str = "Operation not permitted (os error 1)";

fn notice(block: Block) -> (String, String) {
    let (title, body) = block.notice(cfg!(target_os = "macos"));
    (title.to_string(), body.to_string())
}

/// The router probe refused from now on, as a standing policy refuses it.
fn refuse_the_router(h: &Harness) {
    let p =
        h.d.local_probe
            .as_ref()
            .expect("a gateway probe was started");
    let t = h.clock.now();
    p.control().refused(t, FIREWALL);
    p.control().refused(t, FIREWALL);
    assert!(p.blocked().is_some());
}

#[test]
fn a_firewall_on_the_internet_probes_is_said_on_the_desktop_after_fifteen_minutes() {
    let mut h = harness(true);
    h.run_for(30.0, replies);
    h.run_refusing_but(BLOCKED_AFTER_S - 60.0, FIREWALL, &["local"]);
    assert_eq!(
        h.shared.snapshot().internet_blocked.as_deref(),
        Some(FIREWALL)
    );
    assert!(h.notifier.titles().is_empty(), "{:?}", h.notifier.titles());
    h.run_refusing_but(120.0, FIREWALL, &["local"]);
    assert_eq!(
        h.notifier.shown.borrow().as_slice(),
        [notice(Block::Internet)]
    );
    // In `live.json`'s list too, where an assistant reads it.
    let listed: Vec<&str> =
        h.d.notifications
            .iter()
            .map(|n| n.summary.as_str())
            .collect();
    assert_eq!(listed, [notice(Block::Internet).0.as_str()]);
    // While it stands it is not said again.
    h.run_refusing_but(1800.0, FIREWALL, &["local"]);
    assert_eq!(h.notifier.titles().len(), 1, "{:?}", h.notifier.titles());
}

/// The router's notice reaches the desktop under the same rule, in the
/// words it has had since 2026-09-18, and the list holds it once.
#[test]
fn a_refused_router_is_said_on_the_desktop_after_fifteen_minutes() {
    let mut h = harness(true);
    refuse_the_router(&h);
    h.run_for_except(BLOCKED_AFTER_S - 60.0, "local", replies);
    assert!(h.shared.snapshot().router_blocked.is_some());
    assert!(h.notifier.titles().is_empty(), "{:?}", h.notifier.titles());
    h.run_for_except(120.0, "local", replies);
    assert_eq!(
        h.notifier.shown.borrow().as_slice(),
        [notice(Block::Router)]
    );
    let listed: Vec<&str> =
        h.d.notifications
            .iter()
            .map(|n| n.summary.as_str())
            .collect();
    assert_eq!(listed, [notice(Block::Router).0.as_str()]);
    h.run_for_except(1800.0, "local", replies);
    assert_eq!(h.notifier.titles().len(), 1, "{:?}", h.notifier.titles());
}

/// A laptop closed ten minutes into a block has not watched it for
/// fifteen: the time starts again when it is opened.
#[test]
fn a_sleep_inside_the_fifteen_minutes_starts_them_again() {
    let mut h = harness(true);
    h.run_for(30.0, replies);
    h.run_refusing_but(600.0, FIREWALL, &["local"]);
    h.away_for(3600.0);
    h.run_refusing_but(BLOCKED_AFTER_S - 60.0, FIREWALL, &["local"]);
    assert!(h.notifier.titles().is_empty(), "{:?}", h.notifier.titles());
    h.run_refusing_but(120.0, FIREWALL, &["local"]);
    assert_eq!(h.notifier.titles(), [notice(Block::Internet).0]);
}

/// The same firewall the next morning is the same block: said once, and
/// what was said is in the store for the agent that starts after a restart.
#[test]
fn a_block_that_was_said_is_not_said_again_after_a_sleep_or_a_restart() {
    let mut h = harness(true);
    h.run_for(30.0, replies);
    h.run_refusing_but(BLOCKED_AFTER_S + 60.0, FIREWALL, &["local"]);
    assert_eq!(h.notifier.titles().len(), 1);
    h.away_for(16.0 * 3600.0);
    h.run_refusing_but(BLOCKED_AFTER_S + 60.0, FIREWALL, &["local"]);
    assert_eq!(h.notifier.titles().len(), 1, "{:?}", h.notifier.titles());
    // What a fresh agent reads from the same store.
    let mut fresh = BlockWatch::load(&h.d.store);
    let snapshot = h.shared.snapshot();
    assert_eq!(snapshot.internet_blocked.as_deref(), Some(FIREWALL));
    let network = h.d.network().map(|n| n.fingerprint);
    let mut t = h.now() + 3.0 * 86_400.0;
    for _ in 0..600 {
        t += 2.0;
        let seen = fresh.observe(t, &snapshot, network.as_deref());
        assert!(seen.show.is_empty(), "{seen:?}");
    }
}

/// Allowed, and measured again: an index as before, nothing said about
/// it, and a block back another week is a new one.
#[test]
fn a_block_that_is_lifted_and_comes_back_another_week_is_said_again() {
    let mut h = harness(true);
    h.run_for(30.0, replies);
    h.run_refusing_but(BLOCKED_AFTER_S + 60.0, FIREWALL, &["local"]);
    assert_eq!(h.notifier.titles().len(), 1);
    h.transmit_all();
    h.run_for(120.0, replies);
    assert_eq!(h.shared.snapshot().internet_blocked, None);
    assert_eq!(h.notifier.titles().len(), 1, "no back-to-normal");
    h.away_for(7.0 * 86_400.0);
    h.run_for(30.0, replies);
    h.run_refusing_but(BLOCKED_AFTER_S + 60.0, FIREWALL, &["local"]);
    let block = notice(Block::Internet).0;
    assert_eq!(h.notifier.titles(), [block.clone(), block]);
}

/// A router refused as unreachable while nothing past it answers is the
/// network going away, not this machine refusing
/// (design/blocked-and-no-network.md, "Amended"): the outage has its own
/// notices, and no block is said however long it lasts.
#[test]
fn a_router_refused_while_nothing_past_it_answers_is_never_said_to_be_blocked() {
    let mut h = harness(true);
    h.run_for(30.0, replies);
    {
        let c =
            h.d.local_probe
                .as_ref()
                .expect("a router probe")
                .control()
                .clone();
        let t = h.now();
        c.refused(t, "Network is unreachable (os error 101)");
        c.refused(t, "Network is unreachable (os error 101)");
    }
    h.run_for_except(BLOCKED_AFTER_S + 300.0, "local", |_| None);
    assert!(h.d.router_blocked(), "the sends are still refused");
    let titles = h.notifier.titles();
    assert!(!titles.contains(&notice(Block::Router).0), "{titles:?}");
    assert!(!titles.contains(&notice(Block::Internet).0), "{titles:?}");
}

/// Every probe refused as unreachable is no network: nobody is told to
/// allow anything in a firewall.
#[test]
fn no_network_is_never_said_to_be_blocked() {
    let mut h = harness(true);
    h.run_for(30.0, replies);
    h.run_refusing_but(
        BLOCKED_AFTER_S + 300.0,
        "No route to host (os error 65)",
        &[],
    );
    assert!(h.d.no_network());
    let titles = h.notifier.titles();
    assert!(!titles.contains(&notice(Block::Router).0), "{titles:?}");
    assert!(!titles.contains(&notice(Block::Internet).0), "{titles:?}");
}
