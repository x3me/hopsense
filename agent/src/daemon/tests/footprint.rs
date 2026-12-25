//! What the loop costs a machine: reads that were repeated for nothing
//! (an outside review of the code, 2026-10-14). Each count here was
//! several times higher before, and each read was a process on some
//! platform.

use super::*;
use hopsense_core::platform::IfaceKind;

/// `network()` was asked several times a publication and each call asked
/// the neighbour cache again, which on a Mac ran `arp -n`: about four
/// processes a second, a millisecond of CPU each (2026-10-14). The
/// gateway's address is read once a tick, and still every tick, so a new
/// router behind the same address is seen within one.
#[test]
fn the_gateway_is_looked_up_once_a_tick_however_many_ask() {
    let mut h = harness(false);
    h.run_for(10.0, replies);
    let before = h.net.gateway_mac_calls.get();
    // 120 ticks, 30 publications and a minute's flush.
    h.run_for(60.0, replies);
    let calls = h.net.gateway_mac_calls.get() - before;
    assert_eq!(calls, 120, "one lookup a tick");
}

/// The Wi-Fi link was read every tick and every other reading dropped by
/// the watch's one-a-second rule; on Linux each read is `iw dev link`, and
/// 86,000 of them a day were for nothing (2026-10-14). The signal strip's
/// five-second buckets still get a reading a second.
#[test]
fn the_wifi_link_is_read_only_when_the_watch_takes_a_reading() {
    let mut h = harness(false);
    h.net
        .set_route_on("wlan0", IfaceKind::Wifi, "192.168.1.1", "aa:bb:cc:dd:ee:01");
    h.net.set_link(Some(wifi_link("aa:bb:cc:dd:ee:10", 866.0)));
    h.run_for(10.0, replies);
    let before = h.net.wifi_link_calls.get();
    let signal_before = h.d.sig_readings.len();
    h.run_for(60.0, replies);
    let calls = h.net.wifi_link_calls.get() - before;
    assert_eq!(calls, 60, "one read a second");
    assert_eq!(
        h.d.sig_readings.len() - signal_before,
        60,
        "each one a signal reading"
    );
}

/// A due speed check that was waiting for this machine to go quiet asked
/// the platform whether the link is metered on every tick of the wait: on
/// Linux a helper program twice a second, for up to half an hour. The
/// answer stands a minute while the check waits.
#[test]
fn a_waiting_check_asks_whether_the_link_is_metered_once_a_minute() {
    let mut h = harness(false);
    busy(&mut h, CONTENT_AFTER_NETWORK_CHANGE_S + 30.0);
    assert_eq!(h.content.count(), 0, "due, and held back by a download");
    let before = h.net.metered_calls.get();
    busy(&mut h, 300.0);
    let calls = h.net.metered_calls.get() - before;
    assert_eq!(h.content.count(), 0, "still waiting");
    // Five minute rows ask once each, and the waiting check as often.
    assert!(
        (5..=11).contains(&calls),
        "{calls} asks in five minutes of waiting"
    );
}

/// A check never starts on the answer it waited with. The link is marked
/// metered seconds before the machine has been quiet for long enough, well
/// inside the minute the last answer stands for: no check, as when every
/// tick asked. The same wait on a link that stays unmetered ends in a check.
#[test]
fn a_link_that_turns_metered_while_a_check_waits_gets_no_check() {
    for turns_metered in [true, false] {
        let mut h = harness(false);
        // Due at the end of this, and asked about then: the answer stands
        // until a minute later.
        busy(&mut h, CONTENT_AFTER_NETWORK_CHANGE_S);
        busy(&mut h, 15.0);
        h.run_for(CONTENT_QUIET_S - 10.0, replies);
        assert_eq!(h.content.count(), 0, "not yet quiet for long enough");
        if turns_metered {
            h.net.metered.set(Some(true));
        }
        h.run_for(20.0, replies);
        assert!(
            h.now() - (T0 + CONTENT_AFTER_NETWORK_CHANGE_S) < CONTENT_METERED_REUSE_S,
            "inside the minute the first answer stands for"
        );
        if turns_metered {
            assert_eq!(h.content.count(), 0, "a metered link pays for nothing");
            assert!(h.d.content.skipped_metered);
        } else {
            assert_eq!(h.content.count(), 1, "quiet and unmetered: checked");
        }
    }
}

