//! `hopsense-agent unenrol`, as the binary: the refusal off a terminal and
//! the direct leave when no agent is running. The decisions are tested in
//! `leave::cli`; this is the wiring, including that standard input from a
//! pipe is not taken for a person.

use std::process::{Command, Stdio};

use hopsense_core::identity::Identity;

fn enrolled_state(sink: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let mut id = Identity::load_or_create(dir.path()).unwrap();
    id.set_enrolment("d_cli", sink).unwrap();
    dir
}

fn agent(dir: &std::path::Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_hopsense-agent"))
        .arg("--state-dir")
        .arg(dir)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

#[test]
fn unenrol_off_a_terminal_without_yes_refuses_and_changes_nothing() {
    let dir = enrolled_state("http://127.0.0.1:1");
    for verb in ["unenrol", "leave"] {
        let run = agent(dir.path(), &[verb]);
        assert_eq!(run.status.code(), Some(2), "{verb}");
        let err = String::from_utf8_lossy(&run.stderr);
        assert!(err.contains("--yes"), "{err}");
        assert!(Identity::load(dir.path()).unwrap().unwrap().enrolled());
        assert!(!dir.path().join("left").exists());
    }
}

/// No agent running and a service that refuses the connection (port 1 on
/// loopback): the computer leaves, and is told the account still lists it.
#[test]
fn unenrol_yes_with_no_agent_running_leaves_even_when_the_service_is_unreachable() {
    let dir = enrolled_state("http://127.0.0.1:1");
    let run = agent(dir.path(), &["unenrol", "--yes"]);
    let out = String::from_utf8_lossy(&run.stdout);
    let err = String::from_utf8_lossy(&run.stderr);
    assert_eq!(run.status.code(), Some(0), "{out}\n{err}");
    assert!(out.contains("still lists this computer"), "{out}");
    assert!(out.contains("Local history stays"), "{out}");
    assert!(Identity::load(dir.path()).unwrap().is_none());
    let left: Vec<_> = std::fs::read_dir(dir.path().join("left"))
        .unwrap()
        .flatten()
        .collect();
    assert_eq!(left.len(), 1);
    assert!(left[0].path().join("identity.key").exists());
    assert!(left[0].path().join("left.json").exists());

    let again = agent(dir.path(), &["enrolled"]);
    assert_eq!(again.status.code(), Some(3), "not enrolled any more");
    let twice = agent(dir.path(), &["unenrol", "--yes"]);
    assert_eq!(twice.status.code(), Some(3));
}
