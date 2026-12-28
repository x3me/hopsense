//! Giving way to another agent of this user's (2026-12-28,
//! `design/engine.md`).
//!
//! An engine build (`engine = true` in its brand pack) is this agent run by
//! another program, headless, under a brand and a state folder of its own.
//! Its pack names the agents it gives way to (`yield_to`): while one of them
//! runs for this user, two agents would measure one line, and their speed
//! checks would meet on it. So the engine does not start while one runs,
//! and stops when one starts:
//!
//! - **What "runs" means**: the other agent holds the lock in its own
//!   default state folder (`agent.lock`, the one rule every agent keeps:
//!   one agent per state folder), as a whole-file `flock`. Nothing else is
//!   evidence: a `live.json` that is recent, a binary on the `PATH` or a
//!   pid in a file all outlive the agent, and a lock does not.
//! - **Asked by trying it**: a shared lock, tried without waiting and let
//!   go at once, the one question about a lock the kernel answers whole.
//!   A running agent, which holds its lock for writing, never notices: the
//!   try fails at once. Only an agent starting in the microseconds the try
//!   holds it is turned away ("already running", exit 3), and its service
//!   manager starts it again (HopSense's systemd unit: after 5 s).
//!   The kernel's table of locks (`/proc/locks`) was read instead until
//!   the review of 2026-12-28: it is read a page at a time, so a table
//!   longer than a page is no snapshot, and under other programs' lock
//!   churn the agent's own line went missing, a false "free" a loop test
//!   caught under the full suite.
//! - **Nothing of the other agent's is created, changed or followed.** Its
//!   lock is opened for reading, not created, and never through a link; a
//!   folder that is not there stays not there.
//! - **At start, once a minute, and just before heavy work** ([`Gate`]):
//!   the start is checked after the engine's own lock is taken, so "another
//!   engine holds the lock" (exit 3) is said first and the two answers
//!   never mix; a running engine checks on a thread of its own
//!   ([`WATCH_EVERY`]), and the loop asks again before a speed check, a
//!   peak test's part or a capacity run, so none starts beside the other
//!   agent. It stops the loop the way a signal does. A watch that cannot
//!   start stops the loop before it runs ([`arm`]).
//! - **It says why.** It ends with [`EXIT_YIELDED`], one log line, and
//!   [`RECORD_FILE`] in its own state folder, which the program that runs
//!   it reads; a start that goes ahead removes the record.
//!
//! This narrows the overlap to a check that was already running when the
//! other agent started, for at most a minute; zero overlap would need the
//! other agent to ask too, and HopSense does not.

use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::config::Brand;

/// The exit status of an engine that gave way: neither a failure (1, 2)
/// nor "another engine holds the lock" (3). A supervisor that restarts on
/// 3 does not restart on this one.
pub const EXIT_YIELDED: i32 = 4;

/// The exit status of an engine whose watch could not start: it could not
/// start its loop safely, as 1 always meant.
pub const EXIT_UNWATCHED: i32 = 1;

/// Why the engine stopped, in its own state folder.
pub const RECORD_FILE: &str = "yielded.json";

/// How often a running engine asks.
pub const WATCH_EVERY: Duration = Duration::from_secs(60);

/// The lock every agent holds in its state folder.
pub const LOCK_FILE: &str = "agent.lock";

/// One agent to give way to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub name: String,
    pub slug: String,
    /// Its lock in its default state folder.
    pub lock: PathBuf,
}

/// The agents this build gives way to, by their default state folders.
pub fn targets(brand: &Brand) -> Vec<Target> {
    brand
        .yield_to
        .iter()
        .map(|y| Target {
            name: y.name.clone(),
            slug: y.slug.clone(),
            lock: hopsense_core::statedir::default_state_dir(&y.name, &y.slug).join(LOCK_FILE),
        })
        .collect()
}

/// The agent holding a lock, as far as it is known.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Holder {
    /// The pid its lock file names, when it names one.
    pub pid: Option<u32>,
}

