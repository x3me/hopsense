//! Leaving the service this computer is enrolled with: one procedure,
//! whichever door it came through.
//!
//! Until 2026-09-14 a computer enrolled with one account could not move to
//! another: `enrol` refuses an enrolled computer, `identity.key` is minted
//! once and never replaced, and the sink accepts a key once. The only way
//! out was deleting the state folder, which also lost the local history.
//! The design, which this module is (decided 2026-09-14):
//!
//! 1. **Tell the old service first, then leave whatever it answers.** A
//!    stop the sink confirmed (or had already made) is the clean case; a
//!    sink that no longer knows the key is as good as one; a sink that
//!    cannot be reached in [`LEAVE_TIMEOUT_S`] does not keep anyone
//!    enrolled, but the person is told that the old account still lists
//!    this computer and where to remove it.
//! 2. **The key is set aside, not deleted** (`Identity::set_aside`), with a
//!    `left.json` beside it saying what it was enrolled with.
//! 3. **Nothing measured under the old enrolment reaches a later one**: the
//!    queue is emptied, and everything the enrolment wrote into the store
//!    ([`ENROLMENT_META`]) is forgotten, so the loop falls back to the
//!    unenrolled default pool.
//! 4. **The local history stays**, and the panel keeps showing it.
//!
//! Who does it: the measurement loop when one is running (it owns the store,
//! the queue and the identity it signs with), reached from the tray through
//! the shared control and from the CLI and the panel through
//! `hopsense_core::leave`'s request file; and this module directly, holding
//! the agent lock, when no loop is running ([`perform`]).
//!
//! [`LEAVE_TIMEOUT_S`]: hopsense_core::wire::LEAVE_TIMEOUT_S

use std::path::{Path, PathBuf};

use hopsense_core::identity::Identity;
use hopsense_core::leave::{self as files, LeftRecord, Outcome, RemovalReason, SinkAnswer, State};
use hopsense_core::platform;
use hopsense_core::store::Store;
use hopsense_core::wire::{Client, LEAVE_TIMEOUT_S, LeaveResponse, WireError, check_sink_url};

use crate::daemon::{self, AGENT_VERSION};

/// Everything an enrolment wrote into the store, or learnt from the sink it
/// enrolled with afterwards. Leaving deletes all of it, which is exactly
/// the state of a computer that never enrolled. What the machine learnt
/// about itself stays: when it was last alive, when it last ran a check.
pub const ENROLMENT_META: &[&str] = &[
    daemon::META_PROBE_CONFIG,
    daemon::META_PROBE_CONFIG_AGENT,
    daemon::META_UPLOAD_LIMITS,
    daemon::META_TENANT,
    daemon::META_BADGE,
    daemon::META_DASHBOARD_URL,
    crate::version::META_UPDATE,
    daemon::META_INCOMPATIBLE_VERSION,
    daemon::META_LAST_UPLOAD,
    daemon::META_LAST_UPLOAD_ERROR,
    daemon::META_UPLOAD_FAILURES,
    daemon::META_UPLOAD_FAILING_SINCE,
    daemon::META_UPLOAD_DROPPED,
    daemon::META_UPLOAD_FROM,
];

/// The whole of a leave's conversation with the sink may take this long:
/// the first attempt at [`LEAVE_TIMEOUT_S`], and one retry after a `429`'s
/// `Retry-After` when the wait and a useful second attempt still fit.
pub const LEAVE_BUDGET_S: u64 = 20;

/// Ask the sink to stop this device, within [`LEAVE_BUDGET_S`].
///
/// `attempt` makes one request with the timeout it is given; `sleep` and
/// `elapsed` are the real clock outside tests. A sink that is rate-limiting
/// this device is asked once more after the wait it named, if that wait
/// leaves at least a second for the answer; anything else is the answer.
pub fn ask_sink(
    attempt: &mut dyn FnMut(std::time::Duration) -> Result<LeaveResponse, WireError>,
    sleep: &mut dyn FnMut(std::time::Duration),
    elapsed: &mut dyn FnMut() -> std::time::Duration,
) -> Result<LeaveResponse, WireError> {
    use std::time::Duration;
    let budget = Duration::from_secs(LEAVE_BUDGET_S);
    let first = attempt(Duration::from_secs(LEAVE_TIMEOUT_S).min(budget));
    let Err(WireError::RateLimited { retry_after_s }) = first else {
        return first;
    };
    let wait = Duration::from_secs(retry_after_s);
    let spent = elapsed();
    let Some(left) = budget
        .checked_sub(spent)
        .and_then(|b| b.checked_sub(wait))
        .filter(|l| *l >= Duration::from_secs(1))
    else {
        return first;
    };
    sleep(wait);
    attempt(left.min(Duration::from_secs(LEAVE_TIMEOUT_S)))
}

