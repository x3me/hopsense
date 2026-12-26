//! The reference's `test_apps.py`, its fixtures as connections, and the
//! departures (`design/apps.md`): cookies, loopback, other users, the
//! remainder.

use super::*;
use crate::platform::sockdiag::TcpInfo;

fn sock(
    cookie: u64,
    name: &str,
    sent: u64,
    recv: u64,
    srtt: Option<f64>,
    floor: Option<f64>,
) -> Sock {
    Sock {
        cookie,
        owner: Owner::Program(name.into()),
        acked: sent,
        received: recv,
        srtt_ms: srtt,
        min_rtt_ms: floor,
        retrans: 0,
    }
}

/// `ss-tinp.txt`: two of chrome's connections, one of slack's, and an ssh
/// connection whose program `ss` could not name.
fn fixture() -> Vec<Sock> {
    vec![
        sock(1, "chrome", 328_029, 2_724_692, Some(12.8), Some(8.412)),
        Sock {
            retrans: 108,
            ..sock(2, "slack", 13_992, 65_451, Some(31.2), Some(29.004))
        },
        sock(3, "chrome", 4_859, 8_142, Some(15.0), Some(6.55)),
        Sock {
            owner: Owner::Unnamed,
            ..sock(4, "", 999, 888, Some(10.0), None)
        },
    ]
}

/// `ss-rtt-guards.txt`: three that qualify and four that do not.
fn guards() -> Vec<Sock> {
    vec![
        sock(1, "good-a", 40_001, 120_000, Some(20.0), Some(10.0)),
        sock(2, "good-b", 9_001, 31_000, Some(34.0), Some(14.0)),
        Sock {
            retrans: 2400,
            ..sock(3, "good-c", 7_600, 90_000, Some(120.5), Some(100.5))
        },
        sock(4, "tiny", 501, 900, Some(9.0), Some(5.0)),
        sock(5, "no-timing", 50_001, 70_000, None, None),
        sock(
            6,
            "implausible",
            60_001,
            80_000,
            Some(99_999.0),
            Some(12_000.0),
        ),
        sock(7, "inverted", 70_001, 90_000, Some(11.0), Some(40.0)),
    ]
}

fn sample(t: f64, socks: Vec<Sock>) -> Sample {
    Sample {
        t,
        socks,
        ..Sample::default()
    }
}

fn grown(socks: &[Sock], up: u64, down: u64) -> Vec<Sock> {
    socks
        .iter()
        .map(|s| Sock {
            acked: s.acked + up,
            received: s.received + down,
            ..s.clone()
        })
        .collect()
}

fn by_name(r: &Apps) -> HashMap<String, App> {
    r.top
        .iter()
        .map(|a| {
            (
                a.name.clone().unwrap_or_else(|| "(other user)".into()),
                a.clone(),
            )
        })
        .collect()
}

#[test]
fn rates_are_differences_not_lifetimes() {
    let mut t = Traffic::default();
    let base = fixture();
    t.fold(&sample(100.0, base.clone()));
    // The first reading is the baseline: it says who holds connections
    // and counts none of their lives as traffic.
    assert_eq!(t.reading.interval_s, None);
    let chrome = &by_name(&t.reading)["chrome"];
    assert_eq!(
        (
            chrome.conns,
            chrome.down_bytes_per_s,
            chrome.down_total_bytes
        ),
        (2, None, 0)
    );
    t.fold(&sample(103.0, grown(&base, 1000, 3000)));
    let r = by_name(&t.reading);
    assert_eq!(t.reading.interval_s, Some(3.0));
    assert_eq!(r["chrome"].down_bytes_per_s, Some(2000.0));
    assert_eq!(r["chrome"].up_bytes_per_s, Some(667.0));
    assert_eq!(r["chrome"].conns, 2);
    assert_eq!(r["slack"].down_total_bytes, 3000);
    // The connection no program was found for is in no row.
    assert_eq!(r.len(), 2);
}

