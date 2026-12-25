//! Private installer commands. Exit codes carry the outcome; neither a code
//! nor a dashboard capability is printed into an installation log.

use std::io::Read;
use std::path::Path;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use hopsense_core::identity::Identity;

use crate::{daemon::AGENT_VERSION, enrol};

#[derive(clap::Subcommand)]
pub enum Action {
    Enrol {
        #[arg(long, default_value = "")]
        entry: String,
        #[arg(long)]
        sink: Option<String>,
    },
    Ready,
    /// The uninstaller's wait, after `autostart remove`: 0 once no agent
    /// holds this state directory's lock, 21 if one still does after
    /// [`STOP_WAIT`].
    Stopped,
}

/// How long `setup stopped` waits for the agent to let go of its lock.
/// `schtasks /End` ends the process at once; the lock goes with it.
const STOP_WAIT: Duration = Duration::from_secs(10);

pub fn run(action: Action, state: &Path) -> i32 {
    match action {
        Action::Enrol { entry, sink } => enrol_if_needed(state, &entry, sink.as_deref()),
        Action::Ready => {
            let previous = heartbeat(state);
            let deadline = Instant::now() + Duration::from_secs(60);
            loop {
                if heartbeat_advanced(previous, heartbeat(state), unix_now())
                    && daemon_locked(state)
                {
                    return 0;
                }
                if Instant::now() >= deadline {
                    return 20;
                }
                std::thread::sleep(Duration::from_millis(250));
            }
        }
        Action::Stopped => wait_stopped(state, STOP_WAIT),
    }
}

