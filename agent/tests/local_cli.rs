//! The local read interface (spec/local-v1.md) as a program runs it: the
//! real binary, its standard output a pipe. `stream` keeps its mark for as
//! long as it runs and takes it away when its reader goes or it is told to
//! stop; `query`, `events` and `tests` change nothing in the state folder
//! and make none where there is none.

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;

use hopsense_core::store::Store;
use serde_json::Value;

fn agent(state: &Path) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_hopsense-agent"));
    c.arg("--state-dir").arg(state);
    c
}

fn files(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|e| {
            let e = e.unwrap();
            (
                e.file_name().to_string_lossy().into_owned(),
                std::fs::read(e.path()).unwrap(),
            )
        })
        .collect()
}

#[test]
fn the_history_commands_print_one_document_and_change_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("state");
    std::fs::create_dir(&state).unwrap();
    drop(Store::open(&state.join("history.db")).unwrap());
    let before = files(&state);
    for args in [
        &["query", "--window", "2h"][..],
        &["query", "--window", "7d", "--resolution", "hour"],
        &["events"],
        &["tests", "--limit", "5"],
    ] {
        let out = agent(&state).args(args).output().unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        let text = String::from_utf8(out.stdout).unwrap();
        assert_eq!(text.lines().count(), 1, "one document: {text}");
        let v: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(v["v"], 1, "{args:?}");
    }
    assert_eq!(files(&state), before, "the state folder changed");
}

/// `modules --json` (spec/local-v1.md) reads and changes nothing, makes
/// no state folder, and says a person's `off` once it is written; a
/// module not in this version refuses `on`.
#[test]
fn modules_lists_reads_only_and_says_the_persons_choice() {
    let dir = tempfile::tempdir().unwrap();
    let absent = dir.path().join("never-ran");
    let out = agent(&absent).args(["modules", "--json"]).output().unwrap();
    assert!(out.status.success(), "{out:?}");
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["v"], 1);
    assert_eq!(v["defaults"], Value::Null);
    assert!(!absent.exists(), "no state folder is made");

    let state = dir.path().join("state");
    std::fs::create_dir(&state).unwrap();
    drop(Store::open(&state.join("history.db")).unwrap());
    let off = agent(&state)
        .args(["modules", "off", "trace"])
        .output()
        .unwrap();
    assert!(off.status.success(), "{off:?}");
    let before = files(&state);
    let out = agent(&state).args(["modules", "--json"]).output().unwrap();
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    let trace = v["modules"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["name"] == "trace")
        .unwrap()
        .clone();
    assert_eq!(trace["by"], "you", "{trace}");
    let lines = agent(&state).args(["modules"]).output().unwrap();
    assert!(String::from_utf8(lines.stdout).unwrap().contains("apps"));
    assert_eq!(files(&state), before, "listing changed the state folder");

    let refused = agent(&state)
        .args(["modules", "on", "capacity", "--yes"])
        .output()
        .unwrap();
    assert_eq!(refused.status.code(), Some(2), "{refused:?}");
    assert!(
        String::from_utf8(refused.stderr)
            .unwrap()
            .contains("only on a server install")
    );
    // The programs using the network: Linux's alone.
    let apps = agent(&state)
        .args(["modules", "on", "apps", "--yes"])
        .output()
        .unwrap();
    if cfg!(target_os = "linux") {
        assert!(apps.status.success(), "{apps:?}");
        assert!(
            String::from_utf8(apps.stdout)
                .unwrap()
                .contains("Nothing from this leaves this computer.")
        );
    } else {
        assert_eq!(apps.status.code(), Some(2), "{apps:?}");
        assert!(
            String::from_utf8(apps.stderr)
                .unwrap()
                .contains("not on this system")
        );
    }
    for (args, code) in [
        (&["modules", "reset"][..], 2),
        (&["modules", "--json", "--v", "2"], 3),
    ] {
        let out = agent(&absent).args(args).output().unwrap();
        assert_eq!(out.status.code(), Some(code), "{args:?}: {out:?}");
    }
    assert!(!absent.exists());
}

