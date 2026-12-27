//! The index a minute is kept with (2026-12-26, local-v1's `query`): the
//! one the loop publishes from that minute, scored as the minute closes,
//! and none where the loop withholds one. Kept beside the row, never in
//! the upload.

use super::*;

/// The index the history keeps for the minute at `ts`.
fn kept(h: &Harness, ts: i64) -> Option<i64> {
    h.d.store
        .scored_minutes_between(ts, ts + 1)
        .unwrap()
        .first()
        .and_then(|(_, i)| *i)
}

/// Every minute the loop writes is kept with the index it publishes from
/// that minute: the next publication's, at most two seconds on. The round
/// trip moves from minute to minute, so an index a minute stale would not
/// be equal.
#[test]
fn a_minute_is_kept_with_the_index_the_loop_published_from_it() {
    let mut h = harness(false);
    let mut seen = Vec::new();
    for minute in 0..9 {
        let rtt = 8.0 + 45.0 * f64::from(minute % 3);
        let feed = move |_: &str| Some(rtt);
        let before = h.d.minute_index;
        while h.d.minute_index == before {
            h.run_for(0.5, feed);
        }
        let (ts, stored) = h.d.minute_index.unwrap();
        assert_eq!(kept(&h, ts), stored, "the history holds what was scored");
        h.run_for(LIVE_EVERY_S, feed);
        assert_eq!(
            stored,
            h.shared.snapshot().index,
            "minute {ts}: kept as published"
        );
        seen.push(stored);
    }
    assert!(seen.iter().all(Option::is_some), "{seen:?}");
    let distinct: std::collections::BTreeSet<_> = seen.iter().collect();
    assert!(
        distinct.len() >= 2,
        "the index moved with the minutes: {seen:?}"
    );
}

/// A minute the loop withholds the index for (a confirmed outage still
/// open as it closes) is kept with none, never a zero; and the minute's
/// upload carries what it always carried.
#[test]
fn a_minute_in_an_outage_is_kept_with_no_index_and_the_upload_is_unchanged() {
    let mut h = harness(true);
    h.run_for(105.0, replies);
    h.run_for(70.0, |key| if key == "local" { Some(2.0) } else { None });
    assert_eq!(h.d.state(), "wan-down");
    let minutes = h.d.store.scored_minutes_between(0, i64::MAX).unwrap();
    let down: Vec<_> = minutes.iter().filter(|(m, _)| m.outage.is_some()).collect();
    assert!(!down.is_empty(), "a minute closed in the outage");
    assert!(down.iter().all(|(_, i)| i.is_none()), "{down:?}");
    assert_eq!(h.shared.snapshot().index, None, "withheld as published");
    assert!(
        minutes
            .iter()
            .any(|(m, i)| m.outage.is_none() && i.is_some()),
        "the minutes before it were scored"
    );
    let lines = h.minute_lines();
    assert!(!lines.is_empty());
    for line in lines {
        assert!(
            !line.contains("\"idx\"") && !line.contains("\"index\""),
            "the upload is the row: {line}"
        );
    }
}

/// The hour folded once it is over keeps the median of its minutes'
/// indices and how many had one, as `query` serves it.
#[test]
fn the_hour_kept_is_the_median_of_its_minutes_indices() {
    let mut h = harness(false);
    h.run_calm_for(2.0 * 3600.0, 2.0, replies);
    let hours = h.d.store.hours_between(0, i64::MAX).unwrap();
    let full = hours
        .iter()
        .find(|k| k.row.minutes >= 55)
        .expect("a whole hour was folded");
    let (from, to) = (full.row.t, full.row.t + 3600);
    let indices: Vec<Option<i64>> =
        h.d.store
            .scored_minutes_between(from, to)
            .unwrap()
            .into_iter()
            .map(|(_, i)| i)
            .collect();
    assert_eq!(
        (full.row.index, full.row.index_minutes),
        hopsense_core::hours::index_of(indices.into_iter())
    );
    assert!(full.row.index.is_some());
    assert_eq!(full.row.index_minutes, full.row.minutes);
}