#[test]
fn timing_from_the_fixture() {
    let st = timing(1.0, &fixture());
    assert_eq!((st.sockets, st.rejected), (3, 0));
    assert_eq!(st.rtt_p50_ms, Some(15.0));
    assert_eq!(st.floor_p50_ms, Some(8.41));
    // The median of 12.8 - 8.412, 31.2 - 29.004 and 15.0 - 6.55.
    assert_eq!(st.queue_p50_ms, Some(4.39));
    assert_eq!(st.resent_sockets, 1);
}

#[test]
fn queueing_divides_out_distance() {
    let near = sock(1, "near", 50_000, 50_000, Some(15.0), Some(5.0));
    let far = sock(2, "far", 50_000, 50_000, Some(310.0), Some(300.0));
    assert_eq!(
        socket_timing(&near).unwrap().2,
        socket_timing(&far).unwrap().2
    );
    let mid = sock(3, "mid", 50_000, 50_000, Some(60.0), Some(50.0));
    let st = timing(1.0, &[near, far, mid]);
    assert_eq!(st.queue_p50_ms, Some(10.0));
    assert_eq!(st.rtt_p50_ms, Some(60.0));
    assert_eq!(st.floor_p50_ms, Some(50.0));
}

#[test]
fn guards_refuse_implausible_and_thin_connections() {
    let st = timing(1.0, &guards());
    assert_eq!(st.sockets, 3);
    // tiny, implausible and inverted; the untimed one is no rejection.
    assert_eq!(st.rejected, 3);
    assert_eq!(st.resent_sockets, 1);
}

#[test]
fn each_guard_on_its_own() {
    let ok = sock(1, "ok", 50_000, 50_000, Some(20.0), Some(10.0));
    assert!(socket_timing(&ok).is_some());
    let with = |f: &dyn Fn(&mut Sock)| {
        let mut s = ok.clone();
        f(&mut s);
        socket_timing(&s)
    };
    assert!(
        with(&|s| {
            s.acked = 100;
            s.received = 100
        })
        .is_none()
    );
    assert!(with(&|s| s.srtt_ms = Some(99_999.0)).is_none());
    assert!(with(&|s| s.min_rtt_ms = Some(40.0)).is_none());
    // The reference's rounding tolerance still holds.
    assert!(
        with(&|s| {
            s.srtt_ms = Some(20.0);
            s.min_rtt_ms = Some(20.02)
        })
        .is_some()
    );
    assert!(with(&|s| s.srtt_ms = Some(0.0)).is_none());
    assert!(with(&|s| s.min_rtt_ms = None).is_none());
}

#[test]
fn under_three_connections_publishes_no_figure() {
    let two = vec![
        sock(1, "a", 50_000, 50_000, Some(20.0), Some(10.0)),
        sock(2, "b", 50_000, 50_000, Some(22.0), Some(11.0)),
    ];
    let st = timing(5.0, &two);
    assert_eq!((st.t, st.sockets), (Some(5.0), 2));
    for v in [
        st.rtt_p50_ms,
        st.rtt_p95_ms,
        st.floor_p50_ms,
        st.queue_p50_ms,
        st.queue_p95_ms,
    ] {
        assert_eq!(v, None);
    }
    let mut three = two.clone();
    three.push(sock(3, "c", 50_000, 50_000, Some(24.0), Some(12.0)));
    assert!(timing(5.0, &three).rtt_p50_ms.is_some());
    assert_eq!(timing(5.0, &[]).rtt_p50_ms, None);
}

#[test]
fn each_programs_timing_is_the_median_of_its_own() {
    let mut t = Traffic::default();
    let base = guards();
    t.fold(&sample(100.0, base.clone()));
    t.fold(&sample(103.0, grown(&base, 500, 500)));
    let r = by_name(&t.reading);
    assert_eq!(r["good-a"].rtt_ms, Some(20.0));
    assert_eq!(r["good-a"].queue_ms, Some(10.0));
    assert_eq!(r["good-c"].queue_ms, Some(20.0));
    // A program whose connections all failed the guard has no figure.
    assert_eq!(r["tiny"].rtt_ms, None);
    assert_eq!(r["no-timing"].rtt_ms, None);
    assert_eq!(r["inverted"].queue_ms, None);
}