/// Reliability over a week of watched minutes and this network's checks
/// were read again at every publication, every two seconds, though their
/// rows change only when the store is written: about half the loop's CPU on
/// a laptop (2026-10-14). A read now stands until this agent writes
/// anything or a minute passes.
#[test]
fn a_store_read_stands_until_something_is_written_or_a_minute_passes() {
    let mut h = harness(false);
    h.run_for(10.0, replies);
    let net = h.d.network().unwrap().fingerprint;
    let now = h.now();
    h.d.store
        .put_test(&recorded_check(now as i64 - 600, &net, 100.0, 50.0))
        .unwrap();
    assert_eq!(
        h.d.speed_history(&net, None, now).unwrap().len(),
        1,
        "this agent's own write is read at once"
    );
    // A row this connection did not write leaves its generation where it
    // was, which is how a cached read can be told from a fresh one here.
    let other = Store::open(&h._dir.path().join("history.db")).unwrap();
    other
        .put_test(&recorded_check(now as i64 - 300, &net, 120.0, 50.0))
        .unwrap();
    assert_eq!(
        h.d.speed_history(&net, None, now + 30.0).unwrap().len(),
        1,
        "nothing written here: the read stands"
    );
    assert_eq!(
        h.d.speed_history(&net, None, now + STORE_READS_MAX_AGE_S + 1.0)
            .unwrap()
            .len(),
        2,
        "a minute on, read again"
    );
    // Another network's checks are another read.
    assert!(
        h.d.speed_history("ffffffffffffffff", None, now + 62.0)
            .unwrap()
            .is_empty()
    );
    assert_eq!(h.d.speed_history(&net, None, now + 63.0).unwrap().len(), 2);
    // The thirty days are applied to the cached rows at each call, so a
    // check ageing out leaves a cached read when it would leave a fresh one.
    let edge = now - 600.0 + score::BASELINE_DAYS * 86_400.0;
    assert_eq!(h.d.speed_history(&net, None, edge - 10.0).unwrap().len(), 2);
    assert_eq!(
        h.d.speed_history(&net, None, edge + 10.0).unwrap().len(),
        1,
        "a cached read drops it as a fresh one would"
    );
}

/// The upload queue was counted at every publication and four meta rows
/// read with it, the last upload's twice. The count walks the whole queue,
/// which is thousands of lines on a computer that is not enrolled or whose
/// sink is away. Both now stand as the reads above do.
#[test]
fn the_queue_is_counted_and_the_shown_meta_rows_read_after_a_write_or_a_minute() {
    let mut h = harness(false);
    h.run_for(10.0, replies);
    let now = h.now();
    let tenant = |h: &Harness, at: f64| h.d.published_meta(at).tenant;
    h.d.store.queue_push(now as i64, "{}").unwrap();
    h.d.store.meta_set(META_TENANT, "Example ISP").unwrap();
    let queued = h.d.queue_len_now(now);
    assert!(queued >= 1, "this agent's own write is counted at once");
    assert_eq!(tenant(&h, now).as_deref(), Some("Example ISP"));
    assert_eq!(h.d.compose_live(now).upload.queue_len, queued);

    // Rows another connection wrote move no generation here.
    let other = Store::open(&h._dir.path().join("history.db")).unwrap();
    other.queue_push(now as i64, "{}").unwrap();
    other.meta_set(META_TENANT, "Another ISP").unwrap();
    assert_eq!(
        h.d.queue_len_now(now + 30.0),
        queued,
        "nothing written here: the count stands"
    );
    assert_eq!(tenant(&h, now + 30.0).as_deref(), Some("Example ISP"));
    let later = now + STORE_READS_MAX_AGE_S + 1.0;
    assert_eq!(
        h.d.queue_len_now(later),
        queued + 1,
        "a minute on, counted again"
    );
    assert_eq!(tenant(&h, later).as_deref(), Some("Another ISP"));

    // An enrolment by another process is such a write, and the loop looks
    // for one: what it shows of the store is read again when it does.
    other.queue_push(now as i64, "{}").unwrap();
    other.meta_set(META_TENANT, "A third ISP").unwrap();
    assert_eq!(tenant(&h, later + 1.0).as_deref(), Some("Another ISP"));
    h.d.reload_identity();
    assert_eq!(tenant(&h, later + 2.0).as_deref(), Some("A third ISP"));
    assert_eq!(h.d.queue_len_now(later + 2.0), queued + 2);
}

