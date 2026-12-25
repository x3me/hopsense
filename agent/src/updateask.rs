//! `hopsense-agent update`: the terminal's half
//! (since 2026-11-19).
//!
//! For a computer with no tray icon, or reached over SSH. The command
//! installs nothing and fetches nothing: it leaves the running agent a
//! request (`hopsense_core::updateask`) and waits for its answer. The loop
//! takes the path the menu's "Update and restart" takes, so which release,
//! from where, and every check on it stay where they were.
//!
//! macOS and Linux, where the loop installs; Windows updates by its
//! installer.

use std::io::Write;
use std::path::Path;
use std::time::Duration;

use hopsense_core::updateask::{self as files, State};

/// How long the command waits for a running loop to take its request: the
/// loop looks every `daemon::UPDATE_ASK_POLL_S`, so this is plenty and is
/// well inside `files::REQUEST_MAX_AGE_S`.
pub const PICKUP_S: f64 = 30.0;
/// And then for the loop to say what its service offers: the version call
/// is given up after `daemon::UPLOAD_INFLIGHT_MAX_S`, with room.
pub const CHECK_S: f64 = 150.0;
/// And, once the updater runs, for the agent it starts to say how it went:
/// the download's own bound (five minutes on Linux), the swap, the restart
/// and the new agent's first look, with room.
pub const INSTALL_S: f64 = 420.0;
pub const POLL: Duration = Duration::from_millis(250);

/// The terminal, as `update` sees it.
pub struct Console<'a> {
    pub out: &'a mut dyn Write,
    pub err: &'a mut dyn Write,
}

/// Everything outside the decision: the clock, the wait, and whether an
/// agent is running on this state folder.
pub struct World<'a> {
    pub now: &'a mut dyn FnMut() -> f64,
    pub sleep: &'a mut dyn FnMut(Duration),
    pub running: &'a mut dyn FnMut(&Path) -> bool,
}

/// Whether an agent holds `state_dir`'s lock (`agent.lock`, taken by `run`
/// for as long as it runs). No file is no agent.
pub fn agent_running(state_dir: &Path) -> bool {
    let Ok(file) = std::fs::File::open(state_dir.join("agent.lock")) else {
        return false;
    };
    let mut lock = fd_lock::RwLock::new(file);
    matches!(lock.try_write(), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock)
}

/// Returns the process's exit code: 0 when this computer now runs the
/// newest version its service offers (installed just now, or already), 1
/// when it does not or nobody could tell.
pub fn update(
    state_dir: &Path,
    brand: &str,
    console: &mut Console<'_>,
    world: &mut World<'_>,
) -> i32 {
    if !(world.running)(state_dir) {
        let _ = writeln!(
            console.err,
            "{brand} is not running, so nothing was updated. Start it and run this again."
        );
        return 1;
    }
    let started = (world.now)();
    let req = match files::write_request(state_dir, "cli", started as i64) {
        Ok(r) => r,
        Err(e) => {
            let _ = writeln!(
                console.err,
                "The request to update could not be written: {e}"
            );
            return 1;
        }
    };
    let _ = writeln!(console.out, "Asking the running {brand} to update...");
    // When the loop took the request, and when it said the updater runs.
    let mut taken: Option<f64> = None;
    let mut installing: Option<(f64, Option<String>)> = None;
    loop {
        let now = (world.now)();
        if let Some(a) = files::read_answer(state_dir).filter(|a| a.id == req.id) {
            taken.get_or_insert(now);
            match a.state {
                State::Checking => {}
                State::Installing => {
                    if installing.is_none() {
                        let _ = match &a.version {
                            Some(v) => writeln!(console.out, "Installing {v}..."),
                            None => writeln!(console.out, "Installing the update..."),
                        };
                        installing = Some((now, a.version));
                    }
                }
                State::Installed => {
                    let _ = match &a.version {
                        Some(v) => writeln!(console.out, "Updated to {v}."),
                        None => writeln!(console.out, "Updated."),
                    };
                    return 0;
                }
                State::Current => {
                    let _ = match &a.version {
                        Some(v) => writeln!(console.out, "{brand} {v} is the newest version."),
                        None => writeln!(console.out, "{brand} is up to date."),
                    };
                    return 0;
                }
                State::Failed => {
                    let _ = match sentence(&a.message) {
                        Some(why) => writeln!(console.err, "{brand} was not updated. {why}"),
                        None => writeln!(console.err, "{brand} was not updated."),
                    };
                    return 1;
                }
            }
        }
        if taken.is_none() && files::pending(state_dir).is_none_or(|p| p.id != req.id) {
            taken = Some(now);
        }
        match (taken, &installing) {
            (None, _) if now - started > PICKUP_S => {
                if files::withdraw(state_dir, &req.id) {
                    let _ = writeln!(
                        console.err,
                        "The running {brand} did not take the request within {PICKUP_S:.0} s; \
                         nothing was changed."
                    );
                    return 1;
                }
                // Taken between the look and the withdrawal.
                taken = Some(now);
            }
            (Some(at), None) if now - at > CHECK_S => {
                let _ = writeln!(
                    console.err,
                    "The running {brand} took the request and has not answered. {VERSION_HINT}"
                );
                return 1;
            }
            (_, Some((at, version))) if now - at > INSTALL_S => {
                let what = match version {
                    Some(v) => format!("installing {v}"),
                    None => "the install".into(),
                };
                let _ = writeln!(
                    console.err,
                    "{brand} has not said how {what} went. {VERSION_HINT}"
                );
                return 1;
            }
            _ => {}
        }
        (world.sleep)(POLL);
    }
}

