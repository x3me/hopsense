//! "Connect", from the panel (2026-10-24).
//!
//! The panel asks and never does, as with leaving (`leave.rs`): the form in
//! Settings writes `connect-request.json` (`hopsense_core::connect`) with
//! what the person typed, and the window reads the agent's answer back out
//! of `connect-result.json`. The agent enrols; the panel itself still talks
//! to nobody. Connect is the panel's second network action, beside the
//! report's Send (decided 2026-10-24).
//!
//! The tray of a build with no enrolment dialog of its own (Windows,
//! Linux) opens the panel with `--connect`, and the window starts at the
//! form ([`connect_intent`]).
//!
//! Signing in (2026-10-24): the
//! form can ask the agent to sign in to one of the brand's home services
//! instead ([`connect_sign_in`]). The agent answers with the page to finish
//! on, which the panel opens in the browser ([`connect_open`]) only when it
//! is that service's pairing page (`hopsense_core::pairing::check_page`).
//! Still nothing is fetched here: the browser and the agent do the talking.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use hopsense_core::connect::{self as files, Outcome, State as ConnectState};
use serde::Serialize;

use crate::view::HomeServiceView;
use crate::{Dismiss, Paths, decide, dismiss};

#[derive(Default)]
pub struct State {
    /// The form is open or a request is out: the window stays on screen
    /// whatever focus does, because the person is likely in their mail
    /// copying the link.
    pub active: AtomicBool,
    /// Started with `--connect`, and not yet asked about by the page.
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

/// The home services the tray passed, as JSON; any that is not an https
/// origin, or has no region, is left out.
pub fn home_services(json: Option<&str>) -> Vec<HomeServiceView> {
    let Some(json) = json else {
        return Vec::new();
    };
    let listed: Vec<HomeServiceView> = serde_json::from_str(json).unwrap_or_else(|e| {
        log::warn!(
            "panel: the brand's home services did not read ({e}); Connect takes a link or code only"
        );
        Vec::new()
    });
    listed
        .into_iter()
        .filter(|s| !s.region.trim().is_empty())
        .filter(|s| hopsense_core::weburl::home_service(&s.url).is_ok())
        .take(8)
        .collect()
}

/// Where a request stands, as the page is told.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Status {
    /// `waiting` (nobody has taken it), `connecting` (the agent has it and
    /// is asking the server), `signing-in` (the agent waits for the person
    /// in the browser; the outcome holds the page), or `done` (the outcome
    /// is in).
    pub state: &'static str,
    pub outcome: Option<Outcome>,
}

/// Write the request. Returns its id, which the page asks about.
pub fn request(dir: &Path, entry: &str, server: &str, now: i64) -> Result<String, String> {
    if entry.trim().is_empty() {
        return Err("Paste the link or code first.".into());
    }
    if !dir.is_dir() {
        return Err("The agent's state could not be found, so it cannot be asked.".into());
    }
    files::write_request(dir, "panel", entry, server, now)
        .map(|r| r.id)
        .map_err(|e| format!("The request could not be written: {e}"))
}

/// Ask the agent to sign in to `service`, which must be one the tray
/// passed. Returns the request's id.
pub fn request_sign_in(
    dir: &Path,
    service: &str,
    services: &[HomeServiceView],
    now: i64,
) -> Result<String, String> {
    let wanted = service.trim().trim_end_matches('/');
    if !services
        .iter()
        .any(|s| s.url.trim().trim_end_matches('/') == wanted)
    {
        return Err("This build cannot sign in there.".into());
    }
    if !dir.is_dir() {
        return Err("The agent's state could not be found, so it cannot be asked.".into());
    }
    files::write_sign_in(dir, "panel", wanted, now)
        .map(|r| r.id)
        .map_err(|e| format!("The request could not be written: {e}"))
}

pub fn status(dir: &Path, id: &str) -> Status {
    if let Some(o) = files::read_outcome(dir).filter(|o| o.id == id) {
        return match o.state {
            ConnectState::Connecting => Status {
                state: "connecting",
                outcome: None,
            },
            ConnectState::SigningIn => Status {
                state: "signing-in",
                outcome: Some(o),
            },
            _ => Status {
                state: "done",
                outcome: Some(o),
            },
        };
    }
    match files::pending(dir) {
        Some(r) if r.id == id => Status {
            state: "waiting",
            outcome: None,
        },
        // Taken, and the answer not written yet.
        _ => Status {
            state: "connecting",
            outcome: None,
        },
    }
}

/// Withdraw a request nobody took: `true` when withdrawn, so nothing will
/// happen and the code is off the disk.
pub fn cancel(dir: &Path, id: &str) -> bool {
    files::withdraw(dir, id)
}

