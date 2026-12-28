//! "Connect", from the panel (2026-10-24): the agent's half.
//!
//! The panel writes what the person typed (`hopsense_core::connect`); the
//! loop takes it, enrols on a worker thread through the one path every
//! front door uses (`enrol`), and writes back what happened in words the
//! panel shows as they are. A Windows or Linux computer installed without a
//! link had no way to connect afterwards but a terminal command until
//! 2026-10-24.
//!
//! Signing in (2026-10-24): the
//! request names one of the brand's home services, and the loop opens no
//! code at all until a home has taken the computer in (`pairing`).

use hopsense_core::connect::{Outcome, Request, State};
use hopsense_core::wire::WireError;

use crate::config::{Brand, HomeService};
use crate::enrol::{self, Enrolled, Failure};

/// Where the request goes: the link's own server, or the code with the
/// server typed beside it.
pub fn destination(req: &Request) -> Result<(String, String), Failure> {
    enrol::resolve_typed(&req.entry, Some(&req.server))
}

/// The home service a sign-in asks for: one of the brand's, by its exact
/// origin, and never a server a request merely names.
pub fn sign_in_service(req: &Request, brand: &Brand) -> Result<HomeService, Failure> {
    brand.home_service(&req.server).ok_or_else(|| {
        Failure::Other("this build cannot sign in there; paste a link or code instead".into())
    })
}

/// Waiting for the person in the browser, with the page they finish on.
pub fn signing_in(id: &str, at: i64, page: &str) -> Outcome {
    Outcome {
        id: id.into(),
        at,
        state: State::SigningIn,
        service: None,
        message: "Finish in your browser: sign in, then add this computer.".into(),
        open: Some(page.into()),
    }
}

pub fn cancelled(id: &str, at: i64) -> Outcome {
    Outcome {
        id: id.into(),
        at,
        state: State::Cancelled,
        service: None,
        message: "Cancelled. Nothing was changed.".into(),
        open: None,
    }
}

/// Why a sign-in stopped without a home's code.
#[derive(Debug)]
pub enum PairStop {
    /// Nobody added the computer before the agent stopped asking.
    TimedOut { minutes: u32 },
    /// Added, then cancelled on the home's page or run out there.
    CancelledThere,
    /// The service refused the question itself.
    Refused { host: String, why: WireError },
}

pub fn pair_failed(id: &str, at: i64, why: &PairStop) -> Outcome {
    let message = match why {
        PairStop::TimedOut { minutes } => {
            format!("Nobody added this computer in {minutes} minutes. Try again.")
        }
        PairStop::CancelledThere => {
            "The setup was cancelled on the home's page. Try again to add this computer.".into()
        }
        PairStop::Refused { host, why } => match why {
            WireError::AgentTooOld { .. } | WireError::ProtocolRetired { .. } => format!(
                "{host} needs a newer {} to sign in. Update, or paste a link or code.",
                crate::config::brand().name
            ),
            _ => {
                format!("{host} cannot connect computers by sign-in. Paste a link or code instead.")
            }
        },
    };
    Outcome {
        id: id.into(),
        at,
        state: State::Failed,
        service: None,
        message,
        open: None,
    }
}

/// Whether a failed question is worth asking again: the network, a busy
/// or rate-limited service, an answer that did not read (a captive
/// portal's page). A 4xx is the service saying no: a sink with no homes
/// answers `/v1/pair` with 404.
pub fn pair_retryable(why: &WireError) -> bool {
    match why {
        WireError::Server { status, .. } => *status >= 500,
        WireError::Decode(_) => true,
        other => other.retryable(),
    }
}

pub fn connecting(id: &str, at: i64) -> Outcome {
    Outcome {
        id: id.into(),
        at,
        state: State::Connecting,
        service: None,
        message: String::new(),
        open: None,
    }
}

pub fn connected(id: &str, at: i64, done: &Enrolled) -> Outcome {
    Outcome {
        id: id.into(),
        at,
        state: State::Connected,
        service: Some(done.tenant.clone()),
        message: format!("Connected to {}.", done.tenant),
        open: None,
    }
}

pub fn failed(id: &str, at: i64, why: &Failure) -> Outcome {
    Outcome {
        id: id.into(),
        at,
        state: State::Failed,
        service: None,
        message: failure_words(why),
        open: None,
    }
}

/// One failure in the panel's words: what was wrong, then what to do, in
/// at most two sentences. The form stays on screen under it.
pub fn failure_words(why: &Failure) -> String {
    match why {
        Failure::NotACode(_) => sentence(&why.to_string()),
        Failure::NoSink => {
            "Type the server address that came with the code, or paste the whole link.".into()
        }
        Failure::AlreadyEnrolled { sink, .. } => format!(
            "This computer is already connected to {}.",
            enrol::host_of(sink)
        ),
        Failure::Unreachable { .. } => format!(
            "{} Check that this computer is online, then try again.",
            sentence(&why.to_string())
        ),
        other => sentence(&other.to_string()),
    }
}

