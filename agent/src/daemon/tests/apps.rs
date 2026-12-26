//! The `apps` and `sockets` modules on the loop (design/apps.md): off on a
//! plain install, on by the person or the Nexthop plugin's defaults, read
//! every 3 s while someone reads `live.json` and every 30 s otherwise,
//! nothing while paused, and never a program's name off this computer.
// The helpers serve the Linux tests; elsewhere one test asks that nothing
// reads.
#![cfg_attr(not(target_os = "linux"), allow(dead_code, unused_imports))]

use super::*;
use hopsense_core::modules as m;
use hopsense_core::sockets::{Owner, Sock};

/// A program's name nothing but this computer may hold.
const SECRET: &str = "secretprog";

fn choose(store: &Store, name: &str, choice: &str) {
    store
        .meta_set(&["modules", "choice", name].join("."), choice)
        .unwrap();
}

/// A loop with each module's choice as given (`""` for none).
fn with(enrolled: bool, apps: &str, sockets: &str) -> Harness {
    let (apps, sockets) = (apps.to_string(), sockets.to_string());
    let mut h = harness_with(enrolled, T0, |s| {
        if !apps.is_empty() {
            choose(s, "apps", &apps);
        }
        if !sockets.is_empty() {
            choose(s, "sockets", &sockets);
        }
    });
    h.d.start();
    h
}

fn conn(cookie: u64, owner: Owner, down: u64, srtt: f64) -> Sock {
    Sock {
        cookie,
        owner,
        acked: 5_000,
        received: down,
        srtt_ms: Some(srtt),
        min_rtt_ms: Some(srtt - 4.0),
        retrans: 0,
    }
}

/// A table that grows: `SECRET` downloading on two connections, another
/// user's one connection, and one of this user's nobody named.
fn table(h: &Harness, step: u64) {
    let mut t = h.net.sockets.borrow_mut();
    t.socks = vec![
        conn(
            1,
            Owner::Program(SECRET.into()),
            10_000 + step * 30_000,
            20.0,
        ),
        conn(
            2,
            Owner::Program(SECRET.into()),
            10_000 + step * 3_000,
            24.0,
        ),
        conn(3, Owner::OtherUser, 10_000, 30.0),
        conn(4, Owner::Unnamed, 10_000 + step * 1_000, 40.0),
    ];
    t.counters = Some((1_000_000 + step * 60_000, 100_000 + step * 1_000));
}

/// Run `seconds`, the table growing by one step a second.
fn run_growing(h: &mut Harness, seconds: f64) {
    let ticks = (seconds / TICK_S).round() as usize;
    for _ in 0..ticks {
        let step = (h.now() - T0).max(0.0) as u64;
        table(h, step);
        h.run_for(TICK_S, replies);
    }
}

fn asks(h: &Harness) -> usize {
    h.net.sockets.borrow().asked.len()
}

#[test]
fn off_on_a_plain_install_nothing_reads_the_table() {
    let mut h = with(false, "", "");
    run_growing(&mut h, 40.0);
    assert_eq!(asks(&h), 0);
    assert_eq!(h.net.sockets.borrow().alive, 0, "no reader made");
    let live = live_json(&h);
    assert!(live["modules"].get("apps").is_none(), "{live}");
    assert!(live["modules"].get("sockets").is_none(), "{live}");
}

/// A choice on another system never starts a reader: neither module is
/// built for it.
#[cfg(not(target_os = "linux"))]
#[test]
fn neither_runs_off_linux_whatever_was_chosen() {
    let mut h = with(false, "on", "nexthop");
    run_growing(&mut h, 40.0);
    assert_eq!((asks(&h), h.net.sockets.borrow().alive), (0, 0));
}