/// Whether some process holds `lock` for writing, asked by trying it,
/// without creating it anywhere, and never through a link. Whatever pid
/// the lock file names, or none (an agent that has not written it yet, or
/// failed to): the lock decides, the pid is only for the record.
pub fn held(lock: &Path) -> Option<Holder> {
    let mut file = open_existing(lock)?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let pid = read_pid(&mut file);
    tried_and_busy(file).then_some(Holder { pid })
}

/// The first target whose agent runs, other than one whose lock is
/// `own_lock` itself (an engine pointed at the other agent's folder holds
/// that very lock, and the one-agent-a-folder rule already decides it).
pub fn first_held(targets: &[Target], own_lock: &Path) -> Option<(Target, Holder)> {
    targets
        .iter()
        .filter(|t| !same_file(&t.lock, own_lock))
        .find_map(|t| held(&t.lock).map(|h| (t.clone(), h)))
}

/// When the engine gave way.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum When {
    /// It found the other agent running and did not start.
    Start,
    /// The other agent started while it ran, and it stopped.
    Running,
}

/// `yielded.json`: why the engine is not running.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    /// The record's version: 1.
    pub v: u32,
    /// The agent it gave way to, by name and slug.
    pub to: String,
    pub slug: String,
    /// That agent's pid, when its lock names one.
    pub pid: Option<u32>,
    /// Unix seconds.
    pub at: i64,
    pub when: When,
}

/// Write the record and say the one line; `before` is the heavy work it
/// was about to start, if that is when it found out. A record that cannot
/// be written is logged: the exit status still says it.
pub fn give_way(
    state_dir: &Path,
    brand_name: &str,
    t: &Target,
    h: Holder,
    when: When,
    at: i64,
    before: Option<&str>,
) {
    let record = Record {
        v: 1,
        to: t.name.clone(),
        slug: t.slug.clone(),
        pid: h.pid,
        at,
        when,
    };
    let bytes = serde_json::to_vec(&record).expect("a record serialises");
    if let Err(e) = hopsense_core::atomic::write(
        &state_dir.join(RECORD_FILE),
        &bytes,
        hopsense_core::atomic::Claim::Replace,
    ) {
        log::warn!("{RECORD_FILE}: not written: {e}");
    }
    log::warn!("{}", line(brand_name, t, h, when, before));
}

/// The one log line.
pub fn line(brand_name: &str, t: &Target, h: Holder, when: When, before: Option<&str>) -> String {
    let who = match h.pid {
        Some(p) => format!("{} is running (pid {p})", t.name),
        None => format!("{} is running", t.name),
    };
    let what = match (when, before) {
        (When::Start, _) => "does not start".to_string(),
        (When::Running, None) => "stops".to_string(),
        (When::Running, Some(work)) => format!("stops before {work}"),
    };
    format!(
        "{who} and holds {}; {brand_name}'s engine {what}: one agent measures this computer",
        t.lock.display()
    )
}

/// Read the record, if there is one that parses: what the program that
/// runs the engine does, here for the tests.
#[cfg(all(test, unix))]
pub fn read_record(state_dir: &Path) -> Option<Record> {
    let mut f = open_existing(&state_dir.join(RECORD_FILE))?;
    let (bytes, over) = hopsense_core::wire::read_capped(&mut f, 4096).ok()?;
    if over {
        return None;
    }
    serde_json::from_slice(&bytes).ok()
}

/// Take the record away: the engine runs.
pub fn clear_record(state_dir: &Path) {
    let path = state_dir.join(RECORD_FILE);
    if std::fs::symlink_metadata(&path).is_ok_and(|m| !m.is_dir()) {
        let _ = std::fs::remove_file(&path);
    }
}

/// Where an engine notes the holder of its own lock it last told of, so
/// a program retrying while the last engine stops says it once.
pub const BUSY_FILE: &str = "lock-busy";

/// Whether this is the first time the engine is turned away by `pid`
/// holding its own lock (none: a lock that names no pid); noted, so the
/// next retry is not. Best effort: a note that cannot be written makes
/// every retry say it again, as before.
pub fn busy_first_told(state_dir: &Path, pid: Option<u32>) -> bool {
    let path = state_dir.join(BUSY_FILE);
    let now = pid.map_or_else(|| "unknown".to_string(), |p| p.to_string());
    let before = open_existing(&path).and_then(|mut f| {
        let (bytes, over) = hopsense_core::wire::read_capped(&mut f, 64).ok()?;
        (!over).then(|| String::from_utf8_lossy(&bytes).trim().to_string())
    });
    if before.as_deref() == Some(now.as_str()) {
        return false;
    }
    let _ =
        hopsense_core::atomic::write(&path, now.as_bytes(), hopsense_core::atomic::Claim::Replace);
    true
}

