//! The trace module on the loop (`trace@1`, 2026-12-13): from a
//! server-mode probe,
//! to the pool's own Cloudflare anchor and Google target, every
//! `every_min`, kept only when the path differs from the last kept or six
//! hours have passed, never beside a capacity run or the content check.

use super::*;
use crate::modules::trace::TracePart;

use hopsense_core::vpn::TunnelType;
use hopsense_core::wire::{CapacityCfg, Direction, Modules, TraceCfg};

fn trace_cfg() -> TraceCfg {
    TraceCfg {
        enabled: true,
        every_min: 10,
        targets: vec!["cloudflare".into(), "google".into()],
    }
}

fn config_with(trace: Option<TraceCfg>, capacity: Option<CapacityCfg>) -> ProbeConfig {
    ProbeConfig {
        version: 5,
        modules: Modules {
            capacity,
            trace,
            ..Modules::default()
        },
        ..ProbeConfig::default()
    }
}

fn harness_on(server: bool, cfg: &ProbeConfig) -> Harness {
    let json = serde_json::to_string(cfg).unwrap();
    let mut h = harness_with(false, T0, |s| {
        s.meta_set(META_PROBE_CONFIG, &json).unwrap();
        s.meta_set(META_PROBE_CONFIG_AGENT, &probe_config_agent_key(server))
            .unwrap();
    });
    h.d.server_mode = server;
    h.d.start();
    h
}

fn server() -> Harness {
    harness_on(true, &config_with(Some(trace_cfg()), None))
}

/// Past the awake guard and the network's first content check.
fn first_after() -> f64 {
    CONTENT_AWAKE_BEFORE_S.max(CONTENT_AFTER_NETWORK_CHANGE_S) + 10.0
}

fn traces(h: &Harness) -> Vec<serde_json::Value> {
    h.queued_lines()
        .iter()
        .filter(|l| l.starts_with("{\"type\":\"module\""))
        .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap())
        .filter(|v| v["kind"] == "trace")
        .collect()
}

#[test]
fn a_trace_never_runs_off_server_mode_whatever_the_sink_says() {
    let mut h = harness_on(false, &config_with(Some(trace_cfg()), None));
    h.run_calm_for(3600.0, 2.0, replies);
    assert_eq!(h.trace.count(), 0);
    assert!(traces(&h).is_empty());
}

#[test]
fn a_server_traces_the_pools_own_targets_and_keeps_only_what_changed() {
    let mut h = server();
    h.run_for(CONTENT_AWAKE_BEFORE_S - 5.0, replies);
    assert_eq!(h.trace.count(), 0, "not before the awake guard");
    h.run_calm_for(
        first_after() - (CONTENT_AWAKE_BEFORE_S - 5.0) + 120.0,
        2.0,
        replies,
    );
    assert_eq!(h.trace.count(), 1, "one trace");
    // The anchor the pool pings and Google at the address it resolved to:
    // no destination of its own.
    let jobs = h.trace.started.borrow()[0].clone();
    let to: Vec<(String, String)> = jobs
        .iter()
        .map(|j| (j.target.clone(), j.dest.to_string()))
        .collect();
    assert_eq!(
        to,
        vec![
            ("cloudflare".to_string(), "1.1.1.1".to_string()),
            ("google".to_string(), "203.0.113.30".to_string())
        ]
    );
    assert_ne!(jobs[0].ident, jobs[1].ident);
    let first = traces(&h);
    assert_eq!(first.len(), 2, "both kept the first time: {first:?}");
    assert!(first.iter().all(|l| l.get("changed").is_none()));
    assert_eq!(
        first[1]["ts"].as_i64().unwrap(),
        first[0]["ts"].as_i64().unwrap() + 1
    );
    assert_eq!(first[0]["hops"].as_array().unwrap().len(), 4);
    assert_eq!(first[0]["reached"], true);
    assert_eq!(
        h.d.store
            .modules_between("trace", 0, i64::MAX)
            .unwrap()
            .len(),
        2
    );

    // Ten minutes on, the same paths: traced, nothing kept.
    h.run_calm_for(600.0, 2.0, replies);
    assert_eq!(h.trace.count(), 2, "every ten minutes");
    assert_eq!(traces(&h).len(), 2);

    // The third hop moves: found, traced again half a minute later, and
    // kept once the second trace finds it too.
    *h.trace.path.borrow_mut() = FakeTrace::path("198.51.100.77");
    h.run_calm_for(600.0, 2.0, replies);
    assert_eq!(
        h.trace.count(),
        4,
        "three on the schedule and one to confirm"
    );
    let confirm = h.trace.started.borrow()[3].clone();
    assert_eq!(confirm.len(), 2, "both targets moved: {confirm:?}");
    let now = traces(&h);
    assert_eq!(now.len(), 4, "{now:?}");
    for l in &now[2..] {
        assert_eq!(l["changed"], true);
        assert_eq!(l["changed_ttl"], 3);
        assert_eq!(l["changed_from"], "198.51.100.2");
    }
}

