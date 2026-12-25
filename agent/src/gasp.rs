//! The dying gasp: the last thing the agent says before the machine takes
//! it away.
//!
//! Each platform gives a short window before sleep and before shutdown, and
//! the agent must give it straight back. The rules this module exists to
//! keep, in the order they matter:
//!
//! 1. **Nobody's laptop takes visibly longer to close.** The whole thing is
//!    bounded by [`away::GASP_BUDGET_S`], measured from the platform's
//!    notification, and the bound is a deadline rather than a timeout on one
//!    step. If the record is not out by then it is not sent.
//! 2. **Never block sleep waiting for a network that has already gone.** The
//!    attempt runs on its own thread and is simply abandoned at the
//!    deadline; the caller does not wait for a socket to notice it is dead.
//! 3. **Write the reason down before trying to send it.** The local file is
//!    a few hundred microseconds and it survives everything the machine is
//!    about to do. The wire attempt is the part that may fail, and it is
//!    worth only what it adds: telling the sink *now* rather than when the
//!    machine returns. So losing the gasp costs the reason at the sink for
//!    as long as the machine is gone — never the interval, which the return
//!    carries, and never the reason itself, which is on disk.
//!
//! What a lost gasp does cost, in full: a machine that leaves and never
//! comes back is a gap the sink can only call unexplained. That case is the
//! whole reason this exists, and it is also the one no amount of retrying
//! could have helped.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use hopsense_core::away::{self, Departed, Departure};
use hopsense_core::identity::Identity;
use hopsense_core::wire::Client;

/// Where the departure is written. Beside the identity and the history, in
/// the agent's own state directory.
pub const DEPARTURE_FILE: &str = "departure.json";

/// What the agent knows about its own departure, shared between the
/// platform's notification thread and the loop. The loop takes it on its
/// next tick, so an in-process resume closes the same interval the gasp
/// opened rather than opening a second one.
///
/// Every announcement the loop has not taken yet, oldest first. A list and
/// not a single place, because each gasp may already have opened a row on
/// the sink: one replaced here before the loop saw it would never be
/// withdrawn (2026-12-04, `AwayWatch::announce`).
pub type DepartureSlot = Arc<Mutex<Vec<Departed>>>;

pub fn slot() -> DepartureSlot {
    Arc::new(Mutex::new(Vec::new()))
}

/// How the gasp reaches the sink. A trait so the whole of [`Gasp::fire`] —
/// the order of its steps, and what it makes of each answer — is testable
/// without a socket.
pub trait GaspTransport: Send + Sync {
    /// Send one record and return within `budget`, whatever happens.
    fn send(&self, line: &str, budget: Duration) -> Result<(), GaspError>;
}

pub trait GaspClock: Send + Sync {
    fn now(&self) -> f64;
}

pub struct WallClock;