/// The engine started: the next holder is told of again.
pub fn busy_clear(state_dir: &Path) {
    let path = state_dir.join(BUSY_FILE);
    if std::fs::symlink_metadata(&path).is_ok_and(|m| !m.is_dir()) {
        let _ = std::fs::remove_file(&path);
    }
}

/// The yield, asked whenever it matters: by the watch once a minute, and
/// by the loop just before it starts heavy work.
pub struct Gate {
    targets: Vec<Target>,
    own_lock: PathBuf,
    state_dir: PathBuf,
    brand_name: String,
    running: Arc<AtomicBool>,
    yielded: Arc<AtomicBool>,
}

impl Gate {
    pub fn new(
        targets: Vec<Target>,
        own_lock: PathBuf,
        state_dir: PathBuf,
        brand_name: String,
        running: Arc<AtomicBool>,
        yielded: Arc<AtomicBool>,
    ) -> Gate {
        Gate {
            targets,
            own_lock,
            state_dir,
            brand_name,
            running,
            yielded,
        }
    }

    /// Whether the engine may go on, asked now: before `before` (a speed
    /// check, a peak test's part, a capacity run) or, with none, by the
    /// watch. The first time an agent it gives way to runs, the record is
    /// written once and the loop is stopped; every ask after says no.
    pub fn allows(&self, before: Option<&str>) -> bool {
        if self.yielded.load(Ordering::SeqCst) {
            return false;
        }
        let Some((t, h)) = first_held(&self.targets, &self.own_lock) else {
            return true;
        };
        if !self.yielded.swap(true, Ordering::SeqCst) {
            let at = hopsense_core::probe::wall_now() as i64;
            give_way(
                &self.state_dir,
                &self.brand_name,
                &t,
                h,
                When::Running,
                at,
                before,
            );
            self.running.store(false, Ordering::SeqCst);
        }
        false
    }
}

/// Start the watch: [`Gate::allows`] every `every` from a thread of its
/// own (`builder`, named and sized), ending with the loop. A watch that
/// cannot start stops the loop before it runs, so an engine never
/// measures unwatched, and says the exit status to end with.
pub fn arm(
    gate: Arc<Gate>,
    every: Duration,
    builder: std::thread::Builder,
) -> Result<std::thread::JoinHandle<()>, i32> {
    let running = gate.running.clone();
    let spawned = builder.spawn(move || {
        loop {
            std::thread::sleep(every);
            if !gate.running.load(Ordering::SeqCst) || !gate.allows(None) {
                return;
            }
        }
    });
    match spawned {
        Ok(handle) => Ok(handle),
        Err(e) => {
            running.store(false, Ordering::SeqCst);
            log::error!("the yield watch could not start ({e}); the engine does not run unwatched");
            Err(EXIT_UNWATCHED)
        }
    }
}

/// The watch's thread: it reads two small files a minute, so a small
/// stack is plenty.
pub fn watch_thread() -> std::thread::Builder {
    std::thread::Builder::new()
        .name("yield-watch".into())
        .stack_size(128 * 1024)
}

/// Open a file that is already there, for reading, never through a link.
fn open_existing(path: &Path) -> Option<File> {
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK);
    }
    #[cfg(not(unix))]
    if std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) {
        return None;
    }
    opts.open(path).ok()
}

/// The pid an agent writes into its lock, bounded.
fn read_pid(f: &mut File) -> Option<u32> {
    let mut buf = [0u8; 32];
    let mut n = 0;
    while n < buf.len() {
        match f.read(&mut buf[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(_) => return None,
        }
    }
    std::str::from_utf8(&buf[..n]).ok()?.trim().parse().ok()
}

/// Two names for one file. A lock not there yet is compared by its name.
fn same_file(a: &Path, b: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if let (Ok(x), Ok(y)) = (std::fs::metadata(a), std::fs::metadata(b)) {
            return x.dev() == y.dev() && x.ino() == y.ino();
        }
    }
    #[cfg(not(unix))]
    if let (Ok(x), Ok(y)) = (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        return x == y;
    }
    a == b
}

