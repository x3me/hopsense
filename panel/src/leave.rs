//! "Leave this service", from the panel.
//!
//! The panel asks and never does. Leaving is the measurement loop's: it
//! owns the store, the upload queue and the identity it signs with, and it
//! is the one that tells the sink. So the confirmation in the window writes
//! `leave-request.json` (`hopsense_core::leave`), and the window reads the
//! loop's answer back out of `leave-result.json`. There is no network in any of
//! this, which keeps the panel's rule: the panel reads local
//! state and talks to nobody.
//!
//! A panel started with `--leave` opens at the confirmation
//! ([`leave_intent`]); it still asks. The Linux tray started it so until
//! 2026-10-12, when Leave moved to Settings there; no tray passes the flag
//! now, and it still works by hand.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use hopsense_core::leave::{self as files, Outcome, State as LeaveState};
use serde::Serialize;

use crate::{Dismiss, Paths, decide, dismiss};

#[derive(Default)]
pub struct State {
    /// A request is out: the window stays open until its answer is shown,
    /// whatever focus does.
    pub active: AtomicBool,
    /// Started with `--leave`, and not yet asked about by the page.
    intent: AtomicBool,
}

impl State {
    pub fn with_intent(intent: bool) -> State {
        State {
            active: AtomicBool::new(false),
            intent: AtomicBool::new(intent),
        }
    }
}

/// Where a request stands, as the page is told.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Status {
    /// `waiting` (nobody has taken it), `leaving` (the agent has it and is
    /// telling the service), or `done` (the outcome is in).
    pub state: &'static str,
    pub outcome: Option<Outcome>,
}

/// Write the request. Returns its id, which the page asks about.
pub fn request(dir: &Path, now: i64) -> Result<String, String> {
    if !dir.is_dir() {
        return Err("The agent's state could not be found, so it cannot be asked.".into());
    }
    files::write_request(dir, "panel", now)
        .map(|r| r.id)
        .map_err(|e| format!("The request could not be written: {e}"))
}

pub fn status(dir: &Path, id: &str) -> Status {
    if let Some(o) = files::read_outcome(dir).filter(|o| o.id == id) {
        return if o.state == LeaveState::Leaving {
            Status {
                state: "leaving",
                outcome: None,
            }
        } else {
            Status {
                state: "done",
                outcome: Some(o),
            }
        };
    }
    match files::pending(dir) {
        Some(r) if r.id == id => Status {
            state: "waiting",
            outcome: None,
        },
        // Taken, and the answer not written yet.
        _ => Status {
            state: "leaving",
            outcome: None,
        },
    }
}

/// Withdraw a request nobody took. `true` when it was withdrawn, so nothing
/// will happen; `false` when the agent already has it.
pub fn cancel(dir: &Path, id: &str) -> bool {
    files::withdraw(dir, id)
}

/// Whether the window was opened at the confirmation. Once: a page that
/// reloads does not ask again.
#[tauri::command]
pub fn leave_intent(state: tauri::State<'_, Arc<State>>) -> bool {
    state.intent.swap(false, Ordering::SeqCst)
}

#[tauri::command]
pub fn leave_request(
    paths: tauri::State<'_, Arc<Paths>>,
    state: tauri::State<'_, Arc<State>>,
    gate: tauri::State<'_, Dismiss>,
    cache: tauri::State<'_, Arc<Mutex<crate::PanelCache>>>,
) -> Result<String, String> {
    let _ = decide(&gate, dismiss::Event::Used);
    let id = request(&paths.state_dir, hopsense_core::wire::unix_now())?;
    // Held first, then released, as Support and Connect do: a refresh
    // finishing in between then sees the window held and lets go itself.
    state.active.store(true, Ordering::SeqCst);
    crate::release_panel_store(&cache);
    log::info!("panel: asked the agent to leave the service (request {id})");
    Ok(id)
}

#[tauri::command]
pub fn leave_status(
    id: String,
    paths: tauri::State<'_, Arc<Paths>>,
    state: tauri::State<'_, Arc<State>>,
) -> Status {
    let s = status(&paths.state_dir, &id);
    if s.state == "done" {
        state.active.store(false, Ordering::SeqCst);
    }
    s
}

#[tauri::command]
pub fn leave_cancel(
    id: String,
    paths: tauri::State<'_, Arc<Paths>>,
    state: tauri::State<'_, Arc<State>>,
) -> bool {
    let withdrawn = cancel(&paths.state_dir, &id);
    if withdrawn {
        state.active.store(false, Ordering::SeqCst);
    }
    withdrawn
}

#[cfg(test)]
mod tests {
    use super::*;

    fn left(id: &str) -> Outcome {
        Outcome {
            id: id.into(),
            at: 10,
            state: LeaveState::Left,
            sink: Some("sink".into()),
            device_id: Some("d_1".into()),
            answer: Some(files::SinkAnswer::Confirmed),
            set_aside: None,
            message: "Left Example ISP.".into(),
        }
    }

    /// The whole round trip as the page sees it: waiting while the file
    /// sits there, leaving once the agent took it, done with the agent's own
    /// words once it answered.
    #[test]
    fn a_request_is_followed_from_waiting_to_the_agents_answer() {
        let dir = tempfile::tempdir().unwrap();
        let id = request(dir.path(), 1000).unwrap();
        assert_eq!(status(dir.path(), &id).state, "waiting");
        let req = files::pending(dir.path()).unwrap();
        assert_eq!(req.id, id);
        assert_eq!(req.from, "panel");

        // What the loop does: claim it, say it is leaving, then answer.
        assert!(matches!(
            files::take(dir.path(), 1001),
            files::Taken::Request(_)
        ));
        assert_eq!(status(dir.path(), &id).state, "leaving");
        let mut leaving = left(&id);
        leaving.state = LeaveState::Leaving;
        files::write_outcome(dir.path(), &leaving).unwrap();
        assert_eq!(status(dir.path(), &id).state, "leaving");
        files::write_outcome(dir.path(), &left(&id)).unwrap();
        let done = status(dir.path(), &id);
        assert_eq!(done.state, "done");
        assert_eq!(done.outcome.unwrap().message, "Left Example ISP.");
        assert!(!cancel(dir.path(), &id), "too late to withdraw");
    }

    /// An older answer in the file is never taken for this request's.
    #[test]
    fn an_earlier_outcome_is_not_this_requests_answer() {
        let dir = tempfile::tempdir().unwrap();
        files::write_outcome(dir.path(), &left("an-earlier-one")).unwrap();
        let id = request(dir.path(), 1000).unwrap();
        assert_eq!(status(dir.path(), &id).state, "waiting");
    }

    #[test]
    fn a_request_nobody_took_is_withdrawn_and_then_never_taken() {
        let dir = tempfile::tempdir().unwrap();
        let id = request(dir.path(), 1000).unwrap();
        assert!(cancel(dir.path(), &id));
        assert_eq!(files::take(dir.path(), 1001), files::Taken::Nothing);
    }

    #[test]
    fn with_no_state_directory_there_is_nobody_to_ask() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("no-agent-here");
        assert!(request(&missing, 1000).is_err());
        assert!(
            !missing.exists(),
            "the panel never creates the agent's state"
        );
    }

    #[test]
    fn the_intent_is_taken_once() {
        let s = State::with_intent(true);
        assert!(s.intent.swap(false, Ordering::SeqCst));
        assert!(!s.intent.swap(false, Ordering::SeqCst));
        assert!(!State::default().intent.load(Ordering::SeqCst));
    }
}
