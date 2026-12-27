//! Store migrations are additive and tested against every released schema:
//! `tests/fixtures/store-v<N>.sqlite` is a database created by schema
//! version N with a few rows. The current code must open each, migrate it,
//! and read the rows back. Every schema bump adds a fixture (write it with
//! `HOPSENSE_WRITE_FIXTURE=1 cargo test -p hopsense-core --test migrations`
//! BEFORE changing the schema, from the previous version's code).

use std::path::PathBuf;

use hopsense_core::minute::MinuteRow;
use hopsense_core::series::Stats;
use hopsense_core::store::{SCHEMA_VERSION, Store};
use hopsense_core::wire::{Direction, Link, ModuleRecord, Network, NetworkKind, TestRecord};

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

fn sample_row(ts: i64) -> MinuteRow {
    MinuteRow {
        observed: Default::default(),
        kind: "minute".into(),
        ts,
        local: Stats {
            count: 120,
            loss: Some(0.0),
            p50: Some(2.1),
            p75: Some(2.4),
            p95: Some(3.9),
            jitter: Some(0.3),
            last: Some(2.2),
            max: Some(6.0),
        },
        edge: None,
        internet: Stats {
            count: 180,
            loss: Some(0.0056),
            p50: Some(9.7),
            p75: Some(10.4),
            p95: Some(14.9),
            jitter: Some(0.9),
            last: Some(9.8),
            max: Some(31.0),
        },
        wan: None,
        pairs: None,
        instruments: vec!["icmp-anchor".into(), "tcp-anchor".into()],
        lag_icmp: Some(12.4),
        lag_idle: Some(11.9),
        lag_loaded: Some(48.2),
        drain_ms: Some(1400.0),
        drain_settled: Some(true),
        drain_source: None,
        drain_unresolved: None,
        rx_bps: Some(184000.0),
        tx_bps: Some(22000.0),
        rx_pps: None,
        tx_pps: None,
        traffic: None,
        load: "mixed".into(),
        link: Link::of_kind("wifi"),
        network: Some(Network {
            fingerprint: "3f9a1c0e7b2d4a61".into(),
            kind: NetworkKind::Private,
            gateway: None,
            public: None,
        }),
        metered: false,
        tz_offset_s: None,
        vpn: None,
        blocked: Vec::new(),
        captive: false,
        outage: None,
    }
}

/// The module result the v4 fixture holds.
fn sample_module() -> ModuleRecord {
    ModuleRecord {
        kind_tag: "module".into(),
        kind: "capacity".into(),
        ts: 1757301060,
        ok: true,
        target: "cloudflare".into(),
        network: Network {
            fingerprint: "3f9a1c0e7b2d4a61".into(),
            kind: NetworkKind::Private,
            gateway: None,
            public: None,
        },
        direction: Some(Direction::Down),
        streams: Some(4),
        seconds: Some(5.0),
        mbps: Some(287.3),
        bytes: Some(179_562_500),
        retrans_pct: None,
        rtt_ms: Some(12.6),
        ooo_pct: None,
        dest: None,
        reached: None,
        hops: None,
        changed: None,
        changed_ttl: None,
        changed_from: None,
        failure: None,
        vpn: None,
        band_mhz: None,
        once: None,
        lag: None,
    }
}

