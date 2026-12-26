//! The peak test on the loop (`peak@1`, design/modules.md): available
//! while the rule has it on, run only when pressed, a download and then
//! an upload with the capacity engine within the caps, waiting as an
//! asked-for check waits and refused on a metered link, and never a
//! content check.

use super::*;
use crate::deps::CapacityPart;
use hopsense_core::peak::{self as p, MB};
use hopsense_core::wire::{Direction, Modules, PeakCfg};

fn choice_key() -> String {
    ["modules", "choice", "peak"].join(".")
}

/// A loop where the person turned the peak test on, enrolled or not, its
/// sink serving the peak section or not.
fn turned_on(enrolled: bool, served: bool, choice: &str) -> Harness {
    let cfg = ProbeConfig {
        version: 5,
        modules: Modules {
            peak: served.then_some(PeakCfg { enabled: true }),
            ..Modules::default()
        },
        ..ProbeConfig::default()
    };
    let json = serde_json::to_string(&cfg).unwrap();
    let choice = choice.to_string();
    let mut h = harness_with(enrolled, T0, |s| {
        s.meta_set(META_PROBE_CONFIG, &json).unwrap();
        s.meta_set(META_PROBE_CONFIG_AGENT, &probe_config_agent_key(false))
            .unwrap();
        if !choice.is_empty() {
            s.meta_set(&choice_key(), &choice).unwrap();
        }
    });
    h.d.start();
    // Past the first look at the route and the network.
    h.run_for(10.0, replies);
    h
}

fn press(h: &Harness) -> p::Request {
    p::write_request(&h.d.state_dir, "test", h.now() as i64).unwrap()
}

fn peak_live(h: &Harness) -> Option<p::Live> {
    h.d.compose_live(h.now()).modules.peak
}

fn outcome(h: &Harness) -> p::Outcome {
    peak_live(h).and_then(|l| l.outcome).expect("an outcome")
}

fn peak_lines(h: &Harness) -> Vec<serde_json::Value> {
    h.queued_lines()
        .iter()
        .filter(|l| l.starts_with("{\"type\":\"module\""))
        .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap())
        .filter(|l| l["kind"] == "peak")
        .collect()
}

#[test]
fn off_by_default_nothing_is_offered_and_a_press_is_not_taken() {
    let mut h = turned_on(false, false, "");
    assert_eq!(peak_live(&h), None, "no peak test offered while off");
    let live = serde_json::to_value(h.d.compose_live(h.now())).unwrap();
    assert!(live.get("modules").is_none(), "{live}");
    press(&h);
    h.run_for(5.0, replies);
    assert_eq!(h.capacity.count(), 0);
    assert!(
        p::pending(&h.d.state_dir).is_some(),
        "an off module looks for no press"
    );
}

#[test]
fn a_press_runs_the_download_then_the_upload_at_the_caps_and_is_kept_unsent() {
    let mut h = turned_on(false, false, "on");
    let l = peak_live(&h).expect("available");
    assert!(!l.running && l.asked.is_none() && l.outcome.is_none());
    h.run_for(60.0, replies);
    assert_eq!(h.capacity.count(), 0, "on means available, never scheduled");
    let checks_before = h.content.count();

    let req = press(&h);
    h.run_for(3.0, replies);
    let plans: Vec<_> = h
        .capacity
        .started
        .borrow()
        .iter()
        .map(|v| {
            assert_eq!(v.len(), 1, "one ticket a part");
            let p = &v[0];
            (p.direction, p.streams, p.seconds, p.max_bytes)
        })
        .collect();
    assert_eq!(
        plans,
        vec![
            (Direction::Down, 4, 10.0, 400 * MB),
            (Direction::Up, 4, 10.0, 200 * MB)
        ]
    );
    let o = outcome(&h);
    assert_eq!((o.id.as_str(), o.result.as_str()), (req.id.as_str(), "ok"));
    assert_eq!(o.message, "Peak: 280 Mbit/s down · 280 up");
    let l = peak_live(&h).unwrap();
    assert_eq!(
        (l.running, l.last_down_mbps, l.last_up_mbps, l.last_failure),
        (false, Some(280.0), Some(280.0), None)
    );
    assert!(l.last_ts.is_some());

    // Kept as the module's own records, never as a speed check, and not
    // queued: no service asks for it.
    let stored = h.d.store.modules_between("peak", 0, i64::MAX).unwrap();
    assert_eq!(stored.len(), 2);
    assert_eq!(stored[0].direction, Some(Direction::Down));
    assert_eq!(stored[1].direction, Some(Direction::Up));
    assert!(
        stored
            .iter()
            .all(|r| r.kind == "peak" && r.ok && r.target == "cloudflare")
    );
    assert!(peak_lines(&h).is_empty(), "nothing queued without the gate");
    assert!(
        h.d.store
            .tests_between(0, i64::MAX)
            .unwrap()
            .iter()
            .all(|t| t.kind == "content"),
        "no test row"
    );
    assert_eq!(
        h.content.count(),
        checks_before,
        "a press is no speed check"
    );
    // Every byte on the wire charged to the day, kept across a restart.
    let ledger = p::Ledger::load(&h.d.store, h.now() as i64, 0).unwrap();
    assert_eq!(ledger.spent(), 2 * 49_000_000);
}

