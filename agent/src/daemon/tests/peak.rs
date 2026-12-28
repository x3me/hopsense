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

/// Long enough for a press with instant parts to be taken (a look a
/// second), run both parts, and keep them once their probes' last answers
/// have landed (`Daemon::peak_settle_s`, 2.75 s here).
const SETTLED_S: f64 = 6.0;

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
    h.run_for(SETTLED_S, replies);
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
        h.run_for(SETTLED_S, replies);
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
    h.run_for(SETTLED_S, replies);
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
    h.run_for(SETTLED_S, replies);
    assert!(!h.d.modules.is_running());
    assert_eq!(h.capacity.count(), 1, "no upload after an off");
    let stored = h.d.store.modules_between("peak", 0, i64::MAX).unwrap();
    let failures: Vec<_> = stored.iter().map(|r| r.failure.as_deref()).collect();
    assert_eq!(failures, [Some("down:off"), Some("up:off")]);
    let why: Vec<_> = stored
        .iter()
        .map(|r| r.lag.as_ref().and_then(|l| l.withheld.as_deref()))
        .collect();
    assert_eq!(why, [Some("failed"), Some("failed")], "no loaded side");
    assert_eq!(peak_live(&h), None, "off: nothing offered");
}

/// The upload gate: results leave only with the sink's section on and the
/// person's own on; the plugin's on keeps them here, and the envelope says
/// which.
#[test]
fn results_leave_only_past_the_gate() {
    let mut yes = turned_on(true, true, "on");
    press(&yes);
    yes.run_for(SETTLED_S, replies);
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
    plugin.run_for(SETTLED_S, replies);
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
    alone.run_for(SETTLED_S, replies);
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

/// One half second of a press as the fake line runs it: the bytes it
/// carries each way, and the round trips the probes sent in it read
/// (`(internet, router, pairs)`).
#[derive(Clone, Copy)]
struct Half {
    rx: u64,
    tx: u64,
    rtt: (f64, f64, f64),
}

/// The round trips never to be in a figure: the connections opening, the
/// ramps, the tails, the gap between the parts.
const NOT_HELD: (f64, f64, f64) = (500.0, 400.0, 450.0);
const IDLE: (f64, f64, f64) = (8.0, 2.0, 6.0);

fn leg_feed(rtt: (f64, f64, f64)) -> impl Fn(&str) -> Option<f64> + Copy {
    move |key: &str| match key {
        "local" => Some(rtt.1),
        "pair" => Some(rtt.2),
        _ => Some(rtt.0),
    }
}

/// A part's half seconds: opening, a ramp of two, eighteen at the settled
/// `bytes` (nine seconds), a tail.
fn part_halves(down: bool, bytes: u64, held: (f64, f64, f64)) -> Vec<Half> {
    let way = |b: u64| {
        if down {
            Half {
                rx: b,
                tx: b / 50,
                rtt: NOT_HELD,
            }
        } else {
            Half {
                rx: b / 50,
                tx: b,
                rtt: NOT_HELD,
            }
        }
    };
    let mut out = vec![way(0), way(bytes / 6), way(bytes / 3)];
    out.extend((0..18).map(|_| Half {
        rtt: held,
        ..way(bytes)
    }));
    out.push(way(bytes / 12));
    out
}

/// Run `halves` from the tick a part started: the bytes of each half
/// second are added at its end, and the probes sent at its start read its
/// round trips.
fn run_halves(h: &mut Harness, halves: &[Half]) {
    for (i, _) in halves.iter().enumerate() {
        let next = halves.get(i + 1).map_or(NOT_HELD, |n| n.rtt);
        h.net.add_bytes(halves[i].rx, halves[i].tx);
        h.run_for(0.5, leg_feed(next));
    }
}

/// The round trips beside a press (`hopsense_core::peak::lag`): idle the
/// half minute before it, loaded only the half seconds each part held the
/// line. Every probe sent while its connections opened, while it ramped,
/// in its tail and in the gap before the upload read 400 to 500 ms, and
/// none of them reaches a figure; the queue is past the router on the
/// download and in the Wi-Fi's on the upload.
#[test]
fn loaded_round_trips_are_the_seconds_each_part_held_the_line() {
    let mut h = turned_on(true, true, "on");
    h.prober.with_pairs();
    h.d.rebuild_probes();
    h.run_for(40.0, leg_feed(IDLE));
    h.capacity.hold_next.set(true);
    press(&h);
    while h.capacity.count() == 0 {
        h.run_for(0.5, leg_feed(NOT_HELD));
    }
    // 200 Mbit/s down for nine seconds, the internet at 40 and the pairs
    // at 37 while it does.
    run_halves(&mut h, &part_halves(true, 12_500_000, (40.0, 3.0, 37.0)));
    let plan = h.capacity.started.borrow()[0][0];
    h.capacity.hold_next.set(true);
    let tx = h.capacity.held.borrow_mut().take().expect("held");
    tx.send(CapacityPart {
        started: h.now(),
        result: FakeCapacity::ok(&plan),
    })
    .unwrap();
    drop(tx);
    // The gap: the download is taken and the upload opens at the next
    // tick, which carries nothing.
    h.run_for(0.5, leg_feed(NOT_HELD));
    assert_eq!(h.capacity.count(), 2, "the upload started");
    // 80 Mbit/s up, the router at 25 while it does: the Wi-Fi's queue.
    run_halves(&mut h, &part_halves(false, 5_000_000, (60.0, 25.0, 7.0)));
    let plan = h.capacity.started.borrow()[1][0];
    let tx = h.capacity.held.borrow_mut().take().expect("held");
    tx.send(CapacityPart {
        started: h.now(),
        result: FakeCapacity::ok(&plan),
    })
    .unwrap();
    drop(tx);
    // While the last probes land: the upload's phase, nothing kept yet.
    h.run_for(1.0, leg_feed(IDLE));
    let l = peak_live(&h).unwrap();
    assert_eq!((l.running, l.phase.as_deref()), (true, Some("upload")));
    let kept: Vec<_> = peak_lines(&h)
        .iter()
        .map(|l| l["direction"].clone())
        .collect();
    assert_eq!(
        kept,
        ["down"],
        "the download kept while the upload ran, the upload once its probes land"
    );
    h.run_for(SETTLED_S, leg_feed(IDLE));
    assert_eq!(outcome(&h).result, "ok");

    let stored = h.d.store.modules_between("peak", 0, i64::MAX).unwrap();
    assert_eq!(stored.len(), 2);
    let down = stored[0].lag.clone().expect("the download's round trips");
    let up = stored[1].lag.clone().expect("the upload's");
    assert_eq!(
        (down.idle_s, down.loaded_s, down.withheld.as_deref()),
        (30.0, 9.0, None)
    );
    assert_eq!((up.loaded_s, up.withheld.as_deref()), (9.0, None));
    let figures = |g: &hopsense_core::wire::LegLag| {
        (g.idle_p50_ms, g.loaded_p50_ms, g.loaded_p95_ms, g.rise_ms)
    };
    assert_eq!(
        figures(&down.internet),
        (Some(8.0), Some(40.0), Some(40.0), Some(32.0)),
        "nothing at 500 in the download's figure: {down:?}"
    );
    assert_eq!(figures(&down.local).3, Some(1.0));
    assert_eq!(figures(&down.wan).3, Some(31.0), "past the router");
    assert_eq!(
        figures(&up.internet),
        (Some(8.0), Some(60.0), Some(60.0), Some(52.0)),
        "nothing from the gap or the ramp in the upload's: {up:?}"
    );
    assert_eq!(figures(&up.local).3, Some(23.0), "the Wi-Fi's queue");
    assert_eq!(figures(&up.wan).3, Some(1.0));
    // Eighteen half seconds, one probe each a leg, and the pool's two.
    assert_eq!((down.local.loaded_n, down.wan.loaded_n), (18, 18));
    assert!(down.internet.loaded_n >= 36, "{}", down.internet.loaded_n);
    assert!(down.internet.idle_n >= 120, "{}", down.internet.idle_n);

    // Queued past the gate as the records were kept, and said in the
    // live document beside the figures.
    let lines = peak_lines(&h);
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0]["lag"]["internet"]["rise_ms"], 32.0);
    assert_eq!(lines[1]["lag"]["local"]["rise_ms"], 23.0);
    let last = peak_live(&h)
        .unwrap()
        .last_lag
        .expect("the press's round trips");
    assert_eq!((last.down, last.up), (Some(down), Some(up)));
}

