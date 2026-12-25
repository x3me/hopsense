//! Updates for an agent with no account (`design/updates.md`, "An agent
//! with no account", 2026-12-24): with no sink, the brand's update feed is
//! asked at start, every six hours plus this install's offset, and on a
//! person's click; never once updates are turned off; never by an agent
//! that is enrolled; and not at all for a brand without one.

use std::sync::Arc;

use super::*;
use crate::deps::fakes::FakeFeed;

const ORIGIN: &str = "https://updates.example";

/// A computer that never enrolled, its brand carrying an update origin.
fn no_account(prepare: impl FnOnce(&Store)) -> (Harness, Arc<FakeFeed>) {
    let mut h = harness_with(false, T0, prepare);
    let feed = FakeFeed::new(ORIGIN);
    h.d.deps.feed = Some(feed.clone());
    (h, feed)
}

fn snapshot(h: &mut Harness) -> crate::control::Snapshot {
    h.d.last_live = 0.0;
    h.run_for(0.5, replies);
    h.d.shared.snapshot()
}

#[test]
fn with_no_account_the_brand_feed_is_asked_at_start_and_every_six_hours_and_an_offset() {
    let (mut h, feed) = no_account(|_| {});
    h.d.start();
    assert_eq!(feed.calls(), 1, "asked at start");
    assert_eq!(h.sink.version_calls(), 0, "no sink is asked");
    let (seed, offset) = h.d.update_seed();
    assert_eq!(seed, crate::autoupdate::seed(&h.d.store), "the kept seed");
    assert!((0..=crate::autoupdate::CHECK_OFFSET_MAX_S).contains(&offset));
    let due = VERSION_CHECK_EVERY_S + offset as f64;
    h.run_calm_for(due - 8.0, 4.0, replies);
    assert_eq!(feed.calls(), 1, "not before six hours and the offset");
    h.run_calm_for(12.0, 4.0, replies);
    assert_eq!(feed.calls(), 2, "then again");
    assert_eq!(
        snapshot(&mut h).update_origin.as_deref(),
        Some(ORIGIN),
        "the menu installs from the brand's origin"
    );
}

/// The offset is this install's and survives a restart: the seed is in
/// the store, made once.
#[test]
fn the_check_offset_is_the_same_after_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let first = crate::autoupdate::seed(&Store::open(&dir.path().join("history.db")).unwrap());
    let (mut h, _feed) = no_account(|s| {
        s.meta_set(crate::autoupdate::META_SEED, &first).unwrap();
    });
    h.d.start();
    assert_eq!(h.d.update_seed().0, first);
    assert_eq!(
        h.d.update_seed().1,
        crate::autoupdate::check_offset_for(&first)
    );
}

#[test]
fn a_newer_release_on_the_feed_is_offered_and_one_taken_down_is_withdrawn() {
    let (mut h, feed) = no_account(|_| {});
    feed.offer("99.0.0");
    h.d.start();
    let offered = h.d.update.clone().expect("the feed's notice is kept");
    assert_eq!(offered.latest, "99.0.0");
    assert!(offered.available(AGENT_VERSION));
    assert!(
        snapshot(&mut h)
            .update
            .is_some_and(|u| u.available(AGENT_VERSION))
    );
    // The manifest removed (the kill switch): the feed answers 204, the
    // notice says 0.0.0, and nothing is offered any more.
    feed.offer("0.0.0");
    h.run_calm_for(VERSION_CHECK_EVERY_S + 3_700.0, 4.0, replies);
    assert_eq!(feed.calls(), 2);
    assert!(!h.d.update.as_ref().unwrap().available(AGENT_VERSION));
    // An older release is never news either.
    feed.offer("0.0.1");
    h.run_calm_for(VERSION_CHECK_EVERY_S + 3_700.0, 4.0, replies);
    assert!(!h.d.update.as_ref().unwrap().available(AGENT_VERSION));
    assert!(
        h.events()
            .iter()
            .all(|e| e.kind != crate::autoupdate::EVENT_KIND),
        "a test build installs nothing"
    );
}