/// Try a shared lock without waiting and let it go at once: busy only
/// when the lock is taken for writing by someone else. A `flock` meets
/// only another `flock`, so a POSIX byte-range lock on the same file is
/// never read as the agent's.
fn tried_and_busy(file: File) -> bool {
    let lock = fd_lock::RwLock::new(file);
    match lock.try_read() {
        Ok(_guard) => false,
        Err(e) => e.kind() == std::io::ErrorKind::WouldBlock,
    }
}

// On Unix only: an engine is built for Linux alone (build.rs), and these
// hold and try locks as `flock` does. Windows' locks are mandatory, so a
// held one cannot even be read for its pid (error 33), and no Windows
// build gives way to anything (no pack there has `yield_to`).
#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::io::Write;

    /// An agent's lock as `run` takes it: created, held for writing, its
    /// pid written in.
    struct Agent {
        _guard: Box<dyn std::any::Any>,
    }

    fn hold(lock: &Path, pid: Option<u32>) -> Agent {
        std::fs::create_dir_all(lock.parent().unwrap()).unwrap();
        let f = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(lock)
            .unwrap();
        let lock = Box::leak(Box::new(fd_lock::RwLock::new(f)));
        let mut guard = lock.try_write().expect("the lock is free");
        let f: &mut File = &mut guard;
        f.set_len(0).unwrap();
        if let Some(p) = pid {
            writeln!(f, "{p}").unwrap();
        }
        Agent {
            _guard: Box::new(guard),
        }
    }

    fn target(dir: &Path) -> Target {
        Target {
            name: "HopSense".into(),
            slug: "hopsense".into(),
            lock: dir.join("hopsense").join(LOCK_FILE),
        }
    }

    #[test]
    fn a_held_lock_is_held_and_a_free_one_is_not() {
        let dir = tempfile::tempdir().unwrap();
        let t = target(dir.path());
        assert_eq!(held(&t.lock), None, "no folder at all");
        assert!(
            !dir.path().join("hopsense").exists(),
            "asking created nothing"
        );
        let agent = hold(&t.lock, Some(std::process::id()));
        assert_eq!(
            held(&t.lock),
            Some(Holder {
                pid: Some(std::process::id())
            })
        );
        drop(agent);
        assert_eq!(
            held(&t.lock),
            None,
            "the agent stopped: its lock file and pid stay, the lock does not"
        );
    }

    #[test]
    fn asking_never_creates_a_folder_or_follows_a_link() {
        let dir = tempfile::tempdir().unwrap();
        let t = target(dir.path());
        assert_eq!(held(&t.lock), None);
        assert!(!t.lock.parent().unwrap().exists());
        // A link in the lock's name, to a lock that is held: not followed.
        let real = dir.path().join("real.lock");
        let _agent = hold(&real, Some(7));
        std::fs::create_dir_all(t.lock.parent().unwrap()).unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&real, &t.lock).unwrap();
            assert_eq!(held(&t.lock), None, "a link is not the agent's lock");
        }
        let before = std::fs::read(&real).unwrap();
        let _ = held(&real);
        assert_eq!(std::fs::read(&real).unwrap(), before, "nothing written");
    }

    /// Where the kernel's table cannot be read, a shared lock is tried
    /// and let go: busy only while the agent holds its lock, and free
    /// again for the agent's own next start.
    #[test]
    fn the_try_is_busy_only_while_the_lock_is_held() {
        let dir = tempfile::tempdir().unwrap();
        let t = target(dir.path());
        let agent = hold(&t.lock, Some(1));
        assert!(tried_and_busy(open_existing(&t.lock).unwrap()));
        drop(agent);
        assert!(!tried_and_busy(open_existing(&t.lock).unwrap()));
        let mut again = fd_lock::RwLock::new(
            std::fs::OpenOptions::new()
                .write(true)
                .open(&t.lock)
                .unwrap(),
        );
        assert!(again.try_write().is_ok(), "the try left nothing held");
    }

    #[test]
    fn a_folder_in_the_locks_name_is_not_a_lock() {
        let dir = tempfile::tempdir().unwrap();
        let t = target(dir.path());
        std::fs::create_dir_all(&t.lock).unwrap();
        assert_eq!(held(&t.lock), None);
    }

    #[test]
    fn the_engine_never_gives_way_to_its_own_lock() {
        let dir = tempfile::tempdir().unwrap();
        let t = target(dir.path());
        let _agent = hold(&t.lock, Some(std::process::id()));
        assert!(first_held(std::slice::from_ref(&t), &t.lock).is_none());
        let other = dir.path().join("engine").join(LOCK_FILE);
        let (found, h) = first_held(std::slice::from_ref(&t), &other).expect("held");
        assert_eq!(found, t);
        assert_eq!(h.pid, Some(std::process::id()));
    }

    /// A POSIX byte-range lock on the same file is somebody else's, never
    /// the agent's whole-file `flock` (on Linux the two never meet).
    #[cfg(target_os = "linux")]
    #[test]
    fn a_byte_range_lock_on_the_file_is_not_the_agents() {
        use std::os::fd::AsRawFd;
        let dir = tempfile::tempdir().unwrap();
        let t = target(dir.path());
        std::fs::create_dir_all(t.lock.parent().unwrap()).unwrap();
        std::fs::write(&t.lock, b"963\n").unwrap();
        let other = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&t.lock)
            .unwrap();
        // SAFETY: a zeroed flock is a valid "whole file" description, and
        // the descriptor is open for the call.
        let mut range: libc::flock = unsafe { std::mem::zeroed() };
        range.l_type = libc::F_WRLCK as libc::c_short;
        range.l_whence = libc::SEEK_SET as libc::c_short;
        range.l_len = 100;
        assert_eq!(
            unsafe { libc::fcntl(other.as_raw_fd(), libc::F_SETLK, &range) },
            0
        );
        assert_eq!(held(&t.lock), None, "a byte-range lock is not an agent");
    }

    /// Other programs taking and letting go of locks all the while never
    /// hide a held one: the kernel's table, read a page at a time, did
    /// (`/proc/locks`, replaced 2026-12-28).
    #[test]
    fn a_held_lock_stays_held_through_other_programs_lock_churn() {
        let dir = tempfile::tempdir().unwrap();
        let t = target(dir.path());
        let _agent = hold(&t.lock, Some(5));
        let stop = Arc::new(AtomicBool::new(false));
        let churn = {
            let stop = stop.clone();
            let dir = dir.path().join("churn");
            std::fs::create_dir_all(&dir).unwrap();
            // More than a page of `/proc/locks` on Linux, where that
            // table was read; elsewhere few, inside macOS's 256
            // descriptors a process, which the tests running beside this
            // one share.
            let n = if cfg!(target_os = "linux") { 200 } else { 32 };
            std::thread::spawn(move || {
                let mut locks: Vec<_> = (0..n)
                    .map(|i| {
                        let p = dir.join(format!("{i}.lock"));
                        std::fs::write(&p, b"").unwrap();
                        fd_lock::RwLock::new(std::fs::File::open(&p).unwrap())
                    })
                    .collect();
                while !stop.load(Ordering::SeqCst) {
                    let all: Vec<_> = locks.iter_mut().map(|l| l.try_write().ok()).collect();
                    drop(all);
                }
            })
        };
        for _ in 0..500 {
            assert!(held(&t.lock).is_some(), "the agent's lock went missing");
        }
        stop.store(true, Ordering::SeqCst);
        churn.join().unwrap();
    }

    /// An agent that has taken its lock and not written its pid, or failed
    /// to: held, whatever file system the folder is on.
    #[test]
    fn a_lock_with_no_pid_or_a_stale_one_is_held() {
        let dir = tempfile::tempdir().unwrap();
        let t = target(dir.path());
        let _agent = hold(&t.lock, None);
        assert_eq!(held(&t.lock), Some(Holder { pid: None }), "no pid yet");
        let stale = tempfile::tempdir().unwrap();
        let t2 = target(stale.path());
        let _other = hold(&t2.lock, Some(4_000_000));
        assert_eq!(
            held(&t2.lock),
            Some(Holder {
                pid: Some(4_000_000)
            }),
            "a pid that is not the holder's"
        );
    }

    #[test]
    fn giving_way_writes_a_record_the_plugin_reads_and_a_start_clears_it() {
        let dir = tempfile::tempdir().unwrap();
        let t = target(dir.path());
        give_way(
            dir.path(),
            "Nexthop",
            &t,
            Holder { pid: Some(42) },
            When::Running,
            1_767_000_000,
            None,
        );
        let text = std::fs::read_to_string(dir.path().join(RECORD_FILE)).unwrap();
        let v: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(
            v,
            serde_json::json!({
                "v": 1, "to": "HopSense", "slug": "hopsense", "pid": 42,
                "at": 1_767_000_000, "when": "running"
            })
        );
        assert_eq!(read_record(dir.path()).unwrap().when, When::Running);
        clear_record(dir.path());
        assert!(read_record(dir.path()).is_none());
        clear_record(dir.path());
    }

    /// A program retrying while the last engine stops is told once a
    /// holder, and again after a start.
    #[test]
    fn a_busy_lock_is_told_once_for_each_holder() {
        let dir = tempfile::tempdir().unwrap();
        assert!(busy_first_told(dir.path(), Some(10)));
        assert!(!busy_first_told(dir.path(), Some(10)), "the retry is quiet");
        assert!(!busy_first_told(dir.path(), Some(10)));
        assert!(
            busy_first_told(dir.path(), Some(11)),
            "another holder is told"
        );
        assert!(busy_first_told(dir.path(), None));
        assert!(!busy_first_told(dir.path(), None));
        busy_clear(dir.path());
        assert!(
            busy_first_told(dir.path(), Some(11)),
            "told again after a start"
        );
        busy_clear(dir.path());
        busy_clear(dir.path());
        assert!(!dir.path().join(BUSY_FILE).exists());
    }

    #[test]
    fn the_line_names_who_holds_what() {
        let t = Target {
            name: "HopSense".into(),
            slug: "hopsense".into(),
            lock: PathBuf::from("/h/.local/state/hopsense/agent.lock"),
        };
        assert_eq!(
            line("Nexthop", &t, Holder { pid: Some(9) }, When::Start, None),
            "HopSense is running (pid 9) and holds /h/.local/state/hopsense/agent.lock; \
             Nexthop's engine does not start: one agent measures this computer"
        );
        assert!(
            line("Nexthop", &t, Holder { pid: None }, When::Running, None)
                .contains("engine stops:")
        );
        assert!(
            line(
                "Nexthop",
                &t,
                Holder { pid: None },
                When::Running,
                Some("a speed check")
            )
            .contains("engine stops before a speed check:")
        );
    }

    struct World {
        _dir: tempfile::TempDir,
        t: Target,
        state: PathBuf,
        running: Arc<AtomicBool>,
        yielded: Arc<AtomicBool>,
        gate: Arc<Gate>,
    }

    fn world() -> World {
        let dir = tempfile::tempdir().unwrap();
        let t = target(dir.path());
        let state = dir.path().join("engine");
        std::fs::create_dir_all(&state).unwrap();
        let running = Arc::new(AtomicBool::new(true));
        let yielded = Arc::new(AtomicBool::new(false));
        let gate = Arc::new(Gate::new(
            vec![t.clone()],
            state.join(LOCK_FILE),
            state.clone(),
            "Nexthop".into(),
            running.clone(),
            yielded.clone(),
        ));
        World {
            _dir: dir,
            t,
            state,
            running,
            yielded,
            gate,
        }
    }

    #[test]
    fn a_running_engine_stops_when_the_other_agent_starts() {
        let w = world();
        let handle = arm(w.gate.clone(), Duration::from_millis(20), watch_thread()).unwrap();
        std::thread::sleep(Duration::from_millis(120));
        assert!(
            w.running.load(Ordering::SeqCst),
            "nothing to give way to yet"
        );
        let _agent = hold(&w.t.lock, Some(77));
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while w.running.load(Ordering::SeqCst) && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!w.running.load(Ordering::SeqCst), "the loop was stopped");
        assert!(w.yielded.load(Ordering::SeqCst));
        handle.join().unwrap();
        let r = read_record(&w.state).expect("the record");
        assert_eq!(
            (r.to.as_str(), r.pid, r.when),
            ("HopSense", Some(77), When::Running)
        );
    }

    /// Before heavy work the gate asks at once, not at the watch's next
    /// minute: no check starts beside the other agent, the loop stops, and
    /// every ask after says no without asking again.
    #[test]
    fn the_gate_asks_before_heavy_work() {
        let w = world();
        assert!(w.gate.allows(Some("a speed check")), "nothing runs yet");
        assert!(w.running.load(Ordering::SeqCst));
        let agent = hold(&w.t.lock, Some(78));
        assert!(!w.gate.allows(Some("a speed check")));
        assert!(!w.running.load(Ordering::SeqCst), "the loop stops");
        assert!(w.yielded.load(Ordering::SeqCst));
        assert_eq!(read_record(&w.state).unwrap().pid, Some(78));
        clear_record(&w.state);
        drop(agent);
        assert!(
            !w.gate.allows(Some("a peak test")),
            "once given way, always"
        );
        assert!(
            read_record(&w.state).is_none(),
            "and the record written once"
        );
    }

    #[test]
    fn the_watch_ends_with_the_loop() {
        let w = world();
        w.running.store(false, Ordering::SeqCst);
        let handle = arm(w.gate.clone(), Duration::from_millis(5), watch_thread()).unwrap();
        handle.join().unwrap();
        assert!(!w.yielded.load(Ordering::SeqCst));
    }

    /// A watch whose thread cannot start stops the loop before it runs,
    /// and says the status to end with: an engine never measures
    /// unwatched.
    #[test]
    fn a_watch_that_cannot_start_stops_the_loop() {
        let w = world();
        let impossible = std::thread::Builder::new().stack_size(usize::MAX / 2);
        assert_eq!(
            arm(w.gate.clone(), Duration::from_millis(5), impossible).err(),
            Some(EXIT_UNWATCHED)
        );
        assert!(!w.running.load(Ordering::SeqCst), "the loop does not run");
    }

    /// What one check costs, on this machine's own lock table: run with
    /// `cargo test --release -- --ignored cost_of_one_check --nocapture`.
    #[test]
    #[ignore = "a measurement, not a test"]
    fn cost_of_one_check() {
        let dir = tempfile::tempdir().unwrap();
        let t = target(dir.path());
        let _agent = hold(&t.lock, Some(std::process::id()));
        let own = dir.path().join("own.lock");
        let n = 2000;
        let started = std::time::Instant::now();
        for _ in 0..n {
            assert!(first_held(std::slice::from_ref(&t), &own).is_some());
        }
        let held_us = started.elapsed().as_secs_f64() * 1e6 / n as f64;
        drop(_agent);
        let free = tempfile::tempdir().unwrap();
        let none = target(free.path());
        let started = std::time::Instant::now();
        for _ in 0..n {
            assert!(first_held(std::slice::from_ref(&none), &own).is_none());
        }
        let absent_us = started.elapsed().as_secs_f64() * 1e6 / n as f64;
        println!("one check: {held_us:.1} us with the lock held, {absent_us:.1} us with no agent");
    }

    #[test]
    fn targets_are_the_default_state_folders_of_the_packs_agents() {
        let b: Brand = toml::from_str(
            "name = \"Nexthop\"\nslug = \"nexthop-engine\"\nengine = true\n\
             yield_to = [{ name = \"HopSense\", slug = \"hopsense\" }]\n",
        )
        .unwrap();
        let ts = targets(&b);
        assert_eq!(ts.len(), 1);
        assert_eq!(
            ts[0].lock,
            hopsense_core::statedir::default_state_dir("HopSense", "hopsense").join("agent.lock")
        );
        let none: Brand = toml::from_str("name = \"HopSense\"\nslug = \"hopsense\"\n").unwrap();
        assert!(
            targets(&none).is_empty(),
            "a pack without yield_to gives way to nobody"
        );
    }
}