/// One publication read the last upload's row twice, for `live.json` and
/// for the tray: both now take it from one read.
#[test]
fn the_tray_and_the_live_file_show_the_same_last_upload() {
    let mut h = harness(true);
    h.run_for(135.0, replies);
    let live = h.d.compose_live(h.now());
    let shown = live.upload.last_upload_ts;
    assert!(shown.is_some(), "the first minute was uploaded");
    assert_eq!(h.shared.snapshot().last_upload_ts, shown);
}

/// Every accepted upload, one a minute, stored the upload's health again:
/// no error, no failures, failing since never, no version refused, each
/// the value its row already held. A value another connection puts in a
/// row shows whether this agent stored it again, and it does only at the
/// first upload of a run and when the value changes.
#[test]
fn a_healthy_upload_stores_its_health_once_and_then_only_what_changes() {
    const HEALTH: [&str; 4] = [
        META_LAST_UPLOAD_ERROR,
        META_UPLOAD_FAILURES,
        META_UPLOAD_FAILING_SINCE,
        META_INCOMPATIBLE_VERSION,
    ];
    let mut h = harness_with(true, T0, |s| {
        s.meta_set(META_LAST_UPLOAD_ERROR, "the last run's error")
            .unwrap();
    });
    h.d.start();
    h.run_for(135.0, replies);
    let stored = |h: &Harness, key: &str| h.d.store.meta_get(key).unwrap().unwrap_or_default();
    assert!(h.sink.calls() >= 1, "the first minute went up");
    assert_eq!(
        HEALTH.map(|key| stored(&h, key)),
        ["", "0", "", ""].map(String::from),
        "this run's first upload stores every row, whatever the last run left"
    );

    let other = Store::open(&h._dir.path().join("history.db")).unwrap();
    for key in HEALTH {
        other.meta_set(key, "not stored again").unwrap();
    }
    let (uploads, last) = (h.sink.calls(), stored(&h, META_LAST_UPLOAD));
    h.run_for(180.0, replies);
    assert!(h.sink.calls() >= uploads + 2, "healthy uploads went on");
    assert_ne!(stored(&h, META_LAST_UPLOAD), last, "their time is stored");
    for key in HEALTH {
        assert_eq!(stored(&h, key), "not stored again", "{key}");
    }

    // A failure is a change, and so is the success after it.
    h.sink
        .push(Err(WireError::Network("connection refused".into())));
    h.run_for(70.0, replies);
    assert_eq!(stored(&h, META_UPLOAD_FAILURES), "1");
    assert!(stored(&h, META_LAST_UPLOAD_ERROR).contains("connection refused"));
    assert_ne!(stored(&h, META_UPLOAD_FAILING_SINCE), "not stored again");
    h.run_for(UPLOAD_BACKOFF_MAX_S + 70.0, replies);
    assert_eq!(h.d.upload_failures, 0, "the sink took the next batch");
    assert_eq!(
        [
            META_LAST_UPLOAD_ERROR,
            META_UPLOAD_FAILURES,
            META_UPLOAD_FAILING_SINCE
        ]
        .map(|key| stored(&h, key)),
        ["", "0", ""].map(String::from),
        "a restart reads the cleared values"
    );
}