/// Wait up to `limit` for no agent to hold `state`'s lock: 0 when none does
/// (no lock file is no agent), 21 when one still does. The uninstaller asks
/// before it deletes the program and offers to delete the history, so
/// neither happens under a running agent.
fn wait_stopped(state: &Path, limit: Duration) -> i32 {
    let deadline = Instant::now() + limit;
    loop {
        if !daemon_locked(state) {
            return 0;
        }
        if Instant::now() >= deadline {
            return 21;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn enrol_if_needed(state: &Path, entry: &str, sink: Option<&str>) -> i32 {
    // Read before resolving the entry: an upgrade or a retry after successful
    // enrollment must not submit a second, possibly already spent code.
    match Identity::load(state) {
        Ok(Some(identity)) if identity.enrolled() => return 0,
        Err(_) => return 12,
        _ => {}
    }
    if entry.trim().is_empty() {
        return 0; // Explicit local-only installation.
    }
    // The page's second field takes the server as a person types it, with
    // or without `https://` (2026-10-24).
    let result = enrol::resolve_typed(entry, sink)
        .and_then(|(sink, code)| enrol::perform(state, &sink, &code));
    match result {
        Ok(_) => 0,
        Err(error) => enrol_failure(&error),
    }
}

fn enrol_failure(error: &enrol::Failure) -> i32 {
    match error {
        enrol::Failure::AlreadyEnrolled { .. } => 0,
        enrol::Failure::CodeRefused => 10,
        enrol::Failure::Unreachable { .. } => 11,
        enrol::Failure::NotACode(_) | enrol::Failure::NoSink | enrol::Failure::BadSink(_) => 13,
        // A key registered remotely without a saved local enrollment needs
        // recovery; it is NOT a working enrollment we may report as success.
        enrol::Failure::KeyAlreadyEnrolled => 14,
        enrol::Failure::Other(_) => 12,
    }
}

fn unix_now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

fn heartbeat(state: &Path) -> Option<f64> {
    let file = std::fs::File::open(state.join("live.json")).ok()?;
    let mut bytes = Vec::new();
    file.take(64 * 1024 + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() > 64 * 1024 {
        return None;
    }
    let value: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    if value.get("agent_version")?.as_str()? != AGENT_VERSION {
        return None;
    }
    value.get("t")?.as_f64()
}

fn heartbeat_advanced(previous: Option<f64>, current: Option<f64>, now: f64) -> bool {
    current.is_some_and(|t| {
        t.is_finite() && t <= now && now - t < 10.0 && previous.is_none_or(|old| t > old)
    })
}

fn daemon_locked(state: &Path) -> bool {
    let Ok(file) = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(state.join("agent.lock"))
    else {
        return false;
    };
    let mut lock = fd_lock::RwLock::new(file);
    matches!(lock.try_write(), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_retry_preserves_enrollment_even_with_a_bad_or_spent_entry() {
        let dir = tempfile::tempdir().unwrap();
        let mut identity = Identity::load_or_create(dir.path()).unwrap();
        identity
            .set_enrolment("d_original", "https://sink.example")
            .unwrap();
        let key = std::fs::read(dir.path().join("identity.key")).unwrap();
        assert_eq!(enrol_if_needed(dir.path(), "spent-or-invalid", None), 0);
        assert_eq!(std::fs::read(dir.path().join("identity.key")).unwrap(), key);
        assert_eq!(
            Identity::load(dir.path())
                .unwrap()
                .unwrap()
                .device_id
                .as_deref(),
            Some("d_original")
        );
    }

    #[test]
    fn fresh_local_only_does_not_create_or_enrol_an_identity() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(enrol_if_needed(dir.path(), "", None), 0);
        assert!(Identity::load(dir.path()).unwrap().is_none());
        assert_eq!(enrol_if_needed(dir.path(), "bad", None), 13);
    }

    #[test]
    fn enrollment_errors_cannot_turn_into_success_or_expose_server_text() {
        assert_eq!(enrol_failure(&enrol::Failure::CodeRefused), 10);
        assert_eq!(
            enrol_failure(&enrol::Failure::Unreachable {
                host: "host".into(),
                why: "private".into()
            }),
            11
        );
        assert_eq!(enrol_failure(&enrol::Failure::Other("private".into())), 12);
        assert_eq!(enrol_failure(&enrol::Failure::KeyAlreadyEnrolled), 14);
    }

    /// The uninstaller's wait ends when no agent holds the lock, and says
    /// so when one still does: a lock file left by an agent that is gone,
    /// or none at all, is no agent.
    #[test]
    fn stopped_waits_for_the_lock_and_says_when_an_agent_still_holds_it() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(wait_stopped(dir.path(), Duration::ZERO), 0, "no lock file");
        let path = dir.path().join("agent.lock");
        std::fs::write(&path, "1234").unwrap();
        assert_eq!(wait_stopped(dir.path(), Duration::ZERO), 0, "a stale pid");
        let open = |path: &Path| {
            std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(path)
                .unwrap()
        };
        {
            let mut lock = fd_lock::RwLock::new(open(&path));
            let _held = lock.try_write().unwrap();
            let started = Instant::now();
            assert_eq!(wait_stopped(dir.path(), Duration::from_millis(300)), 21);
            assert!(started.elapsed() >= Duration::from_millis(300), "it waited");
        }
        // Let go while it waits: it ends without waiting out its limit.
        let (taken, held) = std::sync::mpsc::channel();
        let file = open(&path);
        let agent = std::thread::spawn(move || {
            let mut lock = fd_lock::RwLock::new(file);
            let _held = lock.try_write().unwrap();
            taken.send(()).unwrap();
            std::thread::sleep(Duration::from_millis(200));
        });
        held.recv().unwrap();
        let started = Instant::now();
        assert_eq!(wait_stopped(dir.path(), Duration::from_secs(30)), 0);
        assert!(started.elapsed() < Duration::from_secs(10));
        agent.join().unwrap();
    }

    #[test]
    fn stale_future_and_unchanged_live_files_do_not_prove_startup() {
        for current in [None, Some(80.0), Some(99.0), Some(101.0), Some(f64::NAN)] {
            assert!(!heartbeat_advanced(Some(99.0), current, 100.0));
        }
        assert!(heartbeat_advanced(Some(98.0), Some(99.0), 100.0));
        assert!(heartbeat_advanced(None, Some(99.0), 100.0));
    }

    #[test]
    fn readiness_requires_our_version_and_a_bounded_valid_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("live.json");
        for text in [
            "broken".into(),
            "x".repeat(65 * 1024),
            r#"{"t":99,"agent_version":"old"}"#.into(),
        ] {
            std::fs::write(&path, text).unwrap();
            assert_eq!(heartbeat(dir.path()), None);
        }
        std::fs::write(
            &path,
            serde_json::json!({"t":99,"agent_version":AGENT_VERSION}).to_string(),
        )
        .unwrap();
        assert_eq!(heartbeat(dir.path()), Some(99.0));
        assert!(!daemon_locked(dir.path()), "no daemon lock exists");
        std::fs::write(dir.path().join("agent.lock"), "1234").unwrap();
        assert!(
            !daemon_locked(dir.path()),
            "a stale PID file is not a running daemon"
        );
    }
}