/// The feed's download page is held to the update origin, as a sink's
/// installer is held to the sink: one anywhere else is not kept.
#[test]
fn the_feeds_download_page_is_kept_only_on_the_update_origin() {
    let (mut h, feed) = no_account(|_| {});
    let answer = |url: &str| {
        Ok(AgentVersion {
            latest: "99.0.0".into(),
            download_url: Some(url.into()),
            sha256: None,
            notes_url: None,
            min_supported: None,
        })
    };
    feed.answer(answer("https://updates.example/download"));
    h.d.start();
    assert_eq!(
        h.d.update.as_ref().unwrap().download_url.as_deref(),
        Some("https://updates.example/download")
    );
    feed.answer(answer("https://elsewhere.example/download"));
    h.d.check_version(h.now());
    assert_eq!(h.d.update.as_ref().unwrap().latest, "99.0.0");
    assert_eq!(
        h.d.update.as_ref().unwrap().download_url.as_deref(),
        Some("https://updates.example/download"),
        "the refused address falls back to the good one for the same version"
    );
}

/// `hopsense-agent updates off`: nothing installs, and with no account
/// nothing is asked either, since nothing would come of it. A person's
/// own click still asks, as it still installs on an enrolled machine.
#[test]
fn updates_off_stops_the_checks_of_an_agent_with_no_account() {
    let (mut h, feed) = no_account(|s| crate::autoupdate::set_allowed(s, false).unwrap());
    feed.offer("99.0.0");
    h.d.start();
    assert_eq!(feed.calls(), 0, "not at start");
    h.run_calm_for(2.0 * VERSION_CHECK_EVERY_S, 4.0, replies);
    assert_eq!(feed.calls(), 0, "and not on the schedule");
    assert!(h.d.update.is_none());
    h.shared.request_update();
    h.run_for(1.0, replies);
    assert_eq!(feed.calls(), 1, "the person's click asked");
}

#[test]
fn an_enrolled_agent_never_asks_the_brand_feed() {
    let mut h = harness_with(true, T0, |_| {});
    let feed = FakeFeed::new(ORIGIN);
    feed.offer("99.0.0");
    h.d.deps.feed = Some(feed.clone());
    h.d.start();
    h.shared.request_update();
    h.run_for(1.0, replies);
    h.run_calm_for(VERSION_CHECK_EVERY_S + 3_700.0, 4.0, replies);
    assert_eq!(feed.calls(), 0, "the brand's origin is never contacted");
    assert!(h.sink.version_calls() >= 2, "its sink is");
    assert_eq!(
        snapshot(&mut h).update_origin.as_deref(),
        Some("http://127.0.0.1:1"),
        "it updates from its sink"
    );
    assert_eq!(
        h.d.store.meta_get(crate::autoupdate::META_SEED).unwrap(),
        None,
        "and keeps no seed: its device id spreads it"
    );
}

/// A brand pack without `updates` behaves as every build before it: an
/// agent with no account asks nobody and offers nothing.
#[test]
fn a_brand_without_an_update_origin_asks_nobody() {
    let mut h = harness(false);
    h.shared.request_update();
    h.run_calm_for(VERSION_CHECK_EVERY_S + 3_700.0, 4.0, replies);
    assert_eq!(h.sink.version_calls(), 0);
    assert!(h.d.update.is_none());
    assert_eq!(snapshot(&mut h).update_origin, None);
    assert_eq!(
        h.d.store.meta_get(crate::autoupdate::META_SEED).unwrap(),
        None
    );
}

/// A computer that leaves its service is a computer with no account: its
/// next check asks the brand's feed, and the sink it left is not asked.
#[test]
fn after_a_leave_the_brand_feed_is_asked() {
    let mut h = harness_with(true, T0, |_| {});
    let feed = FakeFeed::new(ORIGIN);
    h.d.deps.feed = Some(feed.clone());
    h.d.start();
    assert_eq!(h.sink.version_calls(), 1);
    h.shared.request_leave();
    h.run_for(0.5, replies);
    assert_eq!(h.sink.leave_calls(), ["d_test"]);
    assert!(!h.d.identity.enrolled());
    h.run_calm_for(VERSION_CHECK_EVERY_S + 3_700.0, 4.0, replies);
    assert_eq!(h.sink.version_calls(), 1, "the sink it left");
    assert_eq!(feed.calls(), 1, "the brand's feed");
}

/// "Check for updates" with no account and nothing newer: said in words
/// that name no provider.
#[test]
fn check_for_updates_with_no_account_says_current_without_a_provider() {
    let (mut h, feed) = no_account(|_| {});
    h.d.start();
    h.run_for(5.0, replies);
    h.shared.request_update();
    h.run_for(1.0, replies);
    assert_eq!(feed.calls(), 2, "the click asked the feed");
    let told: Vec<(String, String)> =
        h.d.notifications
            .iter()
            .map(|n| (n.summary.clone(), n.body.clone()))
            .collect();
    assert_eq!(told, [crate::autoupdate::current_notice(false)]);
    assert!(!told[0].1.contains("provider"));
}