/// The version notice rides on every upload's answer and was stored each
/// time, once a minute, because the time it was heard had moved. It is
/// stored when what it offers changes and once an hour otherwise, while
/// the notice in memory, which `live.json` shows, is always the newest.
#[test]
fn the_same_version_notice_is_stored_once_an_hour_not_with_every_upload() {
    let mut h = harness(true);
    let offer = |latest: &str| AgentVersion {
        latest: latest.into(),
        download_url: Some("http://127.0.0.1:1/dl".into()),
        sha256: None,
        notes_url: None,
        min_supported: None,
    };
    let answer = |h: &Harness, latest: &str| {
        let mut resp = FakeSink::accepted(1);
        resp.agent = Some(offer(latest));
        h.sink.push(Ok(resp));
    };
    answer(&h, "9.9.9");
    h.run_for(135.0, replies);
    let first = UpdateNotice::load(&h.d.store).expect("stored when first heard");
    assert_eq!(first.latest, "9.9.9");

    for _ in 0..5 {
        answer(&h, "9.9.9");
        h.run_for(60.0, replies);
    }
    let kept = h.d.update.clone().unwrap();
    assert!(
        kept.checked_ts >= first.checked_ts + 240,
        "in memory it is the newest: {} after {}",
        kept.checked_ts,
        first.checked_ts
    );
    assert_eq!(
        UpdateNotice::load(&h.d.store).unwrap(),
        first,
        "the same offer five minutes on: not stored again"
    );

    // Another version is a change, stored at once.
    answer(&h, "10.0.0");
    h.run_for(60.0, replies);
    let second = UpdateNotice::load(&h.d.store).unwrap();
    assert_eq!(second.latest, "10.0.0");

    // And an hour of the same one stores its time once more.
    for _ in 0..61 {
        answer(&h, "10.0.0");
        h.run_for(60.0, replies);
    }
    let hour_on = UpdateNotice::load(&h.d.store).unwrap();
    assert!(hour_on.same_offer(&second));
    assert!(
        hour_on.checked_ts >= second.checked_ts + 3600,
        "{} after {}",
        hour_on.checked_ts,
        second.checked_ts
    );
}

/// The loop's notices were kept for the life of the process, though only
/// the last five are ever shown. A bounded number is kept, the newest.
#[test]
fn the_loops_notices_are_kept_to_a_bound_and_the_newest_stay() {
    let mut h = harness(false);
    h.run_for(5.0, replies);
    for n in 0..(NOTIFICATIONS_KEPT * 3) {
        let now = h.now();
        h.d.desktop_notice(now, &format!("notice {n}"), "said");
        h.run_for(TICK_S, replies);
    }
    assert_eq!(h.d.notifications.len(), NOTIFICATIONS_KEPT);
    let newest = NOTIFICATIONS_KEPT * 3 - 1;
    assert_eq!(
        h.d.compose_live(h.now()).notifications,
        (0..5)
            .map(|back| format!("notice {}", newest - back))
            .collect::<Vec<_>>(),
        "the five `live.json` shows are still the newest, newest first"
    );
}

#[test]
fn a_cached_read_is_fresh_only_on_the_same_generation_and_inside_the_minute() {
    assert!(StoreReads::fresh(7, 100.0, 7, 100.0));
    assert!(StoreReads::fresh(
        7,
        100.0,
        7,
        100.0 + STORE_READS_MAX_AGE_S - 0.5
    ));
    assert!(!StoreReads::fresh(
        7,
        100.0,
        7,
        100.0 + STORE_READS_MAX_AGE_S
    ));
    assert!(
        !StoreReads::fresh(7, 100.0, 8, 100.5),
        "something was written"
    );
    assert!(
        !StoreReads::fresh(7, 100.0, 7, 99.0),
        "a clock that went back"
    );
}

/// The floor that decides whether a minute carried traffic was a tenth of
/// the newest check alone, so one slow or fast reading moved it until the
/// next check; the decision is the median of the recent checks.
#[test]
fn the_busy_floor_is_a_tenth_of_the_median_of_the_last_checks_not_the_newest() {
    let mut h = harness(false);
    h.run_for(10.0, replies);
    let net = h.d.network().unwrap().fingerprint;
    let t = h.now() as i64;
    // Oldest first; the newest read 20 Mbps mid-roam.
    for (i, down) in [200.0, 210.0, 20.0].into_iter().enumerate() {
        h.d.store
            .put_test(&recorded_check(t - 3000 + i as i64 * 600, &net, down, 50.0))
            .unwrap();
    }
    h.d.refresh_busy_floor(h.now());
    assert_eq!(h.d.busy_floor_bps, load::busy_floor_bps(Some(200.0)));
    // Only the last three count: a fourth, older and slower, changes nothing.
    h.d.store
        .put_test(&recorded_check(t - 9000, &net, 5.0, 5.0))
        .unwrap();
    h.d.refresh_busy_floor(h.now());
    assert_eq!(h.d.busy_floor_bps, load::busy_floor_bps(Some(200.0)));
}

