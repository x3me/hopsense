//! The module runner on the loop (2026-12-09):
//! `capacity` to Cloudflare from a server-mode probe, under the content
//! check's guards and stricter ones, never beside the content check, and a
//! change of modules alone never rebuilding a probe; and since 2026-12-25
//! the one-shot a sink asks for (`capacity@3`), run once before its expiry
//! and never again, whether or not the sink is reached.

use super::*;
use crate::deps::CapacityPart;
use crate::modules::budget::{self, Budget, MB};

use hopsense_core::vpn::TunnelType;
use hopsense_core::wire::{CapacityCfg, CapacityOnce, Direction, Modules};

/// Up, on one connection and then on four, hourly, any time of day.
fn capacity() -> CapacityCfg {
    CapacityCfg {
        enabled: true,
        every_min: 60,
        window: None,
        direction: vec![Direction::Up],
        streams: vec![1, 4],
        seconds: 10.0,
        run_mb: 100,
        daily_mb: 1000,
        targets: vec!["cloudflare".into()],
        once: None,
    }
}

fn config_with(version: u64, cap: Option<CapacityCfg>) -> ProbeConfig {
    ProbeConfig {
        version,
        modules: Modules {
            capacity: cap,
            ..Modules::default()
        },
        ..ProbeConfig::default()
    }
}

/// A loop whose kept configuration (served to this agent version) is
/// `cfg`, on a server or not.
fn harness_on(server: bool, enrolled: bool, cfg: &ProbeConfig) -> Harness {
    let json = serde_json::to_string(cfg).unwrap();
    let mut h = harness_with(enrolled, T0, |s| {
        s.meta_set(META_PROBE_CONFIG, &json).unwrap();
        s.meta_set(META_PROBE_CONFIG_AGENT, &probe_config_agent_key(server))
            .unwrap();
    });
    h.d.server_mode = server;
    h.d.start();
    h
}

fn server(cap: CapacityCfg) -> Harness {
    harness_on(true, false, &config_with(5, Some(cap)))
}

/// Long enough after start for the first run: past the awake guard and
/// the network's first content check.
fn first_run_after() -> f64 {
    CONTENT_AWAKE_BEFORE_S.max(CONTENT_AFTER_NETWORK_CHANGE_S) + 10.0
}

