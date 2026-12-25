//! Leaving a service, as the files that carry it between processes.
//!
//! Leaving is done by the measurement loop when one is running, because the
//! loop owns the store, the upload queue and the identity it signs with, and
//! nothing outside it may pull them from under it. Everything else that can
//! start a leave — `hopsense-agent unenrol` in a terminal, the panel's
//! confirmation — is another process, so it asks with a file:
//!
//! - **`leave-request.json`** is written whole by the requester. The loop looks
//!   for it with a `stat` on a slow cadence and *claims* it by renaming it,
//!   so exactly one of "the loop took it" and "the requester withdrew it"
//!   can happen. A request older than [`REQUEST_MAX_AGE_S`] is discarded
//!   unread: one left behind by a requester that died must not make a
//!   computer leave its service whenever the agent next starts.
//! - **`leave-result.json`** is written by whoever performed the leave: "leaving"
//!   when the loop has claimed a request and is asking the sink, then the
//!   outcome, carrying the request's id so a requester reads its own answer
//!   and never an older one.
//! - **`left.json`** sits beside the set-aside key (`identity::set_aside`)
//!   and says what that key was enrolled with and whether the sink confirmed
//!   it had stopped it.
//!
//! This module is in the core, not the agent, because the panel is a
//! separate binary that must not depend on the agent crate and writes the
//! same request.

use std::fs;
use std::io;
use std::path::Path;

use rand::RngCore;
use serde::{Deserialize, Serialize};

pub const REQUEST_FILE: &str = "leave-request.json";
pub const RESULT_FILE: &str = "leave-result.json";
pub const LEFT_RECORD: &str = "left.json";

/// A request this old is never honoured. The CLI and the panel withdraw
/// theirs long before this if nothing took it.
pub const REQUEST_MAX_AGE_S: i64 = 120;

/// The most either file may hold; anything longer is not ours.
const MAX_BYTES: u64 = 16 * 1024;

/// Who asked, as the request says it: `cli` or `panel`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request {
    pub id: String,
    pub at: i64,
    pub from: String,
}

/// Where a leave stands, as the result file says it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum State {
    /// The loop claimed the request and is telling the sink.
    Leaving,
    /// Left: the identity is set aside and the queue emptied.
    Left,
    /// There was nothing to leave.
    NotEnrolled,
    /// The local half failed; `message` says what.
    Failed,
}

/// What the sink said to the device's leave, in the words a record keeps.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SinkAnswer {
    /// `200 {"left": true}`.
    Confirmed,
    /// `403 device_revoked`: stopped before this.
    AlreadyStopped,
    /// `401 signature_invalid`: the sink does not know this key any more,
    /// or refused the request for its clock or its signature, which it does
    /// not tell apart.
    NotRecognised,
    /// No answer, or none that says the device was stopped.
    Unreached,
    /// `410 device_removed` (2026-10-09): the sink deleted this device,
    /// for the reason it gave. Kept as `{"removed": "<reason>"}`.
    Removed(RemovalReason),
}

impl SinkAnswer {
    /// Whether the sink said, in one of its ways, that it no longer takes
    /// anything from this device: stopped it, or deleted it.
    pub fn stopped(self) -> bool {
        matches!(
            self,
            SinkAnswer::Confirmed | SinkAnswer::AlreadyStopped | SinkAnswer::Removed(_)
        )
    }
}

/// Why the sink removed this device, as its `410 device_removed` says it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RemovalReason {
    /// No contact for long enough that the sink deleted it.
    Silent,
    /// The household's owner removed it.
    Owner,
    /// The provider removed it.
    Operator,
    /// It had left, and the stopped device was deleted afterwards.
    Left,
    /// No reason, or one this agent does not know: a plain removal.
    #[serde(other)]
    Unknown,
}

impl RemovalReason {
    /// The reason as `wire::removal_reason` kept it.
    pub fn from_wire(reason: Option<&str>) -> RemovalReason {
        match reason {
            Some("silent") => RemovalReason::Silent,
            Some("owner") => RemovalReason::Owner,
            Some("operator") => RemovalReason::Operator,
            Some("left") => RemovalReason::Left,
            _ => RemovalReason::Unknown,
        }
    }
}

