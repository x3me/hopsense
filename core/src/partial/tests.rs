use super::*;

const NOW: f64 = 1_000_000.0;
const NET: Option<&str> = Some("net-a");

fn sample(t: f64, answered: bool) -> Sample {
    Sample::new(t, answered.then_some(8.0), false)
}

/// A destination asked every `every` seconds over the last `span` before
/// `now`, answering by `answer(t)`.
fn tally(now: f64, span: f64, every: f64, answer: impl Fn(f64) -> bool) -> Tally {
    let mut samples = Vec::new();
    let mut t = now - span;
    while t <= now {
        samples.push(sample(t, answer(t)));
        t += every;
    }
    Tally::of(samples.iter().rev(), now)
}

fn dest(key: &str, group: Group, scored: bool, tally: Tally) -> Destination<'_> {
    Destination {
        key,
        group,
        sparse: false,
        scored,
        tally,
    }
}

/// Every second for two minutes, more than the rule reads, answering until
/// `dies` (never, at `f64::MAX`).
fn every_second(now: f64, dies: f64) -> Tally {
    tally(now, 120.0, 1.0, |t| t < dies)
}

/// Once a minute for ten minutes, answering until `dies`.
fn every_minute(now: f64, dies: f64) -> Tally {
    tally(now, 600.0, 60.0, |t| t < dies)
}

const ALIVE: f64 = f64::MAX;

/// The served household pool on a machine with a far target: Cloudflare's
/// four (the seats and QUIC), Google's two, the far target.
struct Line {
    cloudflare: f64,
    google: f64,
    far: f64,
}

impl Line {
    fn healthy() -> Line {
        Line {
            cloudflare: ALIVE,
            google: ALIVE,
            far: ALIVE,
        }
    }

    fn dests(&self, now: f64) -> Vec<Destination<'static>> {
        let mut out = vec![
            dest(
                "icmp-anchor",
                Group::Cloudflare,
                true,
                every_second(now, self.cloudflare),
            ),
            dest(
                "tcp-anchor",
                Group::Cloudflare,
                true,
                every_second(now, self.cloudflare),
            ),
            dest(
                "tcp-cf",
                Group::Cloudflare,
                true,
                every_second(now, self.cloudflare),
            ),
            dest(
                "quic-anchor",
                Group::Cloudflare,
                false,
                every_second(now, self.cloudflare),
            ),
            dest(
                "tcp-google",
                Group::Google,
                true,
                every_second(now, self.google),
            ),
            dest(
                "quic-google",
                Group::Google,
                false,
                every_second(now, self.google),
            ),
        ];
        out.push(Destination {
            sparse: true,
            ..dest(
                "http-far-one",
                Group::Far,
                false,
                every_minute(now, self.far),
            )
        });
        out
    }
}

/// Look every second from `from` to `to` at the line `line(t)` gives,
/// with `upload(t)` noted once a minute: every change, in order.
fn watch(
    w: &mut PartWatch,
    from: f64,
    to: f64,
    line: impl Fn(f64) -> Line,
    upload: impl Fn(f64) -> Reach,
    excluded: impl Fn(f64) -> bool,
) -> Vec<PartChange> {
    let mut out = Vec::new();
    let mut t = from;
    while t <= to {
        if (t - from) % 60.0 == 0.0 {
            w.note_upload(NET, upload(t), t);
        }
        out.extend(w.observe(t, NET, &line(t).dests(t), excluded(t), true, f64::MIN));
        t += 1.0;
    }
    out
}

fn answered(_: f64) -> Reach {
    Reach::Answered
}

fn never(_: f64) -> bool {
    false
}

#[test]
fn every_served_destination_falls_in_its_network() {
    use Kind::*;
    let trace = ["one"; 4].join(".");
    let google = ["dns", "google"].join(".");
    for (key, kind, target, group) in [
        ("icmp-anchor", Icmp, "1.1.1.1", Group::Cloudflare),
        ("tcp-anchor", Tcp, "1.1.1.1", Group::Cloudflare),
        ("tcp-cf", Tcp, "1.0.0.1", Group::Cloudflare),
        ("quic-anchor", Quic, "1.1.1.1", Group::Cloudflare),
        ("http-trace", Http, trace.as_str(), Group::Cloudflare),
        ("tcp-google", Tcp, google.as_str(), Group::Google),
        ("quic-google", Quic, google.as_str(), Group::Google),
        ("icmp-google", Icmp, "8.8.8.8", Group::Google),
        ("http-far-sofia", Http, "far.example", Group::Far),
        ("icmp-far-sofia", Icmp, "203.0.113.36", Group::Far),
    ] {
        assert_eq!(group_of(key, kind, target), Some(group), "{key}");
    }
    // Written by hand in an operator's file: case and a root dot.
    assert_eq!(
        group_of("tcp-x", Tcp, &format!("{}.", google.to_uppercase())),
        Some(Group::Google)
    );
}