/// [`ask_sink`] over HTTPS to `sink`, on the real clock.
pub fn ask_sink_over_https(
    sink: &str,
    identity: &Identity,
    device_id: &str,
) -> Result<LeaveResponse, WireError> {
    let started = std::time::Instant::now();
    ask_sink(
        &mut |timeout| {
            Client::with_timeout(
                sink,
                AGENT_VERSION,
                platform::os_name(),
                platform::arch(),
                timeout,
            )
            .leave(identity, device_id)
        },
        &mut std::thread::sleep,
        &mut || started.elapsed(),
    )
}

/// The sink's answer to `POST /v1/leave`, and what went wrong when it did
/// not give one.
pub fn answer_of(result: Result<LeaveResponse, WireError>) -> (SinkAnswer, Option<String>) {
    match result {
        Ok(LeaveResponse { left: true }) => (SinkAnswer::Confirmed, None),
        Ok(LeaveResponse { left: false }) => (
            SinkAnswer::Unreached,
            Some("the service answered without confirming it".into()),
        ),
        Err(WireError::Revoked) => (SinkAnswer::AlreadyStopped, None),
        // Deleted before this (2026-10-09): already gone, so a leave, with
        // the sink's reason kept beside the old key.
        Err(WireError::Removed { reason }) => (
            SinkAnswer::Removed(RemovalReason::from_wire(reason.as_deref())),
            None,
        ),
        // The sink answers an unknown device, a bad signature and a clock
        // outside its window the same way, on purpose. The words say "may".
        Err(WireError::SignatureInvalid) => (SinkAnswer::NotRecognised, None),
        Err(WireError::Network(why)) => (SinkAnswer::Unreached, Some(why)),
        Err(e) => (SinkAnswer::Unreached, Some(e.to_string())),
    }
}

/// A leave that happened.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Left {
    pub device_id: String,
    pub sink: String,
    pub tenant: Option<String>,
    pub answer: SinkAnswer,
    /// Why the sink could not be told, when it could not.
    pub why: Option<String>,
    /// Where the old key went.
    pub set_aside: PathBuf,
    pub at: i64,
    /// Records that were waiting to go to the old service.
    pub queue_dropped: usize,
}

/// Why a leave did not happen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Failure {
    NotEnrolled,
    /// The local half could not be done; the sink may already have been
    /// told, which the words say.
    Local(String),
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Failure::NotEnrolled => write!(
                f,
                "this computer is not enrolled with a service, so there is nothing to leave"
            ),
            Failure::Local(why) => write!(f, "{why}"),
        }
    }
}

impl Left {
    /// The service as a person knows it: the provider's name, else the host.
    pub fn service(&self) -> String {
        service_name(self.tenant.as_deref(), &self.sink)
    }

    /// What a person is told, one sentence a line. The CLI adds where the
    /// key went; the panel and the tray show these as they are.
    pub fn message(&self) -> String {
        let service = self.service();
        let host = crate::enrol::host_of(&self.sink);
        let said = match self.answer {
            SinkAnswer::Confirmed => {
                format!(
                    "{service} confirmed it has stopped receiving measurements from this computer."
                )
            }
            SinkAnswer::AlreadyStopped => {
                format!("{service} had already stopped receiving measurements from this computer.")
            }
            SinkAnswer::Removed(_) => format!("{service} had already removed this computer."),
            SinkAnswer::NotRecognised => format!(
                "{host} did not recognise this computer, so it may already have been removed. \
                 If the account still lists it, remove it there."
            ),
            SinkAnswer::Unreached => {
                let why = self
                    .why
                    .as_deref()
                    .map(|w| format!(" ({w})"))
                    .unwrap_or_default();
                format!(
                    "{host} could not be told{why}, so the account still lists this computer. \
                     Remove it there."
                )
            }
        };
        [
            format!("Left {service}."),
            said,
            "Local history stays on this computer; nothing from before is sent to any service."
                .into(),
            "To enrol again you need a new enrolment link or code.".into(),
        ]
        .join("\n")
    }

    /// The result file's record of this leave, for request `id`.
    pub fn outcome(&self, id: &str) -> Outcome {
        Outcome {
            id: id.into(),
            at: self.at,
            state: State::Left,
            sink: Some(self.sink.clone()),
            device_id: Some(self.device_id.clone()),
            answer: Some(self.answer),
            set_aside: Some(self.set_aside.display().to_string()),
            message: self.message(),
        }
    }
}

pub fn service_name(tenant: Option<&str>, sink: &str) -> String {
    match tenant.map(str::trim).filter(|t| !t.is_empty()) {
        Some(t) => t.to_string(),
        None => crate::enrol::host_of(sink),
    }
}