/// A removal by the sink, kept until the computer is enrolled again: the
/// one explanation a person gets for why it stopped reporting, which they
/// did not ask for. The agent keeps it in its store, publishes it in
/// `live.json`, and the panel and the tray word it with [`Removal::note`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Removal {
    pub at: i64,
    pub reason: RemovalReason,
    /// The service as the person knew it when it removed this computer:
    /// the provider's name, else the sink's host.
    #[serde(default)]
    pub service: String,
}

/// `spec/verdict.json`'s `removed` block (1.17.0).
#[derive(Debug, Deserialize)]
struct RemovedWords {
    silent: String,
    owner: String,
    operator: String,
    plain: String,
}

fn removed_words() -> &'static RemovedWords {
    #[derive(Deserialize)]
    struct Spec {
        removed: RemovedWords,
    }
    static WORDS: std::sync::OnceLock<RemovedWords> = std::sync::OnceLock::new();
    WORDS.get_or_init(|| {
        serde_json::from_str::<Spec>(include_str!("../../spec/verdict.json"))
            .expect("spec/verdict.json parses")
            .removed
    })
}

impl Removal {
    /// The sentence the panel and the tray say, from the spec's words.
    pub fn note(&self) -> String {
        let words = removed_words();
        let form = match self.reason {
            RemovalReason::Silent => &words.silent,
            RemovalReason::Owner => &words.owner,
            RemovalReason::Operator => &words.operator,
            RemovalReason::Left | RemovalReason::Unknown => &words.plain,
        };
        let service = self.service.trim();
        let service = if service.is_empty() {
            "the service"
        } else {
            service
        };
        form.replace("{service}", service)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Outcome {
    /// The request's id; empty for a leave nobody asked for by file (the
    /// tray, or the CLI with no loop running).
    pub id: String,
    pub at: i64,
    pub state: State,
    #[serde(default)]
    pub sink: Option<String>,
    #[serde(default)]
    pub device_id: Option<String>,
    #[serde(default)]
    pub answer: Option<SinkAnswer>,
    /// Where the old key went.
    #[serde(default)]
    pub set_aside: Option<String>,
    /// What a person is told, in full.
    #[serde(default)]
    pub message: String,
}

/// `left.json`, beside a set-aside key.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeftRecord {
    pub sink: String,
    pub device_id: String,
    pub left_at: i64,
    /// The sink said it stopped this device (confirmed or already stopped).
    pub sink_confirmed: bool,
    pub answer: SinkAnswer,
}

/// Sixteen random hex digits.
pub fn new_id() -> String {
    let mut b = [0u8; 8];
    rand::rngs::OsRng.fill_bytes(&mut b);
    hex::encode(b)
}

/// Ask the running loop to leave. Replaces an earlier request: there is one
/// computer and one enrolment, so two requests are one request.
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
    /// Something was there and was removed without being honoured: too old,
    /// from the future, or not a request at all.
    Discarded(String),
}

/// The loop's side: look (a `stat`, which is all it costs when there is
/// nothing), claim by renaming, then read what was claimed.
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
        None => Taken::Discarded("not a leave request".into()),
        Some(r) if r.id.is_empty() || r.id.len() > 64 => {
            Taken::Discarded("a leave request with no usable id".into())
        }
        Some(r) if now - r.at > REQUEST_MAX_AGE_S => Taken::Discarded(format!(
            "a leave request {} s old; not honoured",
            now - r.at
        )),
        Some(r) if r.at - now > REQUEST_MAX_AGE_S => {
            Taken::Discarded("a leave request dated in the future; not honoured".into())
        }
        Some(r) => Taken::Request(r),
    }
}

/// The requester's side, when nothing took the request in time: remove it
/// if it is still ours and still there. `true` means withdrawn, so nothing
/// will happen; `false` means the loop already has it (or another request
/// replaced it), so an outcome is coming.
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

pub fn write_left_record(folder: &Path, record: &LeftRecord) -> io::Result<()> {
    let body = serde_json::to_vec_pretty(record).map_err(io::Error::other)?;
    crate::atomic::write(
        &folder.join(LEFT_RECORD),
        &body,
        crate::atomic::Claim::Exclusive,
    )
}

