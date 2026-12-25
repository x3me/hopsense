//! The loop across a wall clock set back: every timer keeps its cadence,
//! and what was open ends on the clock it was opened on
//! (design/unwatched-time.md).

use super::*;

/// Enrolled, on a phone's hotspot over Wi-Fi, measured for a minute and a
/// half, then the wall clock set back an hour: what a dual-boot laptop
/// whose hardware clock holds local time east of UTC does when NTP
/// corrects it after login, and what a resumed virtual machine does.
fn set_back_an_hour() -> (Harness, f64) {
    let mut h = harness_with(true, T0, |_| {});
    h.net.set_route("wlan0", "172.20.10.1", "aa:bb:cc:dd:ee:03");
    h.net.set_link(Some(wifi_link("02:00:00:00:00:01", 400.0)));
    h.d.start();
    h.run_for(90.0, replies);
    let before = h.now();
    h.clock.step_wall(-3600.0);
    (h, before)
}

#[test]
fn a_clock_set_back_does_not_stop_the_loop_taking_a_leave_request() {
    let (mut h, _) = set_back_an_hour();
    hopsense_core::leave::write_request(h._dir.path(), "panel", h.now() as i64).unwrap();
    h.run_for(LEAVE_POLL_S * 3.0, replies);
    assert!(
        hopsense_core::leave::pending(h._dir.path()).is_none(),
        "the request is taken"
    );
    assert!(!h.d.identity.enrolled(), "and the computer left");
}

#[test]
fn a_clock_set_back_does_not_stop_recent_json() {
    let (mut h, _) = set_back_an_hour();
    let path = h.d.state_dir.join("recent.json");
    let _ = std::fs::remove_file(&path);
    h.run_for(
        hopsense_core::recent::RECENT_UNWATCHED_EVERY_S + 1.0,
        replies,
    );
    assert!(path.exists(), "recent.json is written again");
}

#[test]
fn a_clock_set_back_does_not_stop_the_wifi_readings() {
    let (mut h, _) = set_back_an_hour();
    let calls = h.net.wifi_link_calls.get();
    h.net.set_link(Some(LinkInfo {
        rssi_dbm: Some(-71),
        ..wifi_link("02:00:00:00:00:01", 400.0)
    }));
    h.run_for(5.0, replies);
    assert!(
        h.net.wifi_link_calls.get() >= calls + 4,
        "about one reading a second: {} then {}",
        calls,
        h.net.wifi_link_calls.get()
    );
    assert_eq!(
        h.d.link_watch.latest.as_ref().and_then(|l| l.rssi_dbm),
        Some(-71),
        "the newest reading is the one after the step"
    );
}

#[test]
fn an_interval_open_across_a_clock_set_back_never_ends_before_it_began() {
    let (mut h, before) = set_back_an_hour();
    assert_eq!(tunnel_events(&h, "tether").len(), 1);
    h.run_for(30.0, replies);
    // Off the hotspot: whatever is open now closes on the new clock.
    h.net.set_route("wlan0", "192.168.1.1", "aa:bb:cc:dd:ee:01");
    h.run_for(5.0, replies);
    let events = tunnel_events(&h, "tether");
    assert!(!events.is_empty());
    for e in &events {
        let end = e.ended_ts.expect("every tether interval is closed");
        assert!(end >= e.ts, "ends before it began: {e:?}");
    }
    let first = events.iter().min_by_key(|e| e.id).unwrap();
    assert!(
        first.ended_ts.is_some_and(|t| t as f64 <= before + 0.5),
        "the one open at the step ends where watching on the old clock did: \
         {first:?} ({before})"
    );
}

#[test]
fn a_clock_set_back_does_not_stop_an_unenrolled_loop_finding_its_enrolment() {
    let mut h = harness(false);
    h.run_for(30.0, replies);
    h.clock.step_wall(-3600.0);
    h.run_for(1.0, replies);
    let mut id = Identity::load_or_create(h._dir.path()).unwrap();
    id.set_enrolment("d_other", "http://127.0.0.1:1").unwrap();
    h.run_for(IDENTITY_POLL_S + 1.0, replies);
    assert!(h.d.identity.enrolled(), "found by the poll");
}

/// The scheduled speed check waits for a machine that has stayed awake and
/// gone quiet. Both waits were measured from a time on the old clock, so a
/// clock set back held every check for the hour.
#[test]
fn a_clock_set_back_does_not_hold_the_speed_check_for_the_step() {
    for busy_before in [false, true] {
        let mut h = harness(false);
        h.run_for(CONTENT_AFTER_NETWORK_CHANGE_S + 5.0, replies);
        assert_eq!(h.content.count(), 1, "the network's first check");
        h.away_for(away::AWAY_AFTER_S + 10.0);
        h.run_for(CONTENT_AWAKE_BEFORE_S + 5.0, replies);
        if busy_before {
            busy(&mut h, 5.0);
        }
        h.clock.step_wall(-3600.0);
        h.run_for(1.0, replies);
        h.d.content.last_test = h.now() - 3601.0;
        h.run_for(CONTENT_AWAKE_BEFORE_S + CONTENT_QUIET_S + 30.0, replies);
        assert_eq!(
            h.content.count(),
            2,
            "due after the step, and run (busy before it: {busy_before})"
        );
    }
}

