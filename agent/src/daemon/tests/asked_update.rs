//! The menu's "Check for updates" and "Update and restart" on the loop
//! (design/updates.md): a click with nothing newer known
//! asks the sink now, through the loop's own version check, and the
//! answer is installed or said once.

use super::*;

/// The title a click is answered with when nothing newer is offered: the
/// helper's own words for the same answer, when the click opened its window.
const CURRENT: &str = "You\u{2019}re up to date";

fn told(h: &Harness) -> Vec<String> {
    h.d.notifications
        .iter()
        .map(|n| n.summary.clone())
        .collect()
}

fn update_events(h: &Harness) -> Vec<String> {
    h.events()
        .into_iter()
        .filter(|e| e.kind == crate::autoupdate::EVENT_KIND)
        .map(|e| e.detail)
        .collect()
}

/// The sink has nothing newer (`404 no_release`, the fake's answer with
/// no release set): the click asks it, and the person is told once.
#[test]
fn check_for_updates_from_the_menu_asks_the_sink_and_says_it_is_current() {
    let mut h = harness(true);
    assert_eq!(h.sink.version_calls(), 1, "asked at start");
    assert!(h.d.update.is_none(), "nothing newer is known");
    h.run_for(5.0, replies);
    h.shared.request_update();
    h.run_for(1.0, replies);
    assert_eq!(h.sink.version_calls(), 2, "the click asked the sink");
    assert_eq!(told(&h), [CURRENT]);
    assert_eq!(crate::autoupdate::current_notice(true).0, CURRENT);
    h.run_for(60.0, replies);
    assert_eq!(told(&h), [CURRENT], "said once");
    assert_eq!(h.sink.version_calls(), 2, "and asked once");
    assert!(update_events(&h).is_empty(), "nothing was installed");
}

/// The sink's answer to the click offers a newer version: it is installed
/// as a click on "Update and restart" installs it. In a test there is no
/// helper to start (and no platform but macOS starts one from the loop),
/// so the install is seen as the attempt it records.
#[test]
fn a_newer_version_the_click_finds_is_installed_as_asked() {
    let mut h = harness(true);
    h.run_for(5.0, replies);
    h.sink.set_version_answer(Some(AgentVersion {
        latest: "99.0.0".into(),
        download_url: Some("http://127.0.0.1:1/dl".into()),
        sha256: None,
        notes_url: None,
        min_supported: None,
    }));
    h.shared.request_update();
    h.run_for(1.0, replies);
    assert_eq!(h.sink.version_calls(), 2);
    let events = update_events(&h);
    assert_eq!(events.len(), 1, "{events:?}");
    assert!(
        events[0].starts_with("failed 99.0.0 by hand: "),
        "{events:?}"
    );
    assert!(!told(&h).iter().any(|t| t == CURRENT), "{:?}", told(&h));
    // A second click knows the version already and asks nothing.
    h.shared.request_update();
    h.run_for(1.0, replies);
    assert_eq!(h.sink.version_calls(), 2);
}

/// One check a click, never two at once: clicks while the answer is out
/// wait for it, and a click while the schedule's own check is out is
/// answered by that check.
#[test]
fn clicks_while_a_check_is_out_start_no_second_one() {
    let mut h = harness(true);
    h.run_for(5.0, replies);
    h.upload.defer();
    h.shared.request_update();
    h.run_for(1.0, replies);
    h.shared.request_update();
    h.run_for(1.0, replies);
    h.shared.request_update();
    h.run_for(1.0, replies);
    assert_eq!(h.upload.pending(), 1, "one call on the wire");
    assert!(told(&h).is_empty(), "nothing said before the answer");
    assert!(h.upload.run_pending());
    h.upload.resume();
    h.run_for(1.0, replies);
    assert_eq!(h.sink.version_calls(), 2);
    assert_eq!(told(&h), [CURRENT], "one answer, said once");

    // Each later click asks once more, and no more.
    for n in 0..3 {
        h.run_for(10.0, replies);
        h.shared.request_update();
        h.run_for(1.0, replies);
        assert_eq!(h.sink.version_calls(), 3 + n);
    }
    assert_eq!(told(&h).len(), 4);

    // The schedule's check is out when the person clicks.
    h.upload.defer();
    h.d.last_version_check = 0.0;
    h.run_for(0.5, replies);
    assert_eq!(h.upload.pending(), 1, "the schedule asked");
    h.shared.request_update();
    h.run_for(1.0, replies);
    assert_eq!(h.upload.pending(), 1, "the click waits for that answer");
    assert!(h.upload.run_pending());
    h.upload.resume();
    h.run_for(1.0, replies);
    assert_eq!(h.sink.version_calls(), 6);
    assert_eq!(told(&h).len(), 5, "{:?}", told(&h));
}

/// A check that gets no answer says what a failed asked install says,
/// once, and is not retried: the six-hourly schedule is the retry.
#[test]
fn a_click_whose_check_gets_no_answer_says_what_a_failed_install_says() {
    let mut h = harness(true);
    h.run_for(5.0, replies);
    h.upload.defer();
    h.shared.request_update();
    h.run_for(1.0, replies);
    assert_eq!(h.upload.pending(), 1);
    h.run_calm_for(UPLOAD_INFLIGHT_MAX_S + 10.0, 2.0, replies);
    let brand = crate::config::brand().name;
    assert_eq!(told(&h), [format!("{brand} update did not finish")]);
    h.upload.resume();
    h.run_calm_for(600.0, 2.0, replies);
    assert_eq!(told(&h).len(), 1, "said once, not retried");
    assert!(update_events(&h).is_empty(), "a check is not an install");
}

/// A machine with no sink to ask (its enrolment just ended) says the same
/// at once instead of waiting for an answer that cannot come.
#[test]
fn a_click_with_no_sink_to_ask_is_answered_at_once() {
    let mut h = harness(true);
    h.run_for(5.0, replies);
    h.d.deps.sink = None;
    h.shared.request_update();
    h.run_for(1.0, replies);
    assert_eq!(h.sink.version_calls(), 1, "nothing asked");
    assert_eq!(told(&h).len(), 1, "{:?}", told(&h));
}