/// A press made while this computer moves traffic has no baseline: both
/// parts say so, and their speeds stand.
#[test]
fn a_press_over_this_computers_own_traffic_says_its_round_trips_were_not_measured() {
    let mut h = turned_on(false, false, "on");
    h.run_for(10.0, replies);
    busy(&mut h, 30.0);
    press(&h);
    h.run_for(SETTLED_S, replies);
    assert_eq!(outcome(&h).result, "ok", "{}", outcome(&h).message);
    let stored = h.d.store.modules_between("peak", 0, i64::MAX).unwrap();
    let why: Vec<_> = stored
        .iter()
        .map(|r| r.lag.as_ref().and_then(|l| l.withheld.clone()))
        .collect();
    assert_eq!(why, [Some("idle-busy".into()), Some("idle-busy".into())]);
    assert!(stored.iter().all(|r| r.mbps.is_some()));
}

/// What became of one probe in a fake half second: answered at its leg's
/// round trip, lost (charged when its grace runs out, stamped when it was
/// sent, as a real probe charges it), or refused by this computer, which
/// records nothing (`ProbeControl::refused`).
#[derive(Clone, Copy, Debug, PartialEq)]
enum Fate {
    Answered,
    Lost,
    Refused,
}

/// The probe of `key` on this loop: the router's, the pairs' or an
/// internet instrument's.
fn control_of(h: &Harness, key: &str) -> Option<hopsense_core::probe::ProbeControl> {
    let handle = match key {
        "local" => h.d.local_probe.as_ref(),
        "pair" => h.d.pair_probe.as_ref(),
        _ => {
            h.d.internet
                .iter()
                .find(|i| i.cfg.key == key)
                .and_then(|i| i.probe.as_ref())
        }
    };
    handle.map(|p| p.control().clone())
}

