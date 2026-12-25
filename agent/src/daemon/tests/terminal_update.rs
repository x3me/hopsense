//! `hopsense-agent update` on the loop (since 2026-11-19):
//! a request file from a terminal takes the menu's own path (`install_asked`),
//! and what a click is told on the desktop is written to the request's
//! answer instead, the last time by the agent the install started.

use super::*;
use hopsense_core::updateask::{self as files, Answer, State};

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

fn ask(h: &Harness) -> files::Request {
    files::write_request(h._dir.path(), "cli", h.now() as i64).unwrap()
}

fn answer(h: &Harness) -> Answer {
    files::read_answer(h._dir.path()).expect("an answer")
}

fn offers(h: &Harness, version: &str) {
    h.sink.set_version_answer(Some(AgentVersion {
        latest: version.into(),
        download_url: Some("http://127.0.0.1:1/dl".into()),
        sha256: None,
        notes_url: None,
        min_supported: None,
    }));
}

fn result(h: &Harness, outcome: &str, version: &str, message: Option<&str>) {
    crate::autoupdate::write_result(
        h._dir.path(),
        &crate::autoupdate::Outcome {
            version: version.into(),
            outcome: outcome.into(),
            message: message.map(str::to_string),
            ts: h.now() as i64,
            mode: Some("attended".into()),
        },
    )
    .unwrap();
}

/// Nothing newer is known: the loop asks its service, as a click on "Check
/// for updates" does, and the terminal is told, not the desktop.
#[test]
fn a_terminals_request_asks_the_service_and_is_told_this_is_the_newest() {
    let mut h = harness(true);
    h.run_for(5.0, replies);
    assert_eq!(h.sink.version_calls(), 1, "asked at start");
    let req = ask(&h);
    h.run_for(UPDATE_ASK_POLL_S + 1.0, replies);
    assert_eq!(h.sink.version_calls(), 2, "the request asked the service");
    assert!(files::pending(h._dir.path()).is_none(), "taken");
    let a = answer(&h);
    assert_eq!(a.id, req.id);
    assert_eq!(a.state, State::Current);
    assert_eq!(a.version.as_deref(), Some(AGENT_VERSION));
    assert!(told(&h).is_empty(), "{:?}", told(&h));
    h.run_for(60.0, replies);
    assert_eq!(h.sink.version_calls(), 2, "and asked once");
    assert!(update_events(&h).is_empty(), "nothing was installed");
}

/// A newer version is installed as a click on "Update and restart" installs
/// it. In a test there is no updater to start, so the install is seen as
/// the attempt it records, and the terminal is told why it did not start.
#[test]
fn a_newer_version_is_installed_as_the_menu_installs_it() {
    let mut h = harness(true);
    h.run_for(5.0, replies);
    offers(&h, "99.0.0");
    let req = ask(&h);
    h.run_for(UPDATE_ASK_POLL_S + 1.0, replies);
    let events = update_events(&h);
    assert_eq!(events.len(), 1, "{events:?}");
    assert!(
        events[0].starts_with("failed 99.0.0 by hand: "),
        "{events:?}"
    );
    let a = answer(&h);
    assert_eq!(
        (a.id.as_str(), a.state, a.version.as_deref()),
        (req.id.as_str(), State::Failed, Some("99.0.0"))
    );
    assert!(
        events[0].ends_with(&a.message),
        "{events:?} / {:?}",
        a.message
    );
    assert!(told(&h).is_empty(), "the terminal is told: {:?}", told(&h));
}

/// The menu's own answers still go to the desktop: only a request from a
/// terminal is answered in its file.
#[test]
fn a_click_in_the_menu_is_still_answered_on_the_desktop() {
    let mut h = harness(true);
    h.run_for(5.0, replies);
    let req = ask(&h);
    h.run_for(UPDATE_ASK_POLL_S + 1.0, replies);
    assert_eq!(answer(&h).id, req.id);
    assert!(told(&h).is_empty());
    h.run_for(10.0, replies);
    h.shared.request_update();
    h.run_for(1.0, replies);
    assert_eq!(told(&h), [crate::autoupdate::current_notice(true).0]);
    assert_eq!(answer(&h).id, req.id, "and the file is the terminal's");
}