/// The page request `id` is finishing on, if the agent named one and it is
/// a pairing page on one of `services`.
pub fn page_to_open(dir: &Path, id: &str, services: &[HomeServiceView]) -> Result<String, String> {
    let outcome = files::read_outcome(dir)
        .filter(|o| o.id == id && o.state == ConnectState::SigningIn)
        .ok_or("The sign-in is no longer waiting.")?;
    let page = outcome.open.ok_or("The agent named no page to open.")?;
    let origins: Vec<&str> = services.iter().map(|s| s.url.as_str()).collect();
    hopsense_core::pairing::check_page(&page, &origins)
        .map(|u| u.into_string())
        .map_err(|why| {
            log::warn!("panel: the sign-in page was refused and not opened: {why}");
            "That page is not one this build opens.".into()
        })
}

/// Stop the sign-in request `id` started: the agent reads it within a few
/// seconds and stops asking.
pub fn stop(dir: &Path, id: &str, now: i64) -> Result<(), String> {
    files::write_cancel(dir, id, now).map_err(|e| format!("The agent could not be told: {e}"))
}

/// Whether the window was opened at the form. Once: a page that reloads
/// does not ask again.
#[tauri::command]
pub fn connect_intent(state: tauri::State<'_, Arc<State>>) -> bool {
    state.intent.swap(false, Ordering::SeqCst)
}

/// The form opened or closed: hold the window while it is open.
#[tauri::command]
pub fn connect_mode(
    open: bool,
    state: tauri::State<'_, Arc<State>>,
    gate: tauri::State<'_, Dismiss>,
    cache: tauri::State<'_, Arc<Mutex<crate::PanelCache>>>,
) {
    state.active.store(open, Ordering::SeqCst);
    if open {
        crate::release_panel_store(&cache);
    }
    let _ = decide(&gate, dismiss::Event::Used);
}

#[tauri::command]
pub fn connect_request(
    entry: String,
    server: String,
    paths: tauri::State<'_, Arc<Paths>>,
    state: tauri::State<'_, Arc<State>>,
    gate: tauri::State<'_, Dismiss>,
) -> Result<String, String> {
    let _ = decide(&gate, dismiss::Event::Used);
    let id = request(
        &paths.state_dir,
        &entry,
        &server,
        hopsense_core::wire::unix_now(),
    )?;
    state.active.store(true, Ordering::SeqCst);
    // Never the entry: an enrolment link carries a capability.
    log::info!("panel: asked the agent to connect (request {id})");
    Ok(id)
}

#[tauri::command]
pub fn connect_status(id: String, paths: tauri::State<'_, Arc<Paths>>) -> Status {
    status(&paths.state_dir, &id)
}

#[tauri::command]
pub fn connect_cancel(id: String, paths: tauri::State<'_, Arc<Paths>>) -> bool {
    cancel(&paths.state_dir, &id)
}

#[tauri::command]
pub fn connect_sign_in(
    service: String,
    paths: tauri::State<'_, Arc<Paths>>,
    state: tauri::State<'_, Arc<State>>,
    gate: tauri::State<'_, Dismiss>,
) -> Result<String, String> {
    let _ = decide(&gate, dismiss::Event::Used);
    let id = request_sign_in(
        &paths.state_dir,
        &service,
        &paths.home_services,
        hopsense_core::wire::unix_now(),
    )?;
    state.active.store(true, Ordering::SeqCst);
    log::info!("panel: asked the agent to sign in (request {id})");
    Ok(id)
}

/// Open the page the sign-in finishes on. Asynchronous, as `open_site` is:
/// the opener may wait seconds for the desktop portal.
#[tauri::command]
pub async fn connect_open(
    id: String,
    paths: tauri::State<'_, Arc<Paths>>,
    gate: tauri::State<'_, Dismiss>,
) -> Result<(), String> {
    let _ = decide(&gate, dismiss::Event::Used);
    let page = page_to_open(&paths.state_dir, &id, &paths.home_services)?;
    crate::system_opener(&page).map_err(|e| {
        let why = format!("the launcher failed ({:?})", e.kind());
        log::warn!("panel: sign-in page: {why}");
        why
    })
}

