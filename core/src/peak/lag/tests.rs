use super::*;
use proptest::prelude::*;

/// Mbit/s as the bytes a half-second reading carries.
fn half_second(mbps: f64) -> u64 {
    (mbps * 1e6 / 8.0 * 0.5) as u64
}

/// Counter readings every half second from `t0`, each carrying the bytes
/// `per(i)` gives for reading `i` in `direction`.
fn readings(
    t0: f64,
    n: usize,
    direction: Direction,
    per: impl Fn(usize) -> u64,
) -> Vec<(f64, Counters)> {
    let mut c = Counters::default();
    let mut out = vec![(t0, c)];
    for i in 0..n {
        let b = per(i);
        match direction {
            Direction::Down => c.rx_bytes += b,
            Direction::Up => c.tx_bytes += b,
        }
        out.push((t0 + 0.5 * (i + 1) as f64, c));
    }
    out
}

/// Every half second over `[from, to)`, round trips from `rtt(t)`.
fn every_half(from: f64, to: f64, rtt: impl Fn(f64) -> Option<f64>, loaded: bool) -> Vec<Sample> {
    let mut out = Vec::new();
    let mut t = from;
    while t < to {
        out.push(Sample::new(t, rtt(t), loaded));
        t += 0.5;
    }
    out
}

const START: f64 = 1_000.0;

/// A download part from START: half a second opening its connections, a
/// second of ramp at a fifth and two fifths of the line, eight seconds at
/// 200 Mbit/s, half a second of tail. The readings span 10.5 s.
fn download_readings() -> Vec<(f64, Counters)> {
    readings(START, 21, Direction::Down, |i| match i {
        0 => 0,
        1 => half_second(40.0),
        2 => half_second(80.0),
        20 => half_second(30.0),
        _ => half_second(200.0),
    })
}

fn download_span() -> Span {
    Span {
        direction: Direction::Down,
        start: START,
        end: START + 10.5,
    }
}

#[test]
fn the_ramp_the_opening_and_the_tail_do_not_hold_the_line() {
    let (spans, seconds) = held(&download_readings(), &download_span());
    // Readings 3 to 19: seventeen half seconds at the settled rate.
    assert_eq!(spans.len(), 17);
    assert_eq!(seconds, 8.5);
    assert_eq!(spans[0], (START + 1.5, START + 2.0));
    assert_eq!(spans.last().copied(), Some((START + 9.5, START + 10.0)));
}

#[test]
fn only_the_parts_own_direction_and_span_count() {
    let r = download_readings();
    let up = Span {
        direction: Direction::Up,
        ..download_span()
    };
    assert_eq!(
        held(&r, &up),
        (Vec::new(), 0.0),
        "a download moves no upload"
    );
    // The readings before the span (the press's idle seconds) and after
    // it (the gap before the upload) are no part of it.
    let late = Span {
        start: START + 5.0,
        ..download_span()
    };
    let (spans, _) = held(&r, &late);
    assert!(spans.iter().all(|&(a, _)| a >= START + 5.0), "{spans:?}");
}

#[test]
fn a_counter_that_went_backwards_or_a_stalled_loop_is_no_reading() {
    let mut r = download_readings();
    // The interface bounced at the sixth reading: its counters start over.
    for (t, c) in r.iter_mut() {
        if *t >= START + 3.0 {
            c.rx_bytes -= c.rx_bytes.min(70_000_000);
        }
    }
    let (spans, _) = held(&r, &download_span());
    assert!(!spans.contains(&(START + 2.5, START + 3.0)), "{spans:?}");
    // Two readings three seconds apart are no reading of a second.
    let gap = vec![
        (START, Counters::default()),
        (
            START + 3.0,
            Counters {
                rx_bytes: 75_000_000,
                ..Counters::default()
            },
        ),
    ];
    assert_eq!(held(&gap, &download_span()), (Vec::new(), 0.0));
    assert_eq!(held(&[], &download_span()), (Vec::new(), 0.0));
}