#[test]
fn a_quiet_program_keeps_its_totals_and_no_timing() {
    let mut t = Traffic::default();
    let base = fixture();
    t.fold(&sample(100.0, base.clone()));
    t.fold(&sample(103.0, grown(&base, 0, 10)));
    t.fold(&sample(106.0, vec![]));
    let r = by_name(&t.reading);
    let chrome = &r["chrome"];
    assert_eq!((chrome.rtt_ms, chrome.queue_ms), (None, None));
    assert_eq!((chrome.conns, chrome.down_bytes_per_s), (0, Some(0.0)));
    assert_eq!(chrome.down_total_bytes, 20);
    // Its strip shows the quiet.
    assert_eq!(chrome.hist.last().unwrap()[1..], [0.0, 0.0]);
}

#[test]
fn a_connection_born_since_the_last_reading_counts_its_whole_life() {
    let mut t = Traffic::default();
    t.fold(&sample(100.0, vec![]));
    t.fold(&sample(103.0, fixture()));
    assert_eq!(by_name(&t.reading)["slack"].down_total_bytes, 65_451);
}

#[test]
fn the_remainder_is_the_interface_less_every_row_and_never_negative() {
    let mut t = Traffic::default();
    let base = fixture();
    t.fold(&Sample {
        counters: Some((1_000_000, 500_000)),
        ..sample(100.0, base.clone())
    });
    assert_eq!(t.reading.other, None, "no interval yet");
    // The rows moved 3 x 3000 down; the interface 30_000, so 21_000 is
    // QUIC, the unnamed ssh connection's 3000 among it, and overhead.
    t.fold(&Sample {
        counters: Some((1_030_000, 500_000)),
        ..sample(103.0, grown(&base, 1000, 3000))
    });
    let other = t.reading.other.unwrap();
    assert_eq!(other.down_bytes_per_s, 7000.0);
    // Less on the interface than the rows: a connection on another
    // interface. Zero, never below.
    assert_eq!(other.up_bytes_per_s, 0.0);
    // An interface that bounced gives no remainder.
    t.fold(&Sample {
        counters: Some((10, 10)),
        ..sample(106.0, grown(&base, 1000, 3000))
    });
    assert_eq!(t.reading.other, None);
}

#[test]
fn another_users_programs_are_one_unnamed_row() {
    let mut t = Traffic::default();
    let theirs = |c| Sock {
        owner: Owner::OtherUser,
        ..sock(c, "", 10_000, 10_000, Some(30.0), Some(20.0))
    };
    let base = vec![
        theirs(10),
        theirs(11),
        sock(12, "firefox", 0, 0, None, None),
    ];
    t.fold(&sample(100.0, base.clone()));
    t.fold(&sample(102.0, grown(&base, 0, 4000)));
    let row = t.reading.top.iter().find(|a| a.other_user).unwrap();
    assert_eq!(
        (row.name.as_deref(), row.conns, row.down_bytes_per_s),
        (None, 2, Some(4000.0))
    );
    assert_eq!(t.reading.top[0], *row, "the busiest first");
}

#[test]
fn a_gap_a_pause_or_a_step_back_is_a_new_baseline() {
    let mut t = Traffic::default();
    let base = fixture();
    t.fold(&sample(100.0, base.clone()));
    // Two minutes later: the agent was paused or the computer slept.
    t.fold(&sample(
        100.0 + MAX_INTERVAL_S + 1.0,
        grown(&base, 1000, 1_000_000),
    ));
    assert_eq!(t.reading.interval_s, None);
    assert_eq!(by_name(&t.reading)["chrome"].down_total_bytes, 0);
    // The clock stepped back.
    t.fold(&sample(50.0, grown(&base, 2000, 2_000_000)));
    assert_eq!(t.reading.interval_s, None);
    // Told outright, as the loop does on a pause.
    t.fold(&sample(53.0, grown(&base, 2000, 2_000_300)));
    assert_eq!(by_name(&t.reading)["chrome"].down_total_bytes, 600);
    t.forget_interval();
    t.fold(&sample(56.0, grown(&base, 2000, 9_000_000)));
    assert_eq!(by_name(&t.reading)["chrome"].down_total_bytes, 600);
    assert_eq!(t.reading.since, Some(100.0));
}