#[test]
fn a_target_the_table_does_not_know_is_a_group_of_its_own() {
    assert_eq!(
        group_of("icmp-isp", Kind::Icmp, "203.0.113.9"),
        Some(Group::Other("203.0.113.9".into()))
    );
    assert_ne!(
        group_of("icmp-isp", Kind::Icmp, "203.0.113.9"),
        group_of("icmp-isp2", Kind::Icmp, "203.0.113.10")
    );
}

#[test]
fn a_lookup_instrument_asks_a_resolver_and_is_in_no_group() {
    assert_eq!(group_of("dns-resolver", Kind::Dns, "dns.example"), None);
    assert_eq!(group_of("dns-common", Kind::DnsCommon, ""), None);
}

#[test]
fn a_tally_reads_the_minute_and_the_newest_two() {
    let t = tally(NOW, 600.0, 1.0, |t| t < NOW - 30.0);
    assert_eq!(t.asked, 61, "the minute, both ends in");
    assert!(t.answered, "answered thirty seconds ago");
    assert_eq!(t.newest, [Some((NOW, false)), Some((NOW - 1.0, false))]);
    let quiet = tally(NOW, 600.0, 1.0, |t| t < NOW - 61.0);
    assert!(!quiet.answered);
    // Once a minute: the newest two are read from before the minute too.
    let sparse = every_minute(NOW, NOW - 90.0);
    assert_eq!(
        sparse.newest,
        [Some((NOW, false)), Some((NOW - 60.0, false))]
    );
    assert_eq!(sparse.asked, 2);
    assert_eq!(Tally::of(std::iter::empty(), NOW), Tally::default());
}

#[test]
fn a_sample_stamped_after_now_is_not_read() {
    let samples = [sample(NOW - 2.0, false), sample(NOW + 30.0, true)];
    let t = Tally::of(samples.iter().rev(), NOW);
    assert!(!t.answered);
    assert_eq!(t.asked, 1);
    assert_eq!(t.newest[0], Some((NOW - 2.0, false)));
}

#[test]
fn asked_fewer_than_three_times_in_the_minute_is_no_failure() {
    let twice = tally(NOW, 50.0, 30.0, |_| false);
    assert_eq!(twice.asked, 2);
    assert!(!dest("k", Group::Google, true, twice).failed(NOW));
    let thrice = tally(NOW, 50.0, 20.0, |_| false);
    assert_eq!(thrice.asked, ASKED_AT_LEAST);
    assert!(dest("k", Group::Google, true, thrice).failed(NOW));
}

#[test]
fn once_a_minute_fails_on_two_in_a_row_and_never_on_a_stale_pair() {
    let sparse = |t: Tally| Destination {
        sparse: true,
        ..dest("http-far-one", Group::Far, false, t)
    };
    // One failure after an answer is a blip.
    assert!(!sparse(every_minute(NOW, NOW - 30.0)).failed(NOW));
    assert!(!sparse(every_minute(NOW, NOW - 30.0)).answering(NOW));
    assert!(sparse(every_minute(NOW, NOW - 90.0)).failed(NOW));
    // The newest request long ago says nothing now, either way.
    let old = every_minute(NOW - 600.0, NOW - 900.0);
    assert!(!sparse(old).failed(NOW));
    let old = every_minute(NOW - 600.0, ALIVE);
    assert!(!sparse(old).answering(NOW));
    assert!(sparse(every_minute(NOW, ALIVE)).answering(NOW));
}