/// The idle half minute at 8 ms with the router at 2 and the pairs at 6,
/// then the download's seconds at 40 to the internet, the router at 3 and
/// the pairs at 37: the opening, the ramp and the tail at 500 ms, which
/// must never reach the figure.
fn probes() -> Probes {
    let in_held = |t: f64| (START + 1.5..START + 10.0).contains(&t);
    let rtt = |idle: f64, loaded: f64| {
        move |t: f64| {
            Some(if t < START {
                idle
            } else if in_held(t) {
                loaded
            } else {
                500.0
            })
        }
    };
    let from = START - IDLE_S - 5.0;
    let to = START + 13.0;
    Probes {
        local: every_half(from, to, rtt(2.0, 3.0), false),
        wan: every_half(from, to, rtt(6.0, 37.0), false),
        internet: vec![
            every_half(from, to, rtt(8.0, 40.0), false),
            every_half(from, to, rtt(8.0, 40.0), false),
        ],
    }
}

fn down_lag(p: &Probes) -> PeakLag {
    part_lag(
        START,
        Some(&download_span()),
        true,
        Some(10.0),
        &download_readings(),
        p,
    )
}

#[test]
fn idle_and_loaded_round_trips_and_their_rise_per_leg() {
    let l = down_lag(&probes());
    assert_eq!(
        (l.idle_s, l.loaded_s, l.withheld.as_deref()),
        (30.0, 8.5, None)
    );
    assert_eq!(
        l.internet,
        LegLag {
            idle_n: 120,
            idle_lost: 0,
            idle_p50_ms: Some(8.0),
            idle_p95_ms: Some(8.0),
            loaded_n: 34,
            loaded_lost: 0,
            loaded_p50_ms: Some(40.0),
            loaded_p95_ms: Some(40.0),
            rise_ms: Some(32.0),
        },
        "two instruments, 60 idle and 17 loaded each; nothing at 500"
    );
    assert_eq!(
        (l.local.idle_n, l.local.loaded_n, l.local.rise_ms),
        (60, 17, Some(1.0))
    );
    assert_eq!(
        (l.wan.idle_p50_ms, l.wan.loaded_p50_ms, l.wan.rise_ms),
        (Some(6.0), Some(37.0), Some(31.0))
    );
    // Seventeen loaded samples a leg: a median, and no 95th.
    assert_eq!(l.local.loaded_p95_ms, None);
}

#[test]
fn a_loaded_median_below_the_idle_one_is_reported_as_measured() {
    let mut p = probes();
    p.local = every_half(
        START - IDLE_S,
        START + 13.0,
        |t| Some(if t < START { 5.0 } else { 4.2 }),
        false,
    );
    let l = down_lag(&p);
    assert_eq!(l.local.rise_ms, Some(-0.8), "never clamped to zero");
}

#[test]
fn a_part_that_failed_has_no_loaded_side() {
    let l = part_lag(
        START,
        Some(&download_span()),
        false,
        None,
        &download_readings(),
        &probes(),
    );
    assert_eq!(l.withheld.as_deref(), Some("failed"));
    assert_eq!((l.loaded_s, l.internet.loaded_n), (0.0, 0));
    assert_eq!(l.internet.idle_p50_ms, Some(8.0), "the idle side stands");
    assert_eq!((l.internet.loaded_p50_ms, l.internet.rise_ms), (None, None));
    // An upload that never started, its record a guard's.
    let never = part_lag(START, None, false, None, &[], &probes());
    assert_eq!(never.withheld.as_deref(), Some("failed"));
}

#[test]
fn a_part_shorter_than_five_seconds_is_withheld() {
    let l = part_lag(
        START,
        Some(&download_span()),
        true,
        Some(3.2),
        &download_readings(),
        &probes(),
    );
    assert_eq!(l.withheld.as_deref(), Some("short"));
    assert_eq!(l.internet.loaded_p50_ms, None);
    assert_eq!(l.loaded_s, 8.5, "what held is still said");
}