/// `recent.json` was rewritten every five seconds whether or not anything
/// read it: two thirds of what the agent wrote to disk, 0.6 GB a day
/// (2026-10-14). It is rewritten every minute, for a report file's half
/// hour, and every five seconds while the details window is open, which
/// says so at each refresh.
#[test]
fn the_half_hour_file_is_rewritten_every_minute_and_every_five_seconds_while_the_window_is_open() {
    let mut h = harness(false);
    let path = h.d.state_dir.join("recent.json");
    let written = |p: &std::path::Path| -> f64 {
        serde_json::from_str::<hopsense_core::recent::RecentFile>(
            &std::fs::read_to_string(p).unwrap(),
        )
        .unwrap()
        .t
    };
    h.run_for(5.0, replies);
    let first = written(&path);
    h.run_for(30.0, replies);
    assert_eq!(
        written(&path),
        first,
        "nobody looking: not rewritten within the minute"
    );
    h.run_for(30.0, replies);
    assert!(written(&path) > first, "but every minute");

    let mark = h.d.state_dir.join(hopsense_core::recent::PANEL_OPEN_FILE);
    std::fs::write(&mark, format!("{}", h.now())).unwrap();
    let before = written(&path);
    h.run_for(1.5, replies);
    let opened = written(&path);
    assert!(opened > before, "rewritten as soon as the window is seen");
    std::fs::write(&mark, format!("{}", h.now())).unwrap();
    h.run_for(5.0, replies);
    assert!(
        written(&path) >= opened + 5.0,
        "every five seconds while it is open"
    );

    // The window gone: its mark ages past `PANEL_OPEN_FRESH_S`.
    h.run_for(15.0, replies);
    let last = written(&path);
    h.run_for(30.0, replies);
    assert_eq!(written(&path), last, "back to once a minute");
}

/// `live.json` stays readable by every reader after it lost its layout.
#[test]
fn the_live_file_is_compact_and_still_whole() {
    let mut h = harness(false);
    h.run_for(5.0, replies);
    let text = std::fs::read_to_string(h.d.state_dir.join("live.json")).unwrap();
    assert!(!text.contains('\n'), "compact");
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert!(v.get("t").is_some(), "{text}");
}

/// The minute our own speed check ran in was counted as busy, so the
/// video-call and gaming verdicts were judged largely on our own test: a
/// third of a week's busy minutes on this laptop sat beside a check
/// (decided 2026-10-14). It is now
/// `check`, neither quiet nor busy, and the minutes around it are what
/// they were.
#[test]
fn the_minute_our_own_check_ran_in_is_tagged_check() {
    let mut h = harness(false);
    h.run_for(CONTENT_AFTER_NETWORK_CHANGE_S + 1.0, replies);
    assert_eq!(h.content.count(), 1, "the network's first check ran");
    let ran = h.d.content.last_test;
    h.run_for(180.0, replies);
    let rows = h.d.store.minutes_since(0).unwrap();
    // A row holds the minute before its flush, which need not be the
    // minute its label names: look beside the check, not at one label.
    let checked: Vec<i64> = rows
        .iter()
        .filter(|r| r.load == hopsense_core::minute::LOAD_CHECK)
        .map(|r| r.ts)
        .collect();
    assert!(
        !checked.is_empty() && checked.len() <= 2,
        "only the minutes it ran in: {:?}",
        rows.iter()
            .map(|r| (r.ts, r.load.as_str()))
            .collect::<Vec<_>>()
    );
    assert!(
        checked.iter().all(|&ts| (ts as f64 - ran).abs() <= 120.0),
        "{checked:?} beside {ran}"
    );
    assert!(
        rows.iter()
            .filter(|r| r.ts as f64 > ran + 120.0)
            .all(|r| r.load == "idle"),
        "the minutes after it are what they were"
    );
}

