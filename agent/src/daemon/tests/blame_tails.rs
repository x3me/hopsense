//! The tails the tray chooses the hop to blame by: each leg's p95 from the
//! window the index's delay is scored from (`scored_internet`), the last
//! flushed minute's row while it is fresh and the live window's before the
//! first minute or after a gap, beside the live medians a person reads.
//! The row's legs are the ones the per-app verdicts read (the paired
//! probe's far leg where it ran, the subtraction where it did not, the edge
//! split with an edge seated).

use super::*;
use crate::tray::verdict::{Case, Unnamed, case_of};

/// Advance in half-second ticks, feeding every instrument `feed(key, tick)`
/// with the tick counted from `from`; returns the next tick.
fn run_ticks(
    h: &mut Harness,
    from: usize,
    seconds: f64,
    feed: impl Fn(&str, usize) -> Option<f64>,
) -> usize {
    let steps = (seconds / TICK_S).round() as usize;
    for i in from..from + steps {
        tick(h, i, &feed);
    }
    from + steps
}

fn tick(h: &mut Harness, i: usize, feed: &impl Fn(&str, usize) -> Option<f64>) {
    h.clock.advance(TICK_S);
    let t = h.now();
    for key in h.prober.keys() {
        h.prober.feed(&key, t, feed(&key, i));
    }
    h.d.tick(t);
}

/// When the scored minute was flushed, if one has been.
fn flushed_at(h: &Harness) -> Option<f64> {
    h.d.minute_internet.as_ref().map(|(at, _)| *at)
}

/// Tick until the next minute is flushed; returns the next tick.
fn run_to_flush(h: &mut Harness, mut i: usize, feed: impl Fn(&str, usize) -> Option<f64>) -> usize {
    let before = flushed_at(h);
    while flushed_at(h) == before {
        tick(h, i, &feed);
        i += 1;
        assert!(i < 1_000_000, "no minute was flushed");
    }
    i
}

/// A Wi-Fi that retries one reply in ten (4 ms, else 60) under a line
/// 16 ms away (22 one pair in ten): the internet answers in their sum.
fn retrying(key: &str, i: usize) -> Option<f64> {
    let slow = i % 10 == 0;
    let near = if slow { 60.0 } else { 4.0 };
    let far = if slow { 22.0 } else { 16.0 };
    Some(match key {
        "local" => near,
        "pair" => far,
        "icmp-edge" => near + 2.0,
        _ => near + far,
    })
}

/// 4 ms to the router and 16 past it, every reply.
fn clean(key: &str, _i: usize) -> Option<f64> {
    Some(match key {
        "local" => 4.0,
        "pair" => 16.0,
        "icmp-edge" => 6.0,
        _ => 20.0,
    })
}

/// The Wi-Fi retrying one reply in four.
fn heavy(key: &str, i: usize) -> Option<f64> {
    retrying(key, if i % 4 == 0 { 0 } else { 1 })
}

/// The live window now, and the snapshot the loop publishes from it.
fn published(h: &Harness) -> (crate::control::Snapshot, Live) {
    let live = h.d.compose_live(h.now());
    h.d.publish_snapshot(&live);
    (h.shared.snapshot(), live)
}

/// The tails the per-app verdicts read from the newest stored row
/// (`reportfile::minute_figures`): `[near, ISP, far]`, the far leg past the
/// edge with one.
fn row_tails(h: &Harness) -> [Option<f64>; 3] {
    let row = h.d.store.last_minute().unwrap().expect("a stored minute");
    let f = hopsense_core::reportfile::minute_figures(&[], &row);
    match row.edge {
        Some(_) => [f.local_p95, f.isp_p95, f.beyond_p95],
        None => [f.local_p95, None, f.wan_p95],
    }
}

fn tails_of(s: &crate::control::Snapshot) -> [Option<f64>; 3] {
    [s.legs.local_p95, s.legs.isp_p95, s.legs.internet_p95]
}

/// The snapshot held to a degraded index, so the split is what decides.
fn degraded(mut s: crate::control::Snapshot) -> crate::control::Snapshot {
    s.index = Some(70);
    s.responsiveness = Some(68.0);
    s.own = None;
    s
}

/// While the last flushed minute is the one the delay is scored from, the
/// tails are that minute's row's, the figures `apps::blame` gets from it:
/// with the paired probe, without it, and with an edge seated. The medians
/// stay the live window's.
#[test]
fn the_tails_are_the_scored_minutes_row_as_the_per_app_verdicts_read_it() {
    for (pairs, edge) in [(true, false), (false, false), (false, true)] {
        let mut h = harness_with(true, T0, |_| {});
        if pairs {
            h.prober.with_pairs();
        }
        h.d.start();
        if edge {
            h.d.apply_probe_config(config_v(2, "198.51.100.9", true));
        }
        // A minute that retried in its first half and was clean in its
        // second: its tails are not the live 30 s's.
        let i = run_ticks(&mut h, 0, 90.0, retrying);
        let i = run_to_flush(&mut h, i, retrying);
        let i = run_ticks(&mut h, i, 30.0, heavy);
        run_to_flush(&mut h, i, clean);
        let (snap, live) = published(&h);
        let want = row_tails(&h);
        assert_eq!(tails_of(&snap), want, "pairs {pairs} edge {edge}");
        assert_eq!(want[0], Some(60.0), "{want:?}");
        assert_eq!(live.local.p95, Some(4.0), "the live 30 s were clean");
        assert!(want[2].is_some(), "{want:?}");
        assert_eq!(want[1].is_some(), edge, "{want:?}");
        let row = h.d.store.last_minute().unwrap().unwrap();
        assert_eq!(
            row.wan.is_some(),
            pairs,
            "the far leg is the pairs only with them"
        );
        assert_eq!(
            snap.legs.local_ms, live.local.p50,
            "the medians are the live window's"
        );
        assert_eq!(
            case_of(&degraded(snap)),
            Case::Local,
            "pairs {pairs} edge {edge}"
        );
    }
}