#[test]
fn a_part_that_held_the_line_under_five_seconds_is_withheld() {
    // The settled rate is the part's median reading: a part mostly at
    // 20 Mbit/s settled at 20, and every reading of it holds.
    let r = readings(START, 21, Direction::Down, |i| {
        if (3..12).contains(&i) {
            half_second(200.0)
        } else {
            half_second(20.0)
        }
    });
    assert_eq!(held(&r, &download_span()).1, 10.5);
    // The counters were read for four and a half seconds of the part and
    // then were gone (the route went, the loop stalled): ten seconds by
    // the engine's clock, four held.
    let r = readings(START, 9, Direction::Down, |i| {
        if i == 0 { 0 } else { half_second(200.0) }
    });
    let l = part_lag(
        START,
        Some(&download_span()),
        true,
        Some(10.0),
        &r,
        &probes(),
    );
    assert_eq!(
        (l.withheld.as_deref(), l.loaded_s),
        (Some("few-seconds"), 4.0)
    );
    assert_eq!(l.internet.loaded_p50_ms, None);
    assert_eq!(l.internet.idle_p50_ms, Some(8.0));
}

#[test]
fn a_busy_idle_window_withholds_both_sides() {
    let mut p = probes();
    // This computer moved traffic for the last twenty idle seconds.
    for l in p.internet.iter_mut() {
        for s in l.iter_mut() {
            s.loaded = s.t >= START - 20.0 && s.t < START;
        }
    }
    let l = down_lag(&p);
    assert_eq!(l.withheld.as_deref(), Some("idle-busy"));
    assert_eq!((l.internet.idle_p50_ms, l.internet.rise_ms), (None, None));
    assert_eq!(l.internet.idle_n, 40, "the quiet ten seconds, counted");
    // A third of it busy: the quiet twenty seconds are the baseline.
    for l in p.internet.iter_mut() {
        for s in l.iter_mut() {
            s.loaded = s.t >= START - 10.0 && s.t < START;
        }
    }
    let l = down_lag(&p);
    assert_eq!(l.withheld, None);
    assert_eq!((l.internet.idle_n, l.internet.idle_p50_ms), (80, Some(8.0)));
}

#[test]
fn too_few_idle_round_trips_to_the_internet_withholds_the_figure() {
    let mut p = probes();
    // The probes started two seconds before the press: four samples each
    // on two instruments.
    for l in p.internet.iter_mut() {
        l.retain(|s| s.t >= START - 2.0);
    }
    let l = down_lag(&p);
    assert_eq!(l.withheld.as_deref(), Some("idle-missing"));
    assert_eq!(l.internet.idle_n, 8);
    assert_eq!(l.local.rise_ms, None, "every leg");
    // Lost idle probes are no round trips either.
    let mut p = probes();
    for l in p.internet.iter_mut() {
        for s in l.iter_mut().filter(|s| s.t < START) {
            s.rtt = None;
        }
    }
    assert_eq!(down_lag(&p).withheld.as_deref(), Some("idle-missing"));
}

#[test]
fn a_leg_with_too_few_answers_has_no_figure_and_the_others_stand() {
    let mut p = probes();
    p.wan.clear();
    let l = down_lag(&p);
    assert_eq!(l.withheld, None);
    assert_eq!(l.wan, LegLag::default(), "no paired probe on this machine");
    assert!(l.internet.rise_ms.is_some());
    // Lost under load: answered probes counted, not sent ones.
    let mut p = probes();
    for s in p.local.iter_mut().filter(|s| s.t >= START) {
        s.rtt = (s.t.fract() == 0.0).then_some(3.0);
    }
    let l = down_lag(&p);
    assert_eq!(l.local.loaded_n, 8);
    assert_eq!((l.local.loaded_p50_ms, l.local.rise_ms), (None, None));
}

#[test]
fn an_inverted_far_leg_is_withheld_as_the_pairs_always_are() {
    let mut p = probes();
    p.wan = every_half(START - IDLE_S, START + 13.0, |_| Some(-4.0), false);
    let l = down_lag(&p);
    assert_eq!((l.wan.idle_p50_ms, l.wan.loaded_p50_ms), (None, None));
    assert_eq!(l.wan.idle_n, 60);
}

#[test]
fn an_upload_is_read_on_what_left_the_interface() {
    let span = Span {
        direction: Direction::Up,
        start: START,
        end: START + 10.5,
    };
    // The download's counters move too (its acknowledgements), and must
    // not decide the upload's seconds.
    let mut r = readings(START, 21, Direction::Up, |i| {
        if i < 2 { 0 } else { half_second(40.0) }
    });
    for (i, (_, c)) in r.iter_mut().enumerate() {
        c.rx_bytes = i as u64 * half_second(500.0);
    }
    let (spans, s) = held(&r, &span);
    assert_eq!((spans.len(), s), (19, 9.5));
}