/// The fourth press of an hour is refused with the words that say which
/// cap and when it lifts; nothing runs for it.
#[test]
fn a_fourth_press_in_the_hour_is_refused_and_says_when() {
    let mut h = turned_on(false, false, "on");
    for _ in 0..3 {
        press(&h);
        h.run_for(5.0, replies);
        assert_eq!(outcome(&h).result, "ok");
        h.run_for(60.0, replies);
    }
    assert_eq!(h.capacity.count(), 6);
    let req = press(&h);
    h.run_for(2.0, replies);
    let o = outcome(&h);
    assert_eq!(o.id, req.id);
    assert_eq!((o.result.as_str(), o.cap.as_str()), ("cap", "hourly"));
    assert!(
        o.message
            .starts_with("Three peak tests an hour at most: the next can run at "),
        "{}",
        o.message
    );
    assert_eq!(h.capacity.count(), 6, "nothing ran");
}

#[test]
fn a_spent_day_is_refused_until_midnight() {
    let mut h = turned_on(false, false, "on");
    let mut l = p::Ledger::load(&h.d.store, h.now() as i64, 0).unwrap();
    l.reserve(p::DAY_CAP_BYTES);
    l.save(&h.d.store);
    press(&h);
    h.run_for(2.0, replies);
    let o = outcome(&h);
    assert_eq!((o.result.as_str(), o.cap.as_str()), ("cap", "daily"));
    assert_eq!(
        o.message,
        "Today's 1.5 GB of peak tests is used: it starts again at midnight."
    );
    assert_eq!(h.capacity.count(), 0);
}

#[test]
fn a_metered_link_or_a_hotspot_runs_nothing() {
    let mut h = turned_on(false, false, "on");
    h.net.metered.set(Some(true));
    press(&h);
    h.run_for(2.0, replies);
    assert_eq!(outcome(&h).result, "metered");
    assert_eq!(outcome(&h).message, "Not run: this connection is metered.");
    assert_eq!(h.capacity.count(), 0);

    let mut t = turned_on(false, false, "on");
    t.net.set_route("wlan0", "172.20.10.1", "aa:bb:cc:dd:ee:03");
    t.run_for(61.0, replies);
    assert_eq!(t.d.network().unwrap().kind.as_str(), "tether");
    press(&t);
    t.run_for(2.0, replies);
    assert_eq!(
        outcome(&t).message,
        "Not run: this computer is on a phone's hotspot."
    );
    assert_eq!(t.capacity.count(), 0);
}

/// A press while a speed check runs waits for it, saying so, and a check
/// due under a running press waits in turn.
#[test]
fn a_press_waits_for_a_running_check_and_a_check_for_the_press() {
    let mut h = turned_on(false, false, "on");
    h.content.hold_next.set(true);
    h.d.content.boost_at = Some(h.now());
    h.run_for(1.0, replies);
    assert!(h.d.content.is_running());
    let req = press(&h);
    h.run_for(3.0, replies);
    let l = peak_live(&h).unwrap();
    assert_eq!(
        (l.asked, l.waiting_for.as_deref(), l.running),
        (Some(req.at), Some("check"), false)
    );
    assert_eq!(h.capacity.count(), 0);

    h.capacity.hold_next.set(true);
    let (tx, _) = h.content.held.borrow_mut().take().expect("held");
    tx.send(FakeContent::ok(200.0, 40.0, h.now())).unwrap();
    h.run_for(1.0, replies);
    assert_eq!(h.capacity.count(), 1, "the press once the check is in");
    let l = peak_live(&h).unwrap();
    assert_eq!(
        (l.running, l.phase.as_deref(), l.waiting_for),
        (true, Some("download"), None)
    );
    let checks = h.content.count();
    h.d.content.boost_at = Some(h.now());
    h.run_for(5.0, replies);
    assert_eq!(h.content.count(), checks, "no check under a press");

    let tx = h.capacity.held.borrow_mut().take().expect("held");
    let plan = h.capacity.started.borrow()[0][0];
    tx.send(CapacityPart {
        started: h.now(),
        result: FakeCapacity::ok(&plan),
    })
    .unwrap();
    drop(tx);
    h.run_for(2.0, replies);
    assert_eq!(h.capacity.count(), 2, "then the upload");
    assert_eq!(outcome(&h).result, "ok");
}