/// Before the first minute, and after a gap that left the last minute too
/// old to be scored from, the tails are the live window's, as the scored
/// delay is.
#[test]
fn before_the_first_minute_and_after_a_gap_the_live_windows_tails_are_used() {
    for pairs in [true, false] {
        let mut h = harness_with(true, T0, |_| {});
        if pairs {
            h.prober.with_pairs();
        }
        h.d.start();
        let i = run_ticks(&mut h, 0, 40.0, retrying);
        assert_eq!(flushed_at(&h), None, "no minute yet");
        let (snap, live) = published(&h);
        let far = if pairs {
            live.wan.p95
        } else {
            score::wan_from(&live.internet, &live.local).p95
        };
        assert_eq!(tails_of(&snap), [live.local.p95, None, far]);
        assert_eq!(snap.legs.local_p95, Some(60.0));
        assert_eq!(snap.legs.internet_p95, Some(22.0), "pairs {pairs}");

        // A retrying minute flushed, then the machine away for five
        // minutes and clean when it is back: the minute is too old to be
        // scored from, and so are its tails.
        let i = run_to_flush(&mut h, i, retrying);
        let at = flushed_at(&h).unwrap();
        h.clock.advance(300.0);
        run_ticks(&mut h, i, 20.0, clean);
        assert_eq!(flushed_at(&h), Some(at), "no minute since the gap");
        assert!(h.now() - at > SCORED_MINUTE_FRESH_S);
        let (snap, live) = published(&h);
        assert_eq!(tails_of(&snap)[0], live.local.p95);
        assert_eq!(
            snap.legs.local_p95,
            Some(4.0),
            "the stale minute's 60 is not read"
        );
        assert_eq!(snap.legs.internet_p95, Some(16.0), "pairs {pairs}");
    }
}

/// A minute whose delay was the Wi-Fi's tail, then a clean live window: the
/// index is low because of that minute, and the tray names the Wi-Fi until
/// the next minute is scored, never "past your router". Read off the live
/// 30 s it said the far leg once the retries had left the window.
#[test]
fn a_minute_slow_in_the_wi_fi_keeps_the_wi_fi_named_while_it_is_scored() {
    for pairs in [true, false] {
        let mut h = harness_with(true, T0, |_| {});
        if pairs {
            h.prober.with_pairs();
        }
        h.d.start();
        let i = run_ticks(&mut h, 0, 90.0, retrying);
        let mut i = run_to_flush(&mut h, i, retrying);
        let scored = flushed_at(&h);
        let gate = published(&h).0.responsiveness;
        assert!(gate.is_some(), "the delay is scored from the minute");
        let mut looked = 0;
        loop {
            tick(&mut h, i, &clean);
            i += 1;
            if flushed_at(&h) != scored {
                break;
            }
            let (snap, live) = published(&h);
            assert_eq!(snap.legs.local_ms, live.local.p50);
            // The gate reads the same minute the whole time.
            assert_eq!(snap.responsiveness, gate, "{looked}");
            assert_eq!(
                case_of(&degraded(snap.clone())),
                Case::Local,
                "pairs {pairs}, {looked} ticks into the clean minute: {:?}",
                snap.legs
            );
            looked += 1;
        }
        assert!(
            looked >= 100,
            "the whole scored minute was looked at: {looked}"
        );
        // The live window had been clean for half a minute and more: the
        // retries were in the scored minute only.
        assert_eq!(h.d.compose_live(h.now()).local.p95, Some(4.0));
        // The next minute scored is the clean one, and the Wi-Fi is not
        // named from it.
        let (snap, _) = published(&h);
        assert_eq!(snap.legs.local_p95, Some(4.0));
        assert_eq!(case_of(&degraded(snap)), Case::Beyond);
    }
}