#[cfg(target_os = "linux")]
#[test]
fn on_by_the_person_it_names_programs_rates_and_timing() {
    let mut h = with(false, "on", "on");
    run_growing(&mut h, 12.0);
    // The Apps view open: the table every 3 s, live.json every 2 s.
    let marker = h.d.state_dir.join(hopsense_core::recent::READER_APPS_FILE);
    std::fs::write(&marker, format!("{}", h.now())).unwrap();
    run_growing(&mut h, 8.0);
    let live = live_json(&h);
    let apps = &live["modules"]["apps"];
    let top = apps["top"].as_array().unwrap();
    assert_eq!(top[0]["name"], SECRET, "{apps}");
    assert_eq!(top[0]["conns"], 2);
    // 33 kB a second, the two connections together.
    let down = top[0]["down_bytes_per_s"].as_f64().unwrap();
    assert!((down - 33_000.0).abs() < 1.0, "{apps}");
    assert_eq!(top[0]["rtt_ms"], 22.0);
    assert_eq!(top[0]["queue_ms"], 4.0);
    let theirs = top.iter().find(|r| r["other_user"] == true).unwrap();
    assert!(theirs["name"].is_null());
    // The interface's 60 kB a second less the 33 kB the rows carry: the
    // unnamed connection's 1 kB is among the remainder.
    let other = apps["other"]["down_bytes_per_s"].as_f64().unwrap();
    assert!((other - 27_000.0).abs() < 1.0, "{apps}");
    let timing = &live["modules"]["sockets"];
    assert_eq!(timing["sockets"], 4);
    assert_eq!(timing["queue_p50_ms"], 4.0);
    assert_eq!(timing["rtt_p50_ms"], 27.0);
    // Names are asked for, since apps runs.
    assert!(h.net.sockets.borrow().asked.iter().all(|a| a.1));
}

/// Every 3 s while the Apps view is open or a stream reads `apps`, and
/// every 30 s otherwise: the details window's main view, or a bar
/// streaming `live` all day, does not have the table read every 3 s.
#[cfg(target_os = "linux")]
#[test]
fn read_every_3_s_while_the_programs_are_watched_and_every_30_s_otherwise() {
    let mut h = with(false, "on", "");
    run_growing(&mut h, 1.0);
    let first = asks(&h);
    assert_eq!(first, 1, "read once at start");
    let window = h.d.state_dir.join(hopsense_core::recent::PANEL_OPEN_FILE);
    let bar = h.d.state_dir.join(hopsense_core::recent::READER_LIVE_FILE);
    for _ in 0..120 {
        std::fs::write(&window, format!("{}", h.now())).unwrap();
        std::fs::write(&bar, format!("{}", h.now())).unwrap();
        run_growing(&mut h, 0.5);
    }
    let unwatched = asks(&h) - first;
    assert_eq!(
        unwatched, 2,
        "every 30 s while nobody looks at the programs"
    );
    let marker = h.d.state_dir.join(hopsense_core::recent::READER_APPS_FILE);
    let before = asks(&h);
    for _ in 0..60 {
        std::fs::write(&marker, format!("{}", h.now())).unwrap();
        run_growing(&mut h, 0.5);
    }
    let watched = asks(&h) - before;
    assert!(
        (9..=11).contains(&watched),
        "every 3 s while watched: {watched}"
    );
    // Timing alone asks for no names.
    let mut t = with(false, "", "on");
    run_growing(&mut t, 2.0);
    assert!(asks(&t) >= 1);
    assert!(t.net.sockets.borrow().asked.iter().all(|a| !a.1));
}

#[cfg(target_os = "linux")]
#[test]
fn the_persons_off_stops_the_reader_and_forgets_the_names() {
    let mut h = with(false, "on", "");
    run_growing(&mut h, 35.0);
    assert_eq!(h.net.sockets.borrow().alive, 1);
    assert!(live_json(&h)["modules"]["apps"]["top"].is_array());
    let req = m::write_choice(&h.d.state_dir, "apps", false, h.now() as i64).unwrap();
    run_growing(&mut h, 2.0);
    let out = m::read_outcome(&h.d.state_dir).expect("answered");
    assert_eq!((out.id, out.ok), (req.id, true));
    assert_eq!(h.net.sockets.borrow().alive, 0, "the reader is gone");
    let at = asks(&h);
    run_growing(&mut h, 40.0);
    assert_eq!(asks(&h), at, "nothing read after the off");
    let live = live_json(&h);
    assert!(live["modules"].get("apps").is_none(), "{live}");
    assert!(!live.to_string().contains(SECRET));
}

