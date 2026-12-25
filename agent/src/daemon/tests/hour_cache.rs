//! `Daemon::hour_of` caches its store reads against `Store::generation()` and
//! the wall-clock minute boundary (plus mid-minute event expiry), so the two-
//! second publication loop does not re-run `round_trips_since` and `events`
//! while nothing in the store has moved (2026-12-13).

use super::*;

#[test]
fn hour_of_recomputes_only_when_store_or_minute_moves_and_matches_uncached() {
    let mut h = harness(false);
    // Warm past the start-up settling window and first content check.
    h.run_for(CONTENT_AFTER_NETWORK_CHANGE_S + 120.0, replies);
    h.d.reads.borrow_mut().recomputes = ReadCounts::default();

    // Steady state over 10 minutes: 10 minute flushes (~1/min), not ~360
    // two-second reads. Check parity against uncached across ticks.
    for _ in 0..1200 {
        h.run_for(TICK_S, replies);
        let now = h.now();
        assert_eq!(
            h.d.hour_of(now),
            h.d.hour_of_uncached(now),
            "cached hour_of diverged from uncached at t={now}"
        );
    }
    let count = h.d.reads.borrow().recomputes.hour;
    assert!(
        count <= 15,
        "hour_of recomputed {count} times in 10 minutes (expected <= 15)"
    );
}

#[test]
fn hour_of_cache_invalidates_on_minute_flush_event_and_mid_minute_expiry() {
    let mut h = harness(false);
    h.run_for(CONTENT_AFTER_NETWORK_CHANGE_S + 120.0, replies);

    let now = h.now();
    // Prime the cache at a clean timestamp inside the current minute.
    let minute_start = (now as i64).div_euclid(60) * 60;
    let t0 = minute_start as f64 + 10.0;
    assert_eq!(h.d.hour_of(t0), h.d.hour_of_uncached(t0));

    // A quiet heartbeat must NOT invalidate the cache.
    let before = h.d.reads.borrow().recomputes.hour;
    h.d.store
        .meta_set_quiet(META_LAST_ALIVE, &format!("{}", t0 as i64))
        .unwrap();
    assert_eq!(h.d.hour_of(t0 + 2.0), h.d.hour_of_uncached(t0 + 2.0));
    assert_eq!(
        h.d.reads.borrow().recomputes.hour,
        before,
        "quiet heartbeat must not invalidate hour_of"
    );

    // An event written to the store MUST invalidate the cache immediately.
    let ev_ts = minute_start - 300;
    let ev_id =
        h.d.store
            .open_event(ev_ts, "outage", "critical", "wan", "down")
            .unwrap();
    let with_open = h.d.hour_of(t0 + 4.0);
    assert_eq!(with_open, h.d.hour_of_uncached(t0 + 4.0));
    assert_eq!(with_open.2, 1, "open outage must appear immediately");
    assert_eq!(h.d.reads.borrow().recomputes.hour, before + 1);

    // Closing that event at an old timestamp that expires mid-minute (at t0 + 25 s)
    // must keep parity both before and after its mid-minute expiry.
    let sp = &crate::tray::verdict::spec().sparkline;
    let window = (sp.buckets.max(1) as i64) * (sp.minutes_per_bucket.max(1) * 60);
    // Pick ended_ts so `(t - window) as i64 > ended_ts` flips at `minute_start + 35`.
    let old_end = minute_start + 34 - window;
    h.d.store.close_event(ev_id, old_end).unwrap();
    // Rewrite its start so it sits inside the expiring minute, not at ev_ts.
    let expiring_id =
        h.d.store
            .open_event(old_end - 5, "disruption", "warn", "local", "brief")
            .unwrap();
    h.d.store.close_event(expiring_id, old_end).unwrap();

    // Check parity before and after the mid-minute expiry without any store write.
    let t_before_exp = minute_start as f64 + 34.0;
    let t_after_exp = minute_start as f64 + 36.0;
    let r_before = h.d.hour_of(t_before_exp);
    assert_eq!(r_before, h.d.hour_of_uncached(t_before_exp));
    assert_eq!(r_before.1, 1, "expiring disruption still in window at +34s");

    let r_after = h.d.hour_of(t_after_exp);
    assert_eq!(r_after, h.d.hour_of_uncached(t_after_exp));
    assert_eq!(
        r_after.1, 0,
        "expiring disruption must leave window at +36s"
    );

    // Crossing the wall-clock minute boundary invalidates even without a store write.
    let before_min = h.d.reads.borrow().recomputes.hour;
    let t_next_min = (minute_start + 60) as f64 + 1.0;
    assert_eq!(h.d.hour_of(t_next_min), h.d.hour_of_uncached(t_next_min));
    assert_eq!(
        h.d.reads.borrow().recomputes.hour,
        before_min + 1,
        "crossing a minute boundary must recompute"
    );

    // A backward clock step within the same minute stays equal to uncached.
    assert_eq!(
        h.d.hour_of(t_before_exp),
        h.d.hour_of_uncached(t_before_exp)
    );
}