/// The flip at the live window's 5 % step: one near reply in 20 slow, on a
/// steady line. Read off the live 30 s the case changed between publishes
/// every few seconds; read off the scored minute it holds for the minute,
/// and the same from one minute to the next.
#[test]
fn a_tail_on_the_five_percent_step_holds_its_case_for_the_scored_minute() {
    let one_in_twenty = |key: &str, i: usize| {
        let near = if i % 20 == 0 { 60.0 } else { 4.0 };
        Some(match key {
            "local" => near,
            "pair" => 16.0,
            _ => near + 16.0,
        })
    };
    let mut h = harness_with(true, T0, |_| {});
    h.prober.with_pairs();
    h.d.start();
    let i = run_ticks(&mut h, 0, 90.0, one_in_twenty);
    let mut i = run_to_flush(&mut h, i, one_in_twenty);
    let mut per_minute: Vec<(Case, Option<f64>, usize)> = Vec::new();
    for _ in 0..5 {
        let scored = flushed_at(&h);
        let row = h.d.store.last_minute().unwrap().unwrap();
        let mut seen: Vec<Case> = Vec::new();
        let mut tail = None;
        loop {
            tick(&mut h, i, &one_in_twenty);
            i += 1;
            if flushed_at(&h) != scored {
                break;
            }
            let (snap, _) = published(&h);
            tail = snap.legs.local_p95;
            seen.push(case_of(&degraded(snap)));
        }
        seen.dedup();
        assert_eq!(seen.len(), 1, "one case for the minute: {seen:?}");
        per_minute.push((seen[0], tail, row.local.count));
    }
    // Each minute holds six slow replies of its 120 or so, under its p95
    // (the seventh slowest): the far leg holds the tail every minute.
    for (case, tail, count) in &per_minute {
        assert!((119..=121).contains(count), "{per_minute:?}");
        assert_eq!(*tail, Some(4.0), "{per_minute:?}");
        assert_eq!(*case, Case::Beyond, "{per_minute:?}");
    }
}

/// The scored minute holds about 120 router replies, so its p95 is the
/// seventh slowest: a few slow replies from the router do not move it, and
/// the Wi-Fi is not named for them. On a line whose far leg is slow at the
/// tail the blame stays there until the Wi-Fi's own tail holds the share;
/// on a healthy 4 ms / 8 ms line the gates decide and nothing is named.
#[test]
fn a_few_slow_router_replies_name_no_wi_fi() {
    // The far leg slow one pair in ten (16 ms, else 120).
    let far_tail = |key: &str, i: usize| {
        let far = if i % 10 == 5 { 120.0 } else { 16.0 };
        Some(match key {
            "local" => 4.0,
            "pair" => far,
            _ => 4.0 + far,
        })
    };
    for slow_replies in [0usize, 1, 2, 6, 7] {
        let mut h = harness_with(true, T0, |_| {});
        h.prober.with_pairs();
        h.d.start();
        let i = run_ticks(&mut h, 0, 90.0, far_tail);
        let start = run_to_flush(&mut h, i, far_tail);
        // The next minute holds `slow_replies` router echoes at 300 ms.
        run_to_flush(&mut h, start, |key, i| {
            if key == "local" && i >= start && i < start + 2 * slow_replies && i % 2 == 0 {
                Some(300.0)
            } else {
                far_tail(key, i)
            }
        });
        let row = h.d.store.last_minute().unwrap().unwrap();
        let slowest = if slow_replies > 0 { 300.0 } else { 4.0 };
        assert_eq!(row.local.max, Some(slowest), "in the minute");
        let (snap, _) = published(&h);
        assert_eq!(tails_of(&snap), row_tails(&h));
        assert_eq!(snap.legs.internet_p95, Some(120.0), "{:?}", row.wan);
        let s = degraded(snap.clone());
        if slow_replies < 7 {
            assert_eq!(snap.legs.local_p95, Some(4.0), "{slow_replies} slow");
            assert_eq!(case_of(&s), Case::Beyond, "{slow_replies} slow replies");
        } else {
            assert_eq!(snap.legs.local_p95, Some(300.0), "{}", row.local.count);
            assert_eq!(case_of(&s), Case::Local, "300 of a 420 ms tail");
        }
    }

    // A healthy line, 4 ms to the router and 8 ms to the internet, with
    // two slow replies in the scored minute: the index says nothing needs
    // explaining.
    let healthy = |key: &str, _i: usize| {
        Some(match key {
            "local" => 4.0,
            "pair" => 4.0,
            _ => 8.0,
        })
    };
    let mut h = harness_with(true, T0, |_| {});
    h.prober.with_pairs();
    h.d.start();
    let i = run_ticks(&mut h, 0, 90.0, healthy);
    let start = run_to_flush(&mut h, i, healthy);
    run_to_flush(&mut h, start, |key, i| {
        if key == "local" && (i == start || i == start + 2) {
            Some(300.0)
        } else {
            healthy(key, i)
        }
    });
    let (snap, _) = published(&h);
    assert_eq!(snap.legs.local_p95, Some(4.0));
    assert!(
        snap.index.is_some_and(|i| i >= 80),
        "a 4 ms / 8 ms line: {:?}",
        snap.index
    );
    assert_eq!(case_of(&snap), Case::Healthy);
    // Held to a degraded index the slow replies still name nothing: 4 ms
    // each side of the router is a tie at the tail as at the median.
    assert_eq!(
        case_of(&degraded(snap)),
        Case::Degraded(Unnamed::NoSingleHop)
    );
}