impl GaspClock for WallClock {
    fn now(&self) -> f64 {
        hopsense_core::probe::wall_now()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GaspError {
    /// The budget ran out with the attempt still in flight. Not sent, and
    /// deliberately not retried: there is no later.
    OutOfTime,
    /// The network or the sink said no. Also not retried.
    Refused(String),
}

/// What became of one gasp. Every variant except `Failed` means the reason
/// is on disk and the machine's return will carry it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GaspOutcome {
    /// Written down and delivered inside the budget.
    Sent,
    /// Written down; the sink did not hear it in time.
    OutOfTime,
    /// Written down; the network refused it — usually because it has
    /// already gone, which is exactly when this happens.
    Refused(String),
    /// Written down; this device is enrolled with nobody, so there is
    /// nowhere to send it.
    NotEnrolled,
    /// Not even written down. The only outcome that loses anything.
    Failed(String),
}

impl GaspOutcome {
    /// The one line the log gets. A gasp is a normal event on a laptop and
    /// must not read as an incident.
    pub fn line(&self, why: Departure, spent_s: f64) -> String {
        let what = match self {
            GaspOutcome::Sent => "told the sink".into(),
            GaspOutcome::OutOfTime => "out of time, the sink will hear it on our return".into(),
            GaspOutcome::Refused(e) => {
                format!("network gone ({e}); the sink hears it on our return")
            }
            GaspOutcome::NotEnrolled => "not enrolled, nowhere to tell".into(),
            GaspOutcome::Failed(e) => format!("could not record it: {e}"),
        };
        format!("{}: {what} ({spent_s:.2} s)", why.detail())
    }
}

/// Everything the gasp needs, and nothing that would keep it waiting.
///
/// It holds no database handle on purpose. The loop owns the SQLite
/// connection, and a second writer contending for it is exactly the kind of
/// delay this must not have; the departure is a small file instead.
pub struct Gasp {
    state_dir: PathBuf,
    slot: DepartureSlot,
    /// Where the record goes, or `None` while this device is enrolled with
    /// nobody. Behind a lock because enrolment can happen while the loop is
    /// running (the tray's dialog), and the platform's notification thread
    /// already holds this object by then: a subscriber who enrols and then
    /// shuts the lid must not have the gasp silently pointed at nowhere.
    transport: Mutex<Option<Arc<dyn GaspTransport>>>,
    clock: Arc<dyn GaspClock>,
    budget_s: f64,
}

impl Gasp {
    pub fn new(
        state_dir: &Path,
        slot: DepartureSlot,
        transport: Option<Arc<dyn GaspTransport>>,
        clock: Arc<dyn GaspClock>,
        budget_s: f64,
    ) -> Gasp {
        Gasp {
            state_dir: state_dir.to_path_buf(),
            slot,
            transport: Mutex::new(transport),
            clock,
            budget_s,
        }
    }

    /// The production gasp: the departure file beside the identity, and a
    /// signed ingest to the device's own sink if it has one. `None` for the
    /// transport when the device is not enrolled.
    pub fn production(state_dir: &Path, slot: DepartureSlot, identity: &Identity) -> Gasp {
        Gasp::new(
            state_dir,
            slot,
            http_transport(state_dir, identity),
            Arc::new(WallClock),
            away::GASP_BUDGET_S,
        )
    }

    /// Point the gasp at the sink this device has just enrolled with.
    pub fn enrolled(&self, identity: &Identity) {
        if let Ok(mut t) = self.transport.lock() {
            *t = http_transport(&self.state_dir, identity);
        }
    }

    /// The device left its service: a departure from now on is written down
    /// and sent nowhere.
    pub fn left(&self) {
        if let Ok(mut t) = self.transport.lock() {
            *t = None;
        }
    }