#[test]
fn the_words_say_the_internets_rise_each_way() {
    let down = down_lag(&probes());
    let mut up = down.clone();
    up.internet.rise_ms = Some(-0.4);
    let l = PressLag {
        down: Some(down.clone()),
        up: Some(up),
    };
    assert_eq!(
        lag_line(&l).unwrap(),
        "Round trip under load: +32 ms down \u{b7} \u{2212}0.4 ms up"
    );
    assert_eq!(
        lag_details(&l)[0],
        "Download, 8.5 s under load: internet 8.0 \u{2192} 40 ms \u{b7} router 2.0 \u{2192} 3.0 ms \
         \u{b7} past the router 6.0 \u{2192} 37 ms"
    );
    let mut busy = down.clone();
    busy.withheld = Some("idle-busy".into());
    busy.internet.rise_ms = None;
    let l = PressLag {
        down: Some(busy.clone()),
        up: Some(busy.clone()),
    };
    assert_eq!(
        lag_line(&l).unwrap(),
        "Round trip under load not measured: this computer was busy before it"
    );
    assert_eq!(
        lag_details(&l),
        vec![
            "Download: not measured, this computer was busy before it",
            "Upload: not measured, this computer was busy before it"
        ]
    );
    let l = PressLag {
        down: Some(down),
        up: Some(busy),
    };
    assert_eq!(
        lag_line(&l).unwrap(),
        "Round trip under load: +32 ms down \u{b7} up not measured"
    );
    assert_eq!(lag_line(&PressLag::default()), None, "before 0.1.97");
    for why in [
        "failed",
        "short",
        "idle-busy",
        "idle-missing",
        "few-seconds",
    ] {
        assert_ne!(withheld_words(why), "not measured", "{why}");
    }
}

/// The download of [`probes`] losing some of its probes: the first
/// instrument every fourth held probe, the router two and the pairs one,
/// besides probes lost where they never count (the connections opening,
/// the tail) and two lost at rest, one of them while this computer moved
/// traffic.
fn lossy() -> Probes {
    let mut p = probes();
    let held = |t: f64| (START + 1.5..START + 10.0).contains(&t);
    for (n, s) in p.internet[0].iter_mut().filter(|s| held(s.t)).enumerate() {
        if n % 4 == 0 {
            s.rtt = None;
        }
    }
    let lose = |l: &mut Vec<Sample>, at: &[f64]| {
        for s in l.iter_mut().filter(|s| at.contains(&(s.t - START))) {
            s.rtt = None;
        }
    };
    // Held: the router at 3.0 and 9.5 s, the pairs at 6.0 s.
    lose(&mut p.local, &[3.0, 9.5]);
    lose(&mut p.wan, &[6.0]);
    // Never held: the connections opening (0.5 s) and the tail (10.0 s).
    for l in p.internet.iter_mut() {
        lose(l, &[0.5, 10.0]);
    }
    lose(&mut p.local, &[0.5, 10.0]);
    // At rest: the router lost two, and a third while this computer
    // moved traffic, which no idle side counts.
    lose(&mut p.local, &[-10.0, -20.0, -5.0]);
    for s in p.local.iter_mut().filter(|s| s.t == START - 5.0) {
        s.loaded = true;
    }
    p
}