/// One odd trace (2026-12-13, this laptop: a trace that heard nothing past
/// the first hop while the line answered every echo) is traced again, and
/// the second, finding the kept path, keeps nothing: no change, and no
/// change back.
#[test]
fn a_change_one_trace_alone_found_is_not_kept() {
    let mut h = server();
    h.run_calm_for(first_after() + 120.0, 2.0, replies);
    assert_eq!(traces(&h).len(), 2);
    let regular = h.trace.count();
    let mut odd = FakeTrace::path("198.51.100.2");
    odd.hops.truncate(1);
    odd.reached = false;
    *h.trace.path.borrow_mut() = odd;
    // Until the next trace on the schedule, and a little past it.
    let next = h.d.modules.trace.last_run + 600.0 - h.now();
    h.run_calm_for(next + 4.0, 2.0, replies);
    assert_eq!(h.trace.count(), regular + 1);
    assert_eq!(h.d.modules.trace.confirm.len(), 2, "both to confirm");
    // The path is back by the confirmation.
    *h.trace.path.borrow_mut() = FakeTrace::path("198.51.100.2");
    let schedule = h.d.modules.trace.last_run;
    h.run_calm_for(40.0, 2.0, replies);
    assert_eq!(h.trace.count(), regular + 2, "the confirmation ran");
    assert_eq!(
        h.d.modules.trace.last_run, schedule,
        "and left the schedule alone"
    );
    assert!(h.d.modules.trace.confirm.is_empty());
    assert_eq!(traces(&h).len(), 2, "nothing kept: {:?}", traces(&h));
}

#[test]
fn a_trace_and_a_capacity_run_never_overlap_and_the_check_waits_for_a_trace() {
    let cap = CapacityCfg {
        enabled: true,
        every_min: 60,
        window: None,
        direction: vec![Direction::Up],
        streams: vec![1],
        seconds: 10.0,
        run_mb: 100,
        daily_mb: 1000,
        targets: vec!["cloudflare".into()],
        once: None,
    };
    let mut h = harness_on(true, &config_with(Some(trace_cfg()), Some(cap)));
    h.capacity.hold_next.set(true);
    h.run_for(first_after() + 120.0, replies);
    assert_eq!(h.capacity.count(), 1, "capacity first");
    assert_eq!(h.trace.count(), 0, "no trace beside a capacity run");
    let tx = h.capacity.held.borrow_mut().take().expect("held");
    let plan = h.capacity.started.borrow()[0][0];
    tx.send(crate::deps::CapacityPart {
        started: h.now(),
        result: FakeCapacity::ok(&plan),
    })
    .unwrap();
    // The run ends; a trace held open after it.
    h.trace.hold_next.set(true);
    h.run_calm_for(40.0, 2.0, replies);
    assert_eq!(h.trace.count(), 1, "the trace once the run is over");
    assert!(h.d.modules.is_running());
    // A check falls due under the trace: it waits for it.
    let checks = h.content.count();
    h.d.content.boost_at = Some(h.now());
    h.run_for(10.0, replies);
    assert_eq!(h.content.count(), checks, "no check under a trace");
    drop(h.trace.held.borrow_mut().take());
    h.run_for(2.0, replies);
    assert!(!h.d.modules.is_running());
    assert_eq!(h.content.count(), checks + 1, "the check after it");
}

#[test]
fn a_trace_cut_short_by_a_network_change_keeps_nothing() {
    let mut h = server();
    h.trace.hold_next.set(true);
    h.run_calm_for(first_after() + 120.0, 2.0, replies);
    assert_eq!(h.trace.count(), 1);
    let stop = h.trace.stops.borrow()[0].clone();
    h.net
        .macs
        .borrow_mut()
        .insert("192.168.1.1".into(), "aa:bb:cc:dd:ee:99".into());
    h.run_for(1.0, replies);
    assert!(stop.load(Ordering::Relaxed), "told to stop");
    let tx = h.trace.held.borrow_mut().take().expect("held");
    tx.send(TracePart {
        target: "cloudflare".into(),
        dest: "1.1.1.1".parse().unwrap(),
        started: h.now() - 2.0,
        result: FakeTrace::path("198.51.100.2"),
    })
    .unwrap();
    drop(tx);
    h.run_for(1.0, replies);
    assert!(!h.d.modules.is_running());
    assert!(traces(&h).is_empty(), "a path cut short is no path");
}

#[test]
fn a_trace_waits_out_a_tunnel_and_a_metered_link() {
    let mut vpn = server();
    vpn.net.tunnel_everything("wg0", TunnelType::Wireguard);
    vpn.run_for(first_after() + 120.0, replies);
    assert_eq!(vpn.trace.count(), 0, "vpn");
    vpn.net.untunnel();
    vpn.run_calm_for(first_after() + 120.0, 2.0, replies);
    assert!(vpn.trace.count() >= 1, "once the tunnel is gone");

    let mut metered = server();
    metered.net.metered.set(Some(true));
    metered.run_for(first_after() + 120.0, replies);
    assert_eq!(metered.trace.count(), 0, "metered");
}

#[test]
fn switching_the_module_off_stops_a_trace_in_flight() {
    let mut h = server();
    h.trace.hold_next.set(true);
    h.run_calm_for(first_after() + 120.0, 2.0, replies);
    assert_eq!(h.trace.count(), 1);
    h.d.probe_config.modules.trace = None;
    h.d.modules_reconfigured();
    assert!(h.trace.stops.borrow()[0].load(Ordering::Relaxed));
}