/// Where to look when the wait ended with no answer: a new process runs
/// whichever copy is installed now.
const VERSION_HINT: &str = "`hopsense-agent --version` says which version is installed.";

/// A reason as a sentence of its own: the updaters' reasons are clauses
/// ("an update is already being installed"), the loop's are sentences.
/// `None` for no reason at all.
fn sentence(reason: &str) -> Option<String> {
    let reason = reason.trim();
    let mut chars = reason.chars();
    let first = chars.next()?;
    let mut s: String = first.to_uppercase().chain(chars).collect();
    if !s.ends_with(['.', '!', '?']) {
        s.push('.');
    }
    Some(s)
}

#[cfg(test)]
mod tests {
    use super::*;
    use files::Answer;
    use std::cell::{Cell, RefCell};

    const T0: f64 = 1_795_000_000.0;

    /// What the running agent does, as the command sees it: at each time
    /// (seconds after the start) one thing done to the state folder.
    type Step<'a> = (f64, Box<dyn FnMut(&Path) + 'a>);

    /// Run `update` against a scripted agent. The fake clock moves only
    /// when the command sleeps.
    fn run(dir: &Path, running: bool, mut script: Vec<Step<'_>>) -> (i32, String, String, f64) {
        let clock = Cell::new(T0);
        let done = RefCell::new(vec![false; script.len()]);
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = update(
            dir,
            "HopSense",
            &mut Console {
                out: &mut out,
                err: &mut err,
            },
            &mut World {
                now: &mut || clock.get(),
                sleep: &mut |d| {
                    clock.set(clock.get() + d.as_secs_f64());
                    for (i, (at, step)) in script.iter_mut().enumerate() {
                        if !done.borrow()[i] && clock.get() - T0 >= *at {
                            done.borrow_mut()[i] = true;
                            step(dir);
                        }
                    }
                },
                running: &mut |_| running,
            },
        );
        (
            code,
            String::from_utf8(out).unwrap(),
            String::from_utf8(err).unwrap(),
            clock.get() - T0,
        )
    }

    /// The agent takes the request and says `state` about it.
    fn takes(state: State, version: Option<&str>, message: &str) -> Box<dyn FnMut(&Path)> {
        let (version, message) = (version.map(str::to_string), message.to_string());
        Box::new(move |dir| {
            let files::Taken::Request(req) = files::take(dir, T0 as i64) else {
                panic!("no request to take");
            };
            says_for(dir, &req.id, state, version.as_deref(), &message);
        })
    }

    /// The agent says `state` about the request it took earlier.
    fn says(state: State, version: Option<&str>, message: &str) -> Box<dyn FnMut(&Path)> {
        let (version, message) = (version.map(str::to_string), message.to_string());
        Box::new(move |dir| {
            let id = files::read_answer(dir).expect("an answer to move on").id;
            says_for(dir, &id, state, version.as_deref(), &message);
        })
    }

    fn says_for(dir: &Path, id: &str, state: State, version: Option<&str>, message: &str) {
        files::write_answer(
            dir,
            &Answer {
                id: id.into(),
                at: T0 as i64,
                state,
                version: version.map(str::to_string),
                message: message.into(),
            },
        )
        .unwrap();
    }

    #[test]
    fn with_no_agent_running_nothing_is_asked() {
        let dir = tempfile::tempdir().unwrap();
        let (code, out, err, waited) = run(dir.path(), false, vec![]);
        assert_eq!(code, 1);
        assert_eq!(
            err,
            "HopSense is not running, so nothing was updated. Start it and run this again.\n"
        );
        assert!(out.is_empty(), "{out}");
        assert_eq!(waited, 0.0, "nothing to wait for");
        assert!(files::pending(dir.path()).is_none(), "and nothing left");
    }

    #[test]
    fn the_newest_version_already_running_is_said_and_is_success() {
        let dir = tempfile::tempdir().unwrap();
        let (code, out, err, _) = run(
            dir.path(),
            true,
            vec![
                (2.0, takes(State::Checking, None, "")),
                (3.0, says(State::Current, Some("0.1.80"), "")),
            ],
        );
        assert_eq!(code, 0, "{err}");
        assert_eq!(
            out,
            "Asking the running HopSense to update...\n\
             HopSense 0.1.80 is the newest version.\n"
        );
        assert!(err.is_empty(), "{err}");
    }

    #[test]
    fn an_install_is_followed_to_its_end() {
        let dir = tempfile::tempdir().unwrap();
        let (code, out, err, waited) = run(
            dir.path(),
            true,
            vec![
                (2.0, takes(State::Checking, None, "")),
                (4.0, says(State::Installing, Some("0.1.81"), "")),
                (95.0, says(State::Installed, Some("0.1.81"), "")),
            ],
        );
        assert_eq!(code, 0, "{err}");
        assert_eq!(
            out,
            "Asking the running HopSense to update...\n\
             Installing 0.1.81...\n\
             Updated to 0.1.81.\n"
        );
        assert!(err.is_empty(), "{err}");
        assert!((95.0..96.0).contains(&waited), "{waited}");
    }

    #[test]
    fn a_failure_is_said_with_its_reason_and_is_not_success() {
        for (reason, said) in [
            (
                "The service did not answer.",
                "HopSense was not updated. The service did not answer.\n",
            ),
            (
                "an update is already being installed",
                "HopSense was not updated. An update is already being installed.\n",
            ),
            ("", "HopSense was not updated.\n"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let (code, out, err, _) = run(
                dir.path(),
                true,
                vec![(2.0, takes(State::Failed, Some("0.1.81"), reason))],
            );
            assert_eq!(code, 1);
            assert_eq!(err, said);
            assert_eq!(out, "Asking the running HopSense to update...\n");
        }
    }

    /// An agent too old to know the request, or one that is stuck: the
    /// request is taken back, so nothing updates later behind the person.
    #[test]
    fn a_request_nobody_takes_is_withdrawn() {
        let dir = tempfile::tempdir().unwrap();
        let (code, _, err, waited) = run(dir.path(), true, vec![]);
        assert_eq!(code, 1);
        assert_eq!(
            err,
            "The running HopSense did not take the request within 30 s; nothing was changed.\n"
        );
        assert!((PICKUP_S..PICKUP_S + 1.0).contains(&waited), "{waited}");
        assert!(files::pending(dir.path()).is_none(), "withdrawn");
    }

    #[test]
    fn an_agent_that_takes_the_request_and_says_no_more_is_not_waited_for_for_ever() {
        let dir = tempfile::tempdir().unwrap();
        let (code, _, err, waited) = run(
            dir.path(),
            true,
            vec![(2.0, takes(State::Checking, None, ""))],
        );
        assert_eq!(code, 1);
        assert_eq!(
            err,
            "The running HopSense took the request and has not answered. \
             `hopsense-agent --version` says which version is installed.\n"
        );
        assert!((CHECK_S..CHECK_S + 3.0).contains(&waited), "{waited}");
    }

    #[test]
    fn an_install_that_never_says_how_it_went_is_not_waited_for_for_ever() {
        let dir = tempfile::tempdir().unwrap();
        let (code, out, err, waited) = run(
            dir.path(),
            true,
            vec![
                (2.0, takes(State::Checking, None, "")),
                (10.0, says(State::Installing, Some("0.1.81"), "")),
            ],
        );
        assert_eq!(code, 1);
        assert!(out.ends_with("Installing 0.1.81...\n"), "{out}");
        assert_eq!(
            err,
            "HopSense has not said how installing 0.1.81 went. \
             `hopsense-agent --version` says which version is installed.\n"
        );
        assert!(
            (10.0 + INSTALL_S..10.0 + INSTALL_S + 1.0).contains(&waited),
            "{waited}"
        );
    }

    /// An answer left by an earlier request is somebody else's, whatever
    /// it says.
    #[test]
    fn an_earlier_requests_answer_is_never_read_as_this_ones() {
        let dir = tempfile::tempdir().unwrap();
        says_for(
            dir.path(),
            "an-earlier-one",
            State::Installed,
            Some("0.1.79"),
            "",
        );
        let (code, out, err, _) = run(dir.path(), true, vec![]);
        assert_eq!(code, 1, "{out}");
        assert!(!out.contains("Updated"), "{out}");
        assert!(err.contains("did not take the request"), "{err}");
    }

    /// An answer with no version (an updater's outcome that named none)
    /// still ends the wait in plain words.
    #[test]
    fn an_answer_with_no_version_is_still_said() {
        let dir = tempfile::tempdir().unwrap();
        let (code, out, _, _) = run(
            dir.path(),
            true,
            vec![
                (2.0, takes(State::Installing, None, "")),
                (20.0, says(State::Installed, None, "")),
            ],
        );
        assert_eq!(code, 0);
        assert!(
            out.ends_with("Installing the update...\nUpdated.\n"),
            "{out}"
        );

        let dir = tempfile::tempdir().unwrap();
        let (code, out, _, _) = run(
            dir.path(),
            true,
            vec![(2.0, takes(State::Current, None, ""))],
        );
        assert_eq!(code, 0);
        assert!(out.ends_with("HopSense is up to date.\n"), "{out}");
    }

    #[test]
    fn a_lock_nobody_holds_is_no_agent() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!agent_running(dir.path()), "no lock file");
        let path = dir.path().join("agent.lock");
        std::fs::write(&path, b"").unwrap();
        assert!(!agent_running(dir.path()), "a lock nobody holds");
        let mut held = fd_lock::RwLock::new(std::fs::File::open(&path).unwrap());
        let _guard = held.try_write().unwrap();
        assert!(agent_running(dir.path()), "held by a running agent");
    }
}