/// A clause as a sentence: a capital first letter and a full stop.
fn sentence(clause: &str) -> String {
    let clause = clause.trim();
    let mut chars = clause.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    let mut out: String = first.to_uppercase().chain(chars).collect();
    if !out.ends_with(['.', '!', '?']) {
        out.push('.');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(entry: &str, server: &str) -> Request {
        Request {
            id: "r1".into(),
            at: 1000,
            from: "panel".into(),
            entry: entry.into(),
            server: server.into(),
            sign_in: false,
        }
    }

    #[test]
    fn a_link_or_a_code_with_its_server_is_where_the_request_goes() {
        assert_eq!(
            destination(&request("https://acme.example/e/H7K2-9QWD", "")),
            Ok(("https://acme.example".into(), "H7K29QWD".into()))
        );
        assert_eq!(
            destination(&request("h7k2 9qwd", "acme.example")),
            Ok(("https://acme.example".into(), "H7K29QWD".into()))
        );
        assert_eq!(destination(&request("H7K2-9QWD", "")), Err(Failure::NoSink));
    }

    /// Every failure reads as one or two sentences a person can act on, and
    /// none of them repeats the code back.
    #[test]
    fn every_failure_is_a_sentence_that_says_what_to_do() {
        let failures = [
            Failure::NotACode(hopsense_core::enrolcode::CodeError::NotFound),
            Failure::NoSink,
            Failure::BadSink("acme example is not a server address.".into()),
            Failure::AlreadyEnrolled {
                device_id: "d_1".into(),
                sink: "https://acme.example".into(),
            },
            Failure::CodeRefused,
            Failure::KeyAlreadyEnrolled,
            Failure::Unreachable {
                host: "acme.example".into(),
                why: "connection refused".into(),
            },
            Failure::Other("store: disk full".into()),
        ];
        for why in failures {
            let words = failure_words(&why);
            let first = words.chars().next().unwrap();
            assert!(first.is_uppercase(), "{words}");
            assert!(words.ends_with('.'), "{words}");
            assert!(!words.contains("H7K2"), "{words}");
        }
        assert_eq!(
            failure_words(&Failure::AlreadyEnrolled {
                device_id: "d_1".into(),
                sink: "https://acme.example".into(),
            }),
            "This computer is already connected to acme.example."
        );
        assert!(
            failure_words(&Failure::CodeRefused).contains("ask for a new one"),
            "a refused code says to get a new one"
        );
    }

    fn brand() -> Brand {
        Brand {
            name: "Acme".into(),
            slug: "acme".into(),
            tagline: String::new(),
            publisher: String::new(),
            default_sink: String::new(),
            updates: String::new(),
            website: String::new(),
            home_services: vec![
                HomeService {
                    region: "India".into(),
                    url: "https://in.acme.example".into(),

                    ..Default::default()
                },
                HomeService {
                    region: "Nowhere".into(),
                    url: "http://plain.acme.example".into(),

                    ..Default::default()
                },
            ],
            engine: false,
            yield_to: Vec::new(),
        }
    }

    #[test]
    fn a_sign_in_goes_only_to_one_of_the_brands_home_services() {
        let mut req = request("", "https://in.acme.example/");
        req.sign_in = true;
        assert_eq!(sign_in_service(&req, &brand()).unwrap().region, "India");
        for elsewhere in [
            "https://evil.example",
            "http://plain.acme.example",
            "in.acme.example",
            "",
        ] {
            req.server = elsewhere.into();
            assert!(sign_in_service(&req, &brand()).is_err(), "{elsewhere}");
        }
    }

    #[test]
    fn a_stopped_sign_in_says_why_and_what_to_do() {
        let words = |why: PairStop| pair_failed("r1", 1, &why).message;
        assert_eq!(
            words(PairStop::TimedOut { minutes: 15 }),
            "Nobody added this computer in 15 minutes. Try again."
        );
        assert!(words(PairStop::CancelledThere).starts_with("The setup was cancelled"));
        let refused = words(PairStop::Refused {
            host: "in.acme.example".into(),
            why: WireError::Server {
                status: 404,
                body: "not_found".into(),
            },
        });
        assert_eq!(
            refused,
            "in.acme.example cannot connect computers by sign-in. Paste a link or code instead."
        );
        let o = signing_in("r1", 1, "https://in.acme.example/home/pair#p=ab");
        assert_eq!(o.state, State::SigningIn);
        assert_eq!(
            o.open.as_deref(),
            Some("https://in.acme.example/home/pair#p=ab")
        );
        assert_eq!(cancelled("r1", 2).state, State::Cancelled);
        assert!(pair_retryable(&WireError::Network("reset".into())));
        assert!(!pair_retryable(&WireError::Invalid(
            "invalid_request".into()
        )));
        assert!(!pair_retryable(&WireError::Server {
            status: 404,
            body: "not_found".into()
        }));
        assert!(pair_retryable(&WireError::Server {
            status: 502,
            body: String::new()
        }));
    }

    #[test]
    fn the_answers_carry_the_request_and_the_service() {
        let done = Enrolled {
            device_id: "d_1".into(),
            sink: "https://acme.example".into(),
            tenant: "Example ISP".into(),
            dashboard_url: None,
            probe_config_version: 1,
            internet_instruments: 2,
            edge_instruments: 0,
        };
        let o = connected("r1", 1001, &done);
        assert_eq!((o.id.as_str(), o.state), ("r1", State::Connected));
        assert_eq!(o.service.as_deref(), Some("Example ISP"));
        assert_eq!(o.message, "Connected to Example ISP.");
        assert_eq!(connecting("r1", 1000).state, State::Connecting);
        assert_eq!(failed("r1", 1002, &Failure::NoSink).state, State::Failed);
    }
}
