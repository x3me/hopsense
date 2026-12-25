//! A dashboard link the sink replaced (security review S11,
//! spec/protocol-v1.md, "A replaced dashboard link"): the agent mints the
//! new token, sends only its hash, and keeps the link once the sink says it
//! is registered, through a lost answer and a refused hash alike.

use super::*;
use hopsense_core::dashlink;

const OLD_LINK: &str = "http://127.0.0.1:1/d/00000000000000000000000000000000";

fn saying(word: &str) -> IngestResponse {
    IngestResponse {
        dashboard_link: Some(word.into()),
        ..FakeSink::accepted(1)
    }
}

fn renew() -> IngestResponse {
    saying(dashlink::RENEW)
}

fn registered() -> IngestResponse {
    saying(dashlink::REGISTERED)
}

fn link_harness() -> Harness {
    let mut h = harness_with(true, T0, |s| {
        s.queue_push(TS, "a").unwrap();
        s.meta_set(META_DASHBOARD_URL, OLD_LINK).unwrap();
    });
    h.sink.push(Ok(renew()));
    h.d.start();
    h.run_for(0.5, replies);
    assert_eq!(h.sink.calls(), 1);
    assert_eq!(
        h.sink.requests()[0].dashboard_token_hash,
        None,
        "nothing asked yet"
    );
    h
}

fn pending(h: &Harness) -> Option<String> {
    h.d.store
        .meta_get(META_DASHBOARD_PENDING)
        .unwrap()
        .filter(|t| !t.is_empty())
}

fn link(h: &Harness) -> Option<String> {
    h.d.store.meta_get(META_DASHBOARD_URL).unwrap()
}

#[test]
fn a_replaced_link_is_minted_sent_as_a_hash_and_kept_once_taken() {
    let mut h = link_harness();
    let token = pending(&h).expect("asked, a token is minted");
    assert_eq!(token.len(), dashlink::TOKEN_LEN);
    assert_eq!(
        link(&h).as_deref(),
        Some(OLD_LINK),
        "kept until the sink takes the new one"
    );

    h.sink.push(Ok(registered()));
    h.d.store.queue_push(TS + 1, "b").unwrap();
    h.run_for(61.0, replies);
    let sent = h.sink.requests()[1].clone();
    assert_eq!(sent.dashboard_token_hash, Some(dashlink::hash(&token)));
    assert!(
        !sent.lines.iter().any(|l| l.contains(&token)),
        "the token itself never travels"
    );
    assert_eq!(
        link(&h),
        Some(format!("http://127.0.0.1:1/d/{token}")),
        "taken: the new link is the one the tray opens"
    );
    assert_eq!(pending(&h), None);

    h.d.store.queue_push(TS + 2, "c").unwrap();
    h.run_for(61.0, replies);
    assert_eq!(
        h.sink.requests()[2].dashboard_token_hash,
        None,
        "sent until taken, not after"
    );
}

#[test]
fn a_hash_whose_answer_was_lost_goes_again_and_is_kept_once_registered() {
    let mut h = link_harness();
    let token = pending(&h).unwrap();
    h.sink.push(Err(WireError::Server {
        status: 502,
        body: "bad gateway".into(),
    }));
    h.d.store.queue_push(TS + 1, "b").unwrap();
    h.run_for(61.0, replies);
    assert_eq!(
        pending(&h).as_deref(),
        Some(token.as_str()),
        "no answer, nothing decided"
    );
    assert_eq!(link(&h).as_deref(), Some(OLD_LINK));

    h.sink.push(Ok(registered()));
    h.run_for(61.0, replies);
    let requests = h.sink.requests();
    assert!(requests.len() >= 3, "{}", requests.len());
    assert!(
        requests[1..]
            .iter()
            .all(|r| r.dashboard_token_hash.as_deref() == Some(dashlink::hash(&token).as_str())),
        "the same token both times"
    );
    assert_eq!(link(&h), Some(format!("http://127.0.0.1:1/d/{token}")));
    assert_eq!(pending(&h), None);
}

#[test]
fn a_hash_the_sink_did_not_take_is_replaced_by_a_new_token() {
    let mut h = link_harness();
    let first = pending(&h).unwrap();
    h.sink.push(Ok(renew()));
    h.d.store.queue_push(TS + 1, "b").unwrap();
    h.run_for(61.0, replies);
    assert_eq!(
        h.sink.requests()[1].dashboard_token_hash,
        Some(dashlink::hash(&first))
    );
    let second = pending(&h).expect("still asked: another token");
    assert_ne!(first, second, "a refused token is never sent again");
    assert_eq!(link(&h).as_deref(), Some(OLD_LINK));

    h.sink.push(Ok(registered()));
    h.d.store.queue_push(TS + 2, "c").unwrap();
    h.run_for(61.0, replies);
    assert_eq!(
        h.sink.requests()[2].dashboard_token_hash,
        Some(dashlink::hash(&second))
    );
    assert_eq!(link(&h), Some(format!("http://127.0.0.1:1/d/{second}")));
}

#[test]
fn a_token_the_sink_neither_asks_for_nor_holds_is_dropped_and_the_link_kept() {
    // A token left from an interrupted run, sent to a sink that no longer
    // asks and does not hold it (restored from before it asked, say).
    let mut h = harness_with(true, T0, |s| {
        s.queue_push(TS, "a").unwrap();
        s.meta_set(META_DASHBOARD_URL, OLD_LINK).unwrap();
        s.meta_set(META_DASHBOARD_PENDING, "ffffffffffffffffffffffffffffffff")
            .unwrap();
    });
    h.d.start();
    h.run_for(0.5, replies);
    assert_eq!(
        h.sink.requests()[0].dashboard_token_hash,
        Some(dashlink::hash("ffffffffffffffffffffffffffffffff"))
    );
    assert_eq!(
        link(&h).as_deref(),
        Some(OLD_LINK),
        "a silent answer keeps no new link"
    );
    assert_eq!(
        pending(&h),
        None,
        "and the token is dropped, not sent again"
    );

    // `registered` to an upload that carried no hash keeps nothing either.
    h.sink.push(Ok(registered()));
    h.d.store.queue_push(TS + 1, "b").unwrap();
    h.run_for(61.0, replies);
    assert_eq!(h.sink.requests()[1].dashboard_token_hash, None);
    assert_eq!(link(&h).as_deref(), Some(OLD_LINK));

    // A value that is not a token is not one, and never travels.
    h.d.store.meta_set(META_DASHBOARD_PENDING, "short").unwrap();
    h.d.store.queue_push(TS + 2, "c").unwrap();
    h.run_for(61.0, replies);
    assert_eq!(h.sink.requests()[2].dashboard_token_hash, None);
}
