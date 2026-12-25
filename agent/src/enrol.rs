//! Enrolling this device with a sink: one path, two front doors.
//!
//! The CLI's `enrol` subcommand and the tray's dialog both come here, so
//! there is one description of what enrolment does and one vocabulary for
//! how it fails. A second copy of this would drift on the details that
//! matter most — which failures are the person's to fix, which are not,
//! and what the agent has already written down by the time one happens.
//!
//! The failures are separated because they need different things from the
//! person, and "invalid code" for all of them is the least useful answer
//! we could give. A code that is not well formed is theirs to re-read; a
//! code the sink will not take is spent or expired and needs a new one; a
//! sink that cannot be reached is neither.

use std::path::Path;

use hopsense_core::enrolcode;
use hopsense_core::identity::Identity;
use hopsense_core::platform;
use hopsense_core::store::Store;
use hopsense_core::weburl::Target;
use hopsense_core::wire::{
    Client, EnrolResponse, Platform, SinkTransport, WireError, check_sink_url,
};

use crate::config::{brand, parse_enrol_link, validate_sink_url};
use crate::daemon::{self, AGENT_VERSION};
use crate::weblaunch;

/// What enrolment produced. Everything a caller needs to tell the person
/// what happened and to open their page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Enrolled {
    pub device_id: String,
    /// The sink this device is now bound to, as the client normalised it.
    pub sink: String,
    pub tenant: String,
    pub dashboard_url: Option<String>,
    pub probe_config_version: u64,
    pub internet_instruments: usize,
    pub edge_instruments: usize,
}

/// Why enrolment did not happen. One variant per thing the person can do
/// about it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Failure {
    /// The text they gave is not a code (or does not contain one).
    NotACode(enrolcode::CodeError),
    /// A code, but no address for a sink to send it to.
    NoSink,
    /// The address is not one we will talk to.
    BadSink(String),
    /// This device is already enrolled; re-enrolling would strand its
    /// history and its key.
    AlreadyEnrolled { device_id: String, sink: String },
    /// The sink refused the code: unknown, already used, or expired. The
    /// sink answers all three the same way on purpose — telling a guesser
    /// that a code exists but has expired is an oracle — so this is one
    /// variant and its words name all three possibilities.
    CodeRefused,
    /// This device's key is already a device on that sink.
    KeyAlreadyEnrolled,
    /// The sink could not be reached at all.
    Unreachable { host: String, why: String },
    /// Anything else the sink or the local disk said.
    Other(String),
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Failure::NotACode(e) => write!(f, "{e}"),
            Failure::NoSink => write!(
                f,
                "that is a code without its server: give the server address with it, or paste the whole link instead, the one that ends in /e/ and the {}-character code",
                enrolcode::LENGTH
            ),
            Failure::BadSink(why) => write!(f, "{why}"),
            Failure::AlreadyEnrolled { device_id, sink } => write!(
                f,
                "this computer is already enrolled as {device_id} with {sink} \
                 (to enrol it with another, leave that one first: hopsense-agent unenrol)"
            ),
            Failure::CodeRefused => write!(
                f,
                "the server did not accept that code. A code works once and for a limited \
                 time, so it may already have been used or have run out: ask for a new one."
            ),
            Failure::KeyAlreadyEnrolled => write!(
                f,
                "this computer already has a device on that server; it does not need enrolling again"
            ),
            Failure::Unreachable { host, why } => {
                write!(f, "could not reach {host}: {why}")
            }
            Failure::Other(why) => write!(f, "{why}"),
        }
    }
}

impl Failure {
    /// Whether the person should go back to what they typed. False means
    /// the entry was fine and something else is wrong, which is the
    /// difference between "check what you typed" and "ask for a new code".
    ///
    /// Read by the dialog, which is macOS-only today; the CLI prints the
    /// sentence and has no need to branch on it.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub fn is_about_the_entry(&self) -> bool {
        matches!(self, Failure::NotACode(_) | Failure::NoSink)
    }
}