/// A bounded read of a small JSON file that must be a regular file, checked
/// on the open descriptor rather than the path, and on Unix never through a
/// symbolic link. `connect` reads its files with it too.
pub(crate) fn read_json<T: for<'de> Deserialize<'de>>(path: &Path) -> Option<T> {
    use std::io::Read;
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
    }
    let f = options.open(path).ok()?;
    let meta = f.metadata().ok()?;
    if !meta.is_file() || meta.len() > MAX_BYTES {
        return None;
    }
    let mut buf = Vec::new();
    f.take(MAX_BYTES + 1).read_to_end(&mut buf).ok()?;
    if buf.len() as u64 > MAX_BYTES {
        return None;
    }
    serde_json::from_slice(&buf).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_is_taken_once_and_then_is_gone() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(take(dir.path(), 1000), Taken::Nothing);
        let req = write_request(dir.path(), "cli", 1000).unwrap();
        assert_eq!(req.id.len(), 16);
        assert_eq!(pending(dir.path()), Some(req.clone()));
        assert_eq!(take(dir.path(), 1002), Taken::Request(req.clone()));
        assert_eq!(take(dir.path(), 1003), Taken::Nothing, "claimed means gone");
        assert!(!withdraw(dir.path(), &req.id), "too late to withdraw");
        let names: Vec<_> = fs::read_dir(dir.path()).unwrap().flatten().collect();
        assert!(names.is_empty(), "no claimed copy left behind: {names:?}");
    }

    #[test]
    fn a_withdrawn_request_is_never_taken() {
        let dir = tempfile::tempdir().unwrap();
        let req = write_request(dir.path(), "panel", 1000).unwrap();
        assert!(!withdraw(dir.path(), "someone-else"));
        assert!(withdraw(dir.path(), &req.id));
        assert_eq!(take(dir.path(), 1001), Taken::Nothing);
    }

    /// A request left behind by a requester that died must not make the
    /// computer leave whenever the agent next starts.
    #[test]
    fn a_stale_or_malformed_request_is_discarded_unhonoured() {
        let dir = tempfile::tempdir().unwrap();
        write_request(dir.path(), "cli", 1000).unwrap();
        assert!(matches!(
            take(dir.path(), 1000 + REQUEST_MAX_AGE_S + 1),
            Taken::Discarded(_)
        ));
        assert_eq!(take(dir.path(), 5000), Taken::Nothing);

        write_request(dir.path(), "cli", 9000).unwrap();
        assert!(matches!(take(dir.path(), 1000), Taken::Discarded(_)));

        fs::write(dir.path().join(REQUEST_FILE), b"leave please").unwrap();
        assert!(matches!(take(dir.path(), 1000), Taken::Discarded(_)));
        assert!(!dir.path().join(REQUEST_FILE).exists());

        fs::write(
            dir.path().join(REQUEST_FILE),
            vec![b' '; MAX_BYTES as usize + 1],
        )
        .unwrap();
        assert!(matches!(take(dir.path(), 1000), Taken::Discarded(_)));
    }

    /// A link where the request should be is not a request, whatever it
    /// points at.
    #[cfg(unix)]
    #[test]
    fn a_request_that_is_a_link_is_not_read() {
        let dir = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        let real = write_request(elsewhere.path(), "cli", 1000).unwrap();
        std::os::unix::fs::symlink(
            elsewhere.path().join(REQUEST_FILE),
            dir.path().join(REQUEST_FILE),
        )
        .unwrap();
        assert_eq!(pending(dir.path()), None);
        assert!(matches!(take(dir.path(), 1000), Taken::Discarded(_)));
        assert_eq!(
            pending(elsewhere.path()),
            Some(real),
            "the target is left alone"
        );
    }

    #[test]
    fn an_outcome_reads_back_with_its_id() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(read_outcome(dir.path()), None);
        let o = Outcome {
            id: "abc".into(),
            at: 5,
            state: State::Left,
            sink: Some("https://sink.example".into()),
            device_id: Some("d_1".into()),
            answer: Some(SinkAnswer::Unreached),
            set_aside: Some("/x/left/d_1-5".into()),
            message: "Left.".into(),
        };
        write_outcome(dir.path(), &o).unwrap();
        assert_eq!(read_outcome(dir.path()), Some(o));
        let text = fs::read_to_string(dir.path().join(RESULT_FILE)).unwrap();
        assert!(
            text.contains("\"left\"") && text.contains("\"unreached\""),
            "{text}"
        );
    }

    #[test]
    fn only_the_answers_that_say_stopped_count_as_stopped() {
        assert!(SinkAnswer::Confirmed.stopped());
        assert!(SinkAnswer::AlreadyStopped.stopped());
        assert!(SinkAnswer::Removed(RemovalReason::Silent).stopped());
        assert!(SinkAnswer::Removed(RemovalReason::Unknown).stopped());
        assert!(!SinkAnswer::NotRecognised.stopped());
        assert!(!SinkAnswer::Unreached.stopped());
    }

    /// The answer is kept in `left.json` and `leave-result.json`; a reason
    /// a later sink invents reads back as a plain removal, not as a file
    /// nobody can read.
    #[test]
    fn a_removal_answer_keeps_its_reason_and_reads_back_an_unknown_one() {
        let text = serde_json::to_string(&SinkAnswer::Removed(RemovalReason::Owner)).unwrap();
        assert_eq!(text, r#"{"removed":"owner"}"#);
        assert_eq!(
            serde_json::from_str::<SinkAnswer>(&text).unwrap(),
            SinkAnswer::Removed(RemovalReason::Owner)
        );
        assert_eq!(
            serde_json::from_str::<SinkAnswer>(r#"{"removed":"archived"}"#).unwrap(),
            SinkAnswer::Removed(RemovalReason::Unknown)
        );
        assert_eq!(
            serde_json::to_string(&SinkAnswer::Confirmed).unwrap(),
            r#""confirmed""#,
            "the unit answers are written as before"
        );
        let r = Removal {
            at: 5,
            reason: RemovalReason::Silent,
            service: "Example ISP".into(),
        };
        let back: Removal = serde_json::from_str(&serde_json::to_string(&r).unwrap()).unwrap();
        assert_eq!(back, r);
    }

    #[test]
    fn the_reason_on_the_wire_picks_the_form_and_anything_else_is_plain() {
        for (wire, reason) in [
            (Some("silent"), RemovalReason::Silent),
            (Some("owner"), RemovalReason::Owner),
            (Some("operator"), RemovalReason::Operator),
            (Some("left"), RemovalReason::Left),
            (Some("tidied-away"), RemovalReason::Unknown),
            (None, RemovalReason::Unknown),
        ] {
            assert_eq!(RemovalReason::from_wire(wire), reason, "{wire:?}");
        }
    }

    /// One sentence per reason, from the spec, naming the service the
    /// person knew and never a brand of ours.
    #[test]
    fn a_removal_is_said_in_one_sentence_per_reason() {
        let said = |reason, service: &str| {
            Removal {
                at: 0,
                reason,
                service: service.into(),
            }
            .note()
        };
        assert_eq!(
            said(RemovalReason::Silent, "Example ISP"),
            "Removed from Example ISP after a long time without contact. Connect it again with a new code."
        );
        assert_eq!(
            said(RemovalReason::Owner, "Example ISP"),
            "Removed from its home by the home's owner. Connect it again with a new code."
        );
        assert_eq!(
            said(RemovalReason::Operator, "Example ISP"),
            "Removed by your provider. Connect it again with a new code."
        );
        for plain in [RemovalReason::Unknown, RemovalReason::Left] {
            assert_eq!(
                said(plain, "sink.example"),
                "Removed from sink.example. Connect it again with a new code."
            );
        }
        assert_eq!(
            said(RemovalReason::Unknown, "  "),
            "Removed from the service. Connect it again with a new code."
        );
        for reason in [
            RemovalReason::Silent,
            RemovalReason::Owner,
            RemovalReason::Operator,
            RemovalReason::Left,
            RemovalReason::Unknown,
        ] {
            let s = said(reason, "Example ISP");
            assert!(!s.contains('{') && !s.contains('\n'), "{s}");
            assert!(!s.contains("HopSense"), "{s}");
        }
    }
}