/// Write `store-v<SCHEMA_VERSION>.sqlite` from the current code.
#[test]
fn write_fixture_for_current_schema() {
    if std::env::var("HOPSENSE_WRITE_FIXTURE").is_err() {
        return;
    }
    let path = fixtures_dir().join(format!("store-v{SCHEMA_VERSION}.sqlite"));
    let _ = std::fs::remove_file(&path);
    {
        let s = Store::open(&path).unwrap();
        // v8: each minute with the index it was scored at as it closed.
        s.put_scored_minute(&sample_row(1757300100), Some(91), true)
            .unwrap();
        s.put_scored_minute(&sample_row(1757300160), Some(88), true)
            .unwrap();
        let id = s
            .open_event(
                1757300161,
                "outage",
                "critical",
                "wan",
                "router answers, nothing past it does",
            )
            .unwrap();
        s.close_event(id, 1757300228).unwrap();
        s.open_event(
            1757300300,
            "gateway-quiet",
            "warn",
            "local",
            "left open on purpose",
        )
        .unwrap();
        s.put_test(&TestRecord {
            kind_tag: "test".into(),
            kind: "content".into(),
            ts: 1757301000,
            engine: "cloudflare".into(),
            down_mbps: Some(212.4),
            up_mbps: Some(38.1),
            ping_idle: Some(9.6),
            ping_loaded: Some(41.0),
            jitter: Some(1.2),
            bytes: Some(14_000_000),
            ok: true,
            dns_ms: None,
            connect_ms: None,
            tls_ms: None,
            wait_ms: None,
            ttfb_ms: None,
            vpn: None,
            quiet_s: None,
            awake_s: None,
            asked: false,
            failure: None,
            band_mhz: None,
            network: Network {
                fingerprint: "3f9a1c0e7b2d4a61".into(),
                kind: NetworkKind::Private,
                gateway: None,
                public: None,
            },
        })
        .unwrap();
        // v4: a measurement module's result.
        s.put_module(&sample_module()).unwrap();
        // v5: a roam the `kicks` module explained.
        s.put_caused_instant(
            1757300400,
            "roam",
            "info",
            "local",
            "Kicked by the access point (reason 4: inactivity) \u{b7} rejoined another access point",
            "Roamed to another access point",
            &hopsense_core::kicks::Cause {
                by: hopsense_core::kicks::By::Ap,
                reason: 4,
                reason_text: Some("inactivity".into()),
            },
            false,
        )
        .unwrap();
        // v6: the hour the two minutes are in, folded once it ended.
        assert_eq!(s.fold_hours(1757300100 + 7200, 0).unwrap(), 1);
        // v7: the person's names for the access points of a roam.
        let id = s
            .open_event(
                1757300450,
                "roam",
                "info",
                "local",
                "Roamed to another access point",
            )
            .unwrap();
        s.close_event(id, 1757300450).unwrap();
        s.set_event_ap(
            id,
            &hopsense_core::wifinames::ApPair {
                from: Some("Kitchen".into()),
                to: Some("Upstairs hallway".into()),
            },
        )
        .unwrap();
        s.meta_set(
            "probe_config",
            r#"{"version":1,"internet":[{"key":"icmp-anchor","kind":"icmp","target":"1.1.1.1"}]}"#,
        )
        .unwrap();
    }
    // Fold the WAL into the main file so the fixture is one file.
    let c = rusqlite::Connection::open(&path).unwrap();
    c.execute_batch("PRAGMA wal_checkpoint(TRUNCATE); PRAGMA journal_mode=DELETE;")
        .unwrap();
    drop(c);
    let _ = std::fs::remove_file(path.with_extension("sqlite-wal"));
    let _ = std::fs::remove_file(path.with_extension("sqlite-shm"));
    eprintln!("wrote {}", path.display());
}

