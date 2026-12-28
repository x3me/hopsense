//! `run --with-parent --parent-pid`, as the binary, under a subreaper
//! (design/engine.md, *Bound to its program*): the case the review's
//! confirm pass found. A stand-in shell starts the engine and dies before
//! the engine looks. Adopted by this test process, a child subreaper as a
//! user's service manager is, the engine finds a parent above 1 that
//! opens a good pidfd but is not the one named, and ends with 5, having
//! taken no lock and measured nothing. A binary of its own: the subreaper
//! is the whole process's.
#![cfg(target_os = "linux")]

use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

const EXIT_PARENT_GONE: i32 = 5;

fn become_subreaper() {
    // SAFETY: prctl with these arguments changes only this process's
    // reaping of orphans; nothing is borrowed.
    assert_eq!(
        unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0) },
        0
    );
}

/// Wait for `pid`, a child of ours by adoption, and say its exit status.
fn reap(pid: i32, within: Duration) -> Option<i32> {
    let end = Instant::now() + within;
    while Instant::now() < end {
        let mut status = 0;
        // SAFETY: waits for one pid of ours, without blocking.
        let got = unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) };
        if got == pid {
            return libc::WIFEXITED(status).then(|| libc::WEXITSTATUS(status));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    None
}

fn read_pid(file: &Path, within: Duration) -> i32 {
    let end = Instant::now() + within;
    while Instant::now() < end {
        if let Ok(t) = std::fs::read_to_string(file)
            && let Ok(p) = t.trim().parse()
        {
            return p;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("no pid in {}", file.display());
}

/// The engine as a stand-in shell starts it: `start` is the script's
/// part that runs it, with `$shell` the stand-in's pid.
fn stand_in(scratch: &Path, start: &str) -> (std::process::ExitStatus, i32) {
    let home = scratch.join("home");
    std::fs::create_dir_all(&home).unwrap();
    let script = format!("shell=$$\n{start}\nexit 0\n");
    let status = Command::new("sh")
        .arg("-c")
        .arg(&script)
        .env("AGENT", env!("CARGO_BIN_EXE_hopsense-agent"))
        .env("STATE", scratch.join("state"))
        .env("PIDFILE", scratch.join("engine.pid"))
        .env("HOME", &home)
        .env("XDG_STATE_HOME", home.join(".local/state"))
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env_remove("XDG_RUNTIME_DIR")
        .env_remove("DBUS_SESSION_BUS_ADDRESS")
        .status()
        .unwrap();
    let pid = read_pid(&scratch.join("engine.pid"), Duration::from_secs(20));
    (status, pid)
}

/// What an engine that ended with 5 left: one log line, and nothing else.
fn left_nothing_but_a_line(state: &Path) {
    let mut names: Vec<String> = std::fs::read_dir(state)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(names, ["agent.log"], "no lock, no history, no live file");
    let log = std::fs::read_to_string(state.join("agent.log")).unwrap();
    assert_eq!(log.lines().count(), 1, "{log}");
    assert!(log.contains("is gone"), "{log}");
}

#[test]
fn an_engine_whose_shell_died_before_it_looked_ends_with_5() {
    become_subreaper();
    let scratch = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    // The stand-in's child waits for the stand-in to be gone, then becomes
    // the engine: adopted by us before it first asks for its parent.
    let (status, engine) = stand_in(
        scratch.path(),
        r#"( while kill -0 "$shell" 2>/dev/null; do sleep 0.02; done
  exec sh -c 'echo $$ > "$1"; shift; exec "$@"' _ "$PIDFILE" "$AGENT" --state-dir "$STATE" run --headless --with-parent --parent-pid "$shell" ) &"#,
    );
    assert!(status.success(), "the stand-in shell ended");
    let code = reap(engine, Duration::from_secs(20));
    if code.is_none() {
        // SAFETY: a pid of our own child, by adoption.
        unsafe { libc::kill(engine, libc::SIGKILL) };
        let _ = reap(engine, Duration::from_secs(5));
    }
    assert_eq!(
        code,
        Some(EXIT_PARENT_GONE),
        "adopted, the engine does not take its adopter for its shell"
    );
    left_nothing_but_a_line(&scratch.path().join("state"));
}

/// The pid named is not the parent's even while the parent lives: 5, and
/// nothing taken.
#[test]
fn an_engine_named_another_parent_ends_with_5() {
    let scratch = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    std::fs::create_dir_all(scratch.path().join("home")).unwrap();
    let mut run = Command::new(env!("CARGO_BIN_EXE_hopsense-agent"))
        .args(["--state-dir"])
        .arg(scratch.path().join("state"))
        .args(["run", "--headless", "--with-parent", "--parent-pid", "1"])
        .env("HOME", scratch.path().join("home"))
        .env_remove("XDG_RUNTIME_DIR")
        .spawn()
        .unwrap();
    // Bounded: an engine that took the wrong parent would run on.
    let end = Instant::now() + Duration::from_secs(20);
    let status = loop {
        if let Some(s) = run.try_wait().unwrap() {
            break Some(s);
        }
        if Instant::now() > end {
            let _ = run.kill();
            let _ = run.wait();
            break None;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(status.and_then(|s| s.code()), Some(EXIT_PARENT_GONE));
    left_nothing_but_a_line(&scratch.path().join("state"));
}

/// `--parent-pid` goes with `--with-parent`: refused alone, as a usage
/// error, before anything is created.
#[test]
fn a_parent_pid_alone_is_refused() {
    let scratch = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let run = Command::new(env!("CARGO_BIN_EXE_hopsense-agent"))
        .args(["--state-dir"])
        .arg(scratch.path().join("state"))
        .args(["run", "--headless", "--parent-pid", "42"])
        .env("HOME", scratch.path())
        .output()
        .unwrap();
    assert_eq!(run.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&run.stderr).contains("--with-parent"),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert!(!scratch.path().join("state").exists());
}
