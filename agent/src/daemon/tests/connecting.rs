//! The panel's Connect (2026-10-24), on the loop: the request file is taken
//! on the leave's cadence, the enrolment runs on the fake worker, and the
//! loop is enrolled the moment the answer is in.

use super::*;

/// A sink that says yes, as `enrol::perform` would see it: the identity and
/// the sink's answer written into the state folder.
fn says_yes(h: &Harness) {
    let at = h.now() as i64;
    *h.upload.enrolment.borrow_mut() = Some(Rc::new(
        move |dir: &std::path::Path, sink: &str, _code: &str| {
            crate::enrol::perform_with(dir, sink, at, |_, _, _| {
                Ok(hopsense_core::wire::EnrolResponse {
                    protocol_version: hopsense_core::PROTOCOL_VERSION,
                    device_id: "d_connected".into(),
                    tenant: hopsense_core::wire::Tenant {
                        name: "Example ISP".into(),
                        badge: String::new(),
                    },
                    dashboard_url: None,
                    probe_config: ProbeConfig::default(),
                    upload: Default::default(),
                    spec_version: None,
                })
            })
        },
    ));
}

fn outcome(h: &Harness) -> hopsense_core::connect::Outcome {
    hopsense_core::connect::read_outcome(h._dir.path()).expect("an answer")
}

#[test]
fn a_code_and_its_server_from_the_panel_enrol_the_running_loop() {
    let mut h = harness(false);
    h.d.deps.sink = None;
    h.run_for(5.0, replies);
    says_yes(&h);
    let req = hopsense_core::connect::write_request(
        h._dir.path(),
        "panel",
        "h7k2 9qwd",
        "acme.example",
        h.now() as i64,
    )
    .unwrap();
    h.run_for(CONNECT_POLL_S + 0.5, replies);
    assert_eq!(
        *h.upload.enrolled.borrow(),
        vec![("https://acme.example".to_string(), "H7K29QWD".to_string())]
    );
    let o = outcome(&h);
    assert_eq!(o.id, req.id);
    assert_eq!(o.state, hopsense_core::connect::State::Connected);
    assert_eq!(o.message, "Connected to Example ISP.");
    assert!(h.d.identity.enrolled(), "at once, not at the next poll");
    assert_eq!(h.d.identity.device_id.as_deref(), Some("d_connected"));
    assert!(h.d.deps.sink.is_some(), "and it has somewhere to upload");
    assert!(
        hopsense_core::connect::pending(h._dir.path()).is_none(),
        "the code is not left on disk"
    );
}

/// The panel reads `connect-result.json` and `live.json` together: the
/// tick that says connected also writes a `live.json` that says enrolled,
/// though `live.json` is otherwise written every ten seconds with the
/// window closed (2026-12-13).
#[test]
fn live_json_says_enrolled_on_the_tick_that_says_connected() {
    let mut h = harness(false);
    h.d.deps.sink = None;
    h.run_for(5.0, replies);
    // Compositions a second out of step with the connect poll, as a new
    // probe configuration or a wake leaves them.
    h.d.last_live = h.now() - 1.0;
    says_yes(&h);
    hopsense_core::connect::write_request(
        h._dir.path(),
        "panel",
        "h7k2 9qwd",
        "acme.example",
        h.now() as i64,
    )
    .unwrap();
    for _ in 0..((CONNECT_POLL_S + 1.0) / TICK_S) as usize {
        h.run_for(TICK_S, replies);
        if hopsense_core::connect::read_outcome(h._dir.path()).is_some() {
            break;
        }
    }
    assert_eq!(outcome(&h).state, hopsense_core::connect::State::Connected);
    let live = live_json(&h);
    assert_eq!(live["t"].as_f64(), Some(h.now()), "written on this tick");
    assert_eq!(live["upload"]["enrolled"], true, "{}", live["upload"]);
}

/// What the person can fix is answered without asking anybody, and an
/// enrolled computer is never enrolled twice.
#[test]
fn a_request_that_cannot_go_is_answered_without_a_sink() {
    let mut h = harness(false);
    h.run_for(5.0, replies);
    let req = hopsense_core::connect::write_request(
        h._dir.path(),
        "panel",
        "H7K2-9QWD",
        "",
        h.now() as i64,
    )
    .unwrap();
    h.run_for(CONNECT_POLL_S + 0.5, replies);
    let o = outcome(&h);
    assert_eq!(
        (o.id.as_str(), o.state),
        (req.id.as_str(), hopsense_core::connect::State::Failed)
    );
    assert!(o.message.contains("server address"), "{}", o.message);
    assert!(h.upload.enrolled.borrow().is_empty());

    let mut h = harness(true);
    h.run_for(5.0, replies);
    let req = hopsense_core::connect::write_request(
        h._dir.path(),
        "panel",
        "https://acme.example/e/H7K2-9QWD",
        "",
        h.now() as i64,
    )
    .unwrap();
    h.run_for(CONNECT_POLL_S + 0.5, replies);
    let o = outcome(&h);
    assert_eq!(o.id, req.id);
    assert_eq!(o.state, hopsense_core::connect::State::Failed);
    assert!(o.message.contains("already connected"), "{}", o.message);
    assert!(h.upload.enrolled.borrow().is_empty());
}

