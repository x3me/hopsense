//! The paired probe in the loop (2026-09-26, design/paired-legs.md):
//! while it runs, the leg past the router is its differences everywhere the
//! agent says it (live, the minute row, the chart points); without it, the
//! subtraction as before.

use super::*;

/// A ragged Wi-Fi: the router's own stream reads slower than the internet's
/// (they were probed at different instants), which the subtraction withholds
/// as an inversion. The pairs, sent back to back, say 4 ms.
fn ragged(key: &str) -> Option<f64> {
    match key {
        "local" => Some(80.0),
        "pair" => Some(4.0),
        _ => Some(60.0),
    }
}

#[test]
fn with_the_paired_probe_the_far_leg_is_its_pairs_everywhere() {
    let mut h = harness_with(true, T0, |_| {});
    h.prober.with_pairs();
    h.d.start();
    let spawned = h.prober.spawned.borrow().iter().any(|s| s.key == "pair");
    assert!(spawned, "the paired probe starts beside the router's");
    h.run_for(125.0, ragged);

    let live = h.d.compose_live(h.now());
    assert_eq!(live.wan.p50, Some(4.0), "{:?}", live.wan);
    assert_eq!(
        live.local.p50,
        Some(80.0),
        "the router's leg is still its own"
    );

    let last = h.d.store.last_minute().unwrap().unwrap();
    assert_eq!(
        last.wan.as_ref().and_then(|w| w.p50),
        Some(4.0),
        "{:?}",
        last.wan
    );
    // And it travels: the rows the sink was sent carry it.
    let sent = h
        .sink
        .requests()
        .iter()
        .flat_map(|r| r.lines.clone())
        .rfind(|l| l.starts_with("{\"type\":\"minute\""))
        .unwrap();
    assert!(sent.contains("\"wan\":{"), "{sent}");

    let file: hopsense_core::recent::RecentFile =
        serde_json::from_str(&std::fs::read_to_string(h.d.state_dir.join("recent.json")).unwrap())
            .unwrap();
    let measured: Vec<_> = file.points.iter().filter(|p| p.total.is_some()).collect();
    assert!(measured.len() >= 10);
    // Every settled point with its pairs has the leg; none is a gap.
    let full: Vec<_> = measured
        .iter()
        .filter(|p| p.t + 5.0 < h.now() - 10.0)
        .collect();
    assert!(full.iter().all(|p| p.wan == Some(4.0)), "{full:?}");
}

#[test]
fn without_the_paired_probe_the_far_leg_is_subtracted_and_the_row_says_nothing() {
    let mut h = harness_with(true, T0, |_| {});
    h.d.start();
    assert!(!h.prober.spawned.borrow().iter().any(|s| s.key == "pair"));
    h.run_for(125.0, ragged);
    // Router 80, internet 60: an inversion, withheld, as before.
    assert_eq!(h.d.compose_live(h.now()).wan.p50, None);
    let row = h.d.store.last_minute().unwrap().unwrap();
    assert!(
        row.wan.is_none(),
        "no paired probe, no field: the sink subtracts"
    );
    let sent = h
        .sink
        .requests()
        .iter()
        .flat_map(|r| r.lines.clone())
        .rfind(|l| l.starts_with("{\"type\":\"minute\""))
        .unwrap();
    assert!(!sent.contains("\"wan\""), "{sent}");
}

#[test]
fn a_rebuild_starts_the_pairs_afresh() {
    let mut h = harness_with(true, T0, |_| {});
    h.prober.with_pairs();
    h.d.start();
    h.run_for(30.0, ragged);
    assert!(!h.d.pair.lock().unwrap().is_empty());
    h.d.rebuild_probes();
    assert_eq!(h.d.pair.lock().unwrap().len(), 0);
    assert!(h.d.pair_probe.is_some(), "and the probe is started again");
}

/// Every pair's two outcomes reach the minute row (2026-10-14,
/// design/wifi-loss.md): one pair in ten lost both echoes, so the
/// rows count them against the router and the anchor alike, and with ten
/// minutes of them the near leg's loss reaches the live file, red.
#[test]
fn every_pairs_two_outcomes_reach_the_row_and_the_near_legs_loss_the_live_file() {
    let mut h = harness_with(true, T0, |_| {});
    h.prober.with_pairs();
    h.d.start();
    let steps = ((11.0 * 60.0 + 5.0) / TICK_S).round() as usize;
    for i in 0..steps {
        h.clock.advance(TICK_S);
        let t = h.now();
        let lost = i % 10 == 0;
        for key in h.prober.keys() {
            let v = match key.as_str() {
                // The pair writes nothing for the far leg: its router was lost.
                "pair" if lost => continue,
                "pair" => Some(4.0),
                "local" => Some(3.0),
                _ => Some(9.0),
            };
            h.prober.feed(&key, t, v);
        }
        if lost {
            h.d.pair_silent.lock().unwrap().add(t, None, false);
        }
        h.d.tick(t);
    }
    let row = h.d.store.last_minute().unwrap().unwrap();
    let p = row.pairs.expect("the row counts its pairs");
    assert!(p.count >= 100, "{p:?}");
    assert_eq!(p.router_lost, p.anchor_lost, "{p:?}");
    assert!((p.router_lost * 10).abs_diff(p.count) <= 10, "{p:?}");
    let sent = h
        .sink
        .requests()
        .iter()
        .flat_map(|r| r.lines.clone())
        .rfind(|l| l.starts_with("{\"type\":\"minute\""))
        .unwrap();
    assert!(sent.contains("\"pairs\":{\"count\":"), "{sent}");

    let live = h.d.compose_live(h.now());
    let l = live.local_loss.expect("ten minutes of pairs say something");
    assert_eq!(l.band, "bad", "{l:?}");
    assert!((l.loss - 0.1).abs() < 0.01, "{l:?}");
}