/// The `last_alive` heartbeat (every ten seconds then) is read only at
/// start-up to detect a disappearance, yet writing it through `meta_set`
/// bumped SQLite's `total_changes` (`Store::generation`) six times a minute
/// and invalidated every cached store read (2026-12-05).
#[test]
fn the_heartbeat_does_not_invalidate_cached_store_reads() {
    let mut h = harness(false);
    // Warm past the start-up settling window and first content check so the
    // ten-minute window reflects steady-state minute flushes + heartbeats.
    h.run_for(CONTENT_AFTER_NETWORK_CHANGE_S + 120.0, replies);
    let beat_before = h.d.store.meta_get(META_LAST_ALIVE).unwrap();
    h.d.reads.borrow_mut().recomputes = ReadCounts::default();
    h.run_for(600.0, replies);
    let c = h.d.reads.borrow().recomputes;
    let beat_after = h.d.store.meta_get(META_LAST_ALIVE).unwrap();
    eprintln!("D1 unenrolled 10m recomputes: {c:?}");

    // Enrolled steady state (10 minute flushes + 10 uploads).
    let mut he = harness(true);
    he.run_for(CONTENT_AFTER_NETWORK_CHANGE_S + 120.0, replies);
    he.d.reads.borrow_mut().recomputes = ReadCounts::default();
    he.run_for(600.0, replies);
    let ce = he.d.reads.borrow().recomputes;
    eprintln!("D1 enrolled 10m recomputes: {ce:?}");

    assert_ne!(beat_before, beat_after, "heartbeat still persisted");
    // Unenrolled steady state over 10 minutes has 10 minute flushes (~1/min),
    // not ~60 driven by the 10 s heartbeat. (`queue_len` and `meta` stay at 60
    // while unenrolled only because `reload_identity` runs every 10 s and
    // calls `forget_others_rows` unconditionally; tested enrolled below.)
    for (name, count) in [
        ("reliability", c.reliability),
        ("speed", c.speed),
        ("band_change", c.band_change),
    ] {
        assert!(
            count <= 15,
            "{name} recomputed {count} times in 10 minutes (expected <= 15; all={c:?})"
        );
    }
    // Enrolled steady state: 10 minute flushes + 10 uploads (~20), down from
    // 70 when the 10 s heartbeat moved Store::generation().
    for (name, count) in [
        ("reliability", ce.reliability),
        ("speed", ce.speed),
        ("band_change", ce.band_change),
        ("queue_len", ce.queue_len),
        ("meta", ce.meta),
    ] {
        assert!(
            count <= 25,
            "enrolled {name} recomputed {count} times in 10 minutes (expected <= 25; all={ce:?})"
        );
    }
}

/// F2: an unenrolled daemon writes minutes to local history without
/// duplicating them into the upload queue (S06 drops pre-enrolment queue
/// lines at enrolment anyway); an enrolled daemon keeps queueing them.
#[test]
fn unenrolled_minutes_do_not_queue_while_enrolled_ones_do() {
    let queued_minutes = |h: &Harness| {
        h.d.store
            .queue_peek(100)
            .unwrap()
            .into_iter()
            .filter(|(_, line)| line.contains("\"type\":\"minute\""))
            .count()
    };
    let mut unenrolled = harness(false);
    unenrolled.run_for(345.0, replies);
    let local_rows = unenrolled.rows();
    let unenrolled_min_q = queued_minutes(&unenrolled);
    assert!(local_rows >= 5, "local history keeps minutes: {local_rows}");
    assert_eq!(
        unenrolled_min_q, 0,
        "unenrolled daemon queued {unenrolled_min_q} minute line(s) for {local_rows} minutes"
    );

    let mut enrolled = harness(true);
    enrolled.d.deps.sink = None;
    enrolled.run_for(345.0, replies);
    let enrolled_rows = enrolled.rows();
    let enrolled_min_q = queued_minutes(&enrolled);
    assert!(enrolled_rows >= 5, "enrolled minutes: {enrolled_rows}");
    assert_eq!(
        enrolled_min_q, enrolled_rows,
        "enrolled daemon must still queue every minute (queued={enrolled_min_q}, rows={enrolled_rows})"
    );
}

