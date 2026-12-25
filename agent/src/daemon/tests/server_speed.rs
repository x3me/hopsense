//! The speed check's caps by install (decided 2026-12-11,
//! `design/speed-check.md`): a server-mode probe asks with
//! the server's caps, every other install with a person's, and the loop
//! is what decides, from `modules::server_mode`.

use super::*;

/// The first scheduled check on a fresh loop, on a server or not.
fn first_check(server: bool) -> Sizes {
    let mut h = harness_with(false, T0, |_| {});
    h.d.server_mode = server;
    h.d.start();
    h.run_for(
        CONTENT_AWAKE_BEFORE_S.max(CONTENT_AFTER_NETWORK_CHANGE_S) + 10.0,
        replies,
    );
    let started = h.content.started.borrow();
    *started.first().expect("a check started")
}

#[test]
fn a_server_checks_with_the_server_caps_and_a_person_with_the_old_ones() {
    let server = first_check(true);
    assert_eq!(
        (server.down_cap, server.down_request_cap, server.up_cap),
        (
            content::SERVER_DOWN_STREAM_CAP,
            content::CONTENT_DOWN_REQUEST_CAP,
            content::SERVER_UP_STREAM_CAP
        )
    );
    let person = first_check(false);
    // The served target and the hints are the loop's; every cap and count
    // is what a person's computer has always sent.
    assert_eq!(
        person,
        Sizes {
            sustain_target_s: person.sustain_target_s,
            down_hint_mbps: person.down_hint_mbps,
            up_hint_mbps: person.up_hint_mbps,
            ..Sizes::default()
        }
    );
    assert_eq!(
        (person.down_cap, person.down_request_cap, person.up_cap),
        (8_000_000, 8_000_000, 2_000_000)
    );
    // Apart from the caps, the two ask the same.
    assert_eq!(
        Sizes {
            down_cap: person.down_cap,
            up_cap: person.up_cap,
            ..server
        },
        person
    );
}