/// A lost probe is one its own probe charged as lost (`rtt` none), sent in
/// the side's seconds: counted beside the answered ones, kept out of the
/// figures, which stand; nothing lost outside the held seconds counts.
#[test]
fn probes_lost_under_load_are_counted_beside_the_answered_ones() {
    let l = down_lag(&lossy());
    assert_eq!(l.withheld, None, "loss withholds nothing");
    // Seventeen held probes an instrument, five of the first's lost.
    assert_eq!(
        (l.internet.loaded_n, l.internet.loaded_lost),
        (29, 5),
        "{:?}",
        l.internet
    );
    assert_eq!(
        (l.internet.loaded_p50_ms, l.internet.rise_ms),
        (Some(40.0), Some(32.0)),
        "the figures are the answered probes'"
    );
    assert_eq!((l.local.loaded_n, l.local.loaded_lost), (15, 2));
    assert_eq!((l.wan.loaded_n, l.wan.loaded_lost), (16, 1));
    assert_eq!(l.local.loaded_p50_ms, Some(3.0));
    // Sixty at rest on the router: two lost, one taken out as busy.
    assert_eq!((l.local.idle_n, l.local.idle_lost), (57, 2));
    assert_eq!((l.internet.idle_n, l.internet.idle_lost), (120, 0));
    // The pairs' loss is past the router: a pair whose router did not
    // answer writes nothing into their series, so it is not lost there.
    assert_eq!(l.wan.idle_lost, 0);
}

/// A probe with no sample is not lost: a send this computer refused
/// records nothing (`ProbeControl::refused`), and neither does one still
/// in flight when the part is read. Only what a probe charged counts.
#[test]
fn a_refused_or_unanswered_yet_probe_is_not_lost() {
    let mut p = lossy();
    let before = down_lag(&p);
    // The router refused at 4.0 and 4.5 s, and the probes of the last
    // second had not landed when the part was read.
    let gone = |t: f64| [4.0, 4.5, 9.0, 9.5].contains(&(t - START));
    for l in std::iter::once(&mut p.local)
        .chain(std::iter::once(&mut p.wan))
        .chain(p.internet.iter_mut())
    {
        l.retain(|s| !gone(s.t));
    }
    let after = down_lag(&p);
    // Of the router's, 9.5 s was a loss that had landed: it is gone, the
    // rest were answered.
    assert_eq!((after.local.loaded_lost, after.local.loaded_n), (1, 12));
    assert_eq!(after.wan.loaded_lost, before.wan.loaded_lost);
    assert_eq!(after.internet.loaded_lost, 4, "{:?}", after.internet);
    assert_eq!(
        after.internet.loaded_n,
        before.internet.loaded_n - 7,
        "eight held probes fewer on two instruments, one of them a loss"
    );
}

#[test]
fn the_words_say_the_share_lost_under_load_and_only_then() {
    let down = down_lag(&lossy());
    let l = PressLag {
        down: Some(down.clone()),
        up: Some(down.clone()),
    };
    // Ten of 68 probes to the internet under load.
    assert_eq!(
        lag_line(&l).unwrap(),
        "Round trip under load: +32 ms down \u{b7} +32 ms up \u{b7} 15 % of probes lost"
    );
    let details = lag_details(&l);
    assert_eq!(
        details,
        vec![
            "Download, 8.5 s under load: internet 8.0 \u{2192} 40 ms \u{b7} router 2.0 \u{2192} \
             3.0 ms \u{b7} past the router 6.0 \u{2192} 37 ms",
            "Download, lost under load: internet 5 of 34 \u{b7} router 2 of 17 \u{b7} past the \
             router 1 of 17",
            "Upload, 8.5 s under load: internet 8.0 \u{2192} 40 ms \u{b7} router 2.0 \u{2192} \
             3.0 ms \u{b7} past the router 6.0 \u{2192} 37 ms",
            "Upload, lost under load: internet 5 of 34 \u{b7} router 2 of 17 \u{b7} past the \
             router 1 of 17",
            "Before the press, lost: router 2 of 59",
        ]
    );
    // Nothing lost: no clause and no line about it.
    let clean = down_lag(&probes());
    let l = PressLag {
        down: Some(clean.clone()),
        up: Some(clean),
    };
    assert_eq!(
        lag_line(&l).unwrap(),
        "Round trip under load: +32 ms down \u{b7} +32 ms up"
    );
    assert!(
        lag_details(&l).iter().all(|d| !d.contains("lost")),
        "{:?}",
        lag_details(&l)
    );
    // Lost only at rest: the line says nothing of it, the (i) does.
    let mut rest = down_lag(&probes());
    rest.internet.idle_lost = 3;
    let l = PressLag {
        down: Some(rest),
        up: None,
    };
    assert_eq!(
        lag_line(&l).unwrap(),
        "Round trip under load: +32 ms down \u{b7} up not measured"
    );
    assert_eq!(
        lag_details(&l).last().map(String::as_str),
        Some("Before the press, lost: internet 3 of 123")
    );
    // A withheld part's losses stay out of the line's share, which is
    // the figures', and are said behind the (i).
    let mut busy = down_lag(&lossy());
    busy.withheld = Some("idle-busy".into());
    for g in [&mut busy.internet, &mut busy.local, &mut busy.wan] {
        (g.idle_p50_ms, g.idle_p95_ms) = (None, None);
        (g.loaded_p50_ms, g.loaded_p95_ms, g.rise_ms) = (None, None, None);
    }
    let l = PressLag {
        down: Some(down_lag(&probes())),
        up: Some(busy),
    };
    assert_eq!(
        lag_line(&l).unwrap(),
        "Round trip under load: +32 ms down \u{b7} up not measured"
    );
    assert!(
        lag_details(&l).contains(
            &"Upload, lost under load: internet 5 of 34 \u{b7} router 2 of 17 \u{b7} past \
              the router 1 of 17"
                .to_string()
        ),
        "{:?}",
        lag_details(&l)
    );
    // Under one in a hundred: one decimal, never "0 %".
    let mut few = down_lag(&probes());
    few.internet.loaded_n = 199;
    few.internet.loaded_lost = 1;
    let l = PressLag {
        down: Some(few),
        up: None,
    };
    assert!(
        lag_line(&l)
            .unwrap()
            .ends_with("\u{b7} 0.5 % of probes lost"),
        "{}",
        lag_line(&l).unwrap()
    );
}