/// One tick with each probe's fate from `fate(key)`: the round trips from
/// `rtt` where answered.
fn tick_with(h: &mut Harness, rtt: (f64, f64, f64), fate: impl Fn(&str) -> Fate) {
    h.clock.advance(TICK_S);
    let t = h.now();
    for key in h.prober.keys() {
        let control = control_of(h, &key);
        match fate(&key) {
            Fate::Refused => {
                if let Some(c) = control {
                    c.refused(t, "Operation not permitted (os error 1)");
                }
            }
            f => {
                if let Some(c) = control {
                    c.transmitted();
                }
                let rtt = if f == Fate::Lost {
                    None
                } else {
                    leg_feed(rtt)(&key)
                };
                h.prober.feed(&key, t, rtt);
            }
        }
    }
    h.d.tick(t);
}

/// [`run_halves`] with each probe's fate from `fate(half, key)`, `half`
/// the index of the half second the probe is sent in.
fn run_halves_with(h: &mut Harness, halves: &[Half], fate: impl Fn(usize, &str) -> Fate) {
    for (i, half) in halves.iter().enumerate() {
        let next = halves.get(i + 1).map_or(NOT_HELD, |n| n.rtt);
        h.net.add_bytes(half.rx, half.tx);
        tick_with(h, next, |key| fate(i + 1, key));
    }
}

fn leg_of(key: &str) -> &'static str {
    match key {
        "local" => "local",
        "pair" => "pair",
        _ => "internet",
    }
}

