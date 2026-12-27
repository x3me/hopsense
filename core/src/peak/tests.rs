use super::*;
use crate::wire::Network;

/// 2026-12-25 00:00 in India (UTC+05:30).
const MIDNIGHT: i64 = 1_798_137_000;
const IST: i32 = 19_800;

#[test]
fn midnight_is_this_computers() {
    assert_eq!(hhmm(MIDNIGHT, IST), "00:00");
    assert_eq!(day_of(MIDNIGHT - 1, IST) + 1, day_of(MIDNIGHT, IST));
    assert_eq!(hhmm(MIDNIGHT + 14 * 3600 + 5 * 60, IST), "14:05");
}

#[test]
fn a_press_is_a_download_then_an_upload_at_the_caps_or_what_the_day_has_left() {
    let d = plan(Direction::Down, DAY_CAP_BYTES);
    assert_eq!(
        (d.direction, d.streams, d.seconds, d.max_bytes),
        (Direction::Down, 4, 10.0, 400 * MB)
    );
    assert_eq!(plan(Direction::Up, DAY_CAP_BYTES).max_bytes, 200 * MB);
    assert_eq!(plan(Direction::Down, 123 * MB).max_bytes, 123 * MB);
    assert_eq!(plan(Direction::Up, 50 * MB).max_bytes, 50 * MB);
}

/// The fourth press in an hour is refused until the first is an hour old;
/// the hour slides, and a restart keeps it.
#[test]
fn three_presses_an_hour_and_the_hour_survives_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let t0 = MIDNIGHT + 10 * 3600;
    {
        let store = Store::open(&path).unwrap();
        let mut l = Ledger::load(&store, t0, IST).unwrap();
        for i in 0..3 {
            assert_eq!(l.admit(t0 + i * 600, IST), Ok(()));
            l.press(t0 + i * 600);
        }
        l.save(&store);
    }
    let store = Store::open(&path).unwrap();
    let l = Ledger::load(&store, t0 + 1300, IST).unwrap();
    let refused = l.admit(t0 + 1300, IST).unwrap_err();
    assert_eq!(refused, Cap::Hourly { next_at: t0 + 3600 });
    assert_eq!(refused.word(), "hourly");
    assert_eq!(
        refused.words(IST),
        "Three peak tests an hour at most: the next can run at 11:00."
    );
    // An hour after the first, one may start again.
    let later = Ledger::load(&store, t0 + 3601, IST).unwrap();
    assert_eq!(later.admit(t0 + 3601, IST), Ok(()));
}

/// The day's 1.5 GB counts every byte on the wire, survives a restart, and
/// starts again at this computer's midnight; a day refused says the day,
/// not the hour.
#[test]
fn the_day_is_one_and_a_half_gigabytes_and_turns_at_local_midnight() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let t0 = MIDNIGHT + 20 * 3600;
    {
        let store = Store::open(&path).unwrap();
        let mut l = Ledger::load(&store, t0, IST).unwrap();
        l.reserve(400 * MB);
        l.settle(400 * MB, 395 * MB);
        l.reserve(200 * MB);
        l.settle(200 * MB, 210 * MB);
        assert_eq!(l.spent(), 605 * MB);
        l.reserve(900 * MB);
        l.save(&store);
    }
    let store = Store::open(&path).unwrap();
    let l = Ledger::load(&store, t0 + 60, IST).unwrap();
    assert_eq!(l.left(), 0, "a reservation cut off stays charged");
    let refused = l.admit(t0 + 60, IST).unwrap_err();
    assert_eq!(
        refused,
        Cap::Daily {
            resets_at: MIDNIGHT + 86_400
        }
    );
    assert_eq!(
        refused.words(IST),
        "Today's 1.5 GB of peak tests is used: it starts again at midnight."
    );
    let tomorrow = Ledger::load(&store, MIDNIGHT + 86_400, IST).unwrap();
    assert_eq!(tomorrow.left(), DAY_CAP_BYTES);
    assert_eq!(tomorrow.admit(MIDNIGHT + 86_400, IST), Ok(()));
    // Less than the least a press starts on is a spent day.
    let mut nearly = Ledger::load(&store, MIDNIGHT + 86_400, IST).unwrap();
    nearly.reserve(DAY_CAP_BYTES - MIN_LEFT_BYTES + 1);
    assert!(matches!(
        nearly.admit(MIDNIGHT + 86_400, IST),
        Err(Cap::Daily { .. })
    ));
}

#[test]
fn an_unreadable_ledger_starts_afresh() {
    let store = Store::open_in_memory().unwrap();
    store.meta_set(&ledger_key(), "not json").unwrap();
    let l = Ledger::load(&store, MIDNIGHT, IST).unwrap();
    assert_eq!((l.left(), l.admit(MIDNIGHT, IST)), (DAY_CAP_BYTES, Ok(())));
}