#[cfg(target_os = "linux")]
#[test]
fn the_nexthop_defaults_turn_both_on_and_a_pause_reads_nothing() {
    let mut h = harness_with(false, T0, |s| {
        m::defaults_nexthop(s, m::Here::this(false), T0 as i64).unwrap();
    });
    h.d.start();
    run_growing(&mut h, 2.0);
    let live = live_json(&h);
    assert!(live["modules"]["apps"].is_object(), "{live}");
    assert!(live["modules"]["sockets"].is_object(), "{live}");
    h.shared.pause_for(h.now(), PAUSE_S);
    run_growing(&mut h, 1.0);
    assert!(h.d.paused);
    let at = asks(&h);
    run_growing(&mut h, 90.0);
    assert_eq!(asks(&h), at, "nothing read while paused");
    h.shared.resume();
    run_growing(&mut h, 12.0);
    assert!(asks(&h) > at);
    // The first reading after the pause is a baseline: what moved across
    // it is no interval's.
    let apps = &live_json(&h)["modules"]["apps"];
    assert!(
        apps["interval_s"].is_null() || apps["interval_s"].as_f64() <= Some(30.0),
        "{apps}"
    );
}

/// Whether `bytes` hold a program's name.
fn holds_secret(bytes: &[u8]) -> bool {
    bytes.windows(SECRET.len()).any(|w| w == SECRET.as_bytes())
}

/// The program names reach this computer's `live.json` and nothing else:
/// no record the sink is sent, none left waiting in the queue, no minute
/// in the history, no half hour, no report file and no support report.
/// Each is looked at only once it is shown to hold what it should: the
/// minutes on the wire and in the queue, a readable history and half hour,
/// the report's minutes and the support report's reading.
#[cfg(target_os = "linux")]
#[test]
fn program_names_never_leave_this_computer() {
    let mut h = with(true, "on", "on");
    run_growing(&mut h, 200.0);
    assert!(
        holds_secret(live_json(&h).to_string().as_bytes()),
        "shown here"
    );

    // Then the sink stops answering, so what is measured from here waits
    // in the queue.
    for _ in 0..40 {
        h.sink.push(Err(WireError::Unavailable {
            status: 503,
            retry_after_s: None,
        }));
    }
    run_growing(&mut h, 180.0);
    let sent = h.uploaded_lines();
    let queued = h.queued_lines();
    assert!(
        sent.iter().any(|l| l.contains("\"type\":\"minute\"")),
        "minutes were uploaded"
    );
    assert!(
        queued.iter().any(|l| l.contains("\"type\":\"minute\"")),
        "minutes wait in the queue"
    );
    for line in sent.iter().chain(queued.iter()) {
        for word in [SECRET, "other_user", "queue_p50_ms", "down_total_bytes"] {
            assert!(!line.contains(word), "{word} on the wire: {line}");
        }
    }
    // Neither the history nor the half hour holds it; the database's log
    // is looked at when there is one (a checkpoint may have emptied it).
    for (name, needed) in [
        ("history.db", true),
        ("recent.json", true),
        ("history.db-wal", false),
    ] {
        let path = h.d.state_dir.join(name);
        match std::fs::read(&path) {
            Ok(bytes) => {
                assert!(!bytes.is_empty() || !needed, "{name} is empty");
                assert!(!holds_secret(&bytes), "{name} holds a program's name");
            }
            Err(e) => assert!(!needed, "{name} could not be read: {e}"),
        }
    }
    // Nor what a person sends or downloads.
    let now = h.now() as i64;
    let support = hopsense_core::support::collect(
        &h.d.state_dir,
        &h.d.state_dir.join("logs"),
        "test",
        "other",
        "Testing the names",
        1,
        now,
    )
    .unwrap();
    assert!(
        support.agent.as_ref().is_some_and(|a| a.live.is_some()),
        "the support report read the reading now"
    );
    let support_text = serde_json::to_string(&support).unwrap();
    let inputs = hopsense_core::reportfile::gather(
        &h.d.state_dir,
        1,
        now,
        0,
        "test",
        "HopSense",
        Some(support),
    )
    .unwrap();
    assert!(
        !inputs.minutes.is_empty(),
        "the report has the window's minutes"
    );
    assert!(inputs.recent.is_some(), "and the half hour");
    let report = serde_json::to_string(&hopsense_core::reportfile::build(&inputs)).unwrap();
    for text in [&support_text, &report] {
        assert!(!holds_secret(text.as_bytes()), "{text}");
    }
}

