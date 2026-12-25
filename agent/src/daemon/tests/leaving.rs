//! Leaving a service (2026-09-14) and the consent cutoff at enrolment
//! (security review S06), on the loop: the fake sink answers the leave, the
//! fake clock bounds the wait, and the uploads are the wire itself.

use super::*;

/// Rebuild the loop on the same state directory and fakes: a restart.
fn restart(h: &mut Harness, with_sink: bool) {
    let deps = Deps {
        clock: h.clock.clone(),
        net: h.net.clone(),
        prober: h.prober.clone(),
        sink: if with_sink {
            Some(h.sink.clone())
        } else {
            None
        },
        content: h.content.clone(),
        capacity: h.capacity.clone(),
        trace: h.trace.clone(),
        server_mode: h.d.server_mode,
        upload: h.upload.clone(),
        feed: None,
        notifier: h.notifier.clone(),
        sink_for: {
            let (moved, urls) = (h.moved.clone(), h.sink_urls.clone());
            Rc::new(move |url: &str| -> Arc<dyn crate::deps::Sink> {
                urls.borrow_mut().push(url.to_string());
                moved.clone()
            })
        },
    };
    h.d = Daemon::with_deps(
        AgentConfig::default(),
        h._dir.path(),
        Arc::new(AtomicBool::new(true)),
        deps,
        h.shared.clone(),
    )
    .unwrap();
    h.d.start();
}

/// Enrol the way `hopsense-agent enrol` and the tray's dialog do, at this
/// moment on the fake clock, with a sink that says yes. Returns the moment.
fn enrol_now(h: &Harness, device_id: &str) -> i64 {
    let at = h.now() as i64;
    crate::enrol::perform_with(h._dir.path(), "http://127.0.0.1:1", at, |_, _, _| {
        Ok(hopsense_core::wire::EnrolResponse {
            protocol_version: hopsense_core::PROTOCOL_VERSION,
            device_id: device_id.into(),
            tenant: hopsense_core::wire::Tenant {
                name: "Second ISP".into(),
                badge: String::new(),
            },
            dashboard_url: None,
            probe_config: ProbeConfig::default(),
            upload: Default::default(),
            spec_version: None,
        })
    })
    .unwrap();
    at
}

fn ts_of(line: &str) -> i64 {
    serde_json::from_str::<serde_json::Value>(line).unwrap()["ts"]
        .as_i64()
        .unwrap()
}

/// Every line the sink received for `device_id`.
fn lines_for(h: &Harness, device_id: &str) -> Vec<String> {
    h.sink
        .requests()
        .into_iter()
        .filter(|r| r.device_id == device_id)
        .flat_map(|r| r.lines)
        .collect()
}

/// S06, asserted on the wire: nothing starting before `from` went. Every
/// record, including a minute stamped `T` for `[T, T + 60)`, begins at `ts`.
fn assert_nothing_from_before(lines: &[String], from: i64) {
    for l in lines {
        let ts = ts_of(l);
        assert!(ts >= from, "a record starting before {from}: {l}");
    }
}

