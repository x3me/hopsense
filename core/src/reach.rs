//! Did the real internet answer? Port of `nexthopd/net.py::trace_verdict`
//! and the fetch its `CaptiveWatch` runs (`design/sign-in-pages.md`).
//!
//! A probe reply proves a packet came back; it does not prove what sent
//! it. A captive portal, a transparent proxy or any middlebox will happily
//! complete a handshake and answer for an address it does not own, which is
//! how an aircraft's sign-in gateway produced a 10 ms internet leg and an
//! index of 89 with no internet behind it (a MacBook Air, 2026-09-19). The
//! one thing here that can tell the real internet from something standing
//! in for it is the trace page: `open` is the only positive claim, and it
//! needs the body to parse as a trace with an address.
//!
//! Honest limit, the reference's: a portal that answers with a 4xx/5xx, a
//! redirect with an empty body, or a certificate that does not validate
//! for the host all come back as nothing, `silent`. `intercepted` needs a
//! portal serving a 200 over a certificate valid for the host, which is
//! rare. The captive decision does not care (both count against `open`);
//! only the label does.
//!
//! The fetch is one small request to the host the content check already
//! contacts, so no second destination learns the address; `TRACE_URL` is
//! declared in `EGRESS.md`.

use std::io;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::content::Transfer;
use crate::trace::{self, TRACE_MAX_BYTES, TRACE_URL};
use crate::wire::PublicAddr;

/// The reference allows curl five seconds.
pub const FETCH_TIMEOUT: Duration = Duration::from_secs(5);

/// What one check found.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Verdict {
    /// The body was a trace with an address: the real internet answered.
    Open,
    /// Something answered with anything else.
    Intercepted,
    /// Nothing answered at all.
    Silent,
    /// The name never resolved, so nothing was asked (0.2.47).
    Unresolved,
}

impl Verdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Verdict::Open => "open",
            Verdict::Intercepted => "intercepted",
            Verdict::Silent => "silent",
            Verdict::Unresolved => "unresolved",
        }
    }
}

/// The verdict of one fetch: `body` is what came back, `None` when nothing
/// did; `unresolved` says the name did not resolve, which outranks a body
/// (there cannot be one).
pub fn trace_verdict(body: Option<&str>, unresolved: bool) -> Verdict {
    if unresolved {
        return Verdict::Unresolved;
    }
    match body {
        None | Some("") => Verdict::Silent,
        Some(b) => {
            if trace::parse_trace(b).is_some() {
                Verdict::Open
            } else {
                Verdict::Intercepted
            }
        }
    }
}

/// One check: the verdict, and the address when it was proven. `proof` is
/// `Some` only for `Open`: an address is only ever taken from a body that
/// was the internet's.
#[derive(Clone, Debug, PartialEq)]
pub struct Reach {
    pub verdict: Verdict,
    pub proof: Option<PublicAddr>,
}

/// Is this the transport saying the name did not resolve? The reference
/// reads curl's exit 6; here the resolver's words are what there is. Not
/// resolving is judged on the message, so a lookup that timed out (which
/// reads as a timeout, not a resolution failure) stays `silent`, as the
/// reference's does.
pub fn unresolved_error(e: &io::Error) -> bool {
    let m = e.to_string().to_ascii_lowercase();
    [
        "resolve",
        "lookup",
        "name or service",
        "nodename nor servname",
        "no such host",
        "dns error",
    ]
    .iter()
    .any(|w| m.contains(w))
}

/// Run one check over `transfer`. Bounded by `FETCH_TIMEOUT` and
/// `TRACE_MAX_BYTES`; never called on the measurement thread.
pub fn check(transfer: &dyn Transfer) -> Reach {
    match transfer.fetch_text(TRACE_URL, FETCH_TIMEOUT, TRACE_MAX_BYTES) {
        Ok(body) => {
            let proof = trace::parse_trace(&body);
            Reach {
                verdict: trace_verdict(Some(&body), false),
                proof,
            }
        }
        Err(e) => Reach {
            verdict: trace_verdict(None, unresolved_error(&e)),
            proof: None,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    const TRACE: &str =
        "fl=1f1\nh=speed.cloudflare.com\nip=203.0.113.9\nts=1.0\nloc=IN\ncolo=BOM\n";

    #[test]
    fn only_a_trace_with_an_address_is_open() {
        assert_eq!(trace_verdict(Some(TRACE), false), Verdict::Open);
        assert_eq!(
            trace_verdict(Some("<html><body>Please sign in</body></html>"), false),
            Verdict::Intercepted,
            "a portal's page is something answering that is not the internet"
        );
        assert_eq!(
            trace_verdict(Some("loc=IN\ncolo=BOM\n"), false),
            Verdict::Intercepted,
            "a trace without an address proves nothing"
        );
        assert_eq!(trace_verdict(Some(""), false), Verdict::Silent);
        assert_eq!(trace_verdict(None, false), Verdict::Silent);
        assert_eq!(trace_verdict(None, true), Verdict::Unresolved);
        assert_eq!(
            trace_verdict(Some(TRACE), true),
            Verdict::Unresolved,
            "a name that did not resolve cannot have answered"
        );
    }

    #[test]
    fn the_resolvers_words_are_unresolved_and_the_rest_is_silence() {
        assert!(unresolved_error(&io::Error::other(
            "failed to lookup address information: Name or service not known"
        )));
        assert!(unresolved_error(&io::Error::other(
            "dns error: no such host"
        )));
        assert!(!unresolved_error(&io::Error::other("connection refused")));
        assert!(!unresolved_error(&io::Error::other("timed out")));
    }

    /// A transport that answers with a script: what the check makes of
    /// each answer.
    struct Scripted(Mutex<Option<io::Result<String>>>);

    impl Transfer for Scripted {
        fn download(&self, _: &str, _: Duration) -> io::Result<(u64, Duration)> {
            Err(io::Error::other("not this test"))
        }
        fn upload(&self, _: &str, _: u64, _: Duration) -> io::Result<crate::content::Upload> {
            Err(io::Error::other("not this test"))
        }
        fn fetch_text(&self, url: &str, timeout: Duration, max_bytes: usize) -> io::Result<String> {
            assert_eq!(url, TRACE_URL, "the declared host, nothing else");
            assert_eq!(timeout, FETCH_TIMEOUT);
            assert_eq!(max_bytes, TRACE_MAX_BYTES);
            self.0.lock().unwrap().take().expect("one answer")
        }
    }

    fn checked(answer: io::Result<String>) -> Reach {
        check(&Scripted(Mutex::new(Some(answer))))
    }

    #[test]
    fn a_check_reads_the_verdict_and_takes_the_address_only_from_the_internet() {
        let open = checked(Ok(TRACE.into()));
        assert_eq!(open.verdict, Verdict::Open);
        assert_eq!(
            open.proof.as_ref().map(|p| p.ip.as_str()),
            Some("203.0.113.9")
        );
        let portal = checked(Ok("<html>sign in</html>".into()));
        assert_eq!((portal.verdict, portal.proof), (Verdict::Intercepted, None));
        let silent = checked(Err(io::Error::other("connection reset")));
        assert_eq!((silent.verdict, silent.proof), (Verdict::Silent, None));
        let unresolved = checked(Err(io::Error::other("failed to resolve host")));
        assert_eq!(
            (unresolved.verdict, unresolved.proof),
            (Verdict::Unresolved, None)
        );
    }
}