/// What ten minutes of an enrolled machine with its details window closed
/// write into the state folder: `live.json` replaced every ten seconds
/// (every five until 2026-12-13: 120 writes), `recent.json` every minute,
/// and what the store appends to its write-ahead log, printed so a change
/// can be measured before and after. On 2026-12-13 that was 576,800 bytes
/// on 71 ticks: the ten-second heartbeat 60 of them and 206,000 bytes (a
/// heartbeat a minute measured 370,800 on 21), the minute rows, their
/// upload queue and its trimming the rest; one transaction for a minute's
/// row and its queue line measured the same bytes. Since 2026-12-14 the
/// heartbeat rides on the minute's row: on a Mac, 552,080 bytes on 70
/// ticks before and 346,080 on 20 after.
#[cfg(unix)]
#[test]
fn what_ten_unwatched_minutes_write() {
    use std::os::unix::fs::MetadataExt;
    let mut h = harness(true);
    h.run_for(120.0, replies);
    let dir = h._dir.path().to_path_buf();
    let stamp = |name: &str| {
        std::fs::metadata(dir.join(name))
            .map(|m| (m.ino(), m.mtime(), m.mtime_nsec()))
            .ok()
    };
    let wal = || {
        std::fs::metadata(dir.join("history.db-wal"))
            .map(|m| m.len())
            .unwrap_or(0)
    };
    let (mut live, mut recent) = (0, 0);
    let (mut live_at, mut recent_at) = (stamp("live.json"), stamp("recent.json"));
    let wal_before = wal();
    let mut wal_last = wal_before;
    let mut wal_grew = 0;
    for _ in 0..1200 {
        h.run_for(0.5, replies);
        let l = stamp("live.json");
        if l != live_at {
            live += 1;
            live_at = l;
        }
        let r = stamp("recent.json");
        if r != recent_at {
            recent += 1;
            recent_at = r;
        }
        let w = wal();
        assert!(w >= wal_last, "no checkpoint inside the measurement");
        if w > wal_last {
            wal_grew += 1;
        }
        wal_last = w;
    }
    let wal_bytes = wal() - wal_before;
    eprintln!(
        "ten unwatched minutes: live.json {live}, recent.json {recent}, \
         WAL grew on {wal_grew} ticks by {wal_bytes} bytes"
    );
    assert_eq!(live, 60, "live.json every ten seconds");
    assert_eq!(recent, 10, "recent.json every minute");
    // Twice a minute: the minute's row with the heartbeat riding on it,
    // and the upload.
    assert!(
        wal_grew <= 25 && wal_bytes <= 430_000,
        "the store writes twice a minute: {wal_grew} ticks, {wal_bytes} bytes"
    );
}

/// The `t` a published file carries: when it was written.
fn written_at(p: &std::path::Path) -> f64 {
    serde_json::from_str::<serde_json::Value>(&std::fs::read_to_string(p).unwrap()).unwrap()["t"]
        .as_f64()
        .unwrap()
}

/// A local reader (`hopsense-agent stream`, spec/local-v1.md) gets what
/// the details window gets, file by file: `reader-live` has `live.json`
/// written every two seconds and leaves `recent.json` at once a minute, so
/// a bar that reads only the reading now does not have the half hour
/// rewritten every five seconds for nobody; `reader-recent` has the half
/// hour every five seconds. Each falls back once its mark is gone.
#[test]
fn a_stream_mark_speeds_only_the_file_it_reads() {
    let mut h = harness(false);
    let live = h.d.state_dir.join("live.json");
    let recent = h.d.state_dir.join("recent.json");
    let reader_live = h.d.state_dir.join(hopsense_core::recent::READER_LIVE_FILE);
    let reader_recent =
        h.d.state_dir
            .join(hopsense_core::recent::READER_RECENT_FILE);
    h.run_for(12.0, replies);
    // Counts the writes of `path` over `ticks` half-second ticks, with
    // `mark` rewritten before each as a stream does.
    let count = |h: &mut Harness, path: &std::path::Path, mark: Option<&std::path::Path>| {
        let mut gaps = Vec::new();
        let mut last = written_at(path);
        for _ in 0..40 {
            if let Some(m) = mark {
                std::fs::write(m, format!("{}", h.now())).unwrap();
            }
            h.run_for(0.5, replies);
            let t = written_at(path);
            if t > last {
                gaps.push(t - last);
                last = t;
            }
        }
        gaps
    };

    // `reader-live` alone: a live write every two seconds; the half hour
    // is not sped up.
    let recent_before = written_at(&recent);
    let gaps = count(&mut h, &live, Some(&reader_live));
    assert!(
        gaps.len() >= 9 && gaps.iter().all(|&dt| dt <= 2.0 + 1e-6),
        "live.json every 2 s while a stream reads it: {gaps:?}"
    );
    let recent_now = written_at(&recent);
    assert!(
        recent_now == recent_before || recent_now - recent_before >= 60.0 - 1e-6,
        "recent.json only once a minute for a reader of live.json alone"
    );

    // `reader-recent`: the half hour every five seconds.
    std::fs::remove_file(&reader_live).unwrap();
    let gaps = count(&mut h, &recent, Some(&reader_recent));
    assert!(
        (3..=5).contains(&gaps.len()) && gaps[1..].iter().all(|&dt| dt <= 5.0 + 1e-6),
        "recent.json every 5 s while a stream reads it: {gaps:?}"
    );

    // Both gone, as a stream that ended leaves them: live back to every
    // ten seconds.
    std::fs::remove_file(&reader_recent).unwrap();
    h.run_for(2.0, replies);
    let gaps = count(&mut h, &live, None);
    assert!(
        gaps.iter().all(|&dt| dt >= 10.0 - 1e-6),
        "live.json every 10 s again: {gaps:?}"
    );
}