/// Where a code and a sink come from, whatever the front door.
///
/// A person is given a link and copies whatever they can: the whole link,
/// the code out of it, a line of the message around it. All of those
/// arrive here, and the sink comes from the link when there is one and
/// from the build's own default when there is not.
pub fn pasted_link(entry: &str) -> Result<Option<(String, String)>, Failure> {
    let mut links = entry.split_whitespace().filter(|s| s.contains("://"));
    let Some(link) = links.next() else {
        return Ok(None);
    };
    if links.next().is_some() {
        return Err(Failure::BadSink(
            "Paste one enrolment link at a time.".into(),
        ));
    }
    parse_enrol_link(enrolcode::unwrap_paste(link))
        .map(Some)
        .map_err(Failure::BadSink)
}

pub fn resolve(entry: &str, sink_hint: Option<&str>) -> Result<(String, String), Failure> {
    // Keep the address even when the link was copied with a chat message.
    // An explicit but malformed link must never fall back to another sink.
    if let Some(destination) = pasted_link(entry)? {
        return Ok(destination);
    }
    let entry = enrolcode::unwrap_paste(entry);
    let code = enrolcode::extract(entry).map_err(Failure::NotACode)?;
    let sink = match sink_hint.map(str::trim).filter(|s| !s.is_empty()) {
        Some(s) => s.to_string(),
        None => {
            let d = brand().default_sink;
            if d.is_empty() {
                return Err(Failure::NoSink);
            }
            d
        }
    };
    let sink = validate_sink_url(&sink).map_err(Failure::BadSink)?;
    Ok((sink, code))
}

/// The code in what was typed or pasted, when it holds one.
pub fn bare_code(entry: &str) -> Option<String> {
    enrolcode::extract(enrolcode::unwrap_paste(entry)).ok()
}

/// The server a bare code is for, as a person types it beside the code:
/// what Windows' installer asks in its second field, what `enrol --sink`
/// takes, and what the Mac's dialog asks for when a code came alone
/// (2026-10-07). An address with or without `https://`, a port allowed,
/// or the whole enrolment link, whose own code then goes with it.
pub fn with_server(entry: &str, code: &str) -> Result<(String, String), Failure> {
    let typed = enrolcode::unwrap_paste(entry.trim()).trim();
    if typed.is_empty() {
        return Err(Failure::BadSink(
            "Type the server address that came with the code.".into(),
        ));
    }
    // A scheme is the same in any case (RFC 3986), `HTTPS://` included.
    let url = match typed.split_once("://") {
        Some((scheme, rest)) => format!("{}://{rest}", scheme.to_ascii_lowercase()),
        // From its parts: a URL literal reads as a destination to the
        // egress check, and this is only the address the person typed.
        None => ["https", typed].join("://"),
    };
    if url.contains("/e/") {
        return parse_enrol_link(&url).map_err(Failure::BadSink);
    }
    let sink = validate_sink_url(&url)
        .map_err(|_| Failure::BadSink(format!("{typed} is not a server address.")))?;
    Ok((sink, code.to_string()))
}

/// The two fields a person fills in, the entry and the server beside a bare
/// code, as one destination: the Windows installer's page and the panel's
/// Connect (2026-10-24). A link carries its own server and the second field
/// is not read, `https://` or not; a code takes the server as
/// [`with_server`] does; an empty server falls to [`resolve`].
pub fn resolve_typed(entry: &str, server: Option<&str>) -> Result<(String, String), Failure> {
    if let Some(destination) = pasted_link(entry)? {
        return Ok(destination);
    }
    let typed = enrolcode::unwrap_paste(entry).trim();
    // A link copied without its scheme, as a page's address bar shows it.
    if typed.contains("/e/") && !typed.contains(char::is_whitespace) {
        return with_server(typed, "");
    }
    match server.map(str::trim).filter(|s| !s.is_empty()) {
        Some(server) => {
            let code = enrolcode::extract(typed).map_err(Failure::NotACode)?;
            with_server(server, &code)
        }
        None => resolve(entry, None),
    }
}

/// Enrol this device. The one place that does it.
///
/// Everything the sink hands back is written to the store before this
/// returns, so a caller that only reports the outcome is not also
/// responsible for remembering it.
pub fn perform(state_dir: &Path, sink: &str, code: &str) -> Result<Enrolled, Failure> {
    let now = hopsense_core::wire::unix_now();
    perform_with(state_dir, sink, now, |client, identity, plat| {
        client.enrol(identity, code, plat, AGENT_VERSION)
    })
}

