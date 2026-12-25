//! Where the sink says this machine is connected, and what it is enrolled
//! with, for the panel's first lines (2026-10-08, spec/protocol-v1.md
//! `now_on` and `badge`). The words are the sink's and are shown only while
//! the machine is on the network they are about; anything unfit for a
//! screen is dropped rather than shown.

use super::*;
use hopsense_core::wire::NowOn;

fn answering(network: &str, words: &str, badge: Option<&str>) -> IngestResponse {
    IngestResponse {
        now_on: Some(NowOn {
            network: network.into(),
            kind: "tether".into(),
            words: words.into(),
        }),
        badge: badge.map(str::to_string),
        ..FakeSink::accepted(1)
    }
}

/// An enrolled machine on its network after one plain upload, with the
/// fingerprint the daemon is on.
fn on_a_network() -> (Harness, String) {
    let mut h = harness_with(true, T0, |s| {
        s.queue_push(TS, "a").unwrap();
    });
    h.sink.push(Ok(FakeSink::accepted(1)));
    h.d.start();
    h.run_for(0.5, replies);
    assert_eq!(h.sink.calls(), 1);
    let fp = h.d.network_fp.clone().expect("the fake route is a network");
    (h, fp)
}

fn upload(h: &mut Harness, answer: IngestResponse, ts: i64) {
    h.sink.push(Ok(answer));
    h.d.store.queue_push(ts, "b").unwrap();
    h.run_for(61.0, replies);
    // Past the next snapshot, which is published every `LIVE_EVERY_S`.
    h.run_for(LIVE_EVERY_S + 0.5, replies);
}

#[test]
fn the_sinks_words_show_while_the_machine_is_on_the_network_they_are_about() {
    let (mut h, here) = on_a_network();
    assert_eq!(
        h.d.shared.snapshot().network_words,
        None,
        "nothing said yet"
    );

    upload(
        &mut h,
        answering(
            &here,
            "On a phone hotspot · Airtel mobile",
            Some("Enrolled with Example ISP"),
        ),
        TS + 1,
    );
    let snap = h.d.shared.snapshot();
    assert_eq!(
        snap.network_words.as_deref(),
        Some("On a phone hotspot · Airtel mobile")
    );
    assert_eq!(snap.badge.as_deref(), Some("Enrolled with Example ISP"));
    assert_eq!(
        h.d.store.meta_get(META_BADGE).unwrap().as_deref(),
        Some("Enrolled with Example ISP")
    );

    // About another network: not this one's words.
    upload(
        &mut h,
        answering("0000000000000000", "On Example ISP", None),
        TS + 2,
    );
    assert_eq!(h.d.shared.snapshot().network_words, None);
    assert_eq!(
        h.d.shared.snapshot().badge.as_deref(),
        Some("Enrolled with Example ISP"),
        "an answer without a badge keeps the one the sink said"
    );

    // An answer without words: the sink no longer vouches for the last ones.
    upload(&mut h, answering(&here, "On Example ISP", None), TS + 3);
    assert_eq!(
        h.d.shared.snapshot().network_words.as_deref(),
        Some("On Example ISP")
    );
    upload(&mut h, FakeSink::accepted(1), TS + 4);
    assert_eq!(h.d.shared.snapshot().network_words, None);
}

#[test]
fn words_unfit_for_a_screen_are_dropped() {
    let (mut h, here) = on_a_network();
    for bad in [
        "",
        "   ",
        "On a\nnetwork",
        "On a \u{7} network",
        &"x".repeat(hopsense_core::wire::SINK_WORDS_MAX + 1),
    ] {
        upload(&mut h, answering(&here, bad, Some(bad)), TS + 1);
        let snap = h.d.shared.snapshot();
        assert_eq!(snap.network_words, None, "{bad:?}");
        assert_eq!(snap.badge, None, "{bad:?}");
    }
    upload(&mut h, answering(&here, "  On Example ISP  ", None), TS + 2);
    assert_eq!(
        h.d.shared.snapshot().network_words.as_deref(),
        Some("On Example ISP"),
        "trimmed"
    );
}
