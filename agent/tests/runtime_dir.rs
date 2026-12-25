//! Where the live files are, as the real binary finds them (Linux): the
//! default state folder's `live.json`, `recent.json` and the readers' marks
//! are in `$XDG_RUNTIME_DIR/<slug>` (`statedir::live_dir`), and every
//! reader of this program looks there: `live`, `status`, `doctor` and
//! `stream`. A runtime folder that cannot be trusted is the state folder,
//! for the readers as for the agent. Each run is given a home of its own
//! through the environment, so nothing of an installed agent is touched.
#![cfg(target_os = "linux")]

use std::io::{BufRead, BufReader};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::Value;

struct World {
    _root: tempfile::TempDir,
    root: PathBuf,
}

impl World {
    fn new(runtime_mode: u32) -> World {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().to_path_buf();
        for d in ["home", "config", "data", "state/hopsense", "rt"] {
            std::fs::create_dir_all(path.join(d)).unwrap();
        }
        std::fs::set_permissions(
            path.join("rt"),
            std::fs::Permissions::from_mode(runtime_mode),
        )
        .unwrap();
        World {
            _root: root,
            root: path,
        }
    }

    fn state(&self) -> PathBuf {
        self.root.join("state/hopsense")
    }

    fn live(&self) -> PathBuf {
        self.root.join("rt/hopsense")
    }

    /// The agent with this world's environment and no `--state-dir`: the
    /// default state folder, as an installed agent runs.
    fn agent(&self) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_hopsense-agent"));
        c.env("HOME", self.root.join("home"))
            .env("XDG_CONFIG_HOME", self.root.join("config"))
            .env("XDG_DATA_HOME", self.root.join("data"))
            .env("XDG_STATE_HOME", self.root.join("state"))
            .env("XDG_RUNTIME_DIR", self.root.join("rt"))
            .stdin(Stdio::null());
        c
    }
}

fn now() -> f64 {
    hopsense_core::probe::wall_now()
}

fn write_live(dir: &Path, marker: &str) {
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(
        dir.join("live.json"),
        format!(r#"{{"t": {}, "state": "ok", "marker": "{marker}"}}"#, now()),
    )
    .unwrap();
}

fn json_of(out: &std::process::Output) -> Value {
    assert!(out.status.success(), "{out:?}");
    let text = String::from_utf8_lossy(&out.stdout);
    let start = text.find('{').expect("a JSON document");
    serde_json::from_str(&text[start..]).unwrap()
}

#[test]
fn every_reader_looks_in_the_runtime_folder() {
    let w = World::new(0o700);
    std::fs::create_dir(w.live()).unwrap();
    std::fs::set_permissions(w.live(), std::fs::Permissions::from_mode(0o700)).unwrap();
    write_live(&w.live(), "runtime");
    write_live(&w.state(), "left-by-an-older-agent");

    let out = w.agent().arg("live").output().unwrap();
    assert!(out.status.success(), "{out:?}");
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains("\"runtime\""),
        "live read the runtime folder: {text}"
    );

    let status = json_of(&w.agent().arg("status").output().unwrap());
    assert_eq!(status["live_dir"].as_str(), w.live().to_str());
    assert_eq!(status["running"], true);

    let doctor = json_of(&w.agent().arg("doctor").output().unwrap());
    assert_eq!(doctor["live_dir"].as_str(), w.live().to_str());

    // `stream` reads the runtime folder's file and keeps its mark there.
    let mut child = w
        .agent()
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
    assert_eq!(v["running"], true, "{v}");
    let mark = w.live().join("reader-live");
    let end = Instant::now() + Duration::from_secs(10);
    while !mark.exists() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(mark.exists(), "the mark beside the file it asks for");
    assert!(!w.state().join("reader-live").exists());
    drop(out);
    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn a_runtime_folder_open_to_others_is_not_used_by_any_reader() {
    let w = World::new(0o755);
    write_live(&w.state(), "state");
    let status = json_of(&w.agent().arg("status").output().unwrap());
    assert_eq!(status["live_dir"].as_str(), w.state().to_str());
    assert_eq!(status["running"], true);
    let out = w.agent().arg("live").output().unwrap();
    assert!(String::from_utf8_lossy(&out.stdout).contains("\"state\""));
    assert!(!w.live().exists(), "nothing made in it");
}

#[test]
fn a_state_folder_of_ones_own_keeps_its_live_files() {
    let w = World::new(0o700);
    let own = w.root.join("own");
    std::fs::create_dir(&own).unwrap();
    let mut c = w.agent();
    c.arg("--state-dir").arg(&own).arg("status");
    let status = json_of(&c.output().unwrap());
    assert_eq!(status["live_dir"].as_str(), own.to_str());
}