/// A press whose download and upload lose and refuse probes as `down` and
/// `up` say (`fate(half, leg)`), every loss charged a grace after it was
/// sent as the ICMP probe charges it, and two lost at rest. Kept with its
/// probes landed when `settle`, else the agent stops the moment the
/// upload's result is taken.
fn lossy_press(
    h: &mut Harness,
    down: impl Fn(usize, &str) -> Fate,
    up: impl Fn(usize, &str) -> Fate,
    settle: bool,
) -> (hopsense_core::wire::PeakLag, hopsense_core::wire::PeakLag) {
    h.prober.with_pairs();
    h.d.rebuild_probes();
    let grace = hopsense_core::probe::pending_grace_s(0.5);
    for key in h.prober.keys() {
        h.prober.late_losses(&key, grace);
    }
    // At rest: the internet lost every instrument's probe twenty and ten
    // seconds before the press, the router one fifteen before.
    for i in 0..80 {
        let fate = |key: &str| match (i, leg_of(key)) {
            (40 | 60, "internet") | (50, "local") => Fate::Lost,
            _ => Fate::Answered,
        };
        tick_with(h, IDLE, fate);
    }
    h.capacity.hold_next.set(true);
    press(h);
    while h.capacity.count() == 0 {
        h.run_for(0.5, leg_feed(NOT_HELD));
    }
    run_halves_with(
        h,
        &part_halves(true, 12_500_000, (40.0, 3.0, 37.0)),
        |i, key| down(i, leg_of(key)),
    );
    let plan = h.capacity.started.borrow()[0][0];
    h.capacity.hold_next.set(true);
    let tx = h.capacity.held.borrow_mut().take().expect("held");
    tx.send(CapacityPart {
        started: h.now(),
        result: FakeCapacity::ok(&plan),
    })
    .unwrap();
    drop(tx);
    h.run_for(0.5, leg_feed(NOT_HELD));
    assert_eq!(h.capacity.count(), 2, "the upload started");
    run_halves_with(
        h,
        &part_halves(false, 5_000_000, (60.0, 25.0, 7.0)),
        |i, key| up(i, leg_of(key)),
    );
    let plan = h.capacity.started.borrow()[1][0];
    let tx = h.capacity.held.borrow_mut().take().expect("held");
    tx.send(CapacityPart {
        started: h.now(),
        result: FakeCapacity::ok(&plan),
    })
    .unwrap();
    drop(tx);
    if settle {
        h.run_for(SETTLED_S + 1.0, leg_feed(IDLE));
        assert_eq!(outcome(h).result, "ok");
    } else {
        // The tick that takes the upload's result, then a stop.
        h.run_for(0.5, leg_feed(IDLE));
        h.d.shutdown();
    }
    let stored = h.d.store.modules_between("peak", 0, i64::MAX).unwrap();
    assert_eq!(stored.len(), 2);
    (
        stored[0].lag.clone().expect("the download's round trips"),
        stored[1].lag.clone().expect("the upload's"),
    )
}

/// A full queue drops probes (2026-12-27, design/modules.md): each part
/// counts the probes lost while it held the line beside the answered ones,
/// leg by leg, the figures from the answered ones and none withheld for
/// it. Losses in the ramp, the tail and the gap never count; a send this
/// computer refused is not a loss; and the probes sent in a part's last
/// held second, lost after the part ended, count once they land.
#[test]
fn probes_lost_under_load_are_counted_and_a_refusal_is_not() {
    let mut h = turned_on(true, true, "on");
    let (down, up) = lossy_press(
        &mut h,
        |i, leg| match (i, leg) {
            // The connections opening and the tail: never held.
            (1 | 21, _) => Fate::Lost,
            // Held (3 to 20), the last of them too.
            (4 | 8 | 12 | 16 | 20, "internet") | (5 | 19, "local") | (10, "pair") => Fate::Lost,
            _ => Fate::Answered,
        },
        |i, leg| match (i, leg) {
            (6 | 7 | 14, "local") | (9, "pair") | (11, "internet") => Fate::Refused,
            (20, "local") | (19, "internet") => Fate::Lost,
            _ => Fate::Answered,
        },
        true,
    );
    let seated = h.d.bench.active_keys().len() as u32;
    assert_eq!(seated, 2);
    let counts = |g: &hopsense_core::wire::LegLag| (g.loaded_n, g.loaded_lost);
    assert_eq!((down.withheld.as_deref(), down.loaded_s), (None, 9.0));
    assert_eq!(counts(&down.internet), (18 * 2 - 10, 10), "{down:?}");
    assert_eq!(counts(&down.local), (16, 2));
    assert_eq!(counts(&down.wan), (17, 1), "a lost pair, past the router");
    assert_eq!(
        (down.internet.loaded_p50_ms, down.internet.rise_ms),
        (Some(40.0), Some(32.0)),
        "the answered probes' figures, nothing withheld"
    );
    assert_eq!((up.withheld.as_deref(), up.loaded_s), (None, 9.0));
    assert_eq!(counts(&up.local), (14, 1), "refused three times, lost once");
    assert_eq!(counts(&up.wan), (17, 0), "a refused pair is no loss");
    assert_eq!(counts(&up.internet), (36 - 2 - 2, 2), "{up:?}");
    assert_eq!(up.local.rise_ms, Some(23.0));
    // At rest, the same for both parts: the internet's two ticks on each
    // seated instrument and the router's one.
    for p in [&down, &up] {
        assert_eq!(p.internet.idle_lost, 2 * seated, "{p:?}");
        assert_eq!(p.local.idle_lost, 1);
        assert_eq!(p.wan.idle_lost, 0);
    }
    // Said beside the round trips: twelve of the seventy probes to the
    // internet whose outcome was known (the two refused were never sent).
    let last = peak_live(&h)
        .unwrap()
        .last_lag
        .expect("the press's round trips");
    assert_eq!(
        hopsense_core::peak::lag::lag_line(&last).unwrap(),
        "Round trip under load: +32 ms down \u{b7} +52 ms up \u{b7} 17 % of probes lost"
    );
    let lines = peak_lines(&h);
    assert_eq!(lines[0]["lag"]["internet"]["loaded_lost"], 10);
    assert_eq!(lines[1]["lag"]["local"]["loaded_lost"], 1);
    assert_eq!(lines[1]["lag"]["local"]["idle_lost"], 1);
}