/// A server that never answers is given up on, and the loop keeps measuring
/// while it waits.
#[test]
fn a_server_that_never_answers_is_given_up_on() {
    let mut h = harness(false);
    h.run_for(5.0, replies);
    h.upload.defer();
    hopsense_core::connect::write_request(
        h._dir.path(),
        "panel",
        "https://acme.example/e/H7K2-9QWD",
        "",
        h.now() as i64,
    )
    .unwrap();
    h.run_for(CONNECT_POLL_S + 0.5, replies);
    assert_eq!(outcome(&h).state, hopsense_core::connect::State::Connecting);
    let rows_before = h.rows();
    h.run_for(CONNECT_WAIT_MAX_S + 70.0, replies);
    let o = outcome(&h);
    assert_eq!(o.state, hopsense_core::connect::State::Failed);
    assert!(
        o.message.starts_with("No answer from the server"),
        "{}",
        o.message
    );
    assert!(!h.d.identity.enrolled());
    assert!(h.rows() > rows_before, "minutes went on being written");
}

/// A request left by a panel that closed long ago is never honoured.
#[test]
fn a_stale_request_is_removed_unread() {
    let mut h = harness(false);
    h.run_for(5.0, replies);
    says_yes(&h);
    hopsense_core::connect::write_request(
        h._dir.path(),
        "panel",
        "https://acme.example/e/H7K2-9QWD",
        "",
        h.now() as i64 - 600,
    )
    .unwrap();
    h.run_for(CONNECT_POLL_S + 0.5, replies);
    assert!(hopsense_core::connect::pending(h._dir.path()).is_none());
    assert!(hopsense_core::connect::read_outcome(h._dir.path()).is_none());
    assert!(h.upload.enrolled.borrow().is_empty());
    assert!(!h.d.identity.enrolled());
}

// Signing in to connect (2026-10-24): the loop asks the brand's
// home service with a secret only it holds, and enrols the moment a home hands
// it a code.

const SERVICE: &str = "https://in.acme.example";

fn sign_in_harness() -> Harness {
    let mut h = harness(false);
    h.d.deps.sink = None;
    h.d.home_services = vec![crate::config::HomeService {
        region: "India".into(),
        url: SERVICE.into(),

        ..Default::default()
    }];
    h.run_for(5.0, replies);
    h
}

fn sign_in(h: &Harness) -> hopsense_core::connect::Request {
    hopsense_core::connect::write_sign_in(h._dir.path(), "panel", SERVICE, h.now() as i64).unwrap()
}

fn approved(code: &str) -> Result<hopsense_core::wire::PairAnswer, hopsense_core::wire::WireError> {
    Ok(hopsense_core::wire::PairAnswer::Approved {
        code: code.into(),
        tenant: "Asha's flat".into(),
    })
}

#[test]
fn a_sign_in_waits_for_a_home_and_enrols_with_its_code() {
    use hopsense_core::wire::PairAnswer;
    let mut h = sign_in_harness();
    says_yes(&h);
    h.upload
        .pairing
        .borrow_mut()
        .extend([Ok(PairAnswer::Waiting), Ok(PairAnswer::Waiting)]);
    let req = sign_in(&h);
    h.run_for(CONNECT_POLL_S + 0.5, replies);

    // The page to finish on carries the id of the secret, never the secret.
    let o = outcome(&h);
    assert_eq!(
        (o.id.as_str(), o.state),
        (req.id.as_str(), hopsense_core::connect::State::SigningIn)
    );
    let page = o.open.clone().unwrap();
    let (service, secret) = h.upload.paired.borrow()[0].clone();
    assert_eq!(service, SERVICE);
    assert!(hopsense_core::pairing::well_formed(&secret));
    let id = hopsense_core::pairing::id(&secret).unwrap();
    assert!(
        page.starts_with(&format!("{SERVICE}/home/pair#p={id}&n=")),
        "{page}"
    );
    assert!(!page.contains(&secret));
    let on_disk =
        std::fs::read_to_string(h._dir.path().join(hopsense_core::connect::RESULT_FILE)).unwrap();
    assert!(!on_disk.contains(&secret), "the secret stays in memory");
    assert!(
        h.upload.enrolled.borrow().is_empty(),
        "no code until a home gives one"
    );

    h.upload
        .pairing
        .borrow_mut()
        .push_back(approved("H7K29QWD"));
    h.run_for(12.0, replies);
    assert_eq!(
        *h.upload.enrolled.borrow(),
        vec![(SERVICE.to_string(), "H7K29QWD".to_string())]
    );
    let o = outcome(&h);
    assert_eq!(
        (o.id.as_str(), o.state),
        (req.id.as_str(), hopsense_core::connect::State::Connected)
    );
    assert!(h.d.identity.enrolled());
    let asked = h.upload.paired.borrow().len();
    assert_eq!(asked, 3, "asked until the home answered, then never again");
    assert!(
        h.upload.paired.borrow().iter().all(|(_, s)| *s == secret),
        "one secret per sign-in"
    );
}

