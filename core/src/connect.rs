//! Connecting this computer to a service from the panel (2026-10-24), as the
//! files that carry it between processes.
//!
//! The panel asks and never does, as with leaving (`leave`): enrolling talks
//! to a sink and writes the identity the measurement loop signs with, so the
//! agent does it, and the panel stays a window that reads local files.
//! This is the panel's second network action, beside the report's Send,
//! allowed the day it was built (decided 2026-10-24).
//!
//! - **`connect-request.json`** is written whole by the panel: what the
//!   person pasted and the server they typed beside a bare code. It holds an
//!   enrolment code, a short-lived capability, so it is written owner-only
//!   (`atomic::write`), claimed by renaming and removed at once, and a
//!   request older than [`REQUEST_MAX_AGE_S`] is removed unread.
//! - **`connect-result.json`** is the agent's answer, carrying the request's
//!   id so the panel reads its own and never an older one. It never repeats
//!   the code.
//! - **Signing in** (2026-10-24):
//!   a request may instead ask to sign in to one of the brand's home
//!   services. The agent answers `signing-in` with the page to open
//!   (`crate::pairing`), and keeps asking the service until the person adds
//!   the computer there. **`connect-cancel.json`**, written by the panel,
//!   stops it.

use std::fs;
use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::leave::{new_id, read_json};

pub const REQUEST_FILE: &str = "connect-request.json";
pub const RESULT_FILE: &str = "connect-result.json";
pub const CANCEL_FILE: &str = "connect-cancel.json";

/// A request this old is never honoured: one left behind by a panel that
/// closed must not enrol the computer whenever the agent next starts.
pub const REQUEST_MAX_AGE_S: i64 = 120;

/// The most of what was pasted a request carries. A link with the message
/// around it fits; anything longer is not an enrolment.
pub const MAX_ENTRY_CHARS: usize = 600;

/// The most of a typed server address a request carries.
pub const MAX_SERVER_CHARS: usize = 300;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request {
    pub id: String,
    pub at: i64,
    pub from: String,
    /// What the person pasted: a link, a code, or the line around either.
    pub entry: String,
    /// The server they typed beside a bare code; empty with a link. With
    /// `sign_in`, the home service to sign in to.
    #[serde(default)]
    pub server: String,
    /// Sign in to `server` in the browser instead of entering a code.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sign_in: bool,
}

/// Where a connection stands, as the result file says it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum State {
    /// The agent claimed the request and is asking the server.
    Connecting,
    /// Waiting for the person to sign in and add the computer, at `open`.
    SigningIn,
    Connected,
    Failed,
    /// Stopped from the panel while signing in.
    Cancelled,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Outcome {
    pub id: String,
    pub at: i64,
    pub state: State,
    /// The service it is now connected to, by its name.
    #[serde(default)]
    pub service: Option<String>,
    /// What the person is told, in full.
    #[serde(default)]
    pub message: String,
    /// While signing in: the page where the computer is added. It carries
    /// the pairing id, never the secret.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open: Option<String>,
}

/// Ask the agent to connect. Replaces an earlier request: one computer, one
/// enrolment.
pub fn write_request(
    dir: &Path,
    from: &str,
    entry: &str,
    server: &str,
    now: i64,
) -> io::Result<Request> {
    let req = Request {
        id: new_id(),
        at: now,
        from: from.chars().take(16).collect(),
        entry: entry.trim().chars().take(MAX_ENTRY_CHARS).collect(),
        server: server.trim().chars().take(MAX_SERVER_CHARS).collect(),
        sign_in: false,
    };
    write(dir, req)
}

/// Ask the agent to sign in to `service`, one of the brand's home services.
pub fn write_sign_in(dir: &Path, from: &str, service: &str, now: i64) -> io::Result<Request> {
    let req = Request {
        id: new_id(),
        at: now,
        from: from.chars().take(16).collect(),
        entry: String::new(),
        server: service.trim().chars().take(MAX_SERVER_CHARS).collect(),
        sign_in: true,
    };
    write(dir, req)
}