/// The result file's record of a leave that did not happen.
pub fn failed_outcome(id: &str, now: i64, failure: &Failure) -> Outcome {
    Outcome {
        id: id.into(),
        at: now,
        state: match failure {
            Failure::NotEnrolled => State::NotEnrolled,
            Failure::Local(_) => State::Failed,
        },
        sink: None,
        device_id: None,
        answer: None,
        set_aside: None,
        message: match failure {
            Failure::NotEnrolled => "This computer is not enrolled with a service.".into(),
            Failure::Local(why) => format!("Could not leave: {why}"),
        },
    }
}

/// The local half, once the sink has been asked: empty the queue, forget
/// what the enrolment wrote, set the key aside and say so beside it.
///
/// The queue goes first, so that whatever happens after it, nothing that
/// was waiting for the old service is still waiting. A failure to set the
/// key aside leaves the computer enrolled and says so; the S06 cutoff at
/// the next enrolment is the second guard on the queue either way.
pub fn leave_locally(
    state_dir: &Path,
    store: &Store,
    identity: &Identity,
    answer: SinkAnswer,
    why: Option<String>,
    now: i64,
) -> Result<Left, Failure> {
    let (Some(device_id), Some(sink)) = (identity.device_id.clone(), identity.sink_url.clone())
    else {
        return Err(Failure::NotEnrolled);
    };
    let told = if answer.stopped() {
        "The service was told"
    } else {
        "The service may not have been told"
    };
    let tenant = store
        .meta_get(daemon::META_TENANT)
        .ok()
        .flatten()
        .filter(|t| !t.is_empty());
    let queue_dropped = store.queue_clear().map_err(|e| {
        Failure::Local(format!(
            "{told}, but the upload queue could not be emptied ({e}); this computer is still enrolled"
        ))
    })?;
    for key in ENROLMENT_META {
        if let Err(e) = store.meta_delete(key) {
            return Err(Failure::Local(format!(
                "{told}, but the enrolment's settings could not be cleared ({e}); this computer is still enrolled"
            )));
        }
    }
    let set_aside = Identity::set_aside(state_dir, &device_id, now).map_err(|e| {
        Failure::Local(format!(
            "{told}, but the old key could not be set aside ({e}); this computer is still enrolled"
        ))
    })?;
    let record = LeftRecord {
        sink: sink.clone(),
        device_id: device_id.clone(),
        left_at: now,
        sink_confirmed: answer.stopped(),
        answer,
    };
    if let Err(e) = files::write_left_record(&set_aside, &record) {
        log::warn!("leave: left.json beside the old key: {e}");
    }
    log::info!(
        "left {} as {device_id}: sink {:?}{}; {queue_dropped} queued record(s) dropped; key set aside in {}",
        crate::enrol::host_of(&sink),
        answer,
        why.as_deref()
            .map(|w| format!(" ({w})"))
            .unwrap_or_default(),
        set_aside.display()
    );
    Ok(Left {
        device_id,
        sink,
        tenant,
        answer,
        why,
        set_aside,
        at: now,
        queue_dropped,
    })
}

/// Leave with no measurement loop running: the caller holds the agent lock.
pub fn perform(state_dir: &Path, now: i64) -> Result<Left, Failure> {
    perform_with(state_dir, now, |identity, device_id, sink| {
        ask_sink_over_https(sink, identity, device_id)
    })
}

/// [`perform`] with the request passed in, so a test can hand it any answer
/// a sink might give, or none.
pub(crate) fn perform_with(
    state_dir: &Path,
    now: i64,
    send: impl FnOnce(&Identity, &str, &str) -> Result<LeaveResponse, WireError>,
) -> Result<Left, Failure> {
    let identity = match Identity::load(state_dir) {
        Ok(Some(i)) if i.enrolled() => i,
        Ok(_) => return Err(Failure::NotEnrolled),
        Err(e) => return Err(Failure::Local(format!("identity: {e}"))),
    };
    let store = Store::open(&state_dir.join("history.db"))
        .map_err(|e| Failure::Local(format!("store: {e}")))?;
    let device_id = identity.device_id.clone().unwrap_or_default();
    let sink = identity.sink_url.clone().unwrap_or_default();
    // A stored address this agent would not talk to is not asked, and the
    // leave still happens: the person is told the service was not told.
    let (answer, why) = match check_sink_url(&sink) {
        Ok(_) => answer_of(send(&identity, &device_id, &sink)),
        Err(why) => (SinkAnswer::Unreached, Some(why)),
    };
    let result = leave_locally(state_dir, &store, &identity, answer, why, now);
    let outcome = match &result {
        Ok(left) => left.outcome(""),
        Err(f) => failed_outcome("", now, f),
    };
    if let Err(e) = files::write_outcome(state_dir, &outcome) {
        log::warn!("leave: {}: {e}", files::RESULT_FILE);
    }
    result
}