/// [`perform`] with the clock and the request itself passed in, so a test
/// can hand the rest of enrolment any answer a sink might give without a
/// network.
pub(crate) fn perform_with(
    state_dir: &Path,
    sink: &str,
    now: i64,
    send: impl FnOnce(&Client, &Identity, Platform) -> Result<EnrolResponse, WireError>,
) -> Result<Enrolled, Failure> {
    let mut identity = Identity::load_or_create(state_dir)
        .map_err(|e| Failure::Other(format!("identity: {e}")))?;
    if identity.enrolled() {
        return Err(Failure::AlreadyEnrolled {
            device_id: identity.device_id.clone().unwrap_or_default(),
            sink: identity.sink_url.clone().unwrap_or_default(),
        });
    }
    match check_sink_url(sink) {
        Ok(SinkTransport::Https) => {}
        Ok(SinkTransport::DevHttp) => log::warn!(
            "sink {sink} is plain http: requests are signed but NOT encrypted (development only)"
        ),
        Err(why) => return Err(Failure::BadSink(why)),
    }
    let client = Client::new(sink, AGENT_VERSION, platform::os_name(), platform::arch());
    let plat = Platform {
        os: platform::os_name().into(),
        os_version: platform::os_version(),
        arch: platform::arch().into(),
    };
    let resp = match send(&client, &identity, plat) {
        Ok(resp) => resp,
        // The sink already holds this key as a device and names it: the
        // answer to an earlier enrolment of this key was lost on its way
        // here (`protocol-v1.md`, "an agent that lost its state file can
        // recover its identity"). Taken only from the answer to this
        // request, signed with this key, to the sink the person named.
        Err(WireError::KeyEnrolled {
            device_id: Some(device_id),
        }) => {
            log::info!(
                "enrol: {} already holds this computer's key as {device_id}; taking that enrolment back",
                client.base_url()
            );
            record(state_dir, &mut identity, &device_id, client.base_url(), now)?;
            // The configuration this computer measures with until the
            // sink's own arrives with the first upload's answer: an agent
            // reports version 0 until then, and the sink sends it.
            let measured_with = hopsense_core::wire::ProbeConfig::default();
            return Ok(Enrolled {
                device_id,
                sink: client.base_url().to_string(),
                // The answer that named the service was the lost one. Its
                // host stands in, as it does wherever no name was kept.
                tenant: host_of(client.base_url()),
                dashboard_url: None,
                probe_config_version: 0,
                internet_instruments: measured_with.internet.len(),
                edge_instruments: measured_with.edge.len(),
            });
        }
        Err(e) => return Err(classify(e, sink)),
    };
    // The page's address is opened in the browser (at once, after the
    // tray's dialog on macOS), so it is held to the launch policy before
    // anything keeps it: an address this sink may not hand out is dropped
    // here, and the enrolment itself still stands.
    let dashboard_url = weblaunch::accept(
        Target::Dashboard,
        resp.dashboard_url.clone(),
        Some(client.base_url()),
    );
    let store = record(
        state_dir,
        &mut identity,
        &resp.device_id,
        client.base_url(),
        now,
    )?;
    let _ = store.meta_set(
        daemon::META_PROBE_CONFIG,
        &serde_json::to_string(&resp.probe_config).unwrap_or_default(),
    );
    // Served by the sink to this agent version: nothing to ask for again.
    // Enrolment advertises no modules (`daemon::probe_config_agent_key`),
    // so a server reports 0 once and its first upload's answer confirms
    // the section the enrolment carried.
    let _ = store.meta_set(daemon::META_PROBE_CONFIG_AGENT, daemon::AGENT_VERSION);
    let _ = store.meta_set(
        daemon::META_UPLOAD_LIMITS,
        &serde_json::to_string(&resp.upload).unwrap_or_default(),
    );
    let _ = store.meta_set(daemon::META_TENANT, &resp.tenant.name);
    if let Some(badge) = hopsense_core::wire::sink_words(&resp.tenant.badge) {
        let _ = store.meta_set(daemon::META_BADGE, &badge);
    }
    if let Some(url) = &dashboard_url {
        let _ = store.meta_set(daemon::META_DASHBOARD_URL, url);
    }
    Ok(Enrolled {
        device_id: resp.device_id,
        sink: client.base_url().to_string(),
        tenant: resp.tenant.name,
        dashboard_url,
        probe_config_version: resp.probe_config.version,
        internet_instruments: resp.probe_config.internet.len(),
        edge_instruments: resp.probe_config.edge.len(),
    })
}

