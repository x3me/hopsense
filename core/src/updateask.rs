//! Asking the running agent to update now, from a terminal (2026-11-19), as
//! the files that carry it between processes.
//!
//! `hopsense-agent update` asks and never installs, as the panel does with
//! leaving (`leave`) and connecting (`connect`): the measurement loop is the
//! one place an install starts from, so a request from a terminal takes the
//! menu's own path there and cannot collide with the schedule's run.
//!
//! - **`update-request.json`** is written whole by the terminal. It names
//!   nothing to install and nowhere to fetch it from: which release, and
//!   from where, stay the loop's to decide. It is claimed by renaming and
//!   removed at once, and one older than [`REQUEST_MAX_AGE_S`] is removed
//!   unread, so a request nobody took never updates a computer later.
//! - **`update-answer.json`** is the agent's answer, carrying the request's
//!   id so a terminal reads its own and never an older one. It is written
//!   again as the update moves on, the last time by the agent the install
//!   started.

use std::fs;
use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::leave::{new_id, read_json};

pub const REQUEST_FILE: &str = "update-request.json";
pub const ANSWER_FILE: &str = "update-answer.json";

/// A request this old is never honoured: one left behind by a terminal
/// that gave up must not update the computer whenever the agent next looks.
pub const REQUEST_MAX_AGE_S: i64 = 120;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request {
    pub id: String,
    pub at: i64,
    pub from: String,
}

/// Where an update asked for from a terminal stands, as the answer says it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum State {
    /// The agent took the request and is asking its service what is newest.
    Checking,
    /// The updater is running, for `version`.
    Installing,
    /// The agent now running is `version`, the one the install put there.
    Installed,
    /// Nothing newer is offered: `version` is the one running.
    Current,
    /// Nothing was installed; `message` says why.
    Failed,
}

impl State {
    /// Whether this is the last thing the agent will say about the request.
    pub fn settled(self) -> bool {
        matches!(self, State::Installed | State::Current | State::Failed)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Answer {
    pub id: String,
    pub at: i64,
    pub state: State,
    /// The version the state is about, where it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// Why nothing was installed, as the update's own outcome says it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub message: String,
}

/// Ask the agent to update. Replaces an earlier request: one computer, one
/// update.
pub fn write_request(dir: &Path, from: &str, now: i64) -> io::Result<Request> {
    let req = Request {
        id: new_id(),
        at: now,
        from: from.chars().take(16).collect(),
    };
    let body = serde_json::to_vec(&req).map_err(io::Error::other)?;
    crate::atomic::write(
        &dir.join(REQUEST_FILE),
        &body,
        crate::atomic::Claim::Replace,
    )?;
    Ok(req)
}

/// The request waiting to be taken, if there is one.
pub fn pending(dir: &Path) -> Option<Request> {
    read_json(&dir.join(REQUEST_FILE))
}

/// What [`take`] found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Taken {
    Nothing,
    /// A request, claimed: nobody else can take or withdraw it now.
    Request(Request),
    /// Something was there and was removed without being honoured.
    Discarded(String),
}

/// The agent's side: look (a `stat`), claim by renaming, read what was
/// claimed and remove it.
pub fn take(dir: &Path, now: i64) -> Taken {
    let path = dir.join(REQUEST_FILE);
    if fs::symlink_metadata(&path).is_err() {
        return Taken::Nothing;
    }
    let claimed = dir.join(format!("{REQUEST_FILE}.{}.taken", std::process::id()));
    if fs::rename(&path, &claimed).is_err() {
        // Withdrawn between the look and the claim.
        return Taken::Nothing;
    }
    let read: Option<Request> = read_json(&claimed);
    let _ = fs::remove_file(&claimed);
    match read {
        None => Taken::Discarded("not an update request".into()),
        Some(r) if r.id.is_empty() || r.id.len() > 64 => {
            Taken::Discarded("an update request with no usable id".into())
        }
        Some(r) if now - r.at > REQUEST_MAX_AGE_S => Taken::Discarded(format!(
            "an update request {} s old; not honoured",
            now - r.at
        )),
        Some(r) if r.at - now > REQUEST_MAX_AGE_S => {
            Taken::Discarded("an update request dated in the future; not honoured".into())
        }
        Some(r) => Taken::Request(r),
    }
}

/// The terminal's side, when nothing took the request in time: remove it if
/// it is still ours. `true` means withdrawn, so nothing will happen.
pub fn withdraw(dir: &Path, id: &str) -> bool {
    match pending(dir) {
        Some(r) if r.id == id => fs::remove_file(dir.join(REQUEST_FILE)).is_ok(),
        _ => false,
    }
}

pub fn write_answer(dir: &Path, answer: &Answer) -> io::Result<()> {
    let body = serde_json::to_vec_pretty(answer).map_err(io::Error::other)?;
    crate::atomic::write(&dir.join(ANSWER_FILE), &body, crate::atomic::Claim::Replace)
}

pub fn read_answer(dir: &Path) -> Option<Answer> {
    read_json(&dir.join(ANSWER_FILE))
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_795_000_000;

    #[test]
    fn a_request_is_taken_once_and_leaves_nothing_behind() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(take(dir.path(), NOW), Taken::Nothing);
        let req = write_request(dir.path(), "cli", NOW).unwrap();
        assert_eq!(req.from, "cli");
        assert_eq!(pending(dir.path()), Some(req.clone()));
        assert_eq!(take(dir.path(), NOW + 2), Taken::Request(req));
        assert_eq!(take(dir.path(), NOW + 4), Taken::Nothing);
        assert_eq!(pending(dir.path()), None);
        let left: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert!(left.is_empty(), "{left:?}");
    }