/// An install the menu already started is the one a terminal waits for:
/// nothing is started twice.
#[test]
fn a_request_during_an_install_waits_for_that_install() {
    let mut h = harness(true);
    h.run_for(5.0, replies);
    h.d.updating = Some(("99.0.0".into(), h.now()));
    let req = ask(&h);
    h.run_for(UPDATE_ASK_POLL_S + 1.0, replies);
    let a = answer(&h);
    assert_eq!(
        (a.id.as_str(), a.state, a.version.as_deref()),
        (req.id.as_str(), State::Installing, Some("99.0.0"))
    );
    assert_eq!(h.sink.version_calls(), 1, "nothing asked");
    assert!(update_events(&h).is_empty(), "and nothing started");
}

fn waiting(h: &Harness, id: &str, state: State) {
    files::write_answer(
        h._dir.path(),
        &Answer {
            id: id.into(),
            at: h.now() as i64,
            state,
            version: Some("99.0.0".into()),
            message: String::new(),
        },
    )
    .unwrap();
}

/// The agent an install started finds the answer its predecessor left at
/// `installing`, and completes it from the install's own outcome.
#[test]
fn the_installs_outcome_completes_the_answer_a_terminal_waits_on() {
    let mut h = harness(true);
    h.run_for(5.0, replies);

    waiting(&h, "r-installed", State::Installing);
    result(&h, "installed", AGENT_VERSION, None);
    h.run_for(1.0, replies);
    let a = answer(&h);
    assert_eq!(
        (a.id.as_str(), a.state, a.version.as_deref()),
        ("r-installed", State::Installed, Some(AGENT_VERSION))
    );

    waiting(&h, "r-failed", State::Installing);
    result(
        &h,
        "failed",
        "99.0.0",
        Some("the archive's signature did not verify"),
    );
    h.run_for(1.0, replies);
    let a = answer(&h);
    assert_eq!(
        (a.id.as_str(), a.state, a.version.as_deref()),
        ("r-failed", State::Failed, Some("99.0.0"))
    );
    assert_eq!(a.message, "the archive's signature did not verify");
    assert!(
        !told(&h).iter().any(|t| t.contains("did not finish")),
        "a failure is told at the terminal that asked: {:?}",
        told(&h)
    );

    waiting(&h, "r-current", State::Installing);
    result(&h, "current", AGENT_VERSION, None);
    h.run_for(1.0, replies);
    let a = answer(&h);
    assert_eq!(
        (a.id.as_str(), a.state, a.version.as_deref()),
        ("r-current", State::Current, Some(AGENT_VERSION))
    );
}

/// An outcome nobody at a terminal waits for changes no answer: one that
/// was already final stays as it was said, and none is made up.
#[test]
fn an_outcome_changes_no_answer_that_was_already_final() {
    let mut h = harness(true);
    h.run_for(5.0, replies);
    result(&h, "installed", AGENT_VERSION, None);
    h.run_for(1.0, replies);
    assert!(
        files::read_answer(h._dir.path()).is_none(),
        "no terminal asked"
    );

    waiting(&h, "r-old", State::Current);
    let before = answer(&h);
    result(&h, "installed", AGENT_VERSION, None);
    h.run_for(1.0, replies);
    assert_eq!(answer(&h), before);

    // And a failure nobody at a terminal waits for is said on the desktop,
    // as it is for a click.
    result(&h, "failed", "99.0.0", Some("no room on the disk"));
    h.run_for(1.0, replies);
    assert_eq!(answer(&h), before);
    let unfinished = format!("{} update did not finish", crate::config::brand().name);
    let said = told(&h).iter().filter(|t| **t == unfinished).count();
    assert_eq!(said, 1, "{:?}", told(&h));
}