/// A mark that is a FIFO would hold the loop in `open(2)` until a writer
/// came, and a link would be followed. Both are refused, and read as no
/// mark.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn a_mark_that_is_not_a_file_is_not_waited_on_or_followed() {
    let mut h = harness(false);
    let mark = h.d.state_dir.join(hopsense_core::recent::READER_LIVE_FILE);
    let target = h.d.state_dir.join("elsewhere");
    std::fs::write(&target, format!("{}", h.now())).unwrap();
    std::os::unix::fs::symlink(&target, &mark).unwrap();
    let now = h.now();
    assert!(!h.d.live_watched(now), "a link is not a mark");
    std::fs::remove_file(&mark).unwrap();
    let c = std::ffi::CString::new(mark.as_os_str().as_encoded_bytes()).unwrap();
    // SAFETY: a valid C string; mkfifo only creates a node.
    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
    assert!(
        !h.d.live_watched(now + 2.0),
        "a FIFO is refused, not waited on"
    );
}

/// On Linux the files rewritten while someone watches are kept in memory
/// (`statedir::live_dir`, the runtime folder), so watching costs no disk
/// writes. The agent writes both there and reads the readers' marks there;
/// after its first write the copies an older release left in the state
/// folder are taken away, so a reader of that release finds no agent rather
/// than a reading that never changes; and it takes `live.json` away there
/// when it stops.
#[test]
fn the_live_files_are_written_in_the_live_folder_and_the_old_copies_go() {
    use hopsense_core::statedir::{LIVE_FILE, LIVE_FILES, RECENT_FILE};
    let mut h = harness(false);
    let runtime = tempfile::tempdir().unwrap();
    let live_dir = runtime.path().join("hopsense");
    std::fs::create_dir(&live_dir).unwrap();
    h.d.live_dir = live_dir.clone();
    let state = h.d.state_dir.clone();
    for name in LIVE_FILES {
        std::fs::write(state.join(name), br#"{"t": 1.0}"#).unwrap();
    }
    std::fs::write(state.join("tray-anchor.json"), b"{}").unwrap();

    h.run_for(5.0, replies);
    assert!(written_at(&live_dir.join(LIVE_FILE)) > 1.0);
    assert!(written_at(&live_dir.join(RECENT_FILE)) > 1.0);
    for name in LIVE_FILES {
        assert!(!state.join(name).exists(), "{name}: the old copy is gone");
    }
    assert!(
        state.join("tray-anchor.json").exists(),
        "nothing else in the state folder is touched"
    );
    assert!(state.join("history.db").exists());

    // A stream's mark is read where the files are.
    let before = written_at(&live_dir.join(RECENT_FILE));
    for _ in 0..12 {
        std::fs::write(
            live_dir.join(hopsense_core::recent::READER_RECENT_FILE),
            format!("{}", h.now()),
        )
        .unwrap();
        h.run_for(0.5, replies);
    }
    assert!(
        written_at(&live_dir.join(RECENT_FILE)) > before,
        "recent.json sped up by a mark in the live folder"
    );
    assert!(
        !state.join(RECENT_FILE).exists(),
        "and never written in the state folder again"
    );

    // A runtime folder emptied under a running agent is made again.
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::remove_dir_all(&live_dir).unwrap();
        h.run_for(11.0, replies);
        assert!(live_dir.join(LIVE_FILE).exists(), "made again");
        let mode = std::fs::metadata(&live_dir).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
    }

    h.d.shutdown();
    assert!(!live_dir.join(LIVE_FILE).exists(), "taken away on stop");
}