/// A part kept before its last probes have landed, as the agent stops: a
/// probe still out then is in flight, neither answered nor lost.
#[test]
fn a_probe_still_in_flight_when_a_part_is_kept_is_not_lost() {
    let mut h = turned_on(true, true, "on");
    let (_, up) = lossy_press(
        &mut h,
        |_, _| Fate::Answered,
        |i, leg| match (i, leg) {
            // One loss early in the upload, and the router's last two
            // held probes lost: charged a grace after they were sent,
            // after the agent stopped.
            (5 | 19 | 20, "local") => Fate::Lost,
            _ => Fate::Answered,
        },
        false,
    );
    assert_eq!(
        (up.local.loaded_n, up.local.loaded_lost),
        (15, 1),
        "the two still out are neither: {up:?}"
    );
    assert_eq!(up.internet.loaded_lost, 0);
}

/// An engine's press finds HopSense running: no part starts, and the
/// press is told it stopped (design/engine.md).
#[test]
fn an_engines_press_beside_the_agent_it_gives_way_to_runs_nothing() {
    let mut h = turned_on(false, false, "on");
    let mut y = Yield::new();
    h.d.set_yield_gate(Some(y.gate.clone()));
    y.hold();
    press(&h);
    h.run_for(SETTLED_S, replies);
    assert_eq!(h.capacity.count(), 0, "no part beside HopSense");
    assert_eq!(outcome(&h).result, "stopped");
    assert!(y.gave_way());
}

/// HopSense starts during the download: the upload is never started, and
/// its record says the engine was closing.
#[test]
fn an_engines_upload_is_not_started_once_the_agent_it_gives_way_to_runs() {
    let mut h = turned_on(false, false, "on");
    let mut y = Yield::new();
    h.d.set_yield_gate(Some(y.gate.clone()));
    h.capacity.hold_next.set(true);
    press(&h);
    h.run_for(2.0, replies);
    assert_eq!(h.capacity.count(), 1, "the download runs");
    y.hold();
    let tx = h.capacity.held.borrow_mut().take().expect("held");
    let plan = h.capacity.started.borrow()[0][0];
    tx.send(CapacityPart {
        started: h.now(),
        result: FakeCapacity::ok(&plan),
    })
    .unwrap();
    h.run_for(SETTLED_S, replies);
    assert_eq!(h.capacity.count(), 1, "no upload beside HopSense");
    assert!(y.gave_way());
    let stored = h.d.store.modules_between("peak", 0, i64::MAX).unwrap();
    let failures: Vec<_> = stored.iter().map(|r| r.failure.as_deref()).collect();
    assert_eq!(failures, [None, Some("up:stopping")]);
}