    /// Announce a departure and spend at most the budget telling the sink.
    ///
    /// Returns as soon as it is done or the budget is gone, and the caller
    /// releases the platform's hold the moment it returns.
    pub fn fire(&self, why: Departure) -> GaspOutcome {
        let started = self.clock.now();
        let d = Departed { at: started, why };
        // The loop's copy first: it is in memory and cannot fail, and it is
        // what makes an in-process resume close this same interval.
        if let Ok(mut slot) = self.slot.lock() {
            slot.push(d);
        }
        if let Err(e) = write_departure(&self.state_dir, d) {
            return GaspOutcome::Failed(e.to_string());
        }
        // Cloned out from under the lock: nothing may hold it while a
        // socket is being waited on.
        let transport = self.transport.lock().ok().and_then(|t| t.clone());
        let Some(transport) = transport else {
            return GaspOutcome::NotEnrolled;
        };
        let line = match serde_json::to_string(&away::gasp_record(d)) {
            Ok(l) => l,
            Err(e) => return GaspOutcome::Failed(e.to_string()),
        };
        let left = self.budget_s - (self.clock.now() - started);
        if left <= 0.0 {
            // Writing it down already used the budget. Nothing is sent,
            // and nothing is owed: the return will carry it.
            return GaspOutcome::OutOfTime;
        }
        match transport.send(&line, Duration::from_secs_f64(left)) {
            Ok(()) => GaspOutcome::Sent,
            Err(GaspError::OutOfTime) => GaspOutcome::OutOfTime,
            Err(GaspError::Refused(e)) => GaspOutcome::Refused(e),
        }
    }
}

/// Run `send` on its own thread and stop waiting at `budget`.
///
/// The abandoned thread is not joined and not cancelled: there is no way to
/// cancel a socket, and the machine is about to suspend or exit, which ends
/// it either way. What matters is that this function returns on time.
pub fn within<F>(budget: Duration, send: F) -> Result<(), GaspError>
where
    F: FnOnce() -> Result<(), String> + Send + 'static,
{
    let (tx, rx) = mpsc::channel();
    if std::thread::Builder::new()
        .name("gasp".into())
        .spawn(move || {
            let _ = tx.send(send());
        })
        .is_err()
    {
        return Err(GaspError::Refused("no thread for the gasp".into()));
    }
    match rx.recv_timeout(budget) {
        Ok(Ok(())) => Ok(()),
        Ok(Err(e)) => Err(GaspError::Refused(e)),
        Err(RecvTimeoutError::Timeout) => Err(GaspError::OutOfTime),
        // The sender was dropped without answering: the attempt died.
        Err(RecvTimeoutError::Disconnected) => Err(GaspError::Refused("attempt ended".into())),
    }
}

fn http_transport(state_dir: &Path, identity: &Identity) -> Option<Arc<dyn GaspTransport>> {
    match (identity.device_id.clone(), identity.sink_url.clone()) {
        (Some(device_id), Some(url)) if !url.is_empty() => Some(Arc::new(HttpGasp {
            url,
            device_id,
            state_dir: state_dir.to_path_buf(),
        })),
        _ => None,
    }
}

/// One signed ingest carrying the single open `away` line.
///
/// It builds its own client with a short global timeout and loads its own
/// identity: the loop's `Client` and `Identity` belong to the loop's thread,
/// and this runs on the platform's. The sink it goes to is the one that
/// identity names when it fires ([`gasp_url`]), not the one it was built
/// with.
struct HttpGasp {
    url: String,
    device_id: String,
    state_dir: PathBuf,
}

impl GaspTransport for HttpGasp {
    fn send(&self, line: &str, budget: Duration) -> Result<(), GaspError> {
        let url = self.url.clone();
        let device_id = self.device_id.clone();
        let state_dir = self.state_dir.clone();
        let line = line.to_string();
        within(budget, move || {
            let identity = Identity::load_or_create(&state_dir).map_err(|e| e.to_string())?;
            let url = gasp_url(&identity, &url);
            let client = Client::with_timeout(
                &url,
                crate::daemon::AGENT_VERSION,
                hopsense_core::platform::os_name(),
                hopsense_core::platform::arch(),
                budget,
            );
            client
                .ingest(
                    &identity,
                    &device_id,
                    crate::daemon::AGENT_VERSION,
                    // The gasp knows nothing about probe configuration and
                    // claims nothing: zero means "I applied no version",
                    // and the sink answers with its own, which nobody here
                    // will live to read.
                    0,
                    // A last gasp says nothing about updates or its link;
                    // the next ordinary upload does.
                    &hopsense_core::wire::EnvelopeNotes::default(),
                    std::slice::from_ref(&line),
                )
                .map(|_| ())
                .map_err(|e| e.to_string())
        })
    }
}

/// The sink a gasp goes to: the one the stored identity names now, and the
/// address the transport was built with only when the identity names none.
/// A move (`commit_move`) stores the new sink in the identity and swaps the
/// loop's client, and the gasp, built once at the agent's start, kept the
/// old one: two machines that moved to another sink sent their stops to the
/// one they had left until they restarted (found 2026-10-01).
fn gasp_url(stored: &Identity, built_with: &str) -> String {
    stored
        .sink_url
        .as_deref()
        .filter(|u| !u.is_empty())
        .unwrap_or(built_with)
        .to_string()
}

// ------------------------------------------------------------ the file

/// Write the departure where the next run of the agent will find it.
///
/// Temp file then rename, so a machine that loses power mid-write leaves
/// either the old file or the new one and never half of either.
pub fn write_departure(state_dir: &Path, d: Departed) -> io::Result<()> {
    let path = state_dir.join(DEPARTURE_FILE);
    let body = serde_json::to_vec(&d).map_err(io::Error::other)?;
    fs::create_dir_all(state_dir)?;
    // This one is written on the way to sleep or to a power cut, which is
    // the exact moment a rename can land over bytes that never reached the
    // disk — and the whole point of the record is to survive that. It is
    // also reachable from two threads (the power callback and the
    // termination path), which the old shared `.tmp` name could not take.
    hopsense_core::atomic::write(&path, &body, hopsense_core::atomic::Claim::Replace)
}

/// Read back a departure the last run wrote, if there is one and it makes
/// sense. A file we cannot parse is a file we ignore: an unreadable reason
/// is no reason, and the return still carries the interval.
pub fn read_departure(state_dir: &Path) -> Option<Departed> {
    let path = state_dir.join(DEPARTURE_FILE);
    let mut file = fs::File::open(&path).ok()?;
    let (body, over) = hopsense_core::wire::read_capped(&mut file, 4096).ok()?;
    if over {
        return None;
    }
    serde_json::from_slice::<Departed>(&body).ok()
}

/// Forget the departure: it has been explained.
pub fn clear_departure(state_dir: &Path) {
    let _ = fs::remove_file(state_dir.join(DEPARTURE_FILE));
}

/// Forget the departure only if the file still holds `d`. A withdrawal of
/// an announcement a newer one replaced must not take the newer one's file
/// with it: that file is what lets the next run close the newer row.
///
/// Compared to the second and by reason, as the sink keys the row: the
/// time has been through JSON and back, and a departure is never two in
/// one second.
pub fn clear_departure_if(state_dir: &Path, d: Departed) {
    if read_departure(state_dir).is_some_and(|f| f.at as i64 == d.at as i64 && f.why == d.why) {
        clear_departure(state_dir);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    struct FakeClock(std::sync::Mutex<f64>);
    impl FakeClock {
        fn new(t: f64) -> Arc<FakeClock> {
            Arc::new(FakeClock(std::sync::Mutex::new(t)))
        }
        fn advance(&self, dt: f64) {
            *self.0.lock().unwrap() += dt;
        }
    }
    impl GaspClock for FakeClock {
        fn now(&self) -> f64 {
            *self.0.lock().unwrap()
        }
    }

    /// A transport that answers what the test told it to, and charges the
    /// fake clock for the time it pretends to have taken.
    struct FakeTransport {
        answer: Result<(), GaspError>,
        takes_s: f64,
        clock: Arc<FakeClock>,
        lines: Mutex<Vec<String>>,
        budgets: Mutex<Vec<Duration>>,
        calls: AtomicUsize,
    }

    impl FakeTransport {
        fn new(
            clock: Arc<FakeClock>,
            answer: Result<(), GaspError>,
            takes_s: f64,
        ) -> Arc<FakeTransport> {
            Arc::new(FakeTransport {
                answer,
                takes_s,
                clock,
                lines: Mutex::new(Vec::new()),
                budgets: Mutex::new(Vec::new()),
                calls: AtomicUsize::new(0),
            })
        }
    }

    impl GaspTransport for FakeTransport {
        fn send(&self, line: &str, budget: Duration) -> Result<(), GaspError> {
            self.calls.fetch_add(1, Ordering::Relaxed);
            self.lines.lock().unwrap().push(line.to_string());
            self.budgets.lock().unwrap().push(budget);
            self.clock.advance(self.takes_s);
            self.answer.clone()
        }
    }

    fn gasp_with(
        dir: &Path,
        clock: Arc<FakeClock>,
        t: Option<Arc<FakeTransport>>,
    ) -> (Gasp, DepartureSlot) {
        let s = slot();
        let transport: Option<Arc<dyn GaspTransport>> = t.map(|x| x as Arc<dyn GaspTransport>);
        (
            Gasp::new(dir, s.clone(), transport, clock, away::GASP_BUDGET_S),
            s,
        )
    }

    #[test]
    fn the_reason_is_on_disk_before_the_network_is_touched() {
        let dir = tempfile::tempdir().unwrap();
        let clock = FakeClock::new(1_000.0);
        // The network is gone, which is the normal case at sleep.
        let t = FakeTransport::new(
            clock.clone(),
            Err(GaspError::Refused("no route to host".into())),
            0.05,
        );
        let (g, slot) = gasp_with(dir.path(), clock, Some(t.clone()));
        let out = g.fire(Departure::Sleep);
        assert!(matches!(out, GaspOutcome::Refused(_)), "{out:?}");
        assert_eq!(t.calls.load(Ordering::Relaxed), 1);
        let d = read_departure(dir.path()).expect("the reason survived the failed send");
        assert_eq!(d.why, Departure::Sleep);
        assert_eq!(d.at, 1_000.0);
        assert_eq!(slot.lock().unwrap()[0].why, Departure::Sleep);
    }

    #[test]
    fn a_second_gasp_before_the_loop_takes_the_first_keeps_both() {
        // Each gasp may have opened a row on the sink; the loop has to see
        // every one of them to close one and withdraw the rest.
        let dir = tempfile::tempdir().unwrap();
        let clock = FakeClock::new(1_000.0);
        let (g, slot) = gasp_with(dir.path(), clock.clone(), None);
        g.fire(Departure::Sleep);
        clock.advance(32.0);
        g.fire(Departure::Sleep);
        let held: Vec<f64> = slot.lock().unwrap().iter().map(|d| d.at).collect();
        assert_eq!(held, vec![1_000.0, 1_032.0], "oldest first");
        assert_eq!(
            read_departure(dir.path()).unwrap().at,
            1_032.0,
            "the file holds the newest"
        );
    }

    #[test]
    fn a_withdrawal_leaves_a_newer_departure_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        // Wall-clock times with their fractions, as the gasp records them.
        let old = Departed {
            at: 1_796_361_391.737_412,
            why: Departure::Sleep,
        };
        let new = Departed {
            at: 1_796_361_423.380_554,
            why: Departure::Sleep,
        };
        write_departure(dir.path(), new).unwrap();
        clear_departure_if(dir.path(), old);
        assert_eq!(
            read_departure(dir.path()).map(|d| d.at as i64),
            Some(new.at as i64),
            "the newer one stays"
        );
        clear_departure_if(dir.path(), new);
        assert_eq!(read_departure(dir.path()), None, "its own goes");
    }

    #[test]
    fn a_send_that_overruns_is_not_sent_and_is_not_retried() {
        let dir = tempfile::tempdir().unwrap();
        let clock = FakeClock::new(1_000.0);
        let t = FakeTransport::new(clock.clone(), Err(GaspError::OutOfTime), 9.0);
        let (g, _) = gasp_with(dir.path(), clock, Some(t.clone()));
        assert_eq!(g.fire(Departure::Sleep), GaspOutcome::OutOfTime);
        assert_eq!(
            t.calls.load(Ordering::Relaxed),
            1,
            "one attempt and no second one: there is no later"
        );
        assert!(
            read_departure(dir.path()).is_some(),
            "the reason still stands"
        );
    }

    #[test]
    fn the_transport_is_never_given_more_than_the_budget() {
        let dir = tempfile::tempdir().unwrap();
        let clock = FakeClock::new(1_000.0);
        let t = FakeTransport::new(clock.clone(), Ok(()), 0.1);
        let (g, _) = gasp_with(dir.path(), clock.clone(), Some(t.clone()));
        // Writing the file "costs" nothing on the fake clock, so the whole
        // budget is offered; with a slower disk it would be less, never more.
        assert_eq!(g.fire(Departure::Shutdown), GaspOutcome::Sent);
        let given = t.budgets.lock().unwrap()[0].as_secs_f64();
        assert!(
            given <= away::GASP_BUDGET_S + 1e-9,
            "offered {given} s of a {} s budget",
            away::GASP_BUDGET_S
        );
    }

    #[test]
    fn a_slow_disk_eats_the_budget_and_nothing_is_sent() {
        // The clock the file write is charged against is the same one the
        // deadline is measured on, so a machine that took the whole budget
        // to write the reason down sends nothing rather than overrunning.
        struct SlowDisk(Arc<FakeClock>);
        impl GaspClock for SlowDisk {
            fn now(&self) -> f64 {
                let t = self.0.now();
                self.0.advance(away::GASP_BUDGET_S);
                t
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let clock = FakeClock::new(1_000.0);
        let t = FakeTransport::new(clock.clone(), Ok(()), 0.0);
        let g = Gasp::new(
            dir.path(),
            slot(),
            Some(t.clone()),
            Arc::new(SlowDisk(clock)),
            away::GASP_BUDGET_S,
        );
        assert_eq!(g.fire(Departure::Sleep), GaspOutcome::OutOfTime);
        assert_eq!(t.calls.load(Ordering::Relaxed), 0, "no socket was opened");
        assert!(read_departure(dir.path()).is_some());
    }

    #[test]
    fn an_unenrolled_agent_still_records_why_it_went() {
        let dir = tempfile::tempdir().unwrap();
        let clock = FakeClock::new(1_000.0);
        let (g, _) = gasp_with(dir.path(), clock, None);
        assert_eq!(g.fire(Departure::AgentStop), GaspOutcome::NotEnrolled);
        assert_eq!(
            read_departure(dir.path()).unwrap().why,
            Departure::AgentStop
        );
    }

    #[test]
    fn enrolling_while_the_loop_runs_gives_the_gasp_somewhere_to_go() {
        // The likeliest first-day sequence there is: install, enrol from
        // the tray, shut the lid. The platform's notification thread is
        // already holding this object by then, so the transport has to be
        // swapped inside it rather than rebuilt around it.
        let dir = tempfile::tempdir().unwrap();
        let clock = FakeClock::new(1_000.0);
        let (g, _) = gasp_with(dir.path(), clock.clone(), None);
        assert_eq!(g.fire(Departure::Sleep), GaspOutcome::NotEnrolled);
        let t = FakeTransport::new(clock, Ok(()), 0.0);
        if let Ok(mut slot) = g.transport.lock() {
            *slot = Some(t.clone());
        }
        assert_eq!(g.fire(Departure::Sleep), GaspOutcome::Sent);
        assert_eq!(t.calls.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn a_state_directory_that_cannot_be_written_is_reported_not_ignored() {
        let dir = tempfile::tempdir().unwrap();
        // A file where the directory should be: every write under it fails.
        let blocked = dir.path().join("blocked");
        std::fs::write(&blocked, b"not a directory").unwrap();
        let clock = FakeClock::new(1_000.0);
        let t = FakeTransport::new(clock.clone(), Ok(()), 0.0);
        let g = Gasp::new(
            &blocked,
            slot(),
            Some(t.clone()),
            clock,
            away::GASP_BUDGET_S,
        );
        assert!(
            matches!(g.fire(Departure::Sleep), GaspOutcome::Failed(_)),
            "a departure that could not be written down is the one failure worth naming"
        );
        assert_eq!(t.calls.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn within_returns_at_once_when_there_is_no_budget_left() {
        // The real deadline, with no sleeping anywhere: a send that will
        // never answer, and a budget of nothing.
        let (block, never) = mpsc::channel::<()>();
        let e = within(Duration::ZERO, move || {
            let _ = never.recv(); // blocks until the sender is dropped
            Ok(())
        });
        assert_eq!(e, Err(GaspError::OutOfTime));
        drop(block);
    }

    #[test]
    fn within_passes_the_answer_through_when_it_arrives_in_time() {
        assert_eq!(within(Duration::from_secs(30), || Ok(())), Ok(()));
        assert_eq!(
            within(Duration::from_secs(30), || Err("no route to host".into())),
            Err(GaspError::Refused("no route to host".into()))
        );
    }

    #[test]
    fn a_departure_file_that_is_nonsense_is_no_reason_at_all() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(DEPARTURE_FILE), b"{not json").unwrap();
        assert_eq!(read_departure(dir.path()), None);
        std::fs::write(
            dir.path().join(DEPARTURE_FILE),
            b"{\"at\":1,\"why\":\"nap\"}",
        )
        .unwrap();
        assert_eq!(
            read_departure(dir.path()),
            None,
            "an unknown reason is none"
        );
        std::fs::write(dir.path().join(DEPARTURE_FILE), vec![b'x'; 8192]).unwrap();
        assert_eq!(read_departure(dir.path()), None, "and it is a bounded read");
    }

    #[test]
    fn the_departure_round_trips_and_clears() {
        let dir = tempfile::tempdir().unwrap();
        let d = Departed {
            at: 1_757_300_100.0,
            why: Departure::Shutdown,
        };
        write_departure(dir.path(), d).unwrap();
        assert_eq!(read_departure(dir.path()), Some(d));
        clear_departure(dir.path());
        assert_eq!(read_departure(dir.path()), None);
        // Clearing what is not there is not an error.
        clear_departure(dir.path());
    }

    #[test]
    fn a_moved_agent_gasps_to_the_sink_it_moved_to() {
        // Found 2026-10-01: the transport kept the address of the agent's
        // start, so a stop a day after a move went to the sink it had left.
        // Built against a sink nothing listens on, then moved, as
        // `commit_move` stores a move: the gasp must reach the new one.
        use std::io::{Read, Write};
        let dir = tempfile::tempdir().unwrap();
        let device = "d_01M2F6W89F1S47Y8DJZN8QRNNA";
        let mut identity = Identity::load_or_create(dir.path()).unwrap();
        identity
            .set_enrolment(device, "http://127.0.0.1:9")
            .unwrap();
        let transport =
            http_transport(dir.path(), &identity).expect("an enrolled device has a transport");

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let moved_to = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        identity.set_enrolment(device, &moved_to).unwrap();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 1024];
                let n = stream.read(&mut buf).unwrap_or(0);
                let _ = tx.send(String::from_utf8_lossy(&buf[..n]).to_string());
                let _ = stream.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
                );
            }
        });

        // Whatever the answer, what matters is who heard the request.
        let _ = transport.send("{\"kind\":\"away\"}", Duration::from_secs(5));
        let heard = rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the sink it moved to heard nothing: the gasp went to the old one");
        assert!(
            heard.starts_with("POST /v1/ingest"),
            "the moved-to sink heard {heard:?}"
        );
    }

    #[test]
    fn a_gasp_without_a_stored_sink_keeps_the_address_it_was_built_with() {
        let dir = tempfile::tempdir().unwrap();
        let identity = Identity::load_or_create(dir.path()).unwrap();
        assert_eq!(
            gasp_url(&identity, "https://sink.example"),
            "https://sink.example"
        );
    }
}