/// The agent's own log, as it is written to its file and to standard
/// error, never holds a program's name: the loop runs in a child of this
/// test with the agent's logger on at every level, and the parent reads
/// what it wrote. The positive controls: the module's own lines (the
/// reader starting, a failed read, a walk cut short) are in it, and the
/// support report reads the file.
#[cfg(target_os = "linux")]
#[test]
fn program_names_never_reach_the_agents_log() {
    let dir = tempfile::tempdir().unwrap();
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "daemon::tests::apps::the_logs_child",
            "--ignored",
            "--nocapture",
            "--test-threads",
            "1",
        ])
        .env("HOPSENSE_APPS_LOG_CHILD", dir.path())
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stdout}{stderr}");
    assert!(
        stdout.contains("1 passed"),
        "the child ran nothing: {stdout}"
    );
    let file = std::fs::read_to_string(dir.path().join("agent.log")).unwrap();
    for (what, text) in [
        ("the log file", file.as_str()),
        ("standard error", &*stderr),
    ] {
        for control in [
            "apps: reading the system's connections",
            "apps: a reading not whole",
            "apps: the walk for programs' names stopped at its limit",
        ] {
            assert!(text.contains(control), "{what} lacks {control:?}");
        }
        assert!(
            !holds_secret(text.as_bytes()),
            "{what} holds a program's name"
        );
    }
    let support = hopsense_core::support::collect(
        dir.path(),
        dir.path(),
        "test",
        "other",
        "Testing the names",
        1,
        hopsense_core::wire::unix_now(),
    )
    .unwrap();
    let agent = support.agent.as_ref().unwrap();
    assert!(
        agent
            .files
            .iter()
            .any(|f| f.name == "logs" && f.status == "included"),
        "the support report read the log: {:?}",
        agent.files
    );
    assert!(!holds_secret(
        serde_json::to_string(&support).unwrap().as_bytes()
    ));
}

/// The child's half of [`program_names_never_reach_the_agents_log`].
#[cfg(target_os = "linux")]
#[test]
#[ignore = "run by program_names_never_reach_the_agents_log"]
fn the_logs_child() {
    let Some(dir) = std::env::var_os("HOPSENSE_APPS_LOG_CHILD") else {
        return;
    };
    crate::logger::init("trace", Some(&std::path::Path::new(&dir).join("agent.log")));
    let mut h = with(true, "on", "on");
    {
        let mut t = h.net.sockets.borrow_mut();
        t.fail = 1;
        t.walk = Some(hopsense_core::sockets::WalkStats {
            cut: true,
            processes: 8193,
            ..Default::default()
        });
    }
    let marker = h.d.state_dir.join(hopsense_core::recent::READER_APPS_FILE);
    for _ in 0..240 {
        std::fs::write(&marker, format!("{}", h.now())).unwrap();
        run_growing(&mut h, 0.5);
    }
    assert!(holds_secret(live_json(&h).to_string().as_bytes()));
    log::logger().flush();
}

