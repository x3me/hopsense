//! A sink that names another address as its own (2026-09-25,
//! the upload answer's `sink_url`): the device moves there by itself, only
//! once the new address has taken a batch and names itself, and never
//! loses a record or counts a failure when the new address is not ready.

use super::*;

const OLD: &str = "http://127.0.0.1:1";
const NEW: &str = "https://new.example";

fn naming(url: Option<&str>) -> IngestResponse {
    IngestResponse {
        sink_url: url.map(str::to_string),
        ..FakeSink::accepted(1)
    }
}

fn moving_harness() -> Harness {
    let mut h = harness_with(true, T0, |s| {
        s.queue_push(TS, "a").unwrap();
        s.meta_set(META_DASHBOARD_URL, &format!("{OLD}/d/0123456789abcdef"))
            .unwrap();
    });
    h.sink.push(Ok(naming(Some(&format!("{NEW}/")))));
    h.d.start();
    h.run_for(0.5, replies);
    assert_eq!(h.sink.calls(), 1);
    assert_eq!(
        h.d.sink_move.as_ref().map(|m| m.url.as_str()),
        Some(NEW),
        "the named address, trailing slash gone, is the one to try"
    );
    h
}

#[test]
fn a_device_moves_to_the_address_its_sink_names_and_takes_its_link_along() {
    let mut h = moving_harness();
    h.moved.push(Ok(naming(Some(NEW))));
    h.d.store.queue_push(TS + 1, "b").unwrap();
    h.run_for(61.0, replies);
    // Asked for twice: the attempt, then the sink kept after it.
    assert!(
        h.sink_urls.borrow().iter().all(|u| u == NEW),
        "{:?}",
        h.sink_urls.borrow()
    );
    assert_eq!(
        h.moved.requests()[0].lines[0],
        "b",
        "the batch rode the move"
    );
    assert_eq!(h.d.store.queue_len().unwrap(), 0);
    assert_eq!(h.d.identity.sink_url.as_deref(), Some(NEW));
    assert_eq!(h.d.sink_move, None);
    // Stored, so a restart comes back at the new address.
    let reread = Identity::load_or_create(h._dir.path()).unwrap();
    assert_eq!(reread.sink_url.as_deref(), Some(NEW));
    assert_eq!(
        reread.device_id.as_deref(),
        Some("d_test"),
        "the same device"
    );
    assert_eq!(
        h.d.store.meta_get(META_DASHBOARD_URL).unwrap().as_deref(),
        Some("https://new.example/d/0123456789abcdef"),
        "the link's host moved, its token did not"
    );
    // From now on everything goes there.
    h.moved.push(Ok(naming(Some(NEW))));
    h.d.store.queue_push(TS + 2, "c").unwrap();
    h.run_for(61.0, replies);
    assert_eq!((h.sink.calls(), h.moved.calls()), (1, 2));
}

#[test]
fn a_named_address_that_is_not_serving_yet_costs_nothing() {
    let mut h = moving_harness();
    let failures = h.d.upload_failures;
    h.moved.push(Err(WireError::Server {
        status: 502,
        body: "bad gateway".into(),
    }));
    h.d.store.queue_push(TS + 1, "b").unwrap();
    h.run_for(61.0, replies);
    // Tried once there, then the same batch went to the stored address.
    assert_eq!(h.moved.calls(), 1);
    assert_eq!(h.sink.calls(), 2);
    assert_eq!(h.sink.requests()[1].lines[0], "b");
    assert_eq!(h.d.store.queue_len().unwrap(), 0, "nothing lost");
    assert_eq!(h.d.upload_failures, failures, "not an upload failure");
    assert_eq!(h.d.identity.sink_url.as_deref(), Some(OLD));
    let m = h.d.sink_move.clone().expect("still wanted");
    assert!(m.not_before >= h.now() + SINK_MOVE_RETRY_S - 62.0, "{m:?}");
}

#[test]
fn an_address_that_does_not_name_itself_is_not_moved_to() {
    // Two names that each point at the other cannot bounce a device.
    let mut h = moving_harness();
    h.moved.push(Ok(naming(Some("https://third.example"))));
    h.d.store.queue_push(TS + 1, "b").unwrap();
    h.run_for(61.0, replies);
    assert_eq!(h.moved.calls(), 1);
    assert_eq!(
        h.d.store.queue_len().unwrap(),
        0,
        "the batch was taken there"
    );
    assert_eq!(h.d.identity.sink_url.as_deref(), Some(OLD));
    let m = h.d.sink_move.clone().unwrap();
    assert_eq!(m.url, NEW, "the third address is not followed");
    assert!(m.not_before > h.now());
}

#[test]
fn a_step_down_from_https_or_a_non_address_is_ignored() {
    let mut h = harness(true);
    h.d.identity
        .set_enrolment("d_test", "https://old.example")
        .unwrap();
    let now = h.now();
    for named in [
        "http://new.example",
        "not an address",
        "https://new.example/path",
        "https://OLD.example/",
    ] {
        h.d.note_sink_url(Some(named), now);
        assert_eq!(h.d.sink_move, None, "{named}");
    }
    h.d.note_sink_url(None, now);
    assert_eq!(h.d.sink_move, None);
    // And naming the stored address again ends a move in progress.
    h.d.note_sink_url(Some(NEW), now);
    assert!(h.d.sink_move.is_some());
    h.d.note_sink_url(Some("https://old.example"), now);
    assert_eq!(h.d.sink_move, None);
}