/// A check that gets no answer tells the terminal so, once the call is
/// given up, and says nothing on the desktop.
#[test]
fn a_check_that_gets_no_answer_tells_the_terminal() {
    let mut h = harness(true);
    h.run_for(5.0, replies);
    h.upload.defer();
    let req = ask(&h);
    h.run_for(UPDATE_ASK_POLL_S + 1.0, replies);
    assert_eq!(h.upload.pending(), 1);
    let a = answer(&h);
    assert_eq!((a.id.as_str(), a.state), (req.id.as_str(), State::Checking));
    h.run_calm_for(UPLOAD_INFLIGHT_MAX_S + 10.0, 2.0, replies);
    let a = answer(&h);
    assert_eq!((a.id.as_str(), a.state), (req.id.as_str(), State::Failed));
    assert_eq!(a.message, crate::autoupdate::ASKED_NO_ANSWER);
    assert!(told(&h).is_empty(), "{:?}", told(&h));
}

/// A computer connected to no service has nobody to ask, and is told so at
/// once: the menu offers no such click, a terminal can always type one.
#[test]
fn a_computer_connected_to_no_service_is_told_so_at_once() {
    let mut h = harness(false);
    h.run_for(5.0, replies);
    let req = ask(&h);
    h.run_for(UPDATE_ASK_POLL_S + 1.0, replies);
    let a = answer(&h);
    assert_eq!((a.id.as_str(), a.state), (req.id.as_str(), State::Failed));
    assert_eq!(a.message, crate::autoupdate::ASKED_NOT_CONNECTED);
    assert!(told(&h).is_empty(), "{:?}", told(&h));
}

/// A service that refuses the version this computer runs and offers
/// nothing it can install: the menu says "Update required" and offers no
/// click; the terminal is told there is nothing to install.
#[test]
fn a_service_with_nothing_to_install_is_said_as_that() {
    let mut h = harness(true);
    h.run_for(5.0, replies);
    h.d.too_old = true;
    let req = ask(&h);
    h.run_for(UPDATE_ASK_POLL_S + 1.0, replies);
    let a = answer(&h);
    assert_eq!((a.id.as_str(), a.state), (req.id.as_str(), State::Failed));
    assert_eq!(a.message, crate::autoupdate::ASKED_NOTHING_OFFERED);
    assert!(told(&h).is_empty(), "{:?}", told(&h));
}

/// A second request while the first one's check is out starts no second
/// check, and the answer goes to the one asked last.
#[test]
fn a_second_request_while_the_check_is_out_starts_no_second_check() {
    let mut h = harness(true);
    h.run_for(5.0, replies);
    h.upload.defer();
    let first = ask(&h);
    h.run_for(UPDATE_ASK_POLL_S + 1.0, replies);
    assert_eq!(answer(&h).id, first.id);
    let second = ask(&h);
    h.run_for(UPDATE_ASK_POLL_S + 1.0, replies);
    assert_eq!(h.upload.pending(), 1, "one call on the wire");
    assert!(h.upload.run_pending());
    h.upload.resume();
    h.run_for(1.0, replies);
    assert_eq!(h.sink.version_calls(), 2);
    let a = answer(&h);
    assert_eq!(
        (a.id.as_str(), a.state),
        (second.id.as_str(), State::Current)
    );
}

/// A request left by a terminal that gave up is never honoured later.
#[test]
fn a_request_left_too_long_updates_nothing() {
    let mut h = harness(true);
    h.run_for(5.0, replies);
    let at = h.now() as i64 - files::REQUEST_MAX_AGE_S - 5;
    files::write_request(h._dir.path(), "cli", at).unwrap();
    h.run_for(UPDATE_ASK_POLL_S + 1.0, replies);
    assert!(files::pending(h._dir.path()).is_none(), "removed");
    assert!(files::read_answer(h._dir.path()).is_none(), "unanswered");
    assert_eq!(h.sink.version_calls(), 1, "and nothing asked");
}