fn write(dir: &Path, req: Request) -> io::Result<Request> {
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
/// claimed and remove it, so the code is on disk no longer than it waited.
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
        None => Taken::Discarded("not a connect request".into()),
        Some(r) if r.id.is_empty() || r.id.len() > 64 => {
            Taken::Discarded("a connect request with no usable id".into())
        }
        Some(r) if now - r.at > REQUEST_MAX_AGE_S => Taken::Discarded(format!(
            "a connect request {} s old; not honoured",
            now - r.at
        )),
        Some(r) if r.at - now > REQUEST_MAX_AGE_S => {
            Taken::Discarded("a connect request dated in the future; not honoured".into())
        }
        Some(r) => Taken::Request(r),
    }
}

/// The panel's side, when nothing took the request in time: remove it if it
/// is still ours. `true` means withdrawn, so nothing will happen.
pub fn withdraw(dir: &Path, id: &str) -> bool {
    match pending(dir) {
        Some(r) if r.id == id => fs::remove_file(dir.join(REQUEST_FILE)).is_ok(),
        _ => false,
    }
}

pub fn write_outcome(dir: &Path, outcome: &Outcome) -> io::Result<()> {
    let body = serde_json::to_vec_pretty(outcome).map_err(io::Error::other)?;
    crate::atomic::write(&dir.join(RESULT_FILE), &body, crate::atomic::Claim::Replace)
}