#[test]
fn a_press_is_taken_once_and_an_old_one_never() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(take(dir.path(), MIDNIGHT), Taken::Nothing);
    let req = write_request(dir.path(), "cli", MIDNIGHT).unwrap();
    assert_eq!(pending(dir.path()), Some(req.clone()));
    assert_eq!(take(dir.path(), MIDNIGHT + 1), Taken::Request(req));
    assert_eq!(take(dir.path(), MIDNIGHT + 2), Taken::Nothing);
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);

    write_request(dir.path(), "panel", MIDNIGHT).unwrap();
    assert!(matches!(
        take(dir.path(), MIDNIGHT + REQUEST_MAX_AGE_S + 1),
        Taken::Discarded(_)
    ));
    fs::write(dir.path().join(REQUEST_FILE), b"peak please").unwrap();
    assert!(matches!(take(dir.path(), MIDNIGHT), Taken::Discarded(_)));
    assert!(!dir.path().join(REQUEST_FILE).exists());

    let mine = write_request(dir.path(), "cli", MIDNIGHT).unwrap();
    assert!(!withdraw(dir.path(), "someone-else"));
    assert!(withdraw(dir.path(), &mine.id));
    assert_eq!(take(dir.path(), MIDNIGHT), Taken::Nothing);
}

/// A request is only "now": who pressed and when, nothing to run or where.
#[test]
fn a_request_says_only_who_pressed_and_when() {
    let dir = tempfile::tempdir().unwrap();
    write_request(dir.path(), "a very long name for a caller", MIDNIGHT).unwrap();
    let on_disk: serde_json::Value =
        serde_json::from_slice(&fs::read(dir.path().join(REQUEST_FILE)).unwrap()).unwrap();
    let mut keys: Vec<_> = on_disk.as_object().unwrap().keys().cloned().collect();
    keys.sort();
    assert_eq!(keys, ["at", "from", "id"]);
    assert_eq!(on_disk["from"].as_str().unwrap().len(), 16);
}

#[cfg(unix)]
#[test]
fn a_request_that_is_a_link_is_not_read() {
    let dir = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    write_request(elsewhere.path(), "cli", MIDNIGHT).unwrap();
    std::os::unix::fs::symlink(
        elsewhere.path().join(REQUEST_FILE),
        dir.path().join(REQUEST_FILE),
    )
    .unwrap();
    assert!(matches!(take(dir.path(), MIDNIGHT), Taken::Discarded(_)));
    assert!(elsewhere.path().join(REQUEST_FILE).exists());
}

fn part(ts: i64, direction: Direction, mbps: Option<f64>, failure: Option<&str>) -> ModuleRecord {
    let network: Network =
        serde_json::from_str(r#"{"fingerprint":"3f9a1c0e7b2d4a61","kind":"private"}"#).unwrap();
    ModuleRecord {
        kind_tag: "module".into(),
        kind: "peak".into(),
        ts,
        ok: failure.is_none(),
        target: "cloudflare".into(),
        network,
        direction: Some(direction),
        streams: Some(4),
        seconds: mbps.map(|_| 10.0),
        mbps,
        bytes: Some(100 * MB),
        retrans_pct: None,
        rtt_ms: None,
        ooo_pct: None,
        dest: None,
        reached: None,
        hops: None,
        changed: None,
        changed_ttl: None,
        changed_from: None,
        failure: failure.map(str::to_string),
        vpn: Some("wg0".into()),
        band_mhz: Some(5180),
        once: None,
        lag: None,
    }
}

#[test]
fn two_parts_read_back_as_one_press_and_a_lone_part_as_its_own() {
    let parts = vec![
        part(1000, Direction::Down, Some(243.6), None),
        part(1011, Direction::Up, Some(38.2), None),
        // A process that ended after the download.
        part(5000, Direction::Down, Some(250.0), None),
        // A download refused, its upload measured.
        part(9000, Direction::Down, None, Some("down:http-429")),
        part(9012, Direction::Up, Some(37.0), None),
        // An upload with no download before it in the window.
        part(20_000, Direction::Up, Some(39.0), None),
    ];
    let p = presses(&parts);
    assert_eq!(p.len(), 4);
    assert!(p[0].ok());
    assert_eq!(
        (p[0].ts(), p[0].down_mbps(), p[0].up_mbps(), p[0].failure()),
        (1000, Some(243.6), Some(38.2), None)
    );
    assert_eq!(
        (p[0].bytes(), p[0].vpn(), p[0].band_mhz()),
        (200 * MB, Some("wg0"), Some(5180))
    );
    assert!(!p[1].ok());
    assert_eq!(p[1].failure(), Some("up:missing"));
    assert_eq!(
        (p[2].down_mbps(), p[2].up_mbps(), p[2].failure()),
        (None, Some(37.0), Some("down:http-429"))
    );
    assert_eq!((p[3].ts(), p[3].down_mbps()), (20_000, None));
}

#[test]
fn a_press_says_its_figures_or_that_it_has_none() {
    assert_eq!(
        result_words(Some(243.6), Some(38.24)),
        "Peak: 244 Mbit/s down · 38.2 up"
    );
    assert_eq!(
        result_words(None, Some(38.0)),
        "Peak: 38.0 Mbit/s up · the download has no figure"
    );
    assert_eq!(
        result_words(None, None),
        "The peak test has no figure. Run it again"
    );
}