#[test]
fn the_list_and_its_history_are_bounded() {
    let mut t = Traffic::default();
    let many: Vec<Sock> = (0..200)
        .map(|i| sock(i, &format!("p{i}"), 0, 0, None, None))
        .collect();
    t.fold(&sample(0.0, many.clone()));
    for step in 1..40u64 {
        let socks = many
            .iter()
            .map(|s| Sock {
                received: s.received + step * (s.cookie + 1),
                ..s.clone()
            })
            .collect();
        t.fold(&sample(step as f64 * 3.0, socks));
    }
    assert_eq!(t.reading.top.len(), TOP);
    assert_eq!(t.totals.len(), 200, "none forgotten while busy");
    // The busiest is the one moving most.
    assert_eq!(t.reading.top[0].name.as_deref(), Some("p199"));
    for a in &t.reading.top {
        assert!(a.hist.len() <= HIST_MAX);
        let last = a.hist.last().unwrap()[0];
        assert!(a.hist.iter().all(|p| p[0] > last - HIST_S), "{:?}", a.hist);
    }
    // Once quiet, programs past the cap are forgotten.
    t.fold(&sample(130.0, vec![]));
    assert!(t.totals.len() <= MAX_PROGRAMS);
    assert!(t.hist.len() <= MAX_PROGRAMS);
}

#[test]
fn a_loopback_connection_or_one_without_tcp_info_is_not_read() {
    let info = TcpInfo {
        rtt_us: Some(1500),
        min_rtt_us: Some(1000),
        bytes_acked: Some(7),
        bytes_received: Some(9),
        bytes_retrans: None,
    };
    let row = Row {
        cookie: 5,
        inode: 6,
        uid: 1000,
        state: 1,
        loopback: false,
        info: Some(info),
    };
    let s = Sock::of(&row, Owner::Unnamed).unwrap();
    assert_eq!(
        (s.acked, s.received, s.srtt_ms, s.min_rtt_ms, s.retrans),
        (7, 9, Some(1.5), Some(1.0), 0)
    );
    assert_eq!(
        Sock::of(
            &Row {
                loopback: true,
                ..row
            },
            Owner::Unnamed
        ),
        None
    );
    assert_eq!(Sock::of(&Row { info: None, ..row }, Owner::Unnamed), None);
}

#[test]
fn a_programs_name_is_one_short_clean_line() {
    assert_eq!(program_name(b"firefox\n").as_deref(), Some("firefox"));
    assert_eq!(
        program_name(b"Web Content\n").as_deref(),
        Some("Web Content")
    );
    assert_eq!(program_name(b"\n"), None);
    assert_eq!(program_name(b""), None);
    // A program chooses its own name: nothing in it may draw anything.
    let tricky = program_name("ev\u{202e}il\u{7}x\n".as_bytes()).unwrap();
    assert!(
        !tricky.contains('\u{202e}') && !tricky.contains('\u{7}'),
        "{tricky:?}"
    );
    assert!(program_name(&[b'a'; 64]).unwrap().chars().count() <= 15);
    // A name the kernel cut inside a character is still text.
    assert!(program_name(&[0xe2, 0x82]).is_some());
}