/// The person's off stops a press in flight, from another process, and its
/// parts say why.
#[test]
fn turned_off_mid_press_it_stops_and_the_upload_names_why() {
    let mut h = turned_on(false, false, "on");
    h.capacity.hold_next.set(true);
    press(&h);
    h.run_for(2.0, replies);
    assert!(h.d.modules.is_running());
    {
        let other = Store::open(&h.d.state_dir.join("history.db")).unwrap();
        other.meta_set(&choice_key(), "off").unwrap();
    }
    h.run_for(3.0, replies);
    let stop = h.capacity.stops.borrow()[0].clone();
    assert!(stop.load(std::sync::atomic::Ordering::Relaxed), "stopped");
    // The engine answers the stop with its part cut off.
    let tx = h.capacity.held.borrow_mut().take().expect("held");
    let plan = h.capacity.started.borrow()[0][0];
    tx.send(CapacityPart {
        started: h.now(),
        result: hopsense_core::capacity::CapacityResult {
            failure: Some(hopsense_core::content::Failure::Other),
            mbps: None,
            ..FakeCapacity::ok(&plan)
        },
    })
    .unwrap();
    h.run_for(2.0, replies);
    assert!(!h.d.modules.is_running());
    assert_eq!(h.capacity.count(), 1, "no upload after an off");
    let stored = h.d.store.modules_between("peak", 0, i64::MAX).unwrap();
    let failures: Vec<_> = stored.iter().map(|r| r.failure.as_deref()).collect();
    assert_eq!(failures, [Some("down:off"), Some("up:off")]);
    assert_eq!(peak_live(&h), None, "off: nothing offered");
}

/// The upload gate: results leave only with the sink's section on and the
/// person's own on; the plugin's on keeps them here, and the envelope says
/// which.
#[test]
fn results_leave_only_past_the_gate() {
    let mut yes = turned_on(true, true, "on");
    press(&yes);
    yes.run_for(3.0, replies);
    let lines = peak_lines(&yes);
    assert_eq!(lines.len(), 2, "both parts queued");
    assert_eq!(lines[0]["direction"], "down");
    assert_eq!(lines[1]["direction"], "up");
    assert_eq!(
        yes.d
            .modules_said()
            .unwrap()
            .get("peak")
            .map(String::as_str),
        Some("on")
    );

    let mut plugin = turned_on(true, true, "nexthop");
    press(&plugin);
    plugin.run_for(3.0, replies);
    assert_eq!(
        outcome(&plugin).result,
        "ok",
        "it runs in the plugin's name"
    );
    assert!(peak_lines(&plugin).is_empty(), "and stays here");
    assert_eq!(
        plugin
            .d
            .modules_said()
            .unwrap()
            .get("peak")
            .map(String::as_str),
        Some("waiting")
    );

    // On by the person with no section: here only.
    let mut alone = turned_on(true, false, "on");
    press(&alone);
    alone.run_for(3.0, replies);
    assert_eq!(outcome(&alone).result, "ok");
    assert!(peak_lines(&alone).is_empty());
}

/// A press that waits too long is given up, saying so.
#[test]
fn a_press_waits_ten_minutes_at_most() {
    let mut h = turned_on(false, false, "on");
    h.content.hold_next.set(true);
    h.d.content.boost_at = Some(h.now());
    h.run_for(1.0, replies);
    press(&h);
    h.run_for(p::WAIT_MAX_S + 5.0, replies);
    assert_eq!(outcome(&h).result, "expired");
    assert_eq!(h.capacity.count(), 0);
}

/// A press starts only on a kept reservation: a store that refuses the
/// ledger's write runs nothing and says so, since a restart would forget
/// the press (docs/direction-review-2026-12-25.md, point 11).
#[test]
fn a_press_whose_reservation_is_not_kept_runs_nothing() {
    let mut h = turned_on(false, false, "on");
    crate::modules::budget::REFUSE_WRITES.with(|r| r.set(true));
    let req = press(&h);
    h.run_for(3.0, replies);
    crate::modules::budget::REFUSE_WRITES.with(|r| r.set(false));
    assert_eq!(h.capacity.count(), 0);
    let o = outcome(&h);
    assert_eq!(
        (o.id.as_str(), o.result.as_str()),
        (req.id.as_str(), "failed")
    );
    assert_eq!(o.message, "Not run: the day's allowance could not be kept.");
}