#[test]
fn only_a_failure_to_reach_the_service_is_an_upload_that_failed() {
    use WireError::*;
    for (e, want) in [
        (Network("io: Connection refused (os error 111)".into()), Reach::NoAnswer),
        (Network("io: Connection reset by peer (os error 104)".into()), Reach::NoAnswer),
        (Network("io: Connection timed out (os error 110)".into()), Reach::NoAnswer),
        (Network("timeout: global".into()), Reach::NoAnswer),
        (Network("connection failed".into()), Reach::NoAnswer),
        (
            Network("io: An existing connection was forcibly closed by the remote host. (os error 10054)".into()),
            Reach::NoAnswer,
        ),
        (Network("host not found".into()), Reach::NotAsked),
        (
            Network("io: failed to lookup address information: Temporary failure in name resolution".into()),
            Reach::NotAsked,
        ),
        (
            Network("io: failed to lookup address information: nodename nor servname provided, or not known".into()),
            Reach::NotAsked,
        ),
        (Network("io: No such host is known. (os error 11001)".into()), Reach::NotAsked),
        (Network("io: Network is unreachable (os error 101)".into()), Reach::NotAsked),
        (Network("rustls: invalid peer certificate: UnknownIssuer".into()), Reach::NotAsked),
        (Unavailable { status: 502, retry_after_s: None }, Reach::Answered),
        (Server { status: 500, body: String::new() }, Reach::Answered),
        (RateLimited { retry_after_s: 30 }, Reach::Answered),
        (SignatureInvalid, Reach::Answered),
        (Decode("bad".into()), Reach::Answered),
    ] {
        assert_eq!(upload_reach(&e), want, "{e}");
    }
}

#[test]
fn a_healthy_line_says_nothing() {
    let mut w = PartWatch::new();
    let out = watch(
        &mut w,
        NOW,
        NOW + 900.0,
        |_| Line::healthy(),
        answered,
        never,
    );
    assert!(out.is_empty(), "{out:?}");
}

#[test]
fn one_network_silent_while_the_other_answers_opens_after_a_minute_and_closes_when_it_answers() {
    let mut w = PartWatch::new();
    let dies = NOW + 300.0;
    let back = NOW + 900.0;
    let line = |_: f64| Line {
        cloudflare: dies,
        ..Line::healthy()
    };
    let out = watch(&mut w, NOW, back - 1.0, line, answered, never);
    let [PartChange::Open { at, which }] = out[..] else {
        panic!("{out:?}");
    };
    assert_eq!(which, Which::Cloudflare);
    // The first look that saw a whole minute unanswered, dated from it.
    assert!((dies..=dies + 2.0).contains(&at), "{at} vs {dies}");
    assert_eq!(w.since(), Some(at));
    // Its first answer again closes it.
    let up = |t: f64| Line {
        cloudflare: if t >= back { ALIVE } else { dies },
        ..Line::healthy()
    };
    let mut out = Vec::new();
    for t in [back, back + 1.0] {
        out.extend(w.observe(t, NET, &up(t).dests(t), false, true, f64::MIN));
    }
    assert_eq!(out, [PartChange::Close(back)]);
    assert_eq!(w.since(), None);
}

#[test]
fn google_silent_while_cloudflare_answers_is_said_too() {
    let mut w = PartWatch::new();
    let line = |_: f64| Line {
        google: NOW + 300.0,
        ..Line::healthy()
    };
    let out = watch(&mut w, NOW, NOW + 600.0, line, answered, never);
    assert!(
        matches!(
            out[..],
            [PartChange::Open {
                which: Which::Google,
                ..
            }]
        ),
        "{out:?}"
    );
}

#[test]
fn every_network_silent_is_the_outage_not_a_part() {
    let mut w = PartWatch::new();
    let dies = NOW + 300.0;
    let line = |_: f64| Line {
        cloudflare: dies,
        google: dies,
        far: dies,
    };
    let reach = |t: f64| {
        if t < dies {
            Reach::Answered
        } else {
            Reach::NoAnswer
        }
    };
    let out = watch(&mut w, NOW, NOW + 900.0, line, reach, never);
    assert!(out.is_empty(), "{out:?}");
}

#[test]
fn the_other_network_going_silent_too_ends_it() {
    let mut w = PartWatch::new();
    let line = |t: f64| Line {
        cloudflare: NOW + 300.0,
        google: if t > NOW + 600.0 { NOW + 600.0 } else { ALIVE },
        ..Line::healthy()
    };
    let out = watch(&mut w, NOW, NOW + 900.0, line, answered, never);
    assert!(
        matches!(out[..], [PartChange::Open { .. }, PartChange::Close(at)] if at > NOW + 650.0 && at < NOW + 665.0),
        "{out:?}"
    );
}

#[test]
fn one_destination_failing_while_its_sibling_answers_says_nothing() {
    let mut w = PartWatch::new();
    let out = (0..900).flat_map(|s| {
        let t = NOW + s as f64;
        let mut dests = Line::healthy().dests(t);
        // tcp-cf alone gone, as QUIC to Cloudflare was on four Indian
        // machines while every other request to it answered.
        dests[2].tally = every_second(t, NOW + 300.0);
        w.observe(t, NET, &dests, false, true, f64::MIN)
    });
    assert_eq!(out.count(), 0);
}