#[test]
fn a_sign_in_is_stopped_from_the_panel_and_asks_nothing_more() {
    let mut h = sign_in_harness();
    let req = sign_in(&h);
    h.run_for(CONNECT_POLL_S + 0.5, replies);
    assert_eq!(outcome(&h).state, hopsense_core::connect::State::SigningIn);
    hopsense_core::connect::write_cancel(h._dir.path(), &req.id, h.now() as i64).unwrap();
    h.run_for(CONNECT_POLL_S + 0.5, replies);
    let o = outcome(&h);
    assert_eq!(
        (o.id.as_str(), o.state),
        (req.id.as_str(), hopsense_core::connect::State::Cancelled)
    );
    let asked = h.upload.paired.borrow().len();
    h.run_for(30.0, replies);
    assert_eq!(h.upload.paired.borrow().len(), asked);
    assert!(h.upload.enrolled.borrow().is_empty());
}

/// Nobody finishing in the browser ends the sign-in, having asked about
/// every three seconds and no more often.
#[test]
fn a_sign_in_nobody_finishes_ends_after_fifteen_minutes() {
    let mut h = sign_in_harness();
    sign_in(&h);
    h.run_for(
        hopsense_core::pairing::WAIT_MAX_S + CONNECT_POLL_S + 5.0,
        replies,
    );
    let o = outcome(&h);
    assert_eq!(o.state, hopsense_core::connect::State::Failed);
    assert_eq!(
        o.message,
        "Nobody added this computer in 15 minutes. Try again."
    );
    let asked = h.upload.paired.borrow().len() as f64;
    let most = hopsense_core::pairing::WAIT_MAX_S / hopsense_core::pairing::ASK_EVERY_S + 2.0;
    assert!(asked <= most && asked >= most * 0.8, "asked {asked} times");
    let asked = h.upload.paired.borrow().len();
    h.run_for(30.0, replies);
    assert_eq!(
        h.upload.paired.borrow().len(),
        asked,
        "and then never again"
    );
    assert!(!h.d.identity.enrolled());
}

#[test]
fn a_sign_in_goes_nowhere_but_the_brands_home_services() {
    let mut h = sign_in_harness();
    let req = hopsense_core::connect::write_sign_in(
        h._dir.path(),
        "panel",
        "https://evil.example",
        h.now() as i64,
    )
    .unwrap();
    h.run_for(CONNECT_POLL_S + 0.5, replies);
    let o = outcome(&h);
    assert_eq!(
        (o.id.as_str(), o.state),
        (req.id.as_str(), hopsense_core::connect::State::Failed)
    );
    assert!(o.open.is_none());
    assert!(
        h.upload.paired.borrow().is_empty(),
        "nothing asked anywhere"
    );
}

/// The network failing is asked through; the service saying no, or the
/// home cancelling, ends it in words.
#[test]
fn a_sign_in_rides_out_the_network_and_stops_on_a_refusal() {
    use hopsense_core::wire::{PairAnswer, WireError};
    let mut h = sign_in_harness();
    says_yes(&h);
    h.upload.pairing.borrow_mut().extend([
        Err(WireError::Network("connection reset".into())),
        approved("H7K29QWD"),
    ]);
    sign_in(&h);
    h.run_for(CONNECT_POLL_S + 20.0, replies);
    assert_eq!(h.upload.enrolled.borrow().len(), 1);
    assert_eq!(outcome(&h).state, hopsense_core::connect::State::Connected);

    let mut h = sign_in_harness();
    h.upload
        .pairing
        .borrow_mut()
        .push_back(Err(WireError::Server {
            status: 404,
            body: "not_found".into(),
        }));
    sign_in(&h);
    h.run_for(CONNECT_POLL_S + 5.0, replies);
    let o = outcome(&h);
    assert_eq!(o.state, hopsense_core::connect::State::Failed);
    assert_eq!(
        o.message,
        "in.acme.example cannot connect computers by sign-in. Paste a link or code instead."
    );

    let mut h = sign_in_harness();
    h.upload
        .pairing
        .borrow_mut()
        .push_back(Ok(PairAnswer::Cancelled));
    sign_in(&h);
    h.run_for(CONNECT_POLL_S + 5.0, replies);
    let o = outcome(&h);
    assert_eq!(o.state, hopsense_core::connect::State::Failed);
    assert!(
        o.message.starts_with("The setup was cancelled"),
        "{}",
        o.message
    );
    assert!(h.upload.enrolled.borrow().is_empty());
}