    /// A request names nothing to install and nowhere to fetch it from:
    /// what a terminal can write is only "now".
    #[test]
    fn a_request_says_only_who_asked_and_when() {
        let dir = tempfile::tempdir().unwrap();
        let req = write_request(dir.path(), "cli", NOW).unwrap();
        let on_disk: serde_json::Value =
            serde_json::from_slice(&fs::read(dir.path().join(REQUEST_FILE)).unwrap()).unwrap();
        let mut fields: Vec<_> = on_disk.as_object().unwrap().keys().cloned().collect();
        fields.sort();
        assert_eq!(fields, ["at", "from", "id"]);
        assert_eq!(req.at, NOW);
        assert!(!req.id.is_empty());
    }

    #[test]
    fn a_request_left_too_long_or_dated_ahead_is_removed_unread() {
        let dir = tempfile::tempdir().unwrap();
        write_request(dir.path(), "cli", NOW).unwrap();
        assert!(matches!(
            take(dir.path(), NOW + REQUEST_MAX_AGE_S + 1),
            Taken::Discarded(_)
        ));
        assert_eq!(pending(dir.path()), None, "removed, not left for later");

        write_request(dir.path(), "cli", NOW + REQUEST_MAX_AGE_S + 1).unwrap();
        assert!(matches!(take(dir.path(), NOW), Taken::Discarded(_)));
        assert_eq!(pending(dir.path()), None);

        write_request(dir.path(), "cli", NOW).unwrap();
        assert!(matches!(
            take(dir.path(), NOW + REQUEST_MAX_AGE_S),
            Taken::Request(_)
        ));
    }

    #[test]
    fn what_is_not_a_request_is_removed_and_never_honoured() {
        let dir = tempfile::tempdir().unwrap();
        for junk in ["", "{", "[1,2]", r#"{"id":"","at":1,"from":"cli"}"#] {
            fs::write(dir.path().join(REQUEST_FILE), junk).unwrap();
            assert!(
                matches!(take(dir.path(), NOW), Taken::Discarded(_)),
                "{junk:?}"
            );
            assert!(!dir.path().join(REQUEST_FILE).exists(), "{junk:?}");
        }
        let long = format!(r#"{{"id":"{}","at":{NOW},"from":"cli"}}"#, "a".repeat(65));
        fs::write(dir.path().join(REQUEST_FILE), long).unwrap();
        assert!(matches!(take(dir.path(), NOW), Taken::Discarded(_)));
    }

    #[test]
    fn a_request_nobody_took_is_withdrawn_by_the_one_who_wrote_it() {
        let dir = tempfile::tempdir().unwrap();
        let req = write_request(dir.path(), "cli", NOW).unwrap();
        assert!(!withdraw(dir.path(), "another"), "never somebody else's");
        assert_eq!(pending(dir.path()), Some(req.clone()));
        assert!(withdraw(dir.path(), &req.id));
        assert_eq!(take(dir.path(), NOW), Taken::Nothing);
        assert!(!withdraw(dir.path(), &req.id), "nothing left to withdraw");
    }

    #[test]
    fn an_answer_is_read_back_as_written_and_replaced_as_the_update_moves_on() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(read_answer(dir.path()), None);
        let mut a = Answer {
            id: "r1".into(),
            at: NOW,
            state: State::Installing,
            version: Some("9.9.9".into()),
            message: String::new(),
        };
        write_answer(dir.path(), &a).unwrap();
        assert_eq!(read_answer(dir.path()), Some(a.clone()));
        a.state = State::Failed;
        a.message = "the archive's signature did not verify".into();
        write_answer(dir.path(), &a).unwrap();
        assert_eq!(read_answer(dir.path()), Some(a));
    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(512))]

        /// Whatever is in the request file: never a panic, nothing left
        /// behind, and only a request with a usable id from the last two
        /// minutes is honoured.
        #[test]
        fn arbitrary_bytes_in_the_request_file_are_never_honoured_by_mistake(
            bytes in proptest::collection::vec(proptest::prelude::any::<u8>(), 0..512),
            wrap in proptest::prelude::any::<bool>(),
            at in (NOW - 400)..(NOW + 400),
        ) {
            let dir = tempfile::tempdir().unwrap();
            // Half the cases are a well-formed request around the bytes, so
            // the gates past the parser are reached too.
            let body = if wrap {
                let id: String = bytes.iter().map(|b| char::from(b'a' + b % 26)).collect();
                format!(r#"{{"id":"{id}","at":{at},"from":"cli"}}"#).into_bytes()
            } else {
                bytes
            };
            fs::write(dir.path().join(REQUEST_FILE), &body).unwrap();
            match take(dir.path(), NOW) {
                Taken::Request(r) => {
                    proptest::prop_assert!(!r.id.is_empty() && r.id.len() <= 64);
                    proptest::prop_assert!((NOW - r.at).abs() <= REQUEST_MAX_AGE_S);
                }
                Taken::Discarded(_) => {}
                Taken::Nothing => proptest::prop_assert!(false, "a file was there"),
            }
            proptest::prop_assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
        }
    }

    #[test]
    fn the_states_are_spelled_on_disk_as_the_contract_says() {
        let spelled = |s: State| serde_json::to_string(&s).unwrap();
        assert_eq!(spelled(State::Checking), r#""checking""#);
        assert_eq!(spelled(State::Installing), r#""installing""#);
        assert_eq!(spelled(State::Installed), r#""installed""#);
        assert_eq!(spelled(State::Current), r#""current""#);
        assert_eq!(spelled(State::Failed), r#""failed""#);
        assert!(!State::Checking.settled() && !State::Installing.settled());
        assert!(State::Installed.settled() && State::Current.settled() && State::Failed.settled());
    }
}