#[test]
fn the_reading_serialises_with_the_contracts_names() {
    let mut t = Traffic::default();
    t.fold(&sample(100.0, fixture()));
    t.fold(&Sample {
        counters: None,
        ..sample(103.0, grown(&fixture(), 1, 1))
    });
    let v = serde_json::to_value(&t.reading).unwrap();
    for key in ["t", "interval_s", "since", "top", "other", "truncated"] {
        assert!(v.get(key).is_some(), "{key}");
    }
    let row = &v["top"][0];
    for key in [
        "name",
        "other_user",
        "down_bytes_per_s",
        "up_bytes_per_s",
        "conns",
        "down_total_bytes",
        "up_total_bytes",
        "rtt_ms",
        "queue_ms",
        "hist",
    ] {
        assert!(row.get(key).is_some(), "{key}");
    }
    assert_eq!(row["hist"][0].as_array().unwrap().len(), 3);
}

/// A reading that failed, or a table cut short, says which connections
/// continued no more than a gap does: the next whole reading is a
/// baseline, and an old connection is never counted as born again. The
/// review's case: 900,000,000 bytes received at 0, a failed read at 3,
/// 6,000 bytes more at 6 and 3,000 more at 9 give 1,000 bytes a second at
/// 9 and 3,000 bytes in the totals, never 300 MB a second.
#[test]
fn a_reading_that_is_not_whole_counts_nothing_and_the_next_is_a_baseline() {
    let big = |received: u64| vec![sock(7, "firefox", 1_000, received, Some(20.0), Some(10.0))];
    let other = || sock(8, "slack", 500, 500, None, None);
    for kind in ["failed", "truncated"] {
        let mut t = Traffic::default();
        t.fold(&sample(0.0, big(900_000_000)));
        let gap = match kind {
            "failed" => Sample {
                failed: true,
                ..sample(3.0, vec![])
            },
            // A partial table: the continuing connection is not in it.
            _ => Sample {
                truncated: true,
                ..sample(3.0, vec![other()])
            },
        };
        assert!(!gap.whole());
        t.fold(&gap);
        assert_eq!(t.reading.interval_s, None, "{kind}: no rate across it");
        assert!(
            t.reading
                .top
                .iter()
                .all(|a| a.down_bytes_per_s.is_none() && a.rtt_ms.is_none()),
            "{kind}: no rate shown after it: {:?}",
            t.reading.top
        );
        assert_eq!(t.reading.truncated, kind == "truncated");
        // The next whole reading is the baseline: nothing counted.
        t.fold(&sample(6.0, big(900_006_000)));
        assert_eq!(t.reading.interval_s, None, "{kind}: a baseline");
        let firefox = &by_name(&t.reading)["firefox"];
        assert_eq!(
            (firefox.down_bytes_per_s, firefox.down_total_bytes),
            (None, 0),
            "{kind}"
        );
        // Then the interval after it, at its true rate.
        t.fold(&sample(9.0, big(900_009_000)));
        let firefox = &by_name(&t.reading)["firefox"];
        assert_eq!(firefox.down_bytes_per_s, Some(1_000.0), "{kind}");
        assert_eq!(
            firefox.down_total_bytes, 3_000,
            "{kind}: no lifetime in the totals"
        );
        assert_eq!(t.reading.interval_s, Some(3.0));
    }
}

/// The control: a whole reading that held no connection is a fact, and a
/// connection in the next whole reading was born since and counts its
/// whole life.
#[test]
fn an_empty_table_read_whole_is_a_fact_and_a_new_connection_counts() {
    let mut t = Traffic::default();
    t.fold(&sample(0.0, vec![]));
    let empty = sample(3.0, vec![]);
    assert!(empty.whole());
    t.fold(&empty);
    assert_eq!(
        t.reading.interval_s,
        Some(3.0),
        "an interval with nothing in it"
    );
    assert!(t.reading.top.is_empty());
    t.fold(&sample(6.0, vec![sock(9, "curl", 300, 6_000, None, None)]));
    let curl = &by_name(&t.reading)["curl"];
    assert_eq!(
        (curl.down_bytes_per_s, curl.down_total_bytes),
        (Some(2_000.0), 6_000)
    );
}