/// `hopsense-agent unenrol`.
pub mod cli {
    use std::io::{BufRead, Write};
    use std::path::Path;
    use std::time::Duration;

    use hopsense_core::identity::Identity;
    use hopsense_core::leave::{self as files, Outcome, State};
    use hopsense_core::store::Store;

    use super::{Failure, Left};
    use crate::daemon;

    /// How long the CLI waits for a running loop to take its request: the
    /// loop looks for one every `daemon::LEAVE_POLL_S`, so this is plenty
    /// and is still well inside `files::REQUEST_MAX_AGE_S`.
    pub const PICKUP_S: f64 = 30.0;
    /// And then for the loop to say how it went: the sink's timeout, and
    /// the loop's own bound over it, with room.
    pub const OUTCOME_S: f64 = 45.0;
    pub const POLL: Duration = Duration::from_millis(250);

    /// The terminal, as `unenrol` sees it.
    pub struct Console<'a> {
        /// Whether standard input is a terminal a person can answer at.
        pub interactive: bool,
        pub input: &'a mut dyn BufRead,
        pub out: &'a mut dyn Write,
        pub err: &'a mut dyn Write,
    }

    /// Everything outside the decision: the clock, the wait, and the leave
    /// itself when no loop is running.
    pub struct World<'a> {
        pub now: &'a mut dyn FnMut() -> f64,
        pub sleep: &'a mut dyn FnMut(Duration),
        pub direct: &'a mut dyn FnMut(&Path, i64) -> Result<Left, Failure>,
    }

    /// The identity this computer is enrolled with, and the service as a
    /// person knows it (the provider's name, else the host); `None` when it
    /// is not enrolled. `uninstall` asks the same question before it offers
    /// to leave.
    pub fn enrolment(state_dir: &Path) -> std::io::Result<Option<(Identity, String)>> {
        let identity = match Identity::load(state_dir)? {
            Some(i) if i.enrolled() => i,
            _ => return Ok(None),
        };
        let sink = identity.sink_url.clone().unwrap_or_default();
        let tenant = Store::open(&state_dir.join("history.db"))
            .ok()
            .and_then(|s| s.meta_get(daemon::META_TENANT).ok().flatten());
        let service = super::service_name(tenant.as_deref(), &sink);
        Ok(Some((identity, service)))
    }

    /// Returns the process's exit code: 0 left, 1 did not (or could not
    /// tell), 2 refused to proceed without confirmation, 3 not enrolled.
    pub fn unenrol(
        state_dir: &Path,
        yes: bool,
        brand: &str,
        console: &mut Console<'_>,
        world: &mut World<'_>,
    ) -> i32 {
        let (identity, service) = match enrolment(state_dir) {
            Ok(Some(e)) => e,
            Ok(None) => {
                let _ = writeln!(console.err, "{}", Failure::NotEnrolled);
                return 3;
            }
            Err(e) => {
                let _ = writeln!(console.err, "identity: {e}");
                return 1;
            }
        };
        if !yes {
            if !console.interactive {
                let _ = writeln!(
                    console.err,
                    "refusing to leave {service} without confirmation: standard input is not a \
                     terminal. Run this in a terminal, or pass --yes."
                );
                return 2;
            }
            let _ = writeln!(
                console.out,
                "This computer is enrolled with {service} as {}.\n\
                 Leaving means {service} stops receiving measurements from this computer. \
                 Local history stays on this computer. To enrol again you will need a new \
                 enrolment link or code.",
                identity.device_id.as_deref().unwrap_or_default()
            );
            let _ = write!(console.out, "Leave {service}? Type yes to continue: ");
            let _ = console.out.flush();
            let mut line = String::new();
            let _ = console.input.read_line(&mut line);
            if !matches!(line.trim().to_ascii_lowercase().as_str(), "yes" | "y") {
                let _ = writeln!(console.out, "Nothing was changed.");
                return 1;
            }
        }
        match leave_now(state_dir, brand, console, world) {
            Ok(outcome) => {
                print_left(console, &outcome);
                0
            }
            Err(code) => code,
        }
    }

    /// Leave, whichever way is open: this process does it, holding the
    /// agent lock, when no loop is running, and the running loop is asked
    /// when one is. The outcome of a leave that happened, or the exit code
    /// of one that did not (3 not enrolled, 1 anything else) with its
    /// reason already written to `console.err`. `unenrol` prints the
    /// outcome for someone who stays; `uninstall` prints less of it.
    pub fn leave_now(
        state_dir: &Path,
        brand: &str,
        console: &mut Console<'_>,
        world: &mut World<'_>,
    ) -> Result<Outcome, i32> {
        let lock_path = state_dir.join("agent.lock");
        let lock_file = match std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&lock_path)
        {
            Ok(f) => f,
            Err(e) => {
                let _ = writeln!(console.err, "lock {}: {e}", lock_path.display());
                return Err(1);
            }
        };
        let mut lock = fd_lock::RwLock::new(lock_file);
        let now = (world.now)();
        match lock.try_write() {
            Ok(_guard) => {
                // No loop: this process does it, holding the lock so none
                // starts underneath.
                match (world.direct)(state_dir, now as i64) {
                    Ok(left) => Ok(left.outcome("")),
                    Err(f) => {
                        let _ = writeln!(console.err, "could not leave: {f}");
                        Err(if f == Failure::NotEnrolled { 3 } else { 1 })
                    }
                }
            }
            Err(_) => ask_the_loop(state_dir, brand, console, world),
        }
    }

    /// A loop is running and owns the files: ask it, and wait for its answer.
    fn ask_the_loop(
        state_dir: &Path,
        brand: &str,
        console: &mut Console<'_>,
        world: &mut World<'_>,
    ) -> Result<Outcome, i32> {
        let started = (world.now)();
        let req = match files::write_request(state_dir, "cli", started as i64) {
            Ok(r) => r,
            Err(e) => {
                let _ = writeln!(
                    console.err,
                    "{brand} is running, and the request to leave could not be written: {e}"
                );
                return Err(1);
            }
        };
        let _ = writeln!(
            console.out,
            "{brand} is running; asking it to leave (this can take a few seconds)..."
        );
        let mut taken = false;
        loop {
            if let Some(o) = files::read_outcome(state_dir).filter(|o| o.id == req.id) {
                match o.state {
                    State::Leaving => taken = true,
                    State::Left => return Ok(o),
                    state => {
                        let _ = writeln!(console.err, "{}", o.message);
                        return Err(if state == State::NotEnrolled { 3 } else { 1 });
                    }
                }
            }
            if !taken && files::pending(state_dir).is_none_or(|p| p.id != req.id) {
                taken = true;
            }
            let waited = (world.now)() - started;
            if !taken && waited > PICKUP_S {
                if files::withdraw(state_dir, &req.id) {
                    let _ = writeln!(
                        console.err,
                        "the running {brand} did not take the request within {PICKUP_S:.0} s; \
                         nothing was changed. Quit it and run this again."
                    );
                    return Err(1);
                }
                taken = true;
            }
            if taken && waited > PICKUP_S + OUTCOME_S {
                let _ = writeln!(
                    console.err,
                    "the running {brand} took the request but has not said how it went; \
                     `hopsense-agent enrolled` says whether this computer is still enrolled"
                );
                return Err(1);
            }
            (world.sleep)(POLL);
        }
    }

    /// A leave that happened, for someone who stays: where the key went and
    /// how to enrol again.
    fn print_left(console: &mut Console<'_>, o: &Outcome) {
        let _ = writeln!(console.out, "{}", o.message);
        if let Some(path) = &o.set_aside {
            let _ = writeln!(console.out, "The old key was set aside in {path}.");
        }
        let _ = writeln!(
            console.out,
            "Enrol again with: hopsense-agent enrol --link <link>"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hopsense_core::minute::MinuteRow;

    const NOW: i64 = 1_789_000_000;

    /// An enrolled state directory as `enrol::perform` leaves it, with a
    /// queue and a local history under the enrolment.
    fn enrolled_dir() -> (tempfile::TempDir, Identity) {
        let dir = tempfile::tempdir().unwrap();
        let mut id = Identity::load_or_create(dir.path()).unwrap();
        id.set_enrolment("d_01OLD", "https://sink.example").unwrap();
        let store = Store::open(&dir.path().join("history.db")).unwrap();
        for key in ENROLMENT_META {
            store.meta_set(key, "from the old enrolment").unwrap();
        }
        store.meta_set(daemon::META_TENANT, "Example ISP").unwrap();
        store.meta_set(daemon::META_LAST_ALIVE, "123").unwrap();
        store.meta_set(daemon::META_LAST_CONTENT, "456").unwrap();
        for ts in [NOW - 180, NOW - 120, NOW - 60] {
            let row: MinuteRow = serde_json::from_str(&format!(
                r#"{{"type":"minute","ts":{ts},"local":{{}},"internet":{{}},"instruments":[],"load":"idle","link":{{"kind":"ethernet"}},"network":null,"metered":false}}"#
            ))
            .unwrap();
            store.put_minute(&row).unwrap();
        }
        (dir, id)
    }

    fn assert_left_cleanly(dir: &Path, old: &Identity, left: &Left) {
        let store = Store::open(&dir.join("history.db")).unwrap();
        assert_eq!(store.queue_len().unwrap(), 0, "the queue is emptied");
        assert_eq!(left.queue_dropped, 3);
        for key in ENROLMENT_META {
            assert_eq!(store.meta_get(key).unwrap(), None, "{key} survived");
        }
        assert_eq!(
            store.meta_get(daemon::META_LAST_ALIVE).unwrap().as_deref(),
            Some("123"),
            "what the machine knows about itself stays"
        );
        assert_eq!(store.minutes_since(0).unwrap().len(), 3, "history kept");
        assert!(Identity::load(dir).unwrap().is_none(), "nothing in place");
        assert_eq!(
            left.set_aside,
            dir.join("left").join(format!("d_01OLD-{NOW}"))
        );
        let aside = Identity::load(&left.set_aside).unwrap().unwrap();
        assert_eq!(aside.public_key_str(), old.public_key_str());
        let record: LeftRecord = serde_json::from_slice(
            &std::fs::read(left.set_aside.join(files::LEFT_RECORD)).unwrap(),
        )
        .unwrap();
        assert_eq!(record.sink, "https://sink.example");
        assert_eq!(record.device_id, "d_01OLD");
        assert_eq!(record.left_at, NOW);
        assert_eq!(record.sink_confirmed, left.answer.stopped());
        let fresh = Identity::load_or_create(dir).unwrap();
        assert!(!fresh.enrolled());
        assert_ne!(fresh.public_key_str(), old.public_key_str(), "a fresh key");
        let outcome = files::read_outcome(dir).unwrap();
        assert_eq!(outcome.state, State::Left);
        assert_eq!(outcome.answer, Some(left.answer));
    }

    #[test]
    fn a_sink_that_confirms_is_told_first_and_the_computer_leaves() {
        let (dir, old) = enrolled_dir();
        let mut asked = Vec::new();
        let left = perform_with(dir.path(), NOW, |identity, device_id, sink| {
            asked.push((
                identity.public_key_str(),
                device_id.to_string(),
                sink.to_string(),
            ));
            // Asked while the key is still in place: signed by it.
            assert!(Identity::load(dir.path()).unwrap().unwrap().enrolled());
            Ok(LeaveResponse { left: true })
        })
        .unwrap();
        assert_eq!(
            asked,
            [(
                old.public_key_str(),
                "d_01OLD".to_string(),
                "https://sink.example".to_string()
            )]
        );
        assert_eq!(left.answer, SinkAnswer::Confirmed);
        assert_left_cleanly(dir.path(), &old, &left);
        let words = left.message();
        assert!(words.starts_with("Left Example ISP."), "{words}");
        assert!(words.contains("confirmed"), "{words}");
        assert!(words.contains("Local history stays"), "{words}");
        assert!(words.contains("new enrolment link or code"), "{words}");
    }

    #[test]
    fn a_sink_that_no_longer_knows_the_device_still_lets_it_leave() {
        for (answer, expected, says) in [
            (
                Err(WireError::Revoked),
                SinkAnswer::AlreadyStopped,
                "had already stopped",
            ),
            (
                Err(WireError::SignatureInvalid),
                SinkAnswer::NotRecognised,
                "may already have been removed",
            ),
            // A leave answered `410 device_removed` is already gone.
            (
                Err(WireError::Removed {
                    reason: Some("silent".into()),
                }),
                SinkAnswer::Removed(RemovalReason::Silent),
                "had already removed this computer",
            ),
            (
                Err(WireError::Removed { reason: None }),
                SinkAnswer::Removed(RemovalReason::Unknown),
                "had already removed this computer",
            ),
        ] {
            let (dir, old) = enrolled_dir();
            let left = perform_with(dir.path(), NOW, |_, _, _| answer).unwrap();
            assert_eq!(left.answer, expected);
            assert_left_cleanly(dir.path(), &old, &left);
            assert!(left.message().contains(says), "{}", left.message());
        }
    }

    /// The case the design is for: the old service is down, and the person
    /// still leaves, told that the account there still lists the computer.
    #[test]
    fn an_unreachable_sink_still_leaves_and_says_the_account_still_lists_it() {
        for answer in [
            Err(WireError::Network("connection refused".into())),
            Err(WireError::Unavailable {
                status: 503,
                retry_after_s: None,
            }),
            Ok(LeaveResponse { left: false }),
        ] {
            let (dir, old) = enrolled_dir();
            let left = perform_with(dir.path(), NOW, |_, _, _| answer).unwrap();
            assert_eq!(left.answer, SinkAnswer::Unreached);
            assert_left_cleanly(dir.path(), &old, &left);
            let words = left.message();
            assert!(words.contains("still lists this computer"), "{words}");
            assert!(words.contains("sink.example"), "{words}");
        }
        // A stored address the agent will not talk to is not asked at all.
        let dir = tempfile::tempdir().unwrap();
        let mut id = Identity::load_or_create(dir.path()).unwrap();
        id.set_enrolment("d_1", "ftp://sink.example").unwrap();
        let left = perform_with(dir.path(), NOW, |_, _, _| panic!("asked a bad address")).unwrap();
        assert_eq!(left.answer, SinkAnswer::Unreached);
    }

    /// `429` is the one refusal worth a second try, once, inside the budget;
    /// anything else, or a wait that does not fit, is the answer.
    #[test]
    fn a_rate_limited_leave_is_asked_once_more_after_the_wait_when_it_fits() {
        use std::time::Duration;
        let run = |answers: Vec<Result<LeaveResponse, WireError>>, spent_s: u64| {
            let mut answers = std::collections::VecDeque::from(answers);
            let mut timeouts = Vec::new();
            let mut slept = Vec::new();
            let result = ask_sink(
                &mut |t| {
                    timeouts.push(t);
                    answers.pop_front().expect("asked more often than scripted")
                },
                &mut |d| slept.push(d),
                &mut || Duration::from_secs(spent_s),
            );
            (result, timeouts, slept)
        };
        let limited = || Err(WireError::RateLimited { retry_after_s: 5 });

        let (r, timeouts, slept) = run(vec![limited(), Ok(LeaveResponse { left: true })], 1);
        assert_eq!(r.unwrap(), LeaveResponse { left: true });
        assert_eq!(slept, [Duration::from_secs(5)]);
        assert_eq!(timeouts[0], Duration::from_secs(LEAVE_TIMEOUT_S));
        assert!(
            timeouts[1] <= Duration::from_secs(LEAVE_BUDGET_S - 1 - 5),
            "the retry fits the budget: {timeouts:?}"
        );

        // Limited twice: the second refusal is the answer; no third try.
        let (r, timeouts, _) = run(vec![limited(), limited()], 1);
        assert!(matches!(r, Err(WireError::RateLimited { .. })));
        assert_eq!(timeouts.len(), 2);

        // A wait that does not leave a second for the answer is not taken.
        let (r, timeouts, slept) = run(vec![limited()], LEAVE_BUDGET_S - 5);
        assert!(matches!(r, Err(WireError::RateLimited { .. })));
        assert_eq!((timeouts.len(), slept.len()), (1, 0));
        let (_, timeouts, slept) = run(vec![Err(WireError::RateLimited { retry_after_s: 60 })], 0);
        assert_eq!((timeouts.len(), slept.len()), (1, 0));

        // Any other refusal is not retried.
        for other in [
            Err(WireError::Invalid("invalid_request".into())),
            Err(WireError::TooLarge),
            Err(WireError::Network("refused".into())),
        ] {
            let (_, timeouts, slept) = run(vec![other], 0);
            assert_eq!((timeouts.len(), slept.len()), (1, 0));
        }
        // And the answer is still a leave, with the warning.
        let (a, why) = answer_of(Err(WireError::RateLimited { retry_after_s: 5 }));
        assert_eq!(a, SinkAnswer::Unreached);
        assert!(why.unwrap().contains("rate limited"));
    }

    #[test]
    fn there_is_nothing_to_leave_on_an_unenrolled_computer() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            perform_with(dir.path(), NOW, |_, _, _| panic!("asked")),
            Err(Failure::NotEnrolled)
        );
        Identity::load_or_create(dir.path()).unwrap();
        assert_eq!(
            perform_with(dir.path(), NOW, |_, _, _| panic!("asked")),
            Err(Failure::NotEnrolled)
        );
        assert!(!dir.path().join("left").exists());
    }

    /// `unenrol` with no loop running, on a terminal or not.
    fn run_cli(
        dir: &Path,
        yes: bool,
        interactive: bool,
        typed: &str,
        direct: &mut dyn FnMut(&Path, i64) -> Result<Left, Failure>,
    ) -> (i32, String, String) {
        let mut input = std::io::Cursor::new(typed.as_bytes().to_vec());
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = cli::unenrol(
            dir,
            yes,
            "HopSense",
            &mut cli::Console {
                interactive,
                input: &mut input,
                out: &mut out,
                err: &mut err,
            },
            &mut cli::World {
                now: &mut || NOW as f64,
                sleep: &mut |_| panic!("no loop is running: nothing to wait for"),
                direct,
            },
        );
        (
            code,
            String::from_utf8(out).unwrap(),
            String::from_utf8(err).unwrap(),
        )
    }

    fn confirming_sink(dir: &Path, now: i64) -> Result<Left, Failure> {
        perform_with(dir, now, |_, _, _| Ok(LeaveResponse { left: true }))
    }

    #[test]
    fn the_cli_leaves_directly_when_no_loop_holds_the_lock() {
        let (dir, old) = enrolled_dir();
        let (code, out, err) = run_cli(dir.path(), true, false, "", &mut confirming_sink);
        assert_eq!(code, 0, "{err}");
        assert!(out.contains("Left Example ISP."), "{out}");
        assert!(out.contains("confirmed"), "{out}");
        assert!(out.contains("set aside in"), "{out}");
        assert!(out.contains("hopsense-agent enrol --link"), "{out}");
        assert!(Identity::load(dir.path()).unwrap().is_none());
        assert!(
            dir.path()
                .join("left")
                .join(format!("d_01OLD-{NOW}"))
                .join("identity.key")
                .exists()
        );
        let _ = old;
        // And a second run has nothing to leave.
        let (code, _, err) = run_cli(dir.path(), true, false, "", &mut |_, _| {
            panic!("an unenrolled computer asked the sink")
        });
        assert_eq!(code, 3);
        assert!(err.contains("not enrolled"), "{err}");
    }

    /// A script, a pipe or a service manager is not a person who agreed.
    #[test]
    fn the_cli_will_not_leave_without_confirmation_off_a_terminal() {
        let (dir, _) = enrolled_dir();
        let (code, out, err) = run_cli(dir.path(), false, false, "yes\n", &mut |_, _| {
            panic!("left without confirmation")
        });
        assert_eq!(code, 2);
        assert!(
            err.contains("--yes") && err.contains("not a terminal"),
            "{err}"
        );
        assert!(out.is_empty(), "{out}");
        assert!(Identity::load(dir.path()).unwrap().unwrap().enrolled());
    }

    #[test]
    fn the_cli_asks_on_a_terminal_and_only_yes_leaves() {
        for typed in ["", "\n", "no\n", "later\n"] {
            let (dir, _) = enrolled_dir();
            let (code, out, _) = run_cli(dir.path(), false, true, typed, &mut |_, _| {
                panic!("left on {typed:?}")
            });
            assert_eq!(code, 1, "{typed:?}");
            assert!(out.contains("Leave Example ISP?"), "{out}");
            assert!(out.contains("Local history stays"), "{out}");
            assert!(out.contains("Nothing was changed."), "{out}");
            assert!(Identity::load(dir.path()).unwrap().unwrap().enrolled());
        }
        for typed in ["yes\n", "Y\n"] {
            let (dir, _) = enrolled_dir();
            let (code, out, _) = run_cli(dir.path(), false, true, typed, &mut confirming_sink);
            assert_eq!(code, 0, "{typed:?}");
            assert!(out.contains("Left Example ISP."), "{out}");
        }
    }

    #[test]
    fn a_local_failure_is_reported_and_is_not_a_leave() {
        let (dir, _) = enrolled_dir();
        let (code, _, err) = run_cli(dir.path(), true, false, "", &mut |_, _| {
            Err(Failure::Local("the disk said no".into()))
        });
        assert_eq!(code, 1);
        assert!(err.contains("the disk said no"), "{err}");
    }

    #[test]
    fn every_meta_key_an_enrolment_writes_is_forgotten_on_leaving() {
        // The keys `enrol::perform` writes, read off its source: a new one
        // added there and not here would outlive the enrolment.
        let src = include_str!("enrol.rs");
        for (n, line) in src.lines().enumerate() {
            if let Some(at) = line.find("daemon::META_") {
                let name: String = line[at + "daemon::".len()..]
                    .chars()
                    .take_while(|c| c.is_ascii_uppercase() || *c == '_')
                    .collect();
                let listed = ENROLMENT_META_NAMES.contains(&name.as_str());
                assert!(
                    listed,
                    "enrol.rs:{} writes {name}, which leaving keeps",
                    n + 1
                );
            }
        }
    }

    /// The names of [`ENROLMENT_META`]'s constants, for the test above.
    const ENROLMENT_META_NAMES: &[&str] = &[
        "META_PROBE_CONFIG",
        "META_PROBE_CONFIG_AGENT",
        "META_UPLOAD_LIMITS",
        "META_TENANT",
        "META_BADGE",
        "META_DASHBOARD_URL",
        "META_UPDATE",
        "META_INCOMPATIBLE_VERSION",
        "META_LAST_UPLOAD",
        "META_LAST_UPLOAD_ERROR",
        "META_UPLOAD_FAILURES",
        "META_UPLOAD_FAILING_SINCE",
        "META_UPLOAD_DROPPED",
        "META_UPLOAD_FROM",
    ];

    #[test]
    fn the_names_above_are_the_list_itself() {
        assert_eq!(ENROLMENT_META.len(), ENROLMENT_META_NAMES.len());
    }
}