#[test]
fn a_network_that_never_answered_here_says_nothing() {
    let mut w = PartWatch::new();
    // Google's never answered on this network (a filter, a country): it is
    // not a part that went silent.
    let line = |_: f64| Line {
        google: NOW - 1e6,
        ..Line::healthy()
    };
    let out = watch(&mut w, NOW, NOW + 900.0, line, answered, never);
    assert!(out.is_empty(), "{out:?}");
}

#[test]
fn the_far_target_alone_or_the_upload_alone_says_nothing() {
    let dies = NOW + 300.0;
    let far = |_: f64| Line {
        far: dies,
        ..Line::healthy()
    };
    let mut w = PartWatch::new();
    assert!(watch(&mut w, NOW, NOW + 900.0, far, answered, never).is_empty());
    let upload = |t: f64| {
        if t < dies {
            Reach::Answered
        } else {
            Reach::NoAnswer
        }
    };
    let mut w = PartWatch::new();
    assert!(watch(&mut w, NOW, NOW + 900.0, |_| Line::healthy(), upload, never).is_empty());
}

#[test]
fn the_upload_and_the_far_target_failing_together_is_said_and_ends_when_either_answers() {
    let dies = NOW + 300.0;
    let line = |_: f64| Line {
        far: dies,
        ..Line::healthy()
    };
    let upload = |t: f64| {
        if t < dies {
            Reach::Answered
        } else {
            Reach::NoAnswer
        }
    };
    let mut w = PartWatch::new();
    let out = watch(&mut w, NOW, NOW + 900.0, line, upload, never);
    assert!(
        matches!(
            out[..],
            [PartChange::Open {
                which: Which::Ours,
                ..
            }]
        ),
        "{out:?}"
    );
    w.note_upload(NET, Reach::Answered, NOW + 901.0);
    let out = w.observe(
        NOW + 902.0,
        NET,
        &line(0.0).dests(NOW + 902.0),
        false,
        true,
        f64::MIN,
    );
    assert_eq!(out, [PartChange::Close(NOW + 902.0)]);
}

#[test]
fn an_upload_whose_name_did_not_resolve_neither_fails_nor_answers() {
    let dies = NOW + 300.0;
    let line = |_: f64| Line {
        far: dies,
        ..Line::healthy()
    };
    let upload = |t: f64| {
        if t < dies {
            Reach::Answered
        } else {
            Reach::NotAsked
        }
    };
    let mut w = PartWatch::new();
    assert!(watch(&mut w, NOW, NOW + 900.0, line, upload, never).is_empty());
}

#[test]
fn a_configuration_with_one_network_has_nothing_to_compare() {
    let mut w = PartWatch::new();
    let dies = NOW + 300.0;
    let out = (0..900).flat_map(|s| {
        let t = NOW + s as f64;
        let dests: Vec<Destination> = Line {
            cloudflare: dies,
            ..Line::healthy()
        }
        .dests(t)
        .into_iter()
        .filter(|d| d.group == Group::Cloudflare)
        .collect();
        w.note_upload(NET, Reach::NoAnswer, t);
        w.observe(t, NET, &dests, false, true, f64::MIN)
    });
    assert_eq!(out.count(), 0);
}

#[test]
fn an_exclusion_closes_it_and_it_is_never_dated_back_across_one() {
    let dies = NOW + 300.0;
    let line = |_: f64| Line {
        cloudflare: dies,
        ..Line::healthy()
    };
    // Names fail from before the network goes until well after.
    let names = |t: f64| (NOW + 200.0..NOW + 600.0).contains(&t);
    let mut w = PartWatch::new();
    let out = watch(&mut w, NOW, NOW + 900.0, line, answered, names);
    let [PartChange::Open { at, .. }] = out[..] else {
        panic!("{out:?}");
    };
    assert!(
        at >= NOW + 599.0,
        "dated back across the names failing: {at}"
    );

    // Open, then excluded: closed there.
    let mut w = PartWatch::new();
    let late = |t: f64| t >= NOW + 600.0;
    let out = watch(&mut w, NOW, NOW + 700.0, line, answered, late);
    assert!(
        matches!(out[..], [PartChange::Open { .. }, PartChange::Close(at)] if at == NOW + 600.0),
        "{out:?}"
    );
}