fn left_folders(h: &Harness) -> Vec<String> {
    std::fs::read_dir(h._dir.path().join("left"))
        .map(|rd| {
            rd.flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default()
}

fn outcome(h: &Harness) -> hopsense_core::leave::Outcome {
    hopsense_core::leave::read_outcome(h._dir.path()).expect("a leave result")
}

/// The running agent's lock, as `main::run` holds it.
fn hold_lock(dir: &Path) -> fd_lock::RwLock<std::fs::File> {
    let lock_file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(dir.join("agent.lock"))
        .unwrap();
    fd_lock::RwLock::new(lock_file)
}

#[test]
fn leaving_from_the_tray_tells_the_sink_then_leaves_and_measures_on_unenrolled() {
    let mut h = harness(true);
    h.run_for(125.0, replies);
    assert!(!h.uploaded_lines().is_empty(), "uploading while enrolled");
    // What the enrolment and its uploads left behind, and a backlog the sink
    // never received.
    for key in crate::leave::ENROLMENT_META {
        h.d.store.meta_set(key, "from the old enrolment").unwrap();
    }
    h.d.store
        .queue_push(TS, r#"{"type":"minute","ts":999999990}"#)
        .unwrap();
    let rows = h.rows();
    let old_key = h.d.identity.public_key_str();
    let old_salt = h.d.identity.salt;
    let uploads = h.sink.calls();

    h.shared.request_leave();
    assert!(h.shared.snapshot().leaving, "the item greys on the click");
    h.run_for(0.5, replies);

    assert_eq!(h.sink.leave_calls(), ["d_test"], "the sink is told first");
    assert!(!h.d.identity.enrolled());
    assert_ne!(h.d.identity.public_key_str(), old_key, "a fresh key");
    assert_ne!(h.d.identity.salt, old_salt, "and a fresh salt");
    assert!(h.d.deps.sink.is_none(), "nowhere to upload");
    assert_eq!(h.d.store.queue_len().unwrap(), 0, "the backlog is gone");
    for key in crate::leave::ENROLMENT_META {
        assert_eq!(h.d.store.meta_get(key).unwrap(), None, "{key}");
    }
    assert_eq!(h.rows(), rows, "the local history is kept");
    assert_eq!(
        h.d.probe_config,
        unenrolled_probe_config(&AgentConfig::default())
    );
    let folders = left_folders(&h);
    assert_eq!(folders.len(), 1);
    assert!(folders[0].starts_with("d_test-"), "{folders:?}");
    let record: hopsense_core::leave::LeftRecord = serde_json::from_slice(
        &std::fs::read(
            h._dir
                .path()
                .join("left")
                .join(&folders[0])
                .join("left.json"),
        )
        .unwrap(),
    )
    .unwrap();
    assert!(record.sink_confirmed);

    let o = outcome(&h);
    assert_eq!(o.state, hopsense_core::leave::State::Left);
    assert_eq!(o.answer, Some(hopsense_core::leave::SinkAnswer::Confirmed));
    let notice = h.shared.take_leave_notice().expect("the tray is told");
    assert!(notice.message.contains("confirmed"), "{}", notice.message);
    assert!(h.shared.take_leave_notice().is_none(), "once");
    let snap = h.shared.snapshot();
    assert!(
        !snap.enrolled && !snap.leaving,
        "published on the same tick"
    );
    assert_eq!(snap.tenant, None);
    assert_eq!(snap.dashboard_url, None);
    assert!(!h.shared.control().leave, "the request was taken");

    // It goes on measuring, and uploads nothing to anyone; unenrolled minutes
    // stay out of the upload queue (2026-12-05).
    h.run_for(125.0, replies);
    assert!(h.rows() > rows);
    assert_eq!(h.sink.calls(), uploads);
    assert!(
        h.d.store
            .queue_peek(100)
            .unwrap()
            .iter()
            .all(|(_, l)| !l.contains("\"type\":\"minute\""))
    );
    // And a second leave has nothing to leave.
    h.shared.request_leave();
    h.run_for(0.5, replies);
    assert_eq!(h.sink.leave_calls().len(), 1);
    assert_eq!(
        h.shared.take_leave_notice().unwrap().state,
        hopsense_core::leave::State::NotEnrolled
    );
}

#[test]
fn a_sink_that_no_longer_knows_the_device_does_not_keep_it_enrolled() {
    for (answer, expected, confirmed) in [
        (
            WireError::SignatureInvalid,
            hopsense_core::leave::SinkAnswer::NotRecognised,
            false,
        ),
        (
            WireError::Revoked,
            hopsense_core::leave::SinkAnswer::AlreadyStopped,
            true,
        ),
    ] {
        let mut h = harness(true);
        h.run_for(5.0, replies);
        h.sink.push_leave_answer(Err(answer));
        h.shared.request_leave();
        h.run_for(0.5, replies);
        assert!(!h.d.identity.enrolled());
        assert_eq!(outcome(&h).answer, Some(expected));
        let folder = h._dir.path().join("left").join(&left_folders(&h)[0]);
        let record: hopsense_core::leave::LeftRecord =
            serde_json::from_slice(&std::fs::read(folder.join("left.json")).unwrap()).unwrap();
        assert_eq!(record.sink_confirmed, confirmed);
    }
}

/// The sink is down, or hangs. Uploads wait while it is being asked, the
/// wait is bounded, and the computer leaves anyway; an ingest answer that
/// arrives afterwards writes nothing back into the store.
#[test]
fn an_unreachable_sink_is_waited_for_a_bounded_time_and_the_computer_leaves() {
    let mut h = harness(true);
    h.run_for(5.0, replies);
    h.upload.defer();
    h.d.store
        .queue_push(TS, r#"{"type":"event","ts":999999990}"#)
        .unwrap();
    // An upload out on the wire when the leave is asked for.
    h.d.last_upload_try = 0.0;
    h.run_for(0.5, replies);
    assert_eq!(h.upload.pending(), 1, "an upload in flight");

    hopsense_core::leave::write_request(h._dir.path(), "cli", h.now() as i64).unwrap();
    h.run_for(LEAVE_POLL_S + 0.5, replies);
    assert_eq!(h.upload.pending(), 2, "the leave is out, off the loop");
    assert!(
        h.d.identity.enrolled(),
        "not until the sink answers or the wait ends"
    );
    assert!(h.shared.snapshot().leaving);
    let waiting = outcome(&h);
    assert_eq!(waiting.state, hopsense_core::leave::State::Leaving);
    assert!(!waiting.id.is_empty());
    h.d.last_upload_try = 0.0;
    h.run_for(5.0, replies);
    assert_eq!(h.upload.pending(), 2, "no upload starts while leaving");

    h.run_for(LEAVE_WAIT_MAX_S, replies);
    assert!(!h.d.identity.enrolled(), "left without an answer");
    let o = outcome(&h);
    assert_eq!(o.id, waiting.id, "the requester's own answer");
    assert_eq!(o.answer, Some(hopsense_core::leave::SinkAnswer::Unreached));
    assert!(
        o.message.contains("still lists this computer"),
        "{}",
        o.message
    );
    // The answers come in late, to nobody.
    h.sink.push(Ok(FakeSink::accepted(1)));
    assert!(h.upload.run_pending());
    assert!(h.upload.run_pending());
    h.upload.resume();
    h.run_for(1.0, replies);
    assert_eq!(h.d.store.meta_get(META_LAST_UPLOAD).unwrap(), None);
    assert!(!h.d.identity.enrolled());

    // A sink that refuses the connection outright is the same leave.
    let mut n = harness(true);
    n.run_for(5.0, replies);
    n.sink
        .push_leave_answer(Err(WireError::Network("connection refused".into())));
    n.shared.request_leave();
    n.run_for(0.5, replies);
    assert!(!n.d.identity.enrolled());
    let o = outcome(&n);
    assert!(o.message.contains("connection refused"), "{}", o.message);
}

/// The CLI and the panel ask with a file. The loop looks for it with a
/// stat on a slow cadence, honours a fresh one, and discards a stale one
/// without leaving.
#[test]
fn a_leave_request_file_is_honoured_and_a_stale_one_is_not() {
    let mut h = harness(true);
    h.run_for(5.0, replies);
    hopsense_core::leave::write_request(h._dir.path(), "panel", h.now() as i64 - 600).unwrap();
    h.run_for(LEAVE_POLL_S + 0.5, replies);
    assert!(
        h.d.identity.enrolled(),
        "a request ten minutes old is not honoured"
    );
    assert!(
        hopsense_core::leave::pending(h._dir.path()).is_none(),
        "and is removed"
    );
    assert!(h.sink.leave_calls().is_empty());

    let req = hopsense_core::leave::write_request(h._dir.path(), "panel", h.now() as i64).unwrap();
    h.run_for(LEAVE_POLL_S + 0.5, replies);
    assert!(!h.d.identity.enrolled());
    let o = outcome(&h);
    assert_eq!(o.id, req.id);
    assert_eq!(o.state, hopsense_core::leave::State::Left);
    assert!(
        h.shared.take_leave_notice().is_none(),
        "the tray did not ask, so the tray is not the one told"
    );

    // Unenrolled, a request is answered rather than left to time out.
    let again = hopsense_core::leave::write_request(h._dir.path(), "cli", h.now() as i64).unwrap();
    h.run_for(LEAVE_POLL_S + 0.5, replies);
    let o = outcome(&h);
    assert_eq!(o.id, again.id);
    assert_eq!(o.state, hopsense_core::leave::State::NotEnrolled);
}

/// Leave one service, measure for a while, enrol with another: the new one
/// receives nothing measured before its own enrolment, under either key.
#[test]
fn a_later_enrolment_uploads_nothing_from_before_it() {
    let mut h = harness(true);
    h.run_for(125.0, replies);
    h.shared.request_leave();
    h.run_for(0.5, replies);
    assert!(!h.d.identity.enrolled());
    let old_lines = h.uploaded_lines();
    // Five minutes unenrolled, with a content check in them. Minutes stay out
    // of the upload queue while unenrolled; also seed a pre-enrolment queued
    // record so S06's queue cut stays exercised.
    let rows_before = h.rows();
    h.run_for(300.0, replies);
    assert!(h.rows() >= rows_before + 5);
    assert!(
        h.d.store
            .queue_peek(100)
            .unwrap()
            .iter()
            .all(|(_, l)| !l.contains("\"type\":\"minute\""))
    );
    let pre_ts = h.now() as i64 - 60;
    h.d.store
        .queue_push(
            pre_ts,
            &format!(r#"{{"type":"event","kind":"info","ts":{pre_ts}}}"#),
        )
        .unwrap();

    h.d.deps.sink = Some(h.sink.clone());
    let from = enrol_now(&h, "d_second");
    h.shared.request_identity_reload();
    h.run_for(0.5, replies);
    assert_eq!(h.d.identity.device_id.as_deref(), Some("d_second"));
    h.run_for(300.0, replies);

    let new_lines = lines_for(&h, "d_second");
    assert!(
        new_lines.iter().any(|l| l.contains("\"type\":\"minute\"")),
        "the new enrolment does upload"
    );
    assert_nothing_from_before(&new_lines, from);
    for l in &old_lines {
        assert!(
            !new_lines.contains(l),
            "an old line reached the new enrolment: {l}"
        );
    }
    assert!(
        h.rows() >= 11,
        "the history holds every minute, before and after: {}",
        h.rows()
    );
}

/// A service that named another address as its own, and whose move had not
/// happened yet when the computer left, is not followed afterwards: the
/// next enrolment's batches go to the service it enrolled with and nowhere
/// else. The pending move used to outlive the leave, so the first batch of
/// the next enrolment was sent to the address the old service had named.
#[test]
fn a_move_the_old_service_asked_for_is_forgotten_on_leaving() {
    let mut h = harness(true);
    h.run_for(125.0, replies);
    let now = h.now();
    h.d.note_sink_url(Some("https://new.example"), now);
    assert!(h.d.sink_move.is_some(), "a move is pending");
    h.shared.request_leave();
    h.run_for(0.5, replies);
    assert!(!h.d.identity.enrolled());
    assert_eq!(h.d.sink_move, None, "it was the old service's");

    h.d.deps.sink = Some(h.sink.clone());
    enrol_now(&h, "d_second");
    h.shared.request_identity_reload();
    h.run_for(125.0, replies);
    assert!(
        lines_for(&h, "d_second")
            .iter()
            .any(|l| l.contains("\"type\":\"minute\"")),
        "the new enrolment uploads to its own service"
    );
    assert_eq!(
        (h.moved.calls(), h.sink_urls.borrow().len()),
        (0, 0),
        "and nothing went to the address the old one named: {:?}",
        h.sink_urls.borrow()
    );
}

/// S06: a computer that measured before it was enrolled uploads only what
/// it measured from the enrolment on, when the running loop finds the
/// enrolment by itself (another process enrolled it, IDENTITY_POLL_S).
#[test]
fn a_first_enrolment_found_by_the_running_loop_uploads_only_from_the_enrolment_on() {
    let mut h = harness(false);
    h.run_for(345.0, replies);
    let rows_before = h.rows();
    assert!(
        rows_before >= 5,
        "an unenrolled loop keeps local minutes: {rows_before}"
    );
    assert!(
        h.d.store
            .queue_peek(100)
            .unwrap()
            .iter()
            .all(|(_, l)| !l.contains("\"type\":\"minute\"")),
        "unenrolled minutes are not queued"
    );
    // Keep S06's cutoff path exercised even when minutes skip the queue.
    let pre_ts = h.now() as i64 - 60;
    h.d.store
        .queue_push(
            pre_ts,
            &format!(r#"{{"type":"event","kind":"info","ts":{pre_ts}}}"#),
        )
        .unwrap();

    h.d.deps.sink = Some(h.sink.clone());
    let from = enrol_now(&h, "d_first");
    assert_eq!(
        h.d.store.meta_get(META_UPLOAD_FROM).unwrap(),
        Some(from.to_string()),
        "the cutoff is recorded where a restart reads it"
    );
    // The loop keeps flushing minutes measured before the enrolment until it
    // notices it: exactly what a loop in another process does.
    h.run_for(IDENTITY_POLL_S + 1.0, replies);
    assert!(h.d.identity.enrolled(), "found by the poll");
    h.run_for(240.0, replies);

    let lines = lines_for(&h, "d_first");
    assert!(lines.iter().any(|l| l.contains("\"type\":\"minute\"")));
    assert_nothing_from_before(&lines, from);
    assert!(
        h.rows() >= rows_before + 4,
        "and the history keeps everything"
    );
}

/// The same, for an enrolment made while no loop was running, and a queue
/// line from before it that appears afterwards: a restart reads the cutoff
/// and holds it back too.
#[test]
fn a_restart_after_enrolling_does_not_upload_what_was_measured_before() {
    let mut h = harness(false);
    h.run_for(300.0, replies);
    let rows_before = h.rows();
    let from = enrol_now(&h, "d_first");
    assert_eq!(h.d.store.queue_len().unwrap(), 0, "enrolment cut the queue");
    // A record from before the enrolment that lands afterwards: an old
    // loop's last flush.
    h.d.store
        .queue_push(
            from - 30,
            &format!(r#"{{"type":"event","kind":"info","ts":{}}}"#, from - 30),
        )
        .unwrap();
    h.clock.advance(1.0);
    restart(&mut h, true);
    assert_eq!(h.d.upload_from, Some(from));
    h.run_for(180.0, replies);
    let lines = lines_for(&h, "d_first");
    assert!(!lines.is_empty());
    assert_nothing_from_before(&lines, from);
    assert!(!lines.iter().any(|l| l.contains("\"kind\":\"info\"")));
    assert!(h.rows() > rows_before);
}

/// The tray's dialog enrols in this process and asks at once.
#[test]
fn a_first_enrolment_from_the_tray_uploads_only_from_the_enrolment_on() {
    let mut h = harness(false);
    h.run_for(200.0, replies);
    h.d.deps.sink = Some(h.sink.clone());
    let from = enrol_now(&h, "d_tray");
    h.shared.request_identity_reload();
    h.run_for(0.5, replies);
    assert!(h.d.identity.enrolled());
    h.run_for(180.0, replies);
    let lines = lines_for(&h, "d_tray");
    assert!(!lines.is_empty());
    assert_nothing_from_before(&lines, from);
}

/// An enrolment from before the cutoff existed has no cutoff, and its queue
/// goes as it always did: nothing is withheld from a device that consented
/// under an older agent.
#[test]
fn an_enrolment_without_a_recorded_cutoff_uploads_its_queue_as_before() {
    let mut h = harness_with(true, T0, |s| {
        s.queue_push(TS - 3000, "old").unwrap();
    });
    h.d.start();
    assert_eq!(h.d.upload_from, None);
    h.run_for(0.5, replies);
    assert_eq!(h.uploaded_lines(), ["old"]);
}

/// `hopsense-agent unenrol` while the loop runs: the lock is held, so it
/// writes a request and waits; the loop, ticking on the fake clock while the
/// CLI waits, takes it, tells the sink, leaves, and writes the answer the
/// CLI prints.
#[test]
fn the_cli_asks_a_running_loop_and_prints_its_answer() {
    let mut h = harness(true);
    h.run_for(5.0, replies);
    let dir = h._dir.path().to_path_buf();
    let mut lock = hold_lock(&dir);
    let _held = lock.try_write().unwrap();

    let clock = h.clock.clone();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut input = std::io::Cursor::new(Vec::new());
    let code = crate::leave::cli::unenrol(
        &dir,
        true,
        "HopSense",
        &mut crate::leave::cli::Console {
            interactive: false,
            input: &mut input,
            out: &mut out,
            err: &mut err,
        },
        &mut crate::leave::cli::World {
            now: &mut || clock.now(),
            sleep: &mut |d| h.run_for(d.as_secs_f64().max(TICK_S), replies),
            direct: &mut |_, _| panic!("a running loop's files were touched from outside"),
        },
    );
    let (out, err) = (
        String::from_utf8(out).unwrap(),
        String::from_utf8(err).unwrap(),
    );
    assert_eq!(code, 0, "{out}\n{err}");
    assert!(out.contains("is running; asking it to leave"), "{out}");
    assert!(out.contains("Left"), "{out}");
    assert!(out.contains("set aside in"), "{out}");
    assert_eq!(h.sink.leave_calls(), ["d_test"]);
    assert!(!h.d.identity.enrolled());
}

/// A loop that never takes the request (hung, or an older agent that does
/// not know the file): the CLI withdraws it and says nothing changed, and
/// no later start of the agent finds it.
#[test]
fn the_cli_withdraws_a_request_nobody_takes() {
    let h = harness(true);
    let dir = h._dir.path().to_path_buf();
    let mut lock = hold_lock(&dir);
    let _held = lock.try_write().unwrap();
    let clock = h.clock.clone();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut input = std::io::Cursor::new(Vec::new());
    let code = crate::leave::cli::unenrol(
        &dir,
        true,
        "HopSense",
        &mut crate::leave::cli::Console {
            interactive: false,
            input: &mut input,
            out: &mut out,
            err: &mut err,
        },
        &mut crate::leave::cli::World {
            now: &mut || clock.now(),
            sleep: &mut |d| clock.advance(d.as_secs_f64()),
            direct: &mut |_, _| panic!("touched a running loop's files"),
        },
    );
    let err = String::from_utf8(err).unwrap();
    assert_eq!(code, 1);
    assert!(err.contains("nothing was changed"), "{err}");
    assert!(hopsense_core::leave::pending(&dir).is_none(), "withdrawn");
    assert!(Identity::load(&dir).unwrap().unwrap().enrolled());
}

// ------------------------------------------------- removed by the sink

const SILENT_NOTE: &str =
    "Removed from Example ISP after a long time without contact. Connect it again with a new code.";

fn removed(reason: Option<&str>) -> WireError {
    WireError::Removed {
        reason: reason.map(str::to_string),
    }
}

/// An enrolled computer with a provider's name and a backlog, uploading.
fn enrolled_with_backlog() -> Harness {
    let mut h = harness_with(true, T0, |s| {
        s.meta_set(META_TENANT, "Example ISP").unwrap();
        s.queue_push(TS, "x").unwrap();
    });
    h.d.start();
    h
}

fn live_file(h: &Harness) -> crate::live::Live {
    serde_json::from_str(&std::fs::read_to_string(h._dir.path().join("live.json")).unwrap())
        .unwrap()
}

/// The sink deleted this computer (2026-10-09). Before, it answered `401`
/// to every upload and the agent asked again every hour, forever, saying
/// nothing. Now the computer leaves exactly as a completed leave does, and
/// says why.
#[test]
fn a_computer_the_sink_removed_leaves_as_a_leave_does_and_stops_uploading() {
    let mut h = enrolled_with_backlog();
    let old_key = h.d.identity.public_key_str();
    let old_salt = h.d.identity.salt;
    let rows = h.rows();
    h.sink.push(Err(removed(Some("silent"))));
    // The answer is read after this tick's snapshot went out; the next
    // one carries it.
    h.run_for(1.0, replies);
    assert_eq!(h.sink.calls(), 1);

    // The state a leave leaves.
    assert!(!h.d.identity.enrolled(), "the enrolment is dropped");
    assert_ne!(h.d.identity.public_key_str(), old_key, "a fresh key");
    assert_ne!(h.d.identity.salt, old_salt, "and a fresh salt");
    assert!(h.d.deps.sink.is_none(), "nowhere to upload");
    assert_eq!(h.d.store.queue_len().unwrap(), 0, "the backlog is gone");
    for key in crate::leave::ENROLMENT_META {
        assert_eq!(h.d.store.meta_get(key).unwrap(), None, "{key}");
    }
    assert_eq!(
        h.d.probe_config,
        unenrolled_probe_config(&AgentConfig::default())
    );
    let folders = left_folders(&h);
    assert_eq!(folders.len(), 1);
    assert!(folders[0].starts_with("d_test-"), "{folders:?}");
    let record: hopsense_core::leave::LeftRecord = serde_json::from_slice(
        &std::fs::read(
            h._dir
                .path()
                .join("left")
                .join(&folders[0])
                .join("left.json"),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(
        record.answer,
        hopsense_core::leave::SinkAnswer::Removed(hopsense_core::leave::RemovalReason::Silent)
    );
    assert!(record.sink_confirmed);
    let o = outcome(&h);
    assert_eq!(o.state, hopsense_core::leave::State::Left);
    assert_eq!(o.id, "", "nobody asked");
    assert_eq!(o.message, SILENT_NOTE);
    assert!(
        h.shared.take_leave_notice().is_none(),
        "no leave dialog for a leave nobody asked for"
    );
    assert!(
        h.sink.leave_calls().is_empty(),
        "the sink is not asked again"
    );

    // Published to the tray, and in live.json for the panel.
    let snap = h.shared.snapshot();
    assert!(!snap.enrolled);
    assert_eq!(
        snap.removed.as_ref().map(|r| r.note()).as_deref(),
        Some(SILENT_NOTE)
    );
    assert_eq!(
        crate::tray::verdict::verdict_short(&snap),
        "Removed from service"
    );
    h.run_for(2.5, replies);
    let live = live_file(&h);
    assert!(!live.upload.enrolled);
    assert_eq!(
        live.upload.removed.as_ref().map(|r| r.note()).as_deref(),
        Some(SILENT_NOTE)
    );
    assert!(
        live.tray.tooltip.contains(SILENT_NOTE),
        "{}",
        live.tray.tooltip
    );

    // Measuring goes on, locally; nothing goes to anyone.
    h.run_for(180.0, replies);
    assert_eq!(h.sink.calls(), 1, "no further uploads after a removal");
    assert!(h.rows() > rows, "minute rows still land locally");
    assert_eq!(h.d.state(), "ok");
}

/// The note is the one explanation the person gets, so it outlives a
/// restart; and a removal with no reason is said as a plain one.
#[test]
fn the_removal_is_still_said_after_a_restart() {
    let mut h = enrolled_with_backlog();
    h.sink.push(Err(removed(None)));
    h.run_for(1.0, replies);
    assert!(!h.d.identity.enrolled());
    let plain = "Removed from Example ISP. Connect it again with a new code.";
    assert_eq!(
        h.shared.snapshot().removed.map(|r| r.note()).as_deref(),
        Some(plain)
    );

    h.clock.advance(60.0);
    restart(&mut h, false);
    assert_eq!(
        h.d.removed.as_ref().map(|r| r.note()).as_deref(),
        Some(plain)
    );
    h.run_for(2.5, replies);
    assert_eq!(
        h.shared.snapshot().removed.map(|r| r.note()).as_deref(),
        Some(plain)
    );
    assert_eq!(
        live_file(&h).upload.removed.map(|r| r.note()).as_deref(),
        Some(plain)
    );
}

/// Connecting it again with a new code is the way back, and the note goes
/// with it: from the running loop that finds the enrolment, and from a
/// loop that starts after one made while it was not running.
#[test]
fn a_later_enrolment_clears_the_removal() {
    let mut h = enrolled_with_backlog();
    h.sink.push(Err(removed(Some("owner"))));
    h.run_for(1.0, replies);
    assert!(h.shared.snapshot().removed.is_some());
    assert!(h.d.store.meta_get(META_REMOVED).unwrap().is_some());

    h.d.deps.sink = Some(h.sink.clone());
    enrol_now(&h, "d_again");
    h.shared.request_identity_reload();
    h.run_for(2.5, replies);
    assert_eq!(h.d.identity.device_id.as_deref(), Some("d_again"));
    assert_eq!(h.d.removed, None);
    assert_eq!(h.d.store.meta_get(META_REMOVED).unwrap(), None);
    assert_eq!(h.shared.snapshot().removed, None);
    let live = live_file(&h);
    assert!(live.upload.removed.is_none());
    assert!(
        !live.tray.tooltip.contains("Removed"),
        "{}",
        live.tray.tooltip
    );
    h.run_for(120.0, replies);
    assert!(
        lines_for(&h, "d_again")
            .iter()
            .any(|l| l.contains("\"type\":\"minute\"")),
        "and the new enrolment uploads its first post-enrolment minute"
    );

    // Enrolled while no loop ran: the next start finds the enrolment and
    // forgets the removal it had kept.
    let mut n = enrolled_with_backlog();
    n.sink.push(Err(removed(Some("operator"))));
    n.run_for(1.0, replies);
    assert!(n.d.store.meta_get(META_REMOVED).unwrap().is_some());
    enrol_now(&n, "d_offline");
    restart(&mut n, true);
    assert!(n.d.identity.enrolled());
    assert_eq!(n.d.removed, None);
    assert_eq!(n.d.store.meta_get(META_REMOVED).unwrap(), None);
    n.run_for(2.5, replies);
    assert_eq!(n.shared.snapshot().removed, None);
}

/// A person who asked to leave a sink that had already removed this
/// computer is answered by the leave, which left: no second explanation
/// is kept for a removal they asked for.
#[test]
fn a_leave_answered_device_removed_is_a_leave() {
    let mut h = harness(true);
    h.run_for(5.0, replies);
    h.sink.push_leave_answer(Err(removed(Some("silent"))));
    h.shared.request_leave();
    h.run_for(0.5, replies);
    assert!(!h.d.identity.enrolled());
    let o = outcome(&h);
    assert_eq!(o.state, hopsense_core::leave::State::Left);
    assert_eq!(
        o.answer,
        Some(hopsense_core::leave::SinkAnswer::Removed(
            hopsense_core::leave::RemovalReason::Silent
        ))
    );
    assert!(
        o.message.contains("had already removed this computer"),
        "{}",
        o.message
    );
    let notice = h
        .shared
        .take_leave_notice()
        .expect("the tray asked, so it is told");
    assert_eq!(notice.message, o.message);
    assert_eq!(h.d.removed, None);
    assert_eq!(h.shared.snapshot().removed, None);
    assert_eq!(h.d.store.meta_get(META_REMOVED).unwrap(), None);
}

/// An upload out when a leave is asked for comes back `410
/// device_removed` before the leave's own answer: the requester is
/// answered with it, rather than with "not enrolled" a moment later.
#[test]
fn a_removal_arriving_while_leaving_answers_the_leave() {
    let mut h = harness(true);
    h.run_for(5.0, replies);
    h.upload.defer();
    h.d.store
        .queue_push(TS, r#"{"type":"event","ts":999999990}"#)
        .unwrap();
    h.d.last_upload_try = 0.0;
    h.run_for(0.5, replies);
    assert_eq!(h.upload.pending(), 1, "an upload in flight");
    let req = hopsense_core::leave::write_request(h._dir.path(), "panel", h.now() as i64).unwrap();
    h.run_for(LEAVE_POLL_S + 0.5, replies);
    assert_eq!(h.upload.pending(), 2, "the leave is out too");

    h.sink.push(Err(removed(Some("operator"))));
    assert!(h.upload.run_pending(), "the upload answers first");
    h.run_for(0.5, replies);
    assert!(!h.d.identity.enrolled());
    let o = outcome(&h);
    assert_eq!(o.id, req.id, "the requester's own answer");
    assert_eq!(o.state, hopsense_core::leave::State::Left);
    assert_eq!(
        o.answer,
        Some(hopsense_core::leave::SinkAnswer::Removed(
            hopsense_core::leave::RemovalReason::Operator
        ))
    );
    assert!(!h.shared.snapshot().leaving);
    // The leave's own answer comes in late, to nobody.
    assert!(h.upload.run_pending());
    h.upload.resume();
    h.run_for(1.0, replies);
    assert_eq!(outcome(&h).id, req.id);
    assert_eq!(left_folders(&h).len(), 1, "one leave, not two");
}

/// The local half can fail (here: the old key cannot be set aside). The
/// computer is then still enrolled, nothing claims it was removed, and
/// the removed sink is not asked again every minute; once the disk lets
/// it, the next answer finishes the leave.
#[test]
fn a_removal_whose_local_half_fails_waits_an_hour_and_says_nothing_false() {
    let mut h = enrolled_with_backlog();
    // Where the old keys go is a file, so nothing can be set aside there.
    std::fs::write(h._dir.path().join("left"), b"in the way").unwrap();
    h.sink.push(Err(removed(Some("silent"))));
    h.run_for(1.0, replies);
    assert_eq!(h.sink.calls(), 1);
    assert!(h.d.identity.enrolled(), "the key is still in place");
    assert_eq!(h.d.removed, None, "no removal is claimed");
    assert_eq!(h.shared.snapshot().removed, None);
    assert_eq!(outcome(&h).state, hopsense_core::leave::State::Failed);
    assert!(
        h.d.last_upload_error
            .as_deref()
            .is_some_and(|e| e.contains("removed")),
        "{:?}",
        h.d.last_upload_error
    );
    assert!(h.d.upload_not_before >= h.now() + 3600.0 - 2.0);
    h.run_for(180.0, replies);
    assert_eq!(h.sink.calls(), 1, "not asked again every minute");

    std::fs::remove_file(h._dir.path().join("left")).unwrap();
    h.sink.push(Err(removed(Some("silent"))));
    // The hour, passed.
    h.d.upload_not_before = 0.0;
    h.run_for(1.0, replies);
    assert_eq!(h.sink.calls(), 2);
    assert!(!h.d.identity.enrolled());
    // The failed half had already forgotten the provider's name, as a
    // failed leave does, so the service is named by its host.
    let note = h.shared.snapshot().removed.map(|r| r.note()).unwrap();
    assert!(
        note.starts_with("Removed from 127.0.0.1:1 after a long time without contact."),
        "{note}"
    );
}