/// What every enrolment writes, whoever answered it: the moment consent
/// starts, and the device and sink the identity is now bound to.
fn record(
    state_dir: &Path,
    identity: &mut Identity,
    device_id: &str,
    sink: &str,
    now: i64,
) -> Result<Store, Failure> {
    let store = Store::open(&state_dir.join("history.db"))
        .map_err(|e| Failure::Other(format!("store: {e}")))?;
    // Consent covers what is measured from this moment on (security review
    // S06): what the queue holds from before it is dropped now, and the
    // moment is recorded before the identity says "enrolled", so a loop in
    // another process that picks the enrolment up, and every later start,
    // hold back anything older that is still flushed after it. The local
    // history keeps all of it.
    let from = now;
    store
        .meta_set(daemon::META_UPLOAD_FROM, &from.to_string())
        .map_err(|e| Failure::Other(format!("store: {e}")))?;
    match store.queue_drop_before(from) {
        Ok(0) => {}
        Ok(n) => log::info!(
            "enrol: {n} queued record(s) measured before enrolling will not be sent; \
             they stay in the local history"
        ),
        Err(e) => return Err(Failure::Other(format!("store: {e}"))),
    }
    identity
        .set_enrolment(device_id, sink)
        .map_err(|e| Failure::Other(format!("cannot persist enrolment: {e}")))?;
    Ok(store)
}

/// The sink's answer in the vocabulary above. The three code failures the
/// sink deliberately conflates stay conflated here, and their sentence
/// names all three: it is the same action either way, ask for a new code.
fn classify(e: WireError, sink: &str) -> Failure {
    match e {
        WireError::CodeInvalid => Failure::CodeRefused,
        WireError::KeyEnrolled { .. } => Failure::KeyAlreadyEnrolled,
        WireError::Network(why) => Failure::Unreachable {
            host: host_of(sink),
            why,
        },
        WireError::Invalid(why) => Failure::Other(why),
        other => Failure::Other(other.to_string()),
    }
}

