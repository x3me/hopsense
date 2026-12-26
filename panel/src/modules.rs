//! The module switches in Settings and the told-once line (2026-12-25,
//! design/modules.md).
//!
//! The panel asks and never does, as with the notification switches: it
//! reads the person's choices from the history read-only
//! (`hopsense_core::modules::doc`), writes `modules-request.json` with one
//! module and the answer, and reads the agent's answer back out of
//! `modules-result.json`. The agent keeps the choice. Nothing here talks to
//! anyone.

use std::path::Path;

use hopsense_core::modules::{self as m, Doc, Here};
use serde::Serialize;

use crate::{Dismiss, Paths, decide, dismiss};

/// The document the page draws its rows and the line from. A panel runs
/// on a person's computer, never on a server install.
pub fn read(state_dir: &Path) -> Doc {
    let store = crate::history::open(state_dir);
    let enrolled = hopsense_core::identity::Identity::load(state_dir)
        .ok()
        .flatten()
        .is_some_and(|i| i.enrolled());
    // Read and let go: a handle kept open would hold `history.db` against
    // an uninstaller on Windows (`release_panel_store`).
    m::doc(store.as_ref(), Here::this(false), enrolled, 1)
}

/// Where a request stands, as the page is told.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Status {
    /// `waiting` (nobody has taken it) or `done`.
    pub state: &'static str,
    pub ok: bool,
    /// What the person is told when it was not kept.
    pub message: String,
}

pub fn status(dir: &Path, id: &str) -> Status {
    match m::read_outcome(dir).filter(|o| o.id == id) {
        Some(o) => Status {
            state: "done",
            ok: o.ok,
            message: o.message,
        },
        None => Status {
            state: "waiting",
            ok: false,
            message: String::new(),
        },
    }
}

fn written(r: std::io::Result<m::Request>) -> Result<String, String> {
    r.map(|r| r.id)
        .map_err(|e| format!("The request could not be written: {e}"))
}

pub fn request(dir: &Path, name: &str, on: bool, now: i64) -> Result<String, String> {
    if m::manifest(name).is_none() {
        return Err("This build has no such module.".into());
    }
    if !dir.is_dir() {
        return Err("The agent's state could not be found, so it cannot be asked.".into());
    }
    written(m::write_choice(dir, name, on, now))
}

#[tauri::command]
pub fn modules(paths: tauri::State<'_, std::sync::Arc<Paths>>) -> Doc {
    read(&paths.state_dir)
}

#[tauri::command]
pub fn set_module(
    name: String,
    on: bool,
    paths: tauri::State<'_, std::sync::Arc<Paths>>,
    gate: tauri::State<'_, Dismiss>,
) -> Result<String, String> {
    let _ = decide(&gate, dismiss::Event::Used);
    let id = request(&paths.state_dir, &name, on, hopsense_core::wire::unix_now())?;
    log::info!(
        "panel: asked the agent to turn {name} {}",
        if on { "on" } else { "off" }
    );
    Ok(id)
}

#[tauri::command]
pub fn module_status(id: String, paths: tauri::State<'_, std::sync::Arc<Paths>>) -> Status {
    status(&paths.state_dir, &id)
}

/// Nobody took it in time: take it back, so it is not acted on later.
#[tauri::command]
pub fn module_withdraw(id: String, paths: tauri::State<'_, std::sync::Arc<Paths>>) -> bool {
    m::withdraw(&paths.state_dir, &id)
}

/// The told-once line was dismissed.
#[tauri::command]
pub fn modules_told(
    paths: tauri::State<'_, std::sync::Arc<Paths>>,
    gate: tauri::State<'_, Dismiss>,
) -> Result<String, String> {
    let _ = decide(&gate, dismiss::Event::Used);
    if !paths.state_dir.is_dir() {
        return Err("The agent's state could not be found, so it cannot be asked.".into());
    }
    written(m::write_told(
        &paths.state_dir,
        hopsense_core::wire::unix_now(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_is_written_for_the_agent_and_its_answer_read_back() {
        let dir = tempfile::tempdir().unwrap();
        let id = request(dir.path(), "peak", true, 1000).unwrap();
        assert_eq!(status(dir.path(), &id).state, "waiting");
        let outcome = m::Outcome {
            id: id.clone(),
            at: 1001,
            ok: false,
            message: "peak cannot be turned on: not in this version yet".into(),
        };
        m::write_outcome(dir.path(), &outcome).unwrap();
        let s = status(dir.path(), &id);
        assert_eq!((s.state, s.ok), ("done", false));
        assert!(s.message.contains("not in this version"));
        assert_eq!(status(dir.path(), "another").state, "waiting");
        assert!(request(dir.path(), "nonesuch", true, 1000).is_err());
        assert!(request(&dir.path().join("absent"), "peak", true, 1000).is_err());
    }

    /// With no agent ever run, the page has rows to draw and nothing on.
    #[test]
    fn with_no_history_nothing_is_on_and_nothing_is_said() {
        let dir = tempfile::tempdir().unwrap();
        let doc = read(dir.path());
        assert_eq!(doc.modules.len(), m::MANIFESTS.len());
        assert!(
            doc.modules
                .iter()
                .all(|e| e.state != m::State::On || e.by == Some(m::By::Default))
        );
        assert_eq!(doc.defaults, None);
        assert!(!dir.path().join("history.db").exists(), "nothing created");
    }

    /// Settings has a switch for the programs using the network and for
    /// their timing on Linux, off until the person says, private, and
    /// saying nothing ever leaves; elsewhere neither is offered.
    #[test]
    fn the_apps_switches_are_linuxs_and_off_until_asked() {
        let dir = tempfile::tempdir().unwrap();
        let doc = read(dir.path());
        for (name, title) in [
            ("apps", "Apps using the network"),
            ("sockets", "Timing as your apps see it"),
        ] {
            let e = doc.modules.iter().find(|e| e.name == name).unwrap();
            assert_eq!(e.title, title);
            assert_eq!((e.class, e.upload), (m::Class::Private, m::Upload::Never));
            assert!(
                e.consent
                    .ends_with("Nothing from this leaves this computer.")
            );
            if cfg!(target_os = "linux") {
                assert_eq!((e.state, e.by), (m::State::Off, None), "{name}");
            } else {
                assert_eq!(e.state, m::State::Unavailable, "{name}");
            }
        }
    }
}