#[test]
fn every_released_schema_migrates_and_reads_back() {
    let mut fixtures: Vec<PathBuf> = std::fs::read_dir(fixtures_dir())
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("store-v") && n.ends_with(".sqlite"))
        })
        .collect();
    fixtures.sort();
    assert!(
        !fixtures.is_empty(),
        "no store fixtures under tests/fixtures"
    );
    let versions: Vec<i64> = fixtures
        .iter()
        .map(|p| {
            let n = p.file_stem().unwrap().to_str().unwrap();
            n.trim_start_matches("store-v").parse::<i64>().unwrap()
        })
        .collect();
    assert!(
        versions.contains(&SCHEMA_VERSION),
        "schema is v{SCHEMA_VERSION} but there is no store-v{SCHEMA_VERSION}.sqlite fixture; write it with HOPSENSE_WRITE_FIXTURE=1"
    );
    for fixture in &fixtures {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("history.db");
        std::fs::copy(fixture, &path).unwrap();
        // A reader that does not migrate (`hopsense-agent mcp`, a report
        // file) reads Reliability from the history as it is, and the same
        // figure as the upgraded history gives.
        let now = 1757300400.0;
        let unmigrated = Store::open_read_only(&path)
            .unwrap()
            .reliability(now)
            .unwrap_or_else(|e| panic!("{}: read-only Reliability: {e}", fixture.display()));
        let s = Store::open(&path)
            .unwrap_or_else(|e| panic!("{}: open/migrate failed: {e}", fixture.display()));
        let rows = s.minutes_since(0).unwrap();
        assert!(rows.len() >= 2, "{}: minute rows", fixture.display());
        assert_eq!(rows[0].ts, 1757300100);
        assert_eq!(rows[0].internet.p50, Some(9.7));
        assert_eq!(rows[0].link.kind, "wifi");
        let events = s.events(1e12, 100, 1.8e9).unwrap();
        assert!(events.len() >= 2, "{}: events", fixture.display());
        assert!(
            events
                .iter()
                .any(|e| e.kind == "outage" && e.ended_ts == Some(1757300228))
        );
        // Orphans are closed on open by the daemon, not by the store itself.
        assert!(
            events
                .iter()
                .any(|e| e.kind == "gateway-quiet" && e.ended_ts.is_none())
        );
        assert_eq!(s.close_orphans().unwrap(), 1);
        assert!(
            s.queue_len().unwrap() >= 3,
            "{}: queued lines",
            fixture.display()
        );
        let cfg = s.meta_get("probe_config").unwrap().unwrap();
        let parsed: hopsense_core::wire::ProbeConfig = serde_json::from_str(&cfg).unwrap();
        assert_eq!(parsed.version, 1);
        // v2: the network the history held was numbered, in the file.
        let numbered: Vec<(i64, String)> = rusqlite::Connection::open(&path)
            .unwrap()
            .prepare("SELECT n, fingerprint FROM network_number")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(
            numbered,
            [(1, "3f9a1c0e7b2d4a61".to_string())],
            "{}",
            fixture.display()
        );
        assert_eq!(s.kept_networks().unwrap()[0].number, 1);
        // v3: every minute carries whether it was watched, as its JSON says
        // (the sample minutes were), and Reliability reads it unchanged.
        let watched: Vec<Option<i64>> = rusqlite::Connection::open(&path)
            .unwrap()
            .prepare("SELECT watched FROM minute ORDER BY ts")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert!(
            watched.iter().all(|w| *w == Some(1)),
            "{}: {watched:?}",
            fixture.display()
        );
        assert_eq!(
            s.reliability(now).unwrap(),
            unmigrated,
            "{}",
            fixture.display()
        );
        // v4: modules' results, the fixture's own from v4 on, and a place
        // for new ones in every older history.
        let version: i64 = fixture
            .file_stem()
            .and_then(|n| n.to_str())
            .and_then(|n| n.trim_start_matches("store-v").parse().ok())
            .unwrap();
        let held = s.modules_between("capacity", 0, i64::MAX).unwrap();
        if version >= 4 {
            assert_eq!(held, [sample_module()], "{}", fixture.display());
        } else {
            assert!(held.is_empty(), "{}", fixture.display());
        }
        // v5: an event's cause, the fixture's own from v5 on; every older
        // history's events read with none, and take one.
        let caused: Vec<_> = s
            .events(1e12, 100, 1.8e9)
            .unwrap()
            .into_iter()
            .filter_map(|e| e.cause)
            .collect();
        if version >= 5 {
            assert_eq!(caused.len(), 1, "{}", fixture.display());
            assert_eq!(caused[0].reason, 4);
        } else {
            assert!(caused.is_empty(), "{}", fixture.display());
            let cause = hopsense_core::kicks::Cause {
                by: hopsense_core::kicks::By::Link,
                reason: 3,
                reason_text: None,
            };
            s.put_caused_instant(1757300500, "roam", "info", "local", "d", "d", &cause, false)
                .unwrap();
            assert_eq!(s.events(1e12, 100, 1.8e9).unwrap()[0].cause, Some(cause));
        }
        // v6: the fixture's own hour from v6 on; every older history folds
        // its minutes into hours the first time it is asked, once.
        if version < 6 {
            assert!(s.hours_between(0, i64::MAX).unwrap().is_empty());
            assert_eq!(s.fold_hours(1757300100 + 7200, 0).unwrap(), 1);
        }
        assert_eq!(s.fold_hours(1757300100 + 7200, 0).unwrap(), 0);
        let hours = s.hours_between(0, i64::MAX).unwrap();
        assert_eq!(hours.len(), 1, "{}", fixture.display());
        assert_eq!(hours[0].row.t, 1757300100 - 1757300100 % 3600);
        assert_eq!(hours[0].row.minutes, 2);
        assert_eq!(hours[0].row.internet.p50_ms, Some(9.7));
        assert_eq!(hours[0].number, Some(1));
        // v7: an event's access points by name, the fixture's own from v7
        // on; every older history's events read with none, and take them.
        let named: Vec<_> = s
            .events(1e12, 100, 1.8e9)
            .unwrap()
            .into_iter()
            .filter_map(|e| e.ap)
            .collect();
        if version >= 7 {
            assert_eq!(named.len(), 1, "{}", fixture.display());
            assert_eq!(named[0].to.as_deref(), Some("Upstairs hallway"));
        } else {
            assert!(named.is_empty(), "{}", fixture.display());
            let newest = s.events(1e12, 1, 1.8e9).unwrap()[0].id;
            let pair = hopsense_core::wifinames::ApPair {
                from: None,
                to: Some("Hall".into()),
            };
            s.set_event_ap(newest, &pair).unwrap();
            assert_eq!(s.events(1e12, 1, 1.8e9).unwrap()[0].ap, Some(pair));
        }
        // v8: each minute's index, the fixture's own from v8 on, and the
        // hour folded from them their median; every older history's
        // minutes and hours read with none, never a zero.
        let indices: Vec<Option<i64>> = s
            .scored_minutes_between(0, i64::MAX)
            .unwrap()
            .into_iter()
            .map(|(_, i)| i)
            .collect();
        if version >= 8 {
            assert_eq!(indices, [Some(91), Some(88)], "{}", fixture.display());
            assert_eq!(hours[0].row.index, Some(90), "89.5, half to even");
            assert_eq!(hours[0].row.index_minutes, 2);
        } else {
            assert!(indices.iter().all(Option::is_none), "{}", fixture.display());
            assert_eq!(hours[0].row.index, None, "{}", fixture.display());
            assert_eq!(hours[0].row.index_minutes, 0);
            s.put_scored_minute(&sample_row(1757300220), Some(77), false)
                .unwrap();
            assert_eq!(
                s.scored_minutes_between(1757300220, 1757300221).unwrap()[0].1,
                Some(77),
                "{}: takes one",
                fixture.display()
            );
        }
        // A reader that does not migrate reads an older history's minutes
        // with no index, never an error.
        let unmigrated = Store::open_read_only(fixture).unwrap();
        assert_eq!(
            unmigrated
                .scored_minutes_between(0, i64::MAX)
                .unwrap()
                .len(),
            2,
            "{}",
            fixture.display()
        );
        // A reader that does not migrate reads every older history's events
        // with no names, never an error.
        let read_only = Store::open_read_only(fixture).unwrap();
        assert!(
            read_only.events(1e12, 100, 1.8e9).is_ok(),
            "{}",
            fixture.display()
        );
        // The migrated database is at the current version and re-opens.
        drop(s);
        let again = Store::open(&path).unwrap();
        assert_eq!(
            again.minutes_since(0).unwrap().len(),
            rows.len() + usize::from(version < 8)
        );
    }
}