/// A failed read, or a table cut short, never counts a connection twice:
/// the readings across it say no rate and the totals only ever hold what
/// moved since the module turned on.
#[cfg(target_os = "linux")]
#[test]
fn a_failed_or_cut_reading_never_counts_a_connection_twice() {
    for kind in ["fail", "truncate"] {
        let mut h = with(false, "on", "on");
        let marker = h.d.state_dir.join(hopsense_core::recent::READER_APPS_FILE);
        let watched = |h: &mut Harness, s: f64| {
            for _ in 0..(s / TICK_S) as usize {
                std::fs::write(&marker, format!("{}", h.now())).unwrap();
                run_growing(h, TICK_S);
            }
        };
        watched(&mut h, 10.0);
        let first = h.net.sockets.borrow().asked[0].0;
        {
            let mut t = h.net.sockets.borrow_mut();
            match kind {
                "fail" => t.fail = 1,
                _ => t.truncate = 1,
            }
        }
        // Up to the next reading, the one that is not whole.
        let at = h.net.sockets.borrow().asked.len();
        while h.net.sockets.borrow().asked.len() == at {
            watched(&mut h, TICK_S);
        }
        watched(&mut h, 2.0);
        let live = live_json(&h);
        let apps = &live["modules"]["apps"];
        assert!(apps["interval_s"].is_null(), "{kind}: {apps}");
        if kind == "fail" {
            assert!(
                live["modules"]["sockets"]["t"].is_null(),
                "{kind}: no timing from nothing"
            );
        }
        watched(&mut h, 20.0);
        let live = live_json(&h);
        let row = live["modules"]["apps"]["top"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["name"] == SECRET)
            .unwrap()
            .clone();
        // 33 kB a second since the first reading at most: a connection
        // counted as born again would add its whole 20 kB-and-more life.
        let moved = 33_000.0 * (h.now() - first);
        let total = row["down_total_bytes"].as_f64().unwrap();
        assert!(total <= moved, "{kind}: {total} counted for {moved} moved");
        assert!(total > 0.0, "{kind}: counting again after it");
        let down = row["down_bytes_per_s"].as_f64().unwrap();
        assert!((down - 33_000.0).abs() < 1.0, "{kind}: {row}");
    }
}

/// Where the readings are: in `live.json` beside the agent's other live
/// files, which on Linux is the runtime folder in memory, and with a state
/// folder of one's own (or no usable runtime folder) the state folder, on
/// a disk. Local either way; the history never.
#[cfg(target_os = "linux")]
#[test]
fn the_readings_are_in_the_live_folder_whichever_it_is() {
    // A state folder of its own: the readings are there.
    let mut h = with(false, "on", "");
    run_growing(&mut h, 12.0);
    assert_eq!(h.d.live_dir, h.d.state_dir);
    let in_state = std::fs::read(h.d.state_dir.join("live.json")).unwrap();
    assert!(holds_secret(&in_state));
    // The runtime folder: the readings are there and nowhere in the state
    // folder, and the Apps view's mark is read there.
    let mut h = with(false, "on", "");
    let runtime = tempfile::tempdir().unwrap();
    let live_dir = runtime.path().join("hopsense");
    std::fs::create_dir(&live_dir).unwrap();
    h.d.live_dir = live_dir.clone();
    run_growing(&mut h, 12.0);
    assert!(holds_secret(
        &std::fs::read(live_dir.join("live.json")).unwrap()
    ));
    assert!(!h.d.state_dir.join("live.json").exists());
    let before = h.net.sockets.borrow().asked.len();
    for _ in 0..24 {
        std::fs::write(
            live_dir.join(hopsense_core::recent::READER_APPS_FILE),
            format!("{}", h.now()),
        )
        .unwrap();
        run_growing(&mut h, 0.5);
    }
    assert!(
        h.net.sockets.borrow().asked.len() - before >= 3,
        "the mark is read in the live folder"
    );
    for entry in std::fs::read_dir(&h.d.state_dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_file() {
            assert!(
                !holds_secret(&std::fs::read(&path).unwrap()),
                "{}",
                path.display()
            );
        }
    }
}

/// A reader the platform does not give is not asked for every tick.
#[cfg(target_os = "linux")]
#[test]
fn a_refused_reader_is_not_asked_again_and_again() {
    let mut h = harness_with(false, T0, |s| choose(s, "apps", "on"));
    h.net.sockets.borrow_mut().refused = true;
    h.d.start();
    run_growing(&mut h, 60.0);
    assert_eq!(h.d.modules.apps.starts, 1);
    assert!(
        live_json(&h)["modules"]["apps"].is_object(),
        "the module is on"
    );
}