fn module_lines(h: &Harness) -> Vec<serde_json::Value> {
    h.queued_lines()
        .iter()
        .filter(|l| l.starts_with("{\"type\":\"module\""))
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

/// Review Focus 4: the sink switches capacity on for a machine that is
/// not a server, and nothing runs, however long it waits.
#[test]
fn capacity_never_runs_off_server_mode_whatever_the_sink_says() {
    let mut h = harness_on(false, false, &config_with(5, Some(capacity())));
    h.run_calm_for(2.0 * 3600.0, 2.0, replies);
    assert!(h.content.count() >= 1, "the content check ran as ever");
    assert_eq!(h.capacity.count(), 0, "no run off a server");
    assert!(module_lines(&h).is_empty());
    assert!(!h.d.modules.is_running());
}

#[test]
fn capacity_runs_on_a_server_on_its_interval_and_stores_each_part() {
    let mut h = server(capacity());
    h.run_for(CONTENT_AWAKE_BEFORE_S - 5.0, replies);
    assert_eq!(h.capacity.count(), 0, "not before the awake guard");
    h.run_for(first_run_after() - (CONTENT_AWAKE_BEFORE_S - 5.0), replies);
    assert_eq!(h.capacity.count(), 1, "one run");
    let plans = h.capacity.started.borrow()[0].clone();
    assert_eq!(
        plans
            .iter()
            .map(|p| (p.direction, p.streams, p.seconds, p.max_bytes))
            .collect::<Vec<_>>(),
        vec![
            (Direction::Up, 1, 10.0, 50 * MB),
            (Direction::Up, 4, 10.0, 50 * MB)
        ],
        "run_mb shared by the run's two parts"
    );
    assert!(!h.d.modules.is_running(), "both parts taken");
    let lines = module_lines(&h);
    assert_eq!(lines.len(), 2, "one record a part, queued: {lines:?}");
    let stored = h.d.store.modules_between("capacity", 0, i64::MAX).unwrap();
    assert_eq!(stored.len(), 2, "and stored");
    for (line, streams) in lines.iter().zip([1, 4]) {
        assert_eq!(line["kind"], "capacity");
        assert_eq!(line["target"], "cloudflare");
        assert_eq!(line["direction"], "up");
        assert_eq!(line["streams"], streams);
        assert_eq!(line["ok"], true);
        assert_eq!(line["mbps"], 70.0 * f64::from(streams));
        assert_eq!(
            line["network"]["fingerprint"],
            h.d.network().unwrap().fingerprint.as_str()
        );
    }
    let ts: Vec<i64> = lines.iter().map(|l| l["ts"].as_i64().unwrap()).collect();
    assert_eq!(ts[1], ts[0] + 1, "a second apart at least: {ts:?}");
    // Every byte on the wire is charged to the day.
    let today = budget::today(h.now() as i64, 19_800);
    let spent = Budget::load(&h.d.store, &today).unwrap();
    assert_eq!(spent.left(1000), 1000 * MB - 2 * 49_000_000);
    // The next run waits its interval, and the content check's.
    h.run_calm_for(3600.0 - 150.0, 2.0, replies);
    assert_eq!(h.capacity.count(), 1, "not before every_min");
    h.run_calm_for(300.0, 2.0, replies);
    assert_eq!(h.capacity.count(), 2, "hourly");
}

/// Review Focus 1: a run and the content check never overlap, either way
/// round, and no run starts when the check is due within two minutes.
#[test]
fn capacity_waits_for_the_content_check_and_the_check_waits_for_capacity() {
    let mut h = server(capacity());
    h.content.hold_next.set(true);
    h.run_for(first_run_after(), replies);
    assert_eq!(h.content.count(), 1, "the network's first check runs");
    assert!(h.d.content.is_running());
    h.run_for(60.0, replies);
    assert_eq!(h.capacity.count(), 0, "no run under a running check");

    // The check ends: the run starts, and is held open.
    h.capacity.hold_next.set(true);
    let (tx, _) = h.content.held.borrow_mut().take().expect("held");
    tx.send(FakeContent::ok(200.0, 40.0, h.now())).unwrap();
    h.run_for(1.0, replies);
    assert_eq!(h.capacity.count(), 1, "the run after the check");
    assert!(h.d.modules.is_running());

    // A check falls due under the run: it waits.
    h.d.content.boost_at = Some(h.now());
    h.run_for(10.0, replies);
    assert_eq!(h.content.count(), 1, "no check under a running run");
    let tx = h.capacity.held.borrow_mut().take().expect("held");
    let plans = h.capacity.started.borrow()[0].clone();
    for p in &plans {
        tx.send(CapacityPart {
            started: h.now(),
            result: FakeCapacity::ok(p),
        })
        .unwrap();
        h.run_for(0.5, replies);
    }
    assert_eq!(h.content.count(), 1, "nor between its parts");
    h.run_for(1.0, replies);
    assert!(!h.d.modules.is_running());
    assert_eq!(h.content.count(), 2, "the check once the run is over");

    // A run due while a check is due within two minutes waits for it.
    h.d.modules.last_run = 0.0;
    h.d.content.boost_at = Some(h.now() + 90.0);
    h.run_for(60.0, replies);
    assert_eq!(h.capacity.count(), 1, "the check is due within two minutes");
    h.run_for(40.0, replies);
    assert_eq!(h.content.count(), 3);
    assert_eq!(h.capacity.count(), 2, "and the run after it");
}

#[test]
fn capacity_skips_metered_tether_and_vpn() {
    // A metered link pays for nothing.
    let mut metered = server(capacity());
    metered.net.metered.set(Some(true));
    metered.run_for(first_run_after() + 60.0, replies);
    assert_eq!(metered.capacity.count(), 0, "metered");

    // A phone's hotspot.
    let mut tether = server(capacity());
    tether
        .net
        .set_route("wlan0", "172.20.10.1", "aa:bb:cc:dd:ee:03");
    tether.run_for(61.0, replies); // the route is re-read at the flush
    assert_eq!(tether.d.network().unwrap().kind.as_str(), "tether");
    tether.run_for(first_run_after() + 60.0, replies);
    assert_eq!(tether.capacity.count(), 0, "tether");

    // Through a VPN, and once it is gone, the run it owed.
    let mut vpn = server(capacity());
    vpn.net.tunnel_everything("wg0", TunnelType::Wireguard);
    vpn.run_for(first_run_after() + 60.0, replies);
    assert!(vpn.d.vpn.is_some());
    assert_eq!(vpn.capacity.count(), 0, "vpn");
    vpn.net.untunnel();
    vpn.run_for(first_run_after() + 60.0, replies);
    assert!(vpn.d.vpn.is_none());
    assert_eq!(vpn.capacity.count(), 1, "the line, once the tunnel is gone");
}

/// Under ten megabytes of the day's allowance left, no run starts; the
/// next local day it does.
#[test]
fn capacity_waits_for_the_next_day_once_the_day_is_spent() {
    let mut h = server(capacity());
    let today = budget::today(h.now() as i64, 19_800);
    let mut spent = Budget::load(&h.d.store, &today).unwrap();
    spent.add(995 * MB);
    spent.save(&h.d.store);
    h.run_for(first_run_after() + 60.0, replies);
    assert_eq!(h.capacity.count(), 0, "5 MB left");
    let mut yesterday = Budget::load(&h.d.store, "2000-01-01").unwrap();
    yesterday.add(995 * MB);
    yesterday.save(&h.d.store);
    h.d.modules.last_run = 0.0;
    h.run_for(5.0, replies);
    assert_eq!(h.capacity.count(), 1, "a new day's allowance");
}

#[test]
fn a_network_change_stops_a_running_capacity_run() {
    let mut h = server(capacity());
    h.capacity.hold_next.set(true);
    h.run_for(first_run_after(), replies);
    assert_eq!(h.capacity.count(), 1);
    let stop = h.capacity.stops.borrow()[0].clone();
    h.run_for(2.0, replies);
    assert!(!stop.load(Ordering::Relaxed), "nothing changed yet");
    // The gateway's hardware address changes: perhaps another network.
    h.net
        .macs
        .borrow_mut()
        .insert("192.168.1.1".into(), "aa:bb:cc:dd:ee:99".into());
    h.run_for(1.0, replies);
    assert!(stop.load(Ordering::Relaxed), "the run is told to stop");
    // The part in flight ends as a stopped one and names the guard.
    let tx = h.capacity.held.borrow_mut().take().expect("held");
    let plan = h.capacity.started.borrow()[0][0];
    let mut stopped = FakeCapacity::ok(&plan);
    stopped.mbps = None;
    stopped.failure = Some(hopsense_core::content::Failure::Other);
    tx.send(CapacityPart {
        started: h.now() - 3.0,
        result: stopped,
    })
    .unwrap();
    drop(tx);
    h.run_for(1.0, replies);
    assert!(!h.d.modules.is_running());
    let lines = module_lines(&h);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert_eq!(lines[0]["ok"], false);
    assert_eq!(lines[0]["failure"], "up:network-changed");
    assert!(lines[0].get("mbps").is_none());
}

/// 2026-12-10: a guard that stops a run between two parts (here the part
/// in flight completed before it heard) left no record naming it, only a
/// log line. The part it kept from starting is recorded, `ok` false with
/// the guard's name and no bytes, and nothing after it.
#[test]
fn a_guard_between_two_parts_is_recorded_on_the_part_it_kept_from_starting() {
    let mut h = server(capacity());
    h.capacity.hold_next.set(true);
    h.run_for(first_run_after(), replies);
    assert_eq!(h.capacity.count(), 1);
    let stop = h.capacity.stops.borrow()[0].clone();
    h.net
        .macs
        .borrow_mut()
        .insert("192.168.1.1".into(), "aa:bb:cc:dd:ee:99".into());
    h.run_for(1.0, replies);
    assert!(stop.load(Ordering::Relaxed), "the run is told to stop");
    // The first part had already completed: it arrives whole.
    let tx = h.capacity.held.borrow_mut().take().expect("held");
    let plans = h.capacity.started.borrow()[0].clone();
    tx.send(CapacityPart {
        started: h.now() - 3.0,
        result: FakeCapacity::ok(&plans[0]),
    })
    .unwrap();
    h.run_for(1.0, replies);
    assert!(!h.d.modules.is_running(), "the run ended there");
    let gone = h.capacity.held_gone.borrow().clone().expect("held");
    assert_eq!(gone.get(), 1, "the second part never started");
    let lines = module_lines(&h);
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert_eq!(lines[0]["ok"], true);
    assert_eq!(lines[1]["ok"], false);
    assert_eq!(lines[1]["streams"], 4);
    assert_eq!(lines[1]["failure"], "up:network-changed");
    assert_eq!(lines[1]["bytes"], 0);
    assert!(lines[1].get("mbps").is_none());
    assert!(lines[1]["ts"].as_i64() > lines[0]["ts"].as_i64());
    // Charged only what the first part put on the wire.
    let today = budget::today(h.now() as i64, 19_800);
    let spent = Budget::load(&h.d.store, &today).unwrap();
    assert_eq!(spent.left(1000), 1000 * MB - 49_000_000);
    drop(tx);
}

/// A part settles to at most its allowance, so the day ends within
/// `daily_mb`; an allowance lowered during a run holds for the parts
/// still to start: the next one that would not fit is not started, and its
/// record says `budget`.
#[test]
fn a_lowered_allowance_stops_a_run_before_a_part_that_would_not_fit() {
    let mut h = server(capacity());
    h.capacity.hold_next.set(true);
    h.run_for(first_run_after(), replies);
    assert_eq!(h.capacity.count(), 1);
    // The sink lowers the day to 60 MB while the first part runs.
    h.d.probe_config
        .modules
        .capacity
        .as_mut()
        .expect("capacity")
        .daily_mb = 60;
    let tx = h.capacity.held.borrow_mut().take().expect("held");
    let plans = h.capacity.started.borrow()[0].clone();
    tx.send(CapacityPart {
        started: h.now(),
        result: FakeCapacity::ok(&plans[0]),
    })
    .unwrap();
    h.run_for(1.0, replies);
    assert!(!h.d.modules.is_running());
    let gone = h.capacity.held_gone.borrow().clone().expect("held");
    assert_eq!(gone.get(), 1, "11 MB left: the 50 MB part never started");
    let lines = module_lines(&h);
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert_eq!(lines[1]["failure"], "up:budget");
    let today = budget::today(h.now() as i64, 19_800);
    let spent = Budget::load(&h.d.store, &today).unwrap();
    assert_eq!(spent.left(60), 60 * MB - 49_000_000);
    drop(tx);
}

/// A part's allowance is charged to the day before the part starts, so a
/// process that ends in the middle of one (a reboot, a restart, an update)
/// leaves it spent; a part that ends is charged its bytes on the wire.
#[test]
fn a_part_cut_off_by_a_restart_stays_charged() {
    let mut h = server(capacity());
    h.capacity.hold_next.set(true);
    h.run_for(first_run_after(), replies);
    assert_eq!(h.capacity.count(), 1);
    let gone = h.capacity.held_gone.borrow().clone().expect("held");
    assert_eq!(gone.get(), 1, "the first part only");
    let today = budget::today(h.now() as i64, 19_800);
    // What a new process finds, reading the store the old one left.
    let db = h.d.state_dir.join("history.db");
    let left = || {
        let store = Store::open(&db).unwrap();
        Budget::load(&store, &today).unwrap().left(1000)
    };
    assert_eq!(left(), 1000 * MB - 50 * MB, "the first part's 50 MB");
    // The first part ends: charged its bytes on the wire, and the second
    // part's allowance before it is let go.
    let tx = h.capacity.held.borrow_mut().take().expect("held");
    let plans = h.capacity.started.borrow()[0].clone();
    tx.send(CapacityPart {
        started: h.now(),
        result: FakeCapacity::ok(&plans[0]),
    })
    .unwrap();
    h.run_for(0.5, replies);
    assert_eq!(gone.get(), 2);
    assert_eq!(left(), 1000 * MB - 49_000_000 - 50 * MB);
    // The process ends mid-part: the second part stays charged.
    h.d.shutdown();
    drop(tx);
    assert_eq!(left(), 1000 * MB - 49_000_000 - 50 * MB);
}

/// A revoked agent, or one its sink refused as too old, uploads nothing:
/// no run starts, and one in flight stops.
#[test]
fn capacity_does_not_run_for_a_revoked_or_too_old_agent() {
    let mut h = server(capacity());
    h.d.revoked = true;
    h.run_for(first_run_after(), replies);
    assert_eq!(h.capacity.count(), 0, "revoked");
    h.d.revoked = false;
    h.d.too_old = true;
    h.run_for(5.0, replies);
    assert_eq!(h.capacity.count(), 0, "too old");
    h.d.too_old = false;
    h.capacity.hold_next.set(true);
    h.run_for(1.0, replies);
    assert_eq!(h.capacity.count(), 1, "neither");
    let stop = h.capacity.stops.borrow()[0].clone();
    h.d.too_old = true;
    h.run_for(0.5, replies);
    assert!(stop.load(Ordering::Relaxed), "too old mid-run");
    let mut h2 = server(capacity());
    h2.capacity.hold_next.set(true);
    h2.run_for(first_run_after(), replies);
    let stop = h2.capacity.stops.borrow()[0].clone();
    h2.d.revoked = true;
    h2.run_for(0.5, replies);
    assert!(stop.load(Ordering::Relaxed), "revoked mid-run");
}

/// Review Focus 3: a configuration that differs only in its version and
/// its modules is taken without rebuilding a probe (a rebuild is a seam,
/// `design/unwatched-time.md`), kept, and reported.
#[test]
fn a_modules_only_config_change_does_not_rebuild_probes() {
    let mut h = harness_on(true, false, &config_with(5, None));
    h.run_for(30.0, replies);
    assert!(h.d.last_local_ok_ts.is_some(), "the router leg is watched");
    let spawned = h.prober.spawn_count();
    let series = h.d.local.clone();
    h.d.apply_probe_config(config_with(6, Some(capacity())));
    assert_eq!(h.prober.spawn_count(), spawned, "no probe started again");
    assert!(
        Arc::ptr_eq(&series, &h.d.local),
        "the router leg's series is the same one"
    );
    assert!(h.d.last_local_ok_ts.is_some(), "no seam");
    assert_eq!(h.d.probe_config.version, 6);
    assert!(h.d.probe_config.modules.capacity.is_some());
    assert_eq!(h.d.reported_probe_config_version(), 6);
    let kept: ProbeConfig =
        serde_json::from_str(&h.d.store.meta_get(META_PROBE_CONFIG).unwrap().unwrap()).unwrap();
    assert_eq!(kept, config_with(6, Some(capacity())));
    // And the module runs on it.
    h.run_for(first_run_after(), replies);
    assert_eq!(h.capacity.count(), 1);

    // Switched off again, alone: a run in flight stops, no probe restarts.
    h.capacity.hold_next.set(true);
    h.d.modules.last_run = 0.0;
    h.run_for(1.0, replies);
    assert_eq!(h.capacity.count(), 2);
    let stop = h.capacity.stops.borrow()[1].clone();
    let mut off = capacity();
    off.enabled = false;
    h.d.apply_probe_config(config_with(7, Some(off)));
    assert_eq!(h.prober.spawn_count(), spawned);
    assert!(stop.load(Ordering::Relaxed), "switched off mid-run");

    // A change to the probes still rebuilds them.
    h.d.apply_probe_config(ProbeConfig {
        upload_interval_s: 120,
        ..config_with(8, None)
    });
    assert!(h.prober.spawn_count() > spawned, "probes rebuilt");
}

/// A run's minutes are our own traffic, tagged `check` as a content
/// check's are: the run's span goes where the minute's load tag reads.
#[test]
fn capacity_minutes_are_tagged_check() {
    let mut cfg = config_with(5, Some(capacity()));
    cfg.content_check.enabled = false;
    let mut h = harness_on(true, false, &cfg);
    h.capacity.hold_next.set(true);
    h.run_for(CONTENT_AWAKE_BEFORE_S + 1.0, replies);
    assert_eq!(h.capacity.count(), 1, "the run started");
    let ran = h.d.modules.last_run;
    h.run_for(20.0, replies);
    drop(h.capacity.held.borrow_mut().take());
    h.run_for(180.0, replies);
    assert!(!h.d.modules.is_running());
    let rows = h.d.store.minutes_since(0).unwrap();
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

/// A server's envelope says it runs `capacity@1` and `@2`, so its sink may serve
/// the section; any other install runs no module and says none.
#[test]
fn the_envelope_advertises_capacity() {
    let mut h = harness_on(true, true, &config_with(5, None));
    h.d.store.queue_push(TS, "x").unwrap();
    h.run_for(0.5, replies);
    let reqs = h.sink.requests();
    let local: Vec<String> = super::local_modules()
        .iter()
        .map(|m| m.to_string())
        .collect();
    let mut all = local.clone();
    all.extend(["capacity@1", "capacity@2", "capacity@3", "trace@1"].map(String::from));
    assert_eq!(reqs[0].modules, Some(all), "{reqs:?}");

    // A person's computer: only the local modules built.
    let mut desktop = harness_on(false, true, &config_with(5, None));
    desktop.d.store.queue_push(TS, "x").unwrap();
    desktop.run_for(0.5, replies);
    assert_eq!(
        desktop.sink.requests()[0].modules,
        (!local.is_empty()).then_some(local)
    );
}

/// A restart does not run again before the interval: the last run's
/// start is kept, and a new loop on the same state folder reads it.
#[test]
fn a_restart_waits_for_the_interval_since_the_last_run() {
    let mut h = server(capacity());
    h.run_for(first_run_after(), replies);
    assert_eq!(h.capacity.count(), 1);
    let ran = h.d.modules.last_run;
    assert!(ran > T0);
    let deps = Deps {
        clock: h.clock.clone(),
        net: h.net.clone(),
        prober: h.prober.clone(),
        sink: None,
        content: h.content.clone(),
        capacity: h.capacity.clone(),
        trace: h.trace.clone(),
        server_mode: true,
        upload: h.upload.clone(),
        feed: None,
        notifier: h.notifier.clone(),
        sink_for: Rc::new(|_: &str| -> Arc<dyn crate::deps::Sink> { unreachable!("no move") }),
    };
    let mut again = Daemon::with_deps(
        AgentConfig::default(),
        &h.d.state_dir,
        Arc::new(AtomicBool::new(true)),
        deps,
        Shared::new(),
    )
    .unwrap();
    assert_eq!(again.modules.last_run, ran);
    again.start();
    for _ in 0..(first_run_after() / TICK_S) as usize {
        h.clock.advance(TICK_S);
        let t = h.clock.now();
        for key in h.prober.keys() {
            h.prober.feed(&key, t, Some(8.0));
        }
        again.tick(t);
    }
    assert_eq!(h.capacity.count(), 1, "not again before every_min");
}

// ------------------------------------------------- the person's switch

/// What `modules off capacity` from a terminal writes: the same store,
/// through a connection of its own, as another process does.
fn person_says(h: &Harness, on: bool) {
    let store = Store::open(&h.d.state_dir.join("history.db")).unwrap();
    let here = hopsense_core::modules::Here {
        os: std::env::consts::OS,
        server: true,
    };
    hopsense_core::modules::set_choice(&store, here, "capacity", on).unwrap();
}

/// The person's off wins on a server too (design/modules.md, rule 1):
/// nothing runs however long the sink asks, and the envelope tells the
/// sink so; their own on brings it back.
#[test]
fn the_persons_off_wins_over_the_sink_on_a_server() {
    let said = |word: &str| {
        Some(std::collections::BTreeMap::from([(
            "capacity".to_string(),
            word.to_string(),
        )]))
    };
    let mut h = harness_on(true, true, &config_with(5, Some(capacity())));
    h.d.store.queue_push(TS, "x").unwrap();
    h.run_for(0.5, replies);
    assert_eq!(
        h.sink.requests()[0].modules_said,
        said("on"),
        "no choice on a server: on, by the server's section"
    );
    person_says(&h, false);
    h.run_calm_for(first_run_after() + 600.0, 2.0, replies);
    assert_eq!(h.capacity.count(), 0, "no run: the person said off");
    let last = h.sink.requests().last().unwrap().clone();
    assert_eq!(last.modules_said, said("off"));
    assert_eq!(
        last.modules,
        h.sink.requests()[0].modules,
        "what the install could run is still said"
    );
    person_says(&h, true);
    h.run_calm_for(3600.0 + 120.0, 2.0, replies);
    assert!(h.capacity.count() >= 1, "their own on brings it back");
}

/// A `modules off` from a terminal during a run stops it within a second
/// or two, as a switch-off by the sink does: the part cut short says
/// `off`.
#[test]
fn a_terminals_off_stops_a_run_in_progress() {
    let mut h = server(capacity());
    h.capacity.hold_next.set(true);
    h.run_for(first_run_after(), replies);
    assert_eq!(h.capacity.count(), 1);
    let stop = h.capacity.stops.borrow()[0].clone();
    person_says(&h, false);
    h.run_for(2.5, replies);
    assert!(stop.load(Ordering::Relaxed), "the run is told to stop");
    let tx = h.capacity.held.borrow_mut().take().expect("held");
    let plans = h.capacity.started.borrow()[0].clone();
    tx.send(CapacityPart {
        started: h.now() - 3.0,
        result: FakeCapacity::ok(&plans[0]),
    })
    .unwrap();
    h.run_for(1.0, replies);
    assert!(!h.d.modules.is_running());
    let lines = module_lines(&h);
    assert_eq!(lines.last().unwrap()["failure"], "up:off", "{lines:?}");
}

/// The choices are read again only after another process wrote the
/// store, and looked at no more than once a second while a module is in
/// play; an install with no module served never reads them.
#[test]
fn the_choices_are_read_only_when_another_process_wrote() {
    let mut h = server(capacity());
    h.run_calm_for(600.0, 2.0, replies);
    let reads = h.d.modules.switch.reads.get();
    assert!(reads <= 2, "read at start, not every look: {reads}");
    person_says(&h, false);
    h.run_for(3.0, replies);
    assert_eq!(
        h.d.modules.switch.reads.get(),
        reads + 1,
        "read once after the write"
    );

    // Every install has a module in play (`peak` on every platform, and
    // `kicks` too on Linux): read once, and then only after another
    // process wrote.
    let mut desktop = harness_on(false, false, &config_with(5, Some(capacity())));
    desktop.run_calm_for(600.0, 2.0, replies);
    assert_eq!(
        desktop.d.modules.switch.reads.get(),
        1,
        "read once, nothing more"
    );
}

/// The panel's switch: its request file is taken, the choice kept and
/// answered, and the module stops.
#[test]
fn the_panels_request_switches_a_module_and_is_answered() {
    use hopsense_core::modules as m;
    let mut h = server(capacity());
    let req = m::write_choice(&h.d.state_dir, "capacity", false, h.now() as i64).unwrap();
    h.run_for(1.5, replies);
    assert!(!h.d.state_dir.join(m::REQUEST_FILE).exists(), "taken");
    let out = m::read_outcome(&h.d.state_dir).expect("answered");
    assert_eq!((out.id.as_str(), out.ok), (req.id.as_str(), true));
    assert_eq!(m::choice(&h.d.store, "capacity"), m::Choice::Off);
    h.run_calm_for(first_run_after(), 2.0, replies);
    assert_eq!(h.capacity.count(), 0);

    let refused = m::write_choice(&h.d.state_dir, "nonesuch", true, h.now() as i64).unwrap();
    h.run_for(1.5, replies);
    let out = m::read_outcome(&h.d.state_dir).unwrap();
    assert_eq!(out.id, refused.id);
    assert!(
        !out.ok && out.message.contains("no module called"),
        "{out:?}"
    );
}

/// A part starts only on a kept reservation: a store that refuses the
/// allowance's write (a full disk) starts no run, since a restart would
/// forget the spend and the day could end past `daily_mb`
/// (docs/direction-review-2026-12-25.md, point 11).
#[test]
fn a_reservation_not_kept_starts_no_part() {
    budget::REFUSE_WRITES.with(|r| r.set(true));
    let mut h = server(capacity());
    h.run_for(first_run_after(), replies);
    budget::REFUSE_WRITES.with(|r| r.set(false));
    assert_eq!(h.capacity.count(), 0, "no part on an unkept reservation");
    assert!(!h.d.modules.is_running());
    assert!(module_lines(&h).is_empty(), "a skip, not a record");
}

/// The same between two parts: the next part is not started, and its
/// record says `unkept`.
#[test]
fn a_next_reservation_not_kept_stops_the_run_and_says_so() {
    let mut h = server(capacity());
    h.capacity.hold_next.set(true);
    h.run_for(first_run_after(), replies);
    assert_eq!(h.capacity.count(), 1);
    budget::REFUSE_WRITES.with(|r| r.set(true));
    let tx = h.capacity.held.borrow_mut().take().expect("held");
    let plans = h.capacity.started.borrow()[0].clone();
    tx.send(CapacityPart {
        started: h.now(),
        result: FakeCapacity::ok(&plans[0]),
    })
    .unwrap();
    h.run_for(1.0, replies);
    budget::REFUSE_WRITES.with(|r| r.set(false));
    assert!(!h.d.modules.is_running());
    let gone = h.capacity.held_gone.borrow().clone().expect("held");
    assert_eq!(gone.get(), 1, "the second part never started");
    let lines = module_lines(&h);
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert_eq!(lines[1]["failure"], "up:unkept");
    drop(tx);
}

// ------------------------------------------- the one-shot (capacity@3)

/// A schedule not due for half a day, with the one-shot `id` until `until`.
fn with_once(id: &str, until: f64) -> CapacityCfg {
    CapacityCfg {
        every_min: 720,
        once: Some(CapacityOnce {
            id: id.into(),
            until: until as i64,
        }),
        ..capacity()
    }
}

/// A server whose schedule ran just now, so only a one-shot can start a
/// run in the test's hours.
fn server_ran_now(cap: CapacityCfg) -> Harness {
    let mut h = server(cap);
    h.d.modules.last_run = h.now();
    h
}

/// The queued parts that carry one-shot `id`.
fn parts_of(h: &Harness, id: &str) -> usize {
    module_lines(h)
        .iter()
        .filter(|l| l["once"].as_str() == Some(id))
        .count()
}

/// The ids the store keeps as acted on, as a restart reads them.
fn kept_onces(h: &Harness) -> Vec<String> {
    let text =
        h.d.store
            .meta_get(crate::modules::runner::META_ONCE)
            .unwrap()
            .unwrap_or_else(|| "[]".into());
    let kept: Vec<crate::modules::runner::OnceKept> = serde_json::from_str(&text).unwrap();
    kept.into_iter().map(|k| k.id).collect()
}

/// The case the accelerated schedule failed (direction review point 12):
/// a probe that reaches Cloudflare but not its sink kept the 15-minute
/// schedule it was served. A one-shot runs once and never again: not on
/// the configuration it keeps, not through the rest of its half hour, not
/// after a restart before its `until`, and not past it.
#[test]
fn a_one_shot_cut_off_from_its_sink_runs_once_and_never_again() {
    let mut h = harness_on(
        true,
        true,
        &config_with(
            5,
            Some(CapacityCfg {
                every_min: 720,
                ..capacity()
            }),
        ),
    );
    h.d.modules.last_run = h.now();
    let until = h.now() + 1800.0;
    // The sink's last answer carries the press; then it cannot be reached.
    h.d.store.queue_push(TS, "x").unwrap();
    let mut answer = FakeSink::accepted(1);
    answer.probe_config = Some(config_with(6, Some(with_once("press-1", until))));
    h.sink.push(Ok(answer));
    for _ in 0..5000 {
        h.sink
            .push(Err(WireError::Network("connection refused".into())));
    }
    h.run_for(0.5, replies);
    assert_eq!(h.d.probe_config.version, 6, "the press reached the agent");
    h.run_for(first_run_after(), replies);
    assert_eq!(h.capacity.count(), 1, "the one-shot ran");
    // The run is the schedule's last: the next scheduled one comes
    // `every_min` after it.
    let ran_at = h.d.modules.last_run;
    assert!(ran_at >= T0 + CONTENT_AWAKE_BEFORE_S && ran_at < until);
    assert_eq!(parts_of(&h, "press-1"), 2, "each part carries its id");
    assert_eq!(kept_onces(&h), vec!["press-1".to_string()]);
    let calls = h.sink.calls();

    // A restart within the half hour, the configuration kept with it.
    let deps = Deps {
        clock: h.clock.clone(),
        net: h.net.clone(),
        prober: h.prober.clone(),
        sink: Some(h.sink.clone()),
        content: h.content.clone(),
        capacity: h.capacity.clone(),
        trace: h.trace.clone(),
        server_mode: true,
        upload: h.upload.clone(),
        feed: None,
        notifier: h.notifier.clone(),
        sink_for: Rc::new(|_: &str| -> Arc<dyn crate::deps::Sink> { unreachable!("no move") }),
    };
    let mut again = Daemon::with_deps(
        AgentConfig::default(),
        &h.d.state_dir,
        Arc::new(AtomicBool::new(true)),
        deps,
        Shared::new(),
    )
    .unwrap();
    assert!(
        again
            .probe_config
            .modules
            .capacity
            .as_ref()
            .unwrap()
            .once
            .is_some(),
        "the restarted agent still holds the press"
    );
    again.start();
    let until_past = until + 3600.0;
    while h.clock.now() < until_past {
        h.clock.advance(TICK_S);
        let t = h.clock.now();
        for key in h.prober.keys() {
            h.prober.feed(&key, t, Some(8.0));
        }
        again.tick(t);
    }
    assert_eq!(
        h.capacity.count(),
        1,
        "never again, before its until or past it"
    );
    assert!(
        h.sink.calls() > calls,
        "the sink was tried, and never reached"
    );
}

/// Past its `until` a one-shot is ignored, however it was kept; one more
/// than an hour ahead of this clock is a fault or a clock far off, and is
/// not run either until it is within the hour.
#[test]
fn an_expired_or_far_off_one_shot_is_ignored() {
    let mut past = server_ran_now(with_once("late", T0 - 1.0));
    past.run_calm_for(first_run_after() + 3600.0, 2.0, replies);
    assert_eq!(past.capacity.count(), 0, "past its until");
    assert!(kept_onces(&past).is_empty(), "nothing acted on");

    let far = T0 + 4.0 * 3600.0;
    let mut ahead = server_ran_now(with_once("ahead", far));
    ahead.run_calm_for(far - 3600.0 - 60.0 - T0, 2.0, replies);
    assert_eq!(ahead.capacity.count(), 0, "more than an hour ahead");
    // Within the hour it runs as soon as the guards allow; a speed check's
    // own traffic may hold it a minute or two (on macOS the checks fall
    // later than on Linux: 160 s on the Mac Studio).
    ahead.run_calm_for(600.0, 2.0, replies);
    assert_eq!(
        ahead.capacity.count(),
        1,
        "within the hour before its until, once"
    );
}

/// An id already run is never run again, whatever `until` comes with it;
/// a new id is a new press.
#[test]
fn a_repeated_one_shot_id_is_ignored() {
    let mut h = server_ran_now(with_once("press-1", T0 + 1800.0));
    h.run_for(first_run_after(), replies);
    assert_eq!(h.capacity.count(), 1);
    h.d.apply_probe_config(config_with(7, Some(with_once("press-1", h.now() + 1800.0))));
    h.run_calm_for(1200.0, 2.0, replies);
    assert_eq!(h.capacity.count(), 1, "the same id again");
    h.d.apply_probe_config(config_with(8, Some(with_once("press-2", h.now() + 1800.0))));
    h.run_for(5.0, replies);
    assert_eq!(h.capacity.count(), 2, "a new press");
    assert_eq!((parts_of(&h, "press-1"), parts_of(&h, "press-2")), (2, 2));
    assert_eq!(
        kept_onces(&h),
        vec!["press-1".to_string(), "press-2".to_string()]
    );
}

/// The guards hold a one-shot as they hold the schedule: it waits for a
/// tunnel, a pause or the content check, and runs once they lift, before
/// its `until`; one still held at its `until` never runs. The window holds
/// only the schedule: a press is for now.
#[test]
fn a_one_shot_waits_for_the_guards_and_not_for_the_window() {
    let mut vpn = server_ran_now(with_once("vpn", T0 + 1800.0));
    vpn.net.tunnel_everything("wg0", TunnelType::Wireguard);
    vpn.run_for(first_run_after() + 60.0, replies);
    assert_eq!(vpn.capacity.count(), 0, "through a tunnel");
    vpn.net.untunnel();
    vpn.run_for(first_run_after() + 60.0, replies);
    assert_eq!(vpn.capacity.count(), 1, "once the tunnel is gone");

    let mut held = server_ran_now(with_once("held", T0 + 1800.0));
    held.net.tunnel_everything("wg0", TunnelType::Wireguard);
    held.run_calm_for(1900.0, 2.0, replies);
    held.net.untunnel();
    held.run_calm_for(first_run_after() + 600.0, 2.0, replies);
    assert_eq!(held.capacity.count(), 0, "held to its until, never after");

    let mut paused = server_ran_now(with_once("paused", T0 + 1800.0));
    paused
        .shared
        .pause_for(paused.now(), first_run_after() + 60.0);
    paused.run_for(first_run_after() + 30.0, replies);
    assert_eq!(paused.capacity.count(), 0, "paused");
    paused.run_for(60.0, replies);
    assert_eq!(paused.capacity.count(), 1, "the pause over");

    let mut content = server_ran_now(with_once("content", T0 + 1800.0));
    content.content.hold_next.set(true);
    content.run_for(first_run_after(), replies);
    assert!(content.d.content.is_running());
    assert_eq!(
        content.capacity.count(),
        0,
        "never beside the content check"
    );
    let (tx, _) = content.content.held.borrow_mut().take().expect("held");
    tx.send(FakeContent::ok(200.0, 40.0, content.now()))
        .unwrap();
    content.run_for(1.0, replies);
    assert_eq!(content.capacity.count(), 1, "once the check is done");

    // Outside the schedule's window, which a press does not wait for.
    let mut window = with_once("window", T0 + 1800.0);
    window.window = Some("00:00-00:01".into());
    let mut outside = server_ran_now(window);
    outside.run_for(first_run_after(), replies);
    assert_eq!(outside.capacity.count(), 1, "a press is for now");
}

/// The guards a run is skipped by for its interval give a one-shot up for
/// good: a metered link, the day's allowance spent. It is kept as acted
/// on, so it never runs once they lift.
#[test]
fn a_one_shot_a_skip_gives_up_never_runs_later() {
    let mut metered = server_ran_now(with_once("metered", T0 + 1800.0));
    metered.net.metered.set(Some(true));
    metered.run_for(first_run_after() + 60.0, replies);
    assert_eq!(metered.capacity.count(), 0, "metered");
    assert_eq!(kept_onces(&metered), vec!["metered".to_string()]);
    metered.net.metered.set(Some(false));
    metered.run_calm_for(600.0, 2.0, replies);
    assert_eq!(metered.capacity.count(), 0, "given up");

    let mut spent = server_ran_now(with_once("spent", T0 + 1800.0));
    let today = budget::today(spent.now() as i64, 19_800);
    let mut day = Budget::load(&spent.d.store, &today).unwrap();
    day.add(995 * MB);
    day.save(&spent.d.store);
    spent.run_for(first_run_after() + 60.0, replies);
    assert_eq!(spent.capacity.count(), 0, "5 MB left");
    assert_eq!(kept_onces(&spent), vec!["spent".to_string()]);
}

/// A one-shot runs only once its mark is kept (a full disk refuses it): a
/// restart would otherwise run it a second time. Refused, it does not run,
/// and this process never tries it again.
#[test]
fn a_one_shot_whose_mark_is_not_kept_does_not_run() {
    use crate::modules::runner::REFUSE_ONCE_WRITES;
    REFUSE_ONCE_WRITES.with(|r| r.set(true));
    let mut h = server_ran_now(with_once("unkept", T0 + 1800.0));
    h.run_for(first_run_after() + 10.0, replies);
    REFUSE_ONCE_WRITES.with(|r| r.set(false));
    assert_eq!(h.capacity.count(), 0, "no run on an unkept mark");
    assert!(kept_onces(&h).is_empty());
    h.run_calm_for(600.0, 2.0, replies);
    assert_eq!(h.capacity.count(), 0, "and not tried again");
}

/// A scheduled run carries no id, even while a one-shot waits beside it
/// in the configuration: only the run started for the press answers it.
#[test]
fn a_scheduled_run_carries_no_one_shot_id() {
    let mut h = server(capacity());
    h.run_for(first_run_after(), replies);
    assert_eq!(h.capacity.count(), 1);
    assert!(module_lines(&h).iter().all(|l| l.get("once").is_none()));
    // Due together, they are one run, and it answers the press.
    let mut both = server(with_once("both", T0 + 1800.0));
    both.run_for(first_run_after(), replies);
    assert_eq!(both.capacity.count(), 1);
    assert_eq!(parts_of(&both, "both"), 2);
    both.run_calm_for(1200.0, 2.0, replies);
    assert_eq!(both.capacity.count(), 1, "the press is spent");
}

/// An engine's capacity run finds HopSense running: nothing starts
/// (design/engine.md).
#[test]
fn an_engine_runs_no_capacity_beside_the_agent_it_gives_way_to() {
    let mut h = server(capacity());
    let mut y = Yield::new();
    h.d.set_yield_gate(Some(y.gate.clone()));
    // The network's first speed check, which the run waits for, held
    // open: HopSense starts during it, so the run is what meets HopSense.
    h.content.hold_next.set(true);
    h.run_for(
        CONTENT_AWAKE_BEFORE_S.max(CONTENT_AFTER_NETWORK_CHANGE_S) + 2.0,
        replies,
    );
    assert_eq!(h.content.count(), 1, "the first check runs");
    assert_eq!(h.capacity.count(), 0, "and no run yet");
    y.hold();
    let (tx, _) = h.content.held.borrow_mut().take().expect("held");
    tx.send(FakeContent::ok(200.0, 40.0, h.now())).unwrap();
    h.run_for(first_run_after(), replies);
    assert_eq!(h.capacity.count(), 0, "no run beside HopSense");
    assert!(y.gave_way());
}