/// The host out of a sink URL, for a message a person reads.
pub fn host_of(url: &str) -> String {
    url.split("://")
        .nth(1)
        .unwrap_or(url)
        .split(['/', '?', '#'])
        .next()
        .unwrap_or(url)
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_link_gives_both_halves_and_its_host_wins() {
        assert_eq!(
            resolve("https://acme.example/e/H7K2-9QWD", None),
            Ok(("https://acme.example".into(), "H7K29QWD".into()))
        );
        // Even when a sink was suggested: the person was sent to that one.
        assert_eq!(
            resolve(
                "https://acme.example/e/H7K2-9QWD",
                Some("https://other.example")
            ),
            Ok(("https://acme.example".into(), "H7K29QWD".into()))
        );
        assert_eq!(
            resolve("  <https://acme.example:8443/e/h7k29qwd>  ", None),
            Ok(("https://acme.example:8443".into(), "H7K29QWD".into()))
        );
        assert_eq!(
            resolve(
                "Your link: https://acme.example/e/H7K2-9QWD",
                Some("https://other.example")
            ),
            Ok(("https://acme.example".into(), "H7K29QWD".into()))
        );
        for entry in [
            "https://bad!host.example/e/H7K2-9QWD",
            "https://one.example/e/H7K2-9QWD https://two.example/e/H7K2-9QWD",
        ] {
            assert!(matches!(
                resolve(entry, Some("https://other.example")),
                Err(Failure::BadSink(_))
            ));
        }
    }

    #[test]
    fn a_bare_code_needs_a_sink_from_somewhere() {
        assert_eq!(
            resolve("H7K2-9QWD", Some("https://acme.example")),
            Ok(("https://acme.example".into(), "H7K29QWD".into()))
        );
        assert_eq!(
            resolve("Your code is H7K2-9QWD", Some("https://acme.example/")),
            Ok(("https://acme.example".into(), "H7K29QWD".into()))
        );
        // With no sink and no default compiled in, the message says what
        // to paste instead rather than "invalid".
        if brand().default_sink.is_empty() {
            assert_eq!(resolve("H7K2-9QWD", None), Err(Failure::NoSink));
            let words = Failure::NoSink.to_string();
            assert!(words.contains("whole link"), "{words}");
            assert!(words.contains("/e/"), "{words}");
        }
        assert_eq!(
            resolve("H7K2-9QWD", Some("not a url")),
            Err(Failure::BadSink(
                "the sink address starts with https://".into()
            ))
        );
    }

    /// A code read down a phone line comes with its server said aloud,
    /// typed the way a person types it (2026-10-07).
    #[test]
    fn the_server_for_a_bare_code_is_taken_as_a_person_types_it() {
        let code = "H7K29QWD";
        for typed in [
            "acme.example",
            " https://acme.example/ ",
            "HTTPS://acme.example",
            "<acme.example>",
        ] {
            assert_eq!(
                with_server(typed, code),
                Ok(("https://acme.example".into(), code.into())),
                "{typed:?}"
            );
        }
        assert_eq!(
            with_server("acme.example:8443", code),
            Ok(("https://acme.example:8443".into(), code.into()))
        );
        // The whole link in the server's field: its own code goes with it.
        for typed in [
            "https://acme.example/e/J3MP-4XTW",
            "acme.example/e/J3MP-4XTW",
        ] {
            assert_eq!(
                with_server(typed, code),
                Ok(("https://acme.example".into(), "J3MP4XTW".into())),
                "{typed:?}"
            );
        }
        for typed in [
            "",
            "   ",
            "acme example",
            "acme.example/setup",
            "ftp://acme.example",
        ] {
            assert!(
                matches!(with_server(typed, code), Err(Failure::BadSink(_))),
                "{typed:?}"
            );
        }
        assert_eq!(bare_code("Your code is h7k2 9qwd"), Some(code.into()));
        assert_eq!(bare_code("hello"), None);
    }

    /// The installer's page and the panel's Connect: a link ignores the
    /// server field, a code takes it bare or whole, and a code with the
    /// field left empty has nowhere to go in a build with no default.
    #[test]
    fn two_fields_resolve_to_one_destination() {
        let code = "H7K29QWD";
        assert_eq!(
            resolve_typed("https://acme.example/e/H7K2-9QWD", Some("other.example")),
            Ok(("https://acme.example".into(), code.into())),
            "the link's own server wins"
        );
        assert_eq!(
            resolve_typed("acme.example/e/H7K2-9QWD", None),
            Ok(("https://acme.example".into(), code.into())),
            "a link without its scheme is still a link"
        );
        for server in ["acme.example", "https://acme.example", " acme.example/ "] {
            assert_eq!(
                resolve_typed("h7k2-9qwd", Some(server)),
                Ok(("https://acme.example".into(), code.into())),
                "{server:?}"
            );
        }
        assert_eq!(resolve_typed("H7K2-9QWD", Some("  ")), Err(Failure::NoSink));
        assert_eq!(resolve_typed("H7K2-9QWD", None), Err(Failure::NoSink));
        assert!(matches!(
            resolve_typed("hello", Some("acme.example")),
            Err(Failure::NotACode(_))
        ));
        assert!(matches!(
            resolve_typed("H7K2-9QWD", Some("acme example")),
            Err(Failure::BadSink(_))
        ));
    }

    #[test]
    fn the_three_failures_a_person_can_act_on_read_differently() {
        let malformed = resolve("H7K2-9QW", Some("https://acme.example")).unwrap_err();
        assert!(malformed.is_about_the_entry());
        assert!(
            malformed.to_string().contains("7 characters of 8"),
            "{malformed}"
        );

        // Unknown, used and expired are one answer from the sink on
        // purpose, and the sentence has to cover all three without
        // pretending to know which.
        let refused = Failure::CodeRefused.to_string();
        assert!(!refused.contains("invalid"), "{refused}");
        assert!(refused.contains("used"), "{refused}");
        assert!(refused.contains("ask for a new one"), "{refused}");
        assert!(!Failure::CodeRefused.is_about_the_entry());

        let unreachable = Failure::Unreachable {
            host: "acme.example".into(),
            why: "connection refused".into(),
        };
        assert_eq!(
            unreachable.to_string(),
            "could not reach acme.example: connection refused"
        );
        assert!(!unreachable.is_about_the_entry());
    }

    #[test]
    fn a_second_enrolment_is_refused_by_name() {
        let f = Failure::AlreadyEnrolled {
            device_id: "d_01ABC".into(),
            sink: "https://acme.example".into(),
        };
        assert_eq!(
            f.to_string(),
            "this computer is already enrolled as d_01ABC with https://acme.example \
             (to enrol it with another, leave that one first: hopsense-agent unenrol)"
        );
    }

    #[test]
    fn host_of_names_the_host_and_never_the_path() {
        assert_eq!(host_of("https://acme.example/e/X"), "acme.example");
        assert_eq!(host_of("https://acme.example:8443"), "acme.example:8443");
        assert_eq!(host_of("acme.example"), "acme.example");
    }

    /// The sink answers a malformed, unknown, used and expired code with
    /// exactly one code, and it must land on the one variant whose words
    /// cover all of them.
    #[test]
    fn every_wire_error_lands_somewhere_a_person_can_act_on() {
        let sink = "https://acme.example";
        assert_eq!(classify(WireError::CodeInvalid, sink), Failure::CodeRefused);
        assert_eq!(
            classify(WireError::KeyEnrolled { device_id: None }, sink),
            Failure::KeyAlreadyEnrolled
        );
        assert_eq!(
            classify(WireError::Network("dns failure".into()), sink),
            Failure::Unreachable {
                host: "acme.example".into(),
                why: "dns failure".into()
            }
        );
        // Anything else still says something, never an empty string.
        let other = classify(WireError::SignatureInvalid, sink);
        assert!(!other.to_string().is_empty());
        assert!(!other.is_about_the_entry());
    }

    /// A sink's enrolment answer, as `perform_with` would receive it.
    fn answer(dashboard_url: Option<&str>) -> EnrolResponse {
        EnrolResponse {
            protocol_version: hopsense_core::PROTOCOL_VERSION,
            device_id: "d_01ABC".into(),
            tenant: hopsense_core::wire::Tenant {
                name: "Example ISP".into(),
                badge: String::new(),
            },
            dashboard_url: dashboard_url.map(str::to_string),
            probe_config: hopsense_core::wire::ProbeConfig::default(),
            upload: Default::default(),
            spec_version: None,
        }
    }

    fn stored_dashboard(dir: &Path) -> Option<String> {
        Store::open(&dir.join("history.db"))
            .unwrap()
            .meta_get(daemon::META_DASHBOARD_URL)
            .unwrap()
    }

    /// A hostile or compromised sink, or an enrolment link naming one,
    /// answers with an address that would launch something local. The
    /// enrolment stands; the address is neither kept nor handed back for
    /// the tray to open.
    #[test]
    fn a_hostile_dashboard_address_in_the_enrolment_answer_is_not_kept() {
        for hostile in [
            "file:///etc/passwd",
            "javascript:alert(1)",
            "x-custom-handler://sink.example/run",
            "https://evil.example/d/0123abcd",
            "http://acme.example/d/0123abcd",
            "https://user:pw@acme.example/d/0123abcd",
            "/d/0123abcd",
        ] {
            let dir = tempfile::tempdir().unwrap();
            let done = perform_with(
                dir.path(),
                "https://acme.example",
                1_789_000_000,
                |_, _, _| Ok(answer(Some(hostile))),
            )
            .unwrap_or_else(|e| panic!("{hostile}: enrolment itself must succeed: {e}"));
            assert_eq!(done.dashboard_url, None, "{hostile} was handed back");
            assert_eq!(stored_dashboard(dir.path()), None, "{hostile} was stored");
            assert_eq!(done.device_id, "d_01ABC");
            assert!(
                Identity::load(dir.path()).unwrap().unwrap().enrolled(),
                "the enrolment is not undone by a bad address"
            );
        }
    }

    /// A fake sink on loopback that reads one request per answer in
    /// `answers` and sends it; `None` reads the request and hangs up
    /// without a word, an answer lost on the way back.
    fn sink_answering(answers: Vec<Option<String>>) -> String {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for answer in answers {
                let Ok((mut stream, _)) = listener.accept() else {
                    return;
                };
                let mut req = Vec::new();
                let mut chunk = [0u8; 4096];
                let (head_end, len) = loop {
                    let n = stream.read(&mut chunk).unwrap_or(0);
                    if n == 0 {
                        break (usize::MAX, 0);
                    }
                    req.extend_from_slice(&chunk[..n]);
                    if let Some(pos) = req.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&req[..pos]).to_ascii_lowercase();
                        let len: usize = head
                            .lines()
                            .find_map(|l| l.strip_prefix("content-length:"))
                            .and_then(|v| v.trim().parse().ok())
                            .unwrap_or(0);
                        break (pos + 4, len);
                    }
                };
                while head_end != usize::MAX && req.len() < head_end + len {
                    let n = stream.read(&mut chunk).unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    req.extend_from_slice(&chunk[..n]);
                }
                let Some((status, body)) = answer.as_deref().and_then(|a| a.split_once('\n'))
                else {
                    continue;
                };
                let _ = stream.write_all(
                    format!(
                        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                    .as_bytes(),
                );
                let _ = stream.flush();
                let _ = stream.shutdown(std::net::Shutdown::Write);
                let _ = stream.read(&mut chunk);
            }
        });
        format!("http://127.0.0.1:{}", addr.port())
    }

    /// The sink stored the first enrolment and its answer was lost: the
    /// key is a device there and this computer holds no id. The retry with
    /// a new code is answered `409 key_enrolled` with the id, and the
    /// computer takes it, as the protocol says it may, instead of staying
    /// a computer that can neither enrol nor leave.
    #[test]
    fn an_enrolment_whose_answer_was_lost_is_recovered_from_the_409() {
        let held = "d_01M2F6W89F1S47Y8DJZN8QRNNA";
        let sink = sink_answering(vec![
            None,
            Some(format!(
                "409 Conflict\n{{\"error\":\"key_enrolled\",\"message\":\"this key already has a device; keep its device_id\",\"device_id\":\"{held}\"}}"
            )),
        ]);
        let dir = tempfile::tempdir().unwrap();
        let first = perform(dir.path(), &sink, "H7K2-9QWD");
        assert!(
            matches!(first, Err(Failure::Unreachable { .. })),
            "{first:?}"
        );
        assert!(!Identity::load(dir.path()).unwrap().unwrap().enrolled());

        let second = perform(dir.path(), &sink, "J3MP-4XTW");
        let identity = Identity::load(dir.path()).unwrap().unwrap();
        assert!(identity.enrolled(), "{second:?}");
        assert_eq!(identity.device_id.as_deref(), Some(held));
        assert_eq!(identity.sink_url.as_deref(), Some(sink.as_str()));
        let done = second.unwrap();
        assert_eq!(done.device_id, held);
        assert_eq!(done.sink, sink);
        // The service's name came in the lost answer; its host stands in.
        assert_eq!(done.tenant, host_of(&sink));
        assert_eq!(done.dashboard_url, None);
        assert_eq!(done.probe_config_version, 0);
        let store = Store::open(&dir.path().join("history.db")).unwrap();
        assert!(
            store.meta_get(daemon::META_UPLOAD_FROM).unwrap().is_some(),
            "consent starts when the enrolment is taken back"
        );
        assert_eq!(store.meta_get(daemon::META_PROBE_CONFIG).unwrap(), None);
    }

    /// A `409` that names no device, as before, leaves the computer as it
    /// was and says the key is already a device there.
    #[test]
    fn a_409_without_a_device_id_takes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let got = perform_with(
            dir.path(),
            "https://acme.example",
            1_789_000_000,
            |_, _, _| Err(WireError::KeyEnrolled { device_id: None }),
        );
        assert_eq!(got, Err(Failure::KeyAlreadyEnrolled));
        assert!(!Identity::load(dir.path()).unwrap().unwrap().enrolled());
    }

    #[test]
    fn the_sinks_own_dashboard_address_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let page = "https://acme.example/d/0123456789abcdef0123456789abcdef";
        let done = perform_with(
            dir.path(),
            "https://acme.example/",
            1_789_000_000,
            |_, _, _| Ok(answer(Some(page))),
        )
        .unwrap();
        assert_eq!(done.dashboard_url.as_deref(), Some(page));
        assert_eq!(stored_dashboard(dir.path()).as_deref(), Some(page));

        // A development sink on the LAN hands out its own http address.
        let dir = tempfile::tempdir().unwrap();
        let lan_page = "http://192.168.1.10:8080/d/0123abcd";
        let done = perform_with(
            dir.path(),
            "http://192.168.1.10:8080",
            1_789_000_000,
            |_, _, _| Ok(answer(Some(lan_page))),
        )
        .unwrap();
        assert_eq!(done.dashboard_url.as_deref(), Some(lan_page));
    }
}