#[tauri::command]
pub fn connect_stop(id: String, paths: tauri::State<'_, Arc<Paths>>) -> Result<(), String> {
    stop(&paths.state_dir, &id, hopsense_core::wire::unix_now())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn connected(id: &str) -> Outcome {
        Outcome {
            id: id.into(),
            at: 10,
            state: ConnectState::Connected,
            service: Some("Example ISP".into()),
            message: "Connected to Example ISP.".into(),
            open: None,
        }
    }

    fn services() -> Vec<HomeServiceView> {
        vec![HomeServiceView {
            region: "India".into(),
            url: "https://in.acme.example".into(),
            zones: Vec::new(),
        }]
    }

    #[test]
    fn only_https_origins_with_a_region_are_offered() {
        let json = r#"[{"region":"India","url":"https://in.acme.example"},
            {"region":"","url":"https://blank.acme.example"},
            {"region":"Plain","url":"http://plain.acme.example"},
            {"region":"Path","url":"https://path.acme.example/home"}]"#;
        assert_eq!(home_services(Some(json)), services());
        assert!(home_services(Some("not json")).is_empty());
        assert!(home_services(None).is_empty());
    }

    /// A sign-in goes only to a service the tray passed; its page is opened
    /// only while it waits, and only when it is that service's pairing page.
    #[test]
    fn a_sign_in_is_asked_for_and_its_page_opened_only_where_allowed() {
        let dir = tempfile::tempdir().unwrap();
        assert!(request_sign_in(dir.path(), "https://evil.example", &services(), 1000).is_err());
        assert!(files::pending(dir.path()).is_none());
        let id =
            request_sign_in(dir.path(), "https://in.acme.example/", &services(), 1000).unwrap();
        let req = files::pending(dir.path()).unwrap();
        assert!(req.sign_in);
        assert_eq!(req.server, "https://in.acme.example");
        assert!(
            page_to_open(dir.path(), &id, &services()).is_err(),
            "nothing to open yet"
        );

        let page = "https://in.acme.example/home/pair#p=ab&n=Desk&os=linux";
        let waiting = Outcome {
            id: id.clone(),
            at: 1001,
            state: ConnectState::SigningIn,
            service: None,
            message: "Finish in your browser.".into(),
            open: Some(page.into()),
        };
        files::write_outcome(dir.path(), &waiting).unwrap();
        let s = status(dir.path(), &id);
        assert_eq!(s.state, "signing-in");
        assert_eq!(
            page_to_open(dir.path(), &id, &services()).as_deref(),
            Ok(page)
        );
        assert!(page_to_open(dir.path(), "another", &services()).is_err());

        let elsewhere = Outcome {
            open: Some("https://evil.example/home/pair#p=ab".into()),
            ..waiting
        };
        files::write_outcome(dir.path(), &elsewhere).unwrap();
        assert!(
            page_to_open(dir.path(), &id, &services()).is_err(),
            "never another origin"
        );

        stop(dir.path(), &id, 1002).unwrap();
        assert_eq!(files::take_cancel(dir.path()).as_deref(), Some(id.as_str()));
    }

    /// The whole round trip as the page sees it: waiting while the file
    /// sits there, connecting once the agent took it, done with the agent's
    /// own words once it answered.
    #[test]
    fn a_request_is_followed_from_waiting_to_the_agents_answer() {
        let dir = tempfile::tempdir().unwrap();
        let id = request(dir.path(), "K7QM-4TZX", "in.example", 1000).unwrap();
        assert_eq!(status(dir.path(), &id).state, "waiting");
        let req = files::pending(dir.path()).unwrap();
        assert_eq!(
            (req.entry.as_str(), req.server.as_str()),
            ("K7QM-4TZX", "in.example")
        );
        assert_eq!(req.from, "panel");

        // What the loop does: claim it, say it is connecting, then answer.
        assert!(matches!(
            files::take(dir.path(), 1001),
            files::Taken::Request(_)
        ));
        assert_eq!(status(dir.path(), &id).state, "connecting");
        let mut connecting = connected(&id);
        connecting.state = ConnectState::Connecting;
        files::write_outcome(dir.path(), &connecting).unwrap();
        assert_eq!(status(dir.path(), &id).state, "connecting");
        files::write_outcome(dir.path(), &connected(&id)).unwrap();
        let done = status(dir.path(), &id);
        assert_eq!(done.state, "done");
        assert_eq!(done.outcome.unwrap().message, "Connected to Example ISP.");
        assert!(!cancel(dir.path(), &id), "too late to withdraw");
    }

    #[test]
    fn an_earlier_outcome_is_not_this_requests_answer() {
        let dir = tempfile::tempdir().unwrap();
        files::write_outcome(dir.path(), &connected("an-earlier-one")).unwrap();
        let id = request(dir.path(), "K7QM-4TZX", "", 1000).unwrap();
        assert_eq!(status(dir.path(), &id).state, "waiting");
    }

    #[test]
    fn a_request_nobody_took_is_withdrawn_and_then_never_taken() {
        let dir = tempfile::tempdir().unwrap();
        let id = request(dir.path(), "K7QM-4TZX", "", 1000).unwrap();
        assert!(cancel(dir.path(), &id));
        assert_eq!(files::take(dir.path(), 1001), files::Taken::Nothing);
    }

    #[test]
    fn nothing_is_asked_for_an_empty_entry_or_a_missing_folder() {
        let dir = tempfile::tempdir().unwrap();
        assert!(request(dir.path(), "  ", "in.example", 1000).is_err());
        assert!(files::pending(dir.path()).is_none());
        assert!(request(&dir.path().join("gone"), "K7QM-4TZX", "", 1000).is_err());
    }
}