#[test]
fn a_bad_argument_or_an_unserved_version_is_refused_with_its_code() {
    let dir = tempfile::tempdir().unwrap();
    let absent = dir.path().join("never-ran");
    for (args, code) in [
        (&["query", "--window", "2d"][..], 2),
        (&["query", "--window", "371d", "--resolution", "hour"], 2),
        (&["events", "--window", "8d"], 2),
        (&["query", "--window", "soon"], 2),
        (&["events", "--window", "0m"], 2),
        (&["tests", "--limit", "0"], 2),
        (&["tests", "--v", "2"], 3),
        (&["stream", "--v", "2"], 3),
        (&["stream", "--interval", "0"], 2),
    ] {
        let out = agent(&absent).args(args).output().unwrap();
        assert_eq!(out.status.code(), Some(code), "{args:?}: {out:?}");
        assert!(out.stdout.is_empty(), "{args:?} printed a document");
        assert!(!out.stderr.is_empty(), "{args:?} said nothing");
    }
    let out = agent(&absent).args(["tests"]).output().unwrap();
    assert!(out.status.success());
    assert!(!absent.exists(), "no state folder is made");
}

/// The stream's own behaviour where the system says when its reader goes
/// (Linux and macOS); on Windows it notices at its next line.
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod stream {
    use std::io::{BufRead, BufReader};
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    use serde_json::Value;

    use super::agent;

    /// Wait for `cond`, up to ten seconds.
    fn until(mut cond: impl FnMut() -> bool) -> bool {
        let end = Instant::now() + Duration::from_secs(10);
        while Instant::now() < end {
            if cond() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        false
    }

    /// The mark appears with the stream, says the time, and goes when the
    /// stream's reader closes the pipe: the stream notices at once, without a
    /// line to write, and exits 0.
    #[test]
    fn a_stream_keeps_its_mark_until_its_reader_goes() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path();
        let mark = state.join("reader-live");
        let mut child = agent(state)
            .args(["stream", "live"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut out = BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        out.read_line(&mut line).unwrap();
        let (key, json) = line.trim_end().split_once(' ').unwrap();
        assert_eq!(key, "live");
        let v: Value = serde_json::from_str(json).unwrap();
        assert_eq!(
            (v["v"].as_u64(), v["absent"].as_str()),
            (Some(1), Some("missing"))
        );
        assert!(until(|| mark.exists()), "the mark is written");
        let t: f64 = std::fs::read_to_string(&mark).unwrap().parse().unwrap();
        assert!((hopsense_core::probe::wall_now() - t).abs() < 30.0);
        assert!(
            !state.join("reader-recent").exists(),
            "only the key streamed"
        );

        drop(out);
        let mut code = None;
        assert!(
            until(|| {
                code = child.try_wait().unwrap();
                code.is_some()
            }),
            "the stream ends when its reader goes"
        );
        assert!(code.unwrap().success(), "{code:?}");
        assert!(!mark.exists(), "and takes its mark away");
    }

    /// Told to stop, the stream takes its marks away first.
    #[test]
    fn a_stream_told_to_stop_takes_its_marks_away() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path();
        let mut child = agent(state)
            .arg("stream")
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut out = BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        out.read_line(&mut line).unwrap();
        assert!(line.starts_with("live "), "{line}");
        line.clear();
        out.read_line(&mut line).unwrap();
        assert!(line.starts_with("recent "), "{line}");
        let marks = [state.join("reader-live"), state.join("reader-recent")];
        assert!(until(|| marks.iter().all(|m| m.exists())));
        // SAFETY: a plain signal to our own child.
        assert_eq!(
            unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGTERM) },
            0
        );
        let status = child.wait().unwrap();
        assert!(status.success(), "{status:?}");
        assert!(marks.iter().all(|m| !m.exists()), "the marks are gone");
    }

    /// A stream started where no agent ever ran prints that there is no
    /// reading, and makes no folder for its mark.
    #[test]
    fn a_stream_with_no_agent_makes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let absent = dir.path().join("never-ran");
        let mut child = agent(&absent)
            .args(["stream", "recent"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut out = BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        out.read_line(&mut line).unwrap();
        assert!(line.starts_with("recent {"), "{line}");
        assert!(line.contains("\"absent\":\"missing\""), "{line}");
        drop(out);
        assert!(until(|| child.try_wait().unwrap().is_some()));
        assert!(!absent.exists());
    }
}
