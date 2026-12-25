//! `hopsense-agent uninstall`, as the binary: off a terminal and without
//! `--yes` it refuses before doing anything, and it creates no state
//! directory on the way. The decisions are tested in `uninstall`; this is
//! the wiring, including that standard input from a pipe is not taken for a
//! person.
//!
//! Only the refusal is run as the binary: anything further would reach the
//! service manager of whoever runs the tests. Even so the run is contained,
//! should the refusal ever break: a hard link to the binary in a scratch
//! directory (the link is what it would delete), and a home and XDG
//! directories of its own (where it would look for a unit, and find none).
#![cfg(target_os = "linux")]

use std::process::{Command, Stdio};

#[test]
fn uninstall_off_a_terminal_without_yes_refuses_and_creates_nothing() {
    let scratch = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let home = scratch.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let agent = scratch.path().join("hopsense-agent");
    std::fs::hard_link(env!("CARGO_BIN_EXE_hopsense-agent"), &agent).unwrap();
    let run = Command::new(&agent)
        .arg("uninstall")
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("XDG_STATE_HOME", home.join(".local/state"))
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&run.stderr);
    assert_eq!(run.status.code(), Some(2), "{err}");
    assert!(
        err.contains("--yes") && err.contains("not a terminal"),
        "{err}"
    );
    assert!(
        run.stdout.is_empty(),
        "{}",
        String::from_utf8_lossy(&run.stdout)
    );
    assert!(agent.exists(), "the program was deleted");
    assert_eq!(
        std::fs::read_dir(&home).unwrap().count(),
        0,
        "uninstall wrote into the home directory, or created its state"
    );
}