pub fn read_outcome(dir: &Path) -> Option<Outcome> {
    read_json(&dir.join(RESULT_FILE))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Cancel {
    id: String,
    at: i64,
}

/// The panel's side: stop the sign-in that request `id` started.
pub fn write_cancel(dir: &Path, id: &str, now: i64) -> io::Result<()> {
    let body = serde_json::to_vec(&Cancel {
        id: id.into(),
        at: now,
    })
    .map_err(io::Error::other)?;
    crate::atomic::write(&dir.join(CANCEL_FILE), &body, crate::atomic::Claim::Replace)
}

/// The agent's side: the request a cancel names, removed as it is read.
/// A `stat` when there is none.
pub fn take_cancel(dir: &Path) -> Option<String> {
    let path = dir.join(CANCEL_FILE);
    fs::symlink_metadata(&path).ok()?;
    let read: Option<Cancel> = read_json(&path);
    let _ = fs::remove_file(&path);
    read.map(|c| c.id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_is_taken_once_and_leaves_nothing_behind() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(take(dir.path(), 1000), Taken::Nothing);
        let req = write_request(dir.path(), "panel", " K7QM-4TZX ", " in.example ", 1000).unwrap();
        assert_eq!(req.entry, "K7QM-4TZX");
        assert_eq!(req.server, "in.example");
        assert_eq!(pending(dir.path()), Some(req.clone()));
        assert_eq!(take(dir.path(), 1002), Taken::Request(req.clone()));
        assert_eq!(take(dir.path(), 1003), Taken::Nothing, "claimed means gone");
        assert!(!withdraw(dir.path(), &req.id), "too late to withdraw");
        // The code is a capability: no claimed copy stays on disk.
        let names: Vec<_> = fs::read_dir(dir.path()).unwrap().flatten().collect();
        assert!(names.is_empty(), "nothing left behind: {names:?}");
    }

    #[cfg(unix)]
    #[test]
    fn the_request_is_readable_by_its_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        write_request(dir.path(), "panel", "K7QM-4TZX", "", 1000).unwrap();
        let mode = fs::metadata(dir.path().join(REQUEST_FILE))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o077, 0, "mode {mode:o}");
    }

    #[test]
    fn a_withdrawn_request_is_never_taken() {
        let dir = tempfile::tempdir().unwrap();
        let req = write_request(dir.path(), "panel", "K7QM-4TZX", "", 1000).unwrap();
        assert!(withdraw(dir.path(), &req.id));
        assert_eq!(take(dir.path(), 1001), Taken::Nothing);
    }

    #[test]
    fn a_stale_or_future_request_is_removed_unread() {
        let dir = tempfile::tempdir().unwrap();
        write_request(dir.path(), "panel", "K7QM-4TZX", "", 1000).unwrap();
        assert!(matches!(
            take(dir.path(), 1000 + REQUEST_MAX_AGE_S + 1),
            Taken::Discarded(_)
        ));
        assert!(!dir.path().join(REQUEST_FILE).exists());
        write_request(dir.path(), "panel", "K7QM-4TZX", "", 5000).unwrap();
        assert!(matches!(take(dir.path(), 1000), Taken::Discarded(_)));
        assert!(!dir.path().join(REQUEST_FILE).exists());
    }

    #[test]
    fn something_that_is_not_a_request_is_removed() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(REQUEST_FILE), b"connect please").unwrap();
        assert!(matches!(take(dir.path(), 1000), Taken::Discarded(_)));
        assert!(!dir.path().join(REQUEST_FILE).exists());
    }

    #[test]
    fn an_overlong_paste_is_cut_to_the_cap() {
        let dir = tempfile::tempdir().unwrap();
        let long = "x".repeat(MAX_ENTRY_CHARS * 3);
        let req = write_request(dir.path(), "panel", &long, &long, 1000).unwrap();
        assert_eq!(req.entry.chars().count(), MAX_ENTRY_CHARS);
        assert_eq!(req.server.chars().count(), MAX_SERVER_CHARS);
        assert_eq!(
            pending(dir.path()),
            Some(req),
            "and still fits the read cap"
        );
    }

    #[test]
    fn an_outcome_round_trips_and_never_carries_the_code() {
        let dir = tempfile::tempdir().unwrap();
        let o = Outcome {
            id: "abc".into(),
            at: 1,
            state: State::Connected,
            service: Some("Example ISP".into()),
            message: "Connected to Example ISP.".into(),
            open: None,
        };
        write_outcome(dir.path(), &o).unwrap();
        assert_eq!(read_outcome(dir.path()), Some(o));
        let text = fs::read_to_string(dir.path().join(RESULT_FILE)).unwrap();
        assert!(
            !text.contains("\"entry\"") && !text.contains("\"server\""),
            "{text}"
        );
    }

    /// A sign-in asks for the home service only, and an older agent's
    /// request (no `sign_in`) still reads as a code.
    #[test]
    fn a_sign_in_request_names_its_service_and_carries_no_entry() {
        let dir = tempfile::tempdir().unwrap();
        let req = write_sign_in(dir.path(), "panel", " https://home.example ", 1000).unwrap();
        assert!(req.sign_in);
        assert_eq!(
            (req.entry.as_str(), req.server.as_str()),
            ("", "https://home.example")
        );
        assert_eq!(take(dir.path(), 1001), Taken::Request(req));
        let old: Request =
            serde_json::from_str(r#"{"id":"a","at":1,"from":"panel","entry":"K7QM-4TZX"}"#)
                .unwrap();
        assert!(!old.sign_in);
        let code = write_request(dir.path(), "panel", "K7QM-4TZX", "", 1000).unwrap();
        let text = fs::read_to_string(dir.path().join(REQUEST_FILE)).unwrap();
        assert!(
            !text.contains("sign_in"),
            "a code request is written as before: {text}"
        );
        assert!(!code.sign_in);
    }

    #[test]
    fn a_cancel_is_read_once() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(take_cancel(dir.path()), None);
        write_cancel(dir.path(), "r1", 1000).unwrap();
        assert_eq!(take_cancel(dir.path()).as_deref(), Some("r1"));
        assert_eq!(take_cancel(dir.path()), None);
        assert!(
            fs::read_dir(dir.path()).unwrap().next().is_none(),
            "nothing left behind"
        );
    }

    #[test]
    fn a_signing_in_outcome_says_where_to_finish() {
        let dir = tempfile::tempdir().unwrap();
        let o = Outcome {
            id: "r1".into(),
            at: 1,
            state: State::SigningIn,
            service: None,
            message: String::new(),
            open: Some("https://home.example/home/pair#p=ab".into()),
        };
        write_outcome(dir.path(), &o).unwrap();
        let text = fs::read_to_string(dir.path().join(RESULT_FILE)).unwrap();
        assert!(text.contains("\"signing-in\""), "{text}");
        assert_eq!(read_outcome(dir.path()), Some(o));
    }
}