/// So many lost that too few answered for a median: the loss is the
/// reason the line has no figure, and it says so.
#[test]
fn a_part_with_too_few_answers_says_how_many_were_lost() {
    let mut p = probes();
    for l in p.internet.iter_mut() {
        for (i, s) in l
            .iter_mut()
            .filter(|s| (START + 1.5..START + 10.0).contains(&s.t))
            .enumerate()
        {
            if i % 4 != 0 {
                s.rtt = None;
            }
        }
    }
    let down = down_lag(&p);
    assert_eq!(down.withheld, None, "loss withholds nothing");
    assert_eq!(
        (down.internet.loaded_n, down.internet.loaded_lost),
        (10, 24)
    );
    // Ten answered: a median still.
    assert_eq!(down.internet.loaded_p50_ms, Some(40.0));
    let mut fewer = down.clone();
    fewer.internet.loaded_n = 6;
    fewer.internet.loaded_lost = 28;
    fewer.internet.loaded_p50_ms = None;
    fewer.internet.rise_ms = None;
    let l = PressLag {
        down: Some(fewer.clone()),
        up: Some(fewer),
    };
    assert_eq!(
        lag_line(&l).unwrap(),
        "Round trip under load not measured: 82 % of probes lost"
    );
    let mut none = down;
    none.internet = LegLag {
        idle_n: 120,
        idle_p50_ms: Some(8.0),
        loaded_n: 6,
        ..LegLag::default()
    };
    let l = PressLag {
        down: Some(none),
        up: None,
    };
    assert_eq!(
        lag_line(&l).unwrap(),
        "Round trip under load not measured: too few round trips answered"
    );
}

#[test]
fn every_key_is_written_null_where_there_is_no_figure() {
    let v =
        serde_json::to_value(part_lag(START, None, false, None, &[], &Probes::default())).unwrap();
    assert_eq!(
        v,
        serde_json::json!({
            "idle_s": 30.0, "loaded_s": 0.0, "withheld": "failed",
            "local": {"idle_n": 0, "idle_lost": 0, "idle_p50_ms": null, "idle_p95_ms": null,
                      "loaded_n": 0, "loaded_lost": 0, "loaded_p50_ms": null,
                      "loaded_p95_ms": null, "rise_ms": null},
            "wan": {"idle_n": 0, "idle_lost": 0, "idle_p50_ms": null, "idle_p95_ms": null,
                    "loaded_n": 0, "loaded_lost": 0, "loaded_p50_ms": null,
                    "loaded_p95_ms": null, "rise_ms": null},
            "internet": {"idle_n": 0, "idle_lost": 0, "idle_p50_ms": null, "idle_p95_ms": null,
                         "loaded_n": 0, "loaded_lost": 0, "loaded_p50_ms": null,
                         "loaded_p95_ms": null, "rise_ms": null},
        })
    );
}