#[test]
fn not_opened_inside_the_wake_window_nor_dated_before_it() {
    let mut w = PartWatch::new();
    let dies = NOW + 300.0;
    let floor = NOW + 400.0;
    let line = Line {
        cloudflare: dies,
        ..Line::healthy()
    };
    let mut out = Vec::new();
    for s in 0..700 {
        let t = NOW + s as f64;
        out.extend(w.observe(t, NET, &line.dests(t), false, t >= floor, floor));
    }
    let [PartChange::Open { at, .. }] = out[..] else {
        panic!("{out:?}");
    };
    assert_eq!(at, floor);
}

#[test]
fn a_move_starts_again_and_closes_what_was_open() {
    let mut w = PartWatch::new();
    let line = |_: f64| Line {
        cloudflare: NOW + 300.0,
        ..Line::healthy()
    };
    let out = watch(&mut w, NOW, NOW + 600.0, line, answered, never);
    assert_eq!(out.len(), 1);
    // Another network where Cloudflare's has never answered.
    let t = NOW + 601.0;
    let out = w.observe(t, Some("net-b"), &line(t).dests(t), false, true, f64::MIN);
    assert_eq!(out, [PartChange::Close(t)]);
    for s in 2..600 {
        let t = NOW + 600.0 + s as f64;
        assert!(
            w.observe(t, Some("net-b"), &line(t).dests(t), false, true, f64::MIN)
                .is_empty()
        );
    }
}

#[test]
fn a_seam_ends_it_where_watching_stopped_and_forgets_what_answered() {
    let mut w = PartWatch::new();
    let line = |_: f64| Line {
        cloudflare: NOW + 300.0,
        ..Line::healthy()
    };
    watch(&mut w, NOW, NOW + 600.0, line, answered, never);
    let began = w.since().unwrap();
    assert_eq!(w.lost_sight(NOW + 600.0), Some(NOW + 600.0));
    assert_eq!(w.lost_sight(NOW + 601.0), None, "once");
    // Never closed before it began, whatever the clock says.
    let mut w = PartWatch::new();
    watch(&mut w, NOW, NOW + 600.0, line, answered, never);
    assert_eq!(w.lost_sight(began - 100.0), Some(began));
    // After the seam Cloudflare's has not answered: it counts for nothing.
    let mut w2 = PartWatch::new();
    w2.lost_sight(NOW);
    let t = NOW + 1000.0;
    assert!(
        w2.observe(t, NET, &line(t).dests(t), false, true, f64::MIN)
            .is_empty()
    );
}

proptest::proptest! {
    #![proptest_config(proptest::prelude::ProptestConfig::with_cases(64))]
    /// Whatever the networks do, an interval opens no earlier than the
    /// floor and no later than the look, closes no earlier than it began,
    /// alternates open and close, and never opens while excluded or while
    /// both networks are silent.
    #[test]
    fn edges_are_ordered_and_in_their_bounds(
        cf in proptest::collection::vec(0.0f64..1200.0, 0..3),
        g in proptest::collection::vec(0.0f64..1200.0, 0..3),
        far in 0.0f64..1500.0,
        excluded in proptest::collection::vec((0.0f64..1200.0, 0.0f64..300.0), 0..3),
        floor in 0.0f64..600.0,
    ) {
        // Each network alternates alive and dead at the given offsets.
        let alive = |cuts: &[f64], t: f64| cuts.iter().filter(|c| NOW + **c <= t).count() % 2 == 0;
        let mut w = PartWatch::new();
        let mut open: Option<f64> = None;
        let mut t = NOW;
        while t <= NOW + 1200.0 {
            let ex = excluded.iter().any(|(a, d)| (NOW + a..NOW + a + d).contains(&t));
            let line = Line {
                cloudflare: if alive(&cf, t) { ALIVE } else { f64::MIN },
                google: if alive(&g, t) { ALIVE } else { f64::MIN },
                far: NOW + far,
            };
            // A dead network has answered before: arm everything first.
            let dests = if t < NOW + 5.0 { Line::healthy().dests(t) } else { line.dests(t) };
            let fl = NOW + floor;
            for change in w.observe(t, NET, &dests, ex, t >= fl, fl) {
                match change {
                    PartChange::Open { at, .. } => {
                        proptest::prop_assert!(open.is_none());
                        proptest::prop_assert!(!ex);
                        proptest::prop_assert!(at <= t && at >= fl);
                        proptest::prop_assert!(alive(&cf, t) || alive(&g, t));
                        open = Some(at);
                    }
                    PartChange::Close(at) => {
                        let began = open.take();
                        proptest::prop_assert!(began.is_some());
                        proptest::prop_assert!(at >= began.unwrap() && at <= t);
                    }
                }
            }
            t += 1.0;
        }
    }
}