/// A step forward keeps the schedule as it always has: the minute rows go
/// on a minute apart rather than one at once for the hour the clock jumped.
#[test]
fn a_clock_set_forward_keeps_the_minute_cadence() {
    let mut h = harness(false);
    // T0 = 1_000_040; first whole minute [1_000_080, 1_000_140) closes at T0 + 100 s.
    h.run_for(130.0, replies);
    let rows = h.rows();
    assert_eq!(rows, 1);
    // Half a minute past the last flush (1_000_170); stepping forward an hour
    // is a seam whose first whole wall-clock minute is [1_003_800, 1_003_860).
    h.clock.step_wall(3600.0);
    h.run_for(85.0, replies);
    assert_eq!(
        h.rows(),
        rows,
        "no row for the jumped hour or the partial minute after the step"
    );
    h.run_for(10.0, replies);
    assert_eq!(
        h.rows(),
        rows + 1,
        "first row after the step is the first whole minute"
    );
}

// --------------------------------------- every wall-clock time is carried

/// The loop's source, read as text: the test below holds the structs'
/// fields against `carry_across_step` and `NOT_CARRIED`.
const DAEMON_RS: &str = include_str!("../../daemon.rs");

/// The structs whose wall-clock times a step of the clock must carry.
const SCHEDULED: &[&str] = &[
    "Daemon",
    "ContentState",
    "SinkMove",
    "InflightConnect",
    "InflightSignIn",
    "InflightLeave",
    "InflightUpload",
];

/// The fields of `struct name` whose type holds an `f64`.
fn f64_fields(name: &str) -> Vec<String> {
    let open = DAEMON_RS
        .find(&format!("struct {name} {{\n"))
        .unwrap_or_else(|| panic!("struct {name} not found"));
    let body = &DAEMON_RS[open..];
    let body = &body[..body.find("\n}\n").expect("the struct's end")];
    body.lines()
        .skip(1)
        .filter_map(|l| {
            let l = l.trim();
            if l.starts_with("//") || l.starts_with('#') {
                return None;
            }
            let l = l
                .strip_prefix("pub(crate) ")
                .or_else(|| l.strip_prefix("pub "))
                .unwrap_or(l);
            let (field, ty) = l.split_once(':')?;
            ty.contains("f64").then(|| field.trim().to_string())
        })
        .collect()
}

/// The body of `name`'s `carry_across_step`.
fn carry_body(name: &str) -> &'static str {
    let head = format!("\nimpl {name} {{\n");
    let mut from = 0;
    while let Some(i) = DAEMON_RS[from..].find(&head) {
        let start = from + i + head.len();
        let block = &DAEMON_RS[start..];
        let block = &block[..block.find("\n}\n").expect("the impl's end")];
        if let Some(f) = block.find("fn carry_across_step(") {
            let body = &DAEMON_RS[start + f..];
            return &body[..body.find("\n    }\n").expect("the fn's end")];
        }
        from = start;
    }
    panic!("{name} has no carry_across_step");
}

fn names(body: &str, field: &str) -> bool {
    let pat = format!(".{field}");
    body.match_indices(&pat).any(|(i, _)| {
        !body[i + pat.len()..]
            .chars()
            .next()
            .is_some_and(|c| c.is_alphanumeric() || c == '_')
    })
}

/// A wall-clock time added to the loop's state and not to the step's
/// carry stops when the clock is set back, for as long as it was set back:
/// eight of them were carried and fourteen were not. Every `f64` field of
/// the scheduled structs is carried or listed with its reason, never both,
/// and the list names only fields that exist.
#[test]
fn every_wall_clock_time_the_loop_keeps_is_carried_across_a_step_or_says_why_not() {
    let mut missing = Vec::new();
    let mut both = Vec::new();
    for &name in SCHEDULED {
        let body = carry_body(name);
        for field in f64_fields(name) {
            let listed = NOT_CARRIED.iter().any(|&(s, f, _)| s == name && f == field);
            match (names(body, &field), listed) {
                (false, false) => missing.push(format!("{name}.{field}")),
                (true, true) => both.push(format!("{name}.{field}")),
                _ => {}
            }
        }
    }
    assert!(
        missing.is_empty(),
        "carry these in carry_across_step, or list them in NOT_CARRIED with the reason: \
         {missing:?}"
    );
    assert!(both.is_empty(), "carried and listed as not: {both:?}");
    for &(name, field, why) in NOT_CARRIED {
        assert!(
            f64_fields(name).iter().any(|f| f == field),
            "NOT_CARRIED names {name}.{field}, which holds no f64 now ({why})"
        );
        assert!(!why.is_empty());
    }
}