proptest! {
    /// Whatever the line did: the held seconds lie inside the part and add
    /// up to no more than it lasted, every held reading carries at least
    /// the fraction of the settled rate, a rise is exactly loaded less
    /// idle, a figure has its count behind it, and the 95th is never under
    /// the median.
    #[test]
    fn held_seconds_and_rises_keep_their_bounds(
        rates in proptest::collection::vec(0u64..30_000_000, 2..40),
        rtts in proptest::collection::vec(proptest::option::of(0.1f64..900.0), 120),
        short in any::<bool>(),
    ) {
        let r = readings(START, rates.len(), Direction::Down, |i| rates[i]);
        let span = Span { direction: Direction::Down, start: START, end: START + 0.5 * rates.len() as f64 };
        let (spans, s) = held(&r, &span);
        prop_assert!(s <= span.end - span.start + 1e-9);
        for &(a, b) in &spans {
            prop_assert!(a >= span.start && b <= span.end && b > a);
        }
        let p = Probes {
            local: (0..120).map(|i| Sample::new(START - IDLE_S + 0.5 * i as f64, rtts[i], false)).collect(),
            wan: Vec::new(),
            internet: vec![(0..120).map(|i| Sample::new(START - IDLE_S + 0.5 * i as f64, rtts[i], false)).collect()],
        };
        let l = part_lag(START, Some(&span), true, Some(if short { 3.0 } else { 10.0 }), &r, &p);
        prop_assert_eq!(l.loaded_s, round_half_even(s, 1));
        for g in [&l.local, &l.internet] {
            if let (Some(i), Some(lo), Some(rise)) = (g.idle_p50_ms, g.loaded_p50_ms, g.rise_ms) {
                prop_assert_eq!(rise, round_half_even(lo - i, 2));
            }
            prop_assert!(g.idle_p50_ms.is_none() || g.idle_n as usize >= MIN_SAMPLES);
            prop_assert!(g.loaded_p50_ms.is_none() || g.loaded_n as usize >= MIN_SAMPLES);
            prop_assert!(g.loaded_p95_ms.is_none() || g.loaded_n as usize >= MIN_P95_SAMPLES);
            if let (Some(a), Some(b)) = (g.idle_p50_ms, g.idle_p95_ms) {
                prop_assert!(b >= a);
            }
            if l.withheld.is_some() {
                prop_assert!(g.loaded_p50_ms.is_none() && g.rise_ms.is_none());
            }
        }
        if short {
            prop_assert_eq!(l.withheld.as_deref(), Some("short"));
        }
        // Every probe sent in a side's seconds is answered or lost, never
        // both and never neither; and losing one withholds nothing.
        let sent = |from: f64, to: f64| rtts.iter().enumerate()
            .filter(|(i, _)| { let t = START - IDLE_S + 0.5 * *i as f64; t >= from && t < to })
            .count() as u32;
        prop_assert_eq!(l.local.idle_n + l.local.idle_lost, sent(START - IDLE_S, START));
        let held_sent: u32 = spans.iter().map(|&(a, b)| sent(a, b)).sum();
        prop_assert_eq!(l.local.loaded_n + l.local.loaded_lost, held_sent);
        prop_assert_eq!(l.internet.loaded_lost, l.local.loaded_lost);
        let answered: Vec<Option<f64>> = rtts.iter().map(|r| Some(r.unwrap_or(1.0))).collect();
        let p2 = Probes {
            local: (0..120).map(|i| Sample::new(START - IDLE_S + 0.5 * i as f64, answered[i], false)).collect(),
            wan: Vec::new(),
            internet: vec![(0..120).map(|i| Sample::new(START - IDLE_S + 0.5 * i as f64, answered[i], false)).collect()],
        };
        let l2 = part_lag(START, Some(&span), true, Some(if short { 3.0 } else { 10.0 }), &r, &p2);
        if l.withheld.as_deref() != Some("idle-missing") {
            prop_assert_eq!(&l.withheld, &l2.withheld, "a loss never withholds the part");
        }
    }
}
