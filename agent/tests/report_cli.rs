//! `hopsense-agent report`: the report file (`spec/report-v1.md`) from a
//! state directory, written where it was asked for and never over another
//! file, and nothing created where no agent ever ran.

use std::path::{Path, PathBuf};
use std::process::Command;

use hopsense_core::minute::MinuteRow;
use hopsense_core::reportfile;
use hopsense_core::store::Store;

fn agent() -> Command {
    Command::new(env!("CARGO_BIN_EXE_hopsense-agent"))
}

/// The conformance fixture's minute rows, moved to end a minute before now
/// so they sit in the window a real export reads.
fn recent_minutes() -> Vec<MinuteRow> {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../spec/conformance/report-inputs.json");
    let inputs: reportfile::Inputs =
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let now = hopsense_core::wire::unix_now();
    let last = now - now.rem_euclid(60) - 60;
    let n = inputs.minutes.len() as i64;
    inputs
        .minutes
        .into_iter()
        .enumerate()
        .map(|(i, mut m)| {
            m.ts = last - 60 * (n - 1 - i as i64);
            m
        })
        .collect()
}

fn run(state: &Path, args: &[&str]) -> std::process::Output {
    agent()
        .arg("--state-dir")
        .arg(state)
        .arg("report")
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn report_writes_the_file_it_names_and_never_over_another() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("state");
    let store = Store::open(&state.join("history.db")).unwrap();
    for m in recent_minutes() {
        store.put_minute(&m).unwrap();
    }
    drop(store);
    let out = dir.path().join("mine.json.gz");
    let first = run(&state, &["--hours", "1", "--out", out.to_str().unwrap()]);
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&first.stdout).trim(),
        out.display().to_string(),
        "it says where the file is"
    );
    let report = reportfile::parse(&std::fs::read(&out).unwrap()).unwrap();
    assert_eq!(report.window.hours, 1);
    assert_eq!(report.minutes.len(), 59);
    assert_eq!(report.summary.network.as_deref(), Some("n1"));
    assert!(
        report.support.is_none(),
        "the command carries no support report"
    );
    let text = String::from_utf8(serde_json::to_vec(&report).unwrap()).unwrap();
    assert!(!text.contains("192.168.1.1"), "the LAN gateway stays home");
    // The same path again is refused, and the file is untouched.
    let before = std::fs::read(&out).unwrap();
    let again = run(&state, &["--out", out.to_str().unwrap()]);
    assert!(!again.status.success());
    assert!(String::from_utf8_lossy(&again.stderr).contains("already exists"));
    assert_eq!(std::fs::read(&out).unwrap(), before);
    // A window the file does not offer is refused in words.
    let odd = run(
        &state,
        &[
            "--hours",
            "2",
            "--out",
            dir.path().join("odd.json.gz").to_str().unwrap(),
        ],
    );
    assert!(!odd.status.success());
    assert!(String::from_utf8_lossy(&odd.stderr).contains("Choose 1, 6 or 24 hours."));
}

#[test]
fn report_on_a_computer_with_no_agent_creates_nothing_and_says_too_little() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("never-ran");
    let out = dir.path().join("empty.json.gz");
    let run = run(&state, &["--out", out.to_str().unwrap()]);
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert!(!state.exists(), "no state directory, no identity");
    let report = reportfile::parse(&std::fs::read(&out).unwrap()).unwrap();
    assert_eq!(report.summary.fault, reportfile::Fault::Unknown);
    assert_eq!(report.now.state, "unknown");
}

#[test]
fn report_text_still_prints_the_plain_summary() {
    let dir = tempfile::tempdir().unwrap();
    let text = run(dir.path(), &["--text", "--hours", "24"]);
    assert!(
        text.status.success(),
        "{}",
        String::from_utf8_lossy(&text.stderr)
    );
    let stdout = String::from_utf8_lossy(&text.stdout);
    assert!(stdout.contains("report \u{b7} agent"), "{stdout}");
    assert!(stdout.contains("window 24 h"), "{stdout}");
}
