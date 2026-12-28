//! An engine bound to the program that started it (`run --with-parent`,
//! 2026-12-28, `design/engine.md`).
//!
//! The plugin's shell runs the engine as its child. When the shell dies
//! abruptly, nothing asks the engine to stop: an orphan would go on
//! measuring, hold its lock against the next shell's engine, and measure
//! beside it once its folder is removed. So, with `--with-parent`:
//!
//! - **At start** the parent is the process that started it. With
//!   `--parent-pid <pid>` the program names itself (2026-12-28, after the
//!   review's confirm pass): a shell that died before the engine first
//!   looked leaves it adopted by init or by a subreaper, whose pid is
//!   above 1, stays put and opens a good pidfd, so `getppid` alone would
//!   bind it to its adopter. So the parent must be that pid before the
//!   pidfd is opened and still after it ([`bind_named`]), or the start ends
//!   with [`EXIT_PARENT_GONE`], before the lock and having written nothing
//!   but one log line. Without the pid (an older plugin), `getppid` is
//!   taken as the parent, and one that is init ends the start with 2.
//! - **While running**, a thread waits on a pidfd of that parent
//!   (`pidfd_open`, Linux 5.3), so it wakes only when the parent ends,
//!   whatever adopts the engine then (init or a subreaper such as the
//!   user's service manager). The loop is stopped as a signal stops it,
//!   and the engine ends cleanly, letting go of its lock.
//! - **Where a pidfd cannot be had**, it asks `getppid` every
//!   [`POLL_EVERY`] instead, and says so in the log.
//!
//! It watches the process, not the thread that started it, so a shell
//! that starts the engine from a thread that later ends does not stop it,
//! which `PR_SET_PDEATHSIG` would. The parent must start the engine
//! directly: a wrapper that does not `exec` it is the parent, and would
//! outlive the shell.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// The exit status of an engine whose named parent is not its parent: it
/// was gone before the engine looked, or went while it bound.
pub const EXIT_PARENT_GONE: i32 = 5;

/// How often the parent is asked where it cannot be waited on.
pub const POLL_EVERY: Duration = Duration::from_secs(2);

/// The parent the engine is bound to.
pub struct Bound {
    pub pid: i32,
    #[cfg(target_os = "linux")]
    pidfd: Option<std::os::fd::OwnedFd>,
}

/// Bind to the process that started this one. Fails, in words, when it is
/// already gone, or off Linux.
pub fn bind() -> Result<Bound, String> {
    #[cfg(target_os = "linux")]
    {
        // SAFETY: getppid takes nothing and cannot fail.
        let pid = unsafe { libc::getppid() };
        bind_to(pid, true)
    }
    #[cfg(not(target_os = "linux"))]
    {
        Err("--with-parent is for Linux".into())
    }
}

/// Bind to `expected`, the parent the program that started the engine
/// named (`--parent-pid`): `getppid` must be it before the pidfd is
/// opened and again after, the same where no pidfd can be had (the
/// fallback then asks `getppid` for that pid). Fails, in words, otherwise:
/// the caller ends with [`EXIT_PARENT_GONE`].
pub fn bind_named(expected: i32) -> Result<Bound, String> {
    #[cfg(target_os = "linux")]
    {
        // SAFETY: getppid takes nothing and cannot fail.
        let now = unsafe { libc::getppid() };
        if now != expected {
            return Err(format!(
                "the program that started it (pid {expected}) is gone: its parent is pid {now}"
            ));
        }
        bind_to(expected, true)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = expected;
        Err("--with-parent is for Linux".into())
    }
}

/// [`bind`] to `pid`; `is_parent` says whether it must stay this
/// process's parent (always, except in the tests, which watch a child).
#[cfg(target_os = "linux")]
fn bind_to(pid: i32, is_parent: bool) -> Result<Bound, String> {
    use std::os::fd::{FromRawFd, OwnedFd};
    if pid <= 1 {
        return Err("the program that started it is gone".into());
    }
    // SAFETY: pidfd_open takes a pid and flags and returns a new
    // descriptor or -1; nothing is borrowed.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
    let pidfd = (fd >= 0).then(|| {
        // SAFETY: a descriptor pidfd_open just returned, owned by nobody
        // else.
        unsafe { OwnedFd::from_raw_fd(fd as i32) }
    });
    // The pid could have been reused between getppid and pidfd_open: still
    // our parent after the pidfd is open, the pidfd is of our parent.
    // SAFETY: as above.
    if is_parent && unsafe { libc::getppid() } != pid {
        return Err("the program that started it is gone".into());
    }
    if pidfd.is_none() && !is_parent {
        return Err(format!("process {pid} is gone"));
    }
    Ok(Bound { pid, pidfd })
}

/// Wait for the parent to end on a thread of its own (`builder`), then
/// mark `gone` and stop the loop through `running`. A watch that cannot
/// start stops the loop before it runs, as the yield's does, and says the
/// status to end with (1: the loop could not start safely).
pub fn arm(
    bound: Bound,
    running: Arc<AtomicBool>,
    gone: Arc<AtomicBool>,
    builder: std::thread::Builder,
) -> Result<std::thread::JoinHandle<()>, i32> {
    let stop = running.clone();
    let spawned = builder.spawn(move || {
        wait_for_end(&bound, &running);
        if running.load(Ordering::SeqCst) {
            log::warn!(
                "the program that started this engine (pid {}) has ended; the engine stops",
                bound.pid
            );
            gone.store(true, Ordering::SeqCst);
            running.store(false, Ordering::SeqCst);
        }
    });
    match spawned {
        Ok(h) => Ok(h),
        Err(e) => {
            stop.store(false, Ordering::SeqCst);
            log::error!("the parent watch could not start ({e}); the engine does not run unbound");
            Err(crate::yielding::EXIT_UNWATCHED)
        }
    }
}

/// The watch's thread: it blocks, so a small stack is plenty.
pub fn watch_thread() -> std::thread::Builder {
    std::thread::Builder::new()
        .name("parent-watch".into())
        .stack_size(64 * 1024)
}

/// Return once the parent has ended, or the loop has.
fn wait_for_end(bound: &Bound, running: &AtomicBool) {
    #[cfg(target_os = "linux")]
    if let Some(fd) = &bound.pidfd {
        use std::os::fd::AsRawFd;
        let mut p = libc::pollfd {
            fd: fd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        loop {
            // SAFETY: one pollfd, owned here, for the call's length.
            let n = unsafe { libc::poll(&mut p, 1, -1) };
            if n > 0
                || (n < 0 && std::io::Error::last_os_error().raw_os_error() != Some(libc::EINTR))
            {
                return;
            }
        }
    }
    log::info!("parent watch: no pidfd here; asking every {POLL_EVERY:?}");
    while running.load(Ordering::SeqCst) && still_parent(bound.pid) {
        std::thread::sleep(POLL_EVERY);
    }
}

fn still_parent(pid: i32) -> bool {
    #[cfg(unix)]
    {
        // SAFETY: getppid takes nothing and cannot fail.
        unsafe { libc::getppid() == pid }
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        true
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    fn flags() -> (Arc<AtomicBool>, Arc<AtomicBool>) {
        (
            Arc::new(AtomicBool::new(true)),
            Arc::new(AtomicBool::new(false)),
        )
    }

    fn until(what: impl Fn() -> bool, secs: u64) -> bool {
        let end = std::time::Instant::now() + Duration::from_secs(secs);
        while std::time::Instant::now() < end {
            if what() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        what()
    }

    /// The test process's own parent (the test runner) is alive: bound.
    #[test]
    fn a_living_parent_binds() {
        let b = bind().expect("the runner is alive");
        assert!(b.pid > 1);
        assert!(b.pidfd.is_some(), "a pidfd on this kernel");
    }

    /// The parent named must be the parent: the test runner is ours, and
    /// no other pid is.
    #[test]
    fn a_named_parent_binds_only_when_it_is_the_parent() {
        // SAFETY: getppid takes nothing and cannot fail.
        let ppid = unsafe { libc::getppid() };
        assert_eq!(bind_named(ppid).map(|b| b.pid), Ok(ppid));
        assert!(bind_named(ppid + 1).is_err());
        assert!(bind_named(1).is_err());
        assert!(bind_named(std::process::id() as i32).is_err(), "not itself");
    }

    #[test]
    fn a_parent_that_is_gone_does_not_bind() {
        assert!(bind_to(1, true).is_err(), "adopted by init");
        assert!(
            bind_to(1, false).is_err(),
            "init is never the parent to wait on"
        );
        assert!(bind_to(0, true).is_err());
    }

    /// The watch wakes when the watched process ends, and not before; the
    /// loop is stopped and `gone` set.
    #[test]
    fn the_loop_stops_when_the_parent_ends() {
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let b = bind_to(child.id() as i32, false).unwrap();
        let (running, gone) = flags();
        let h = arm(b, running.clone(), gone.clone(), watch_thread()).unwrap();
        std::thread::sleep(Duration::from_millis(200));
        assert!(running.load(Ordering::SeqCst), "the parent lives");
        child.kill().unwrap();
        assert!(until(|| !running.load(Ordering::SeqCst), 10), "stopped");
        assert!(gone.load(Ordering::SeqCst));
        h.join().unwrap();
        let _ = child.wait();
    }

    /// A process that has already ended cannot be bound to; one that ends
    /// before the watch starts still stops the loop.
    #[test]
    fn a_parent_that_ends_before_the_watch_still_stops_the_loop() {
        let mut child = std::process::Command::new("true").spawn().unwrap();
        let b = bind_to(child.id() as i32, false);
        let _ = child.wait();
        if let Ok(b) = b {
            let (running, gone) = flags();
            let h = arm(b, running.clone(), gone.clone(), watch_thread()).unwrap();
            assert!(until(|| !running.load(Ordering::SeqCst), 10));
            assert!(gone.load(Ordering::SeqCst));
            h.join().unwrap();
        }
        let gone_pid = child.id() as i32;
        assert!(
            bind_to(gone_pid, false).is_err(),
            "reaped: nothing to wait on"
        );
    }

    #[test]
    fn a_watch_that_cannot_start_stops_the_loop() {
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let b = bind_to(child.id() as i32, false).unwrap();
        let (running, gone) = flags();
        let impossible = std::thread::Builder::new().stack_size(usize::MAX / 2);
        assert_eq!(
            arm(b, running.clone(), gone, impossible).err(),
            Some(crate::yielding::EXIT_UNWATCHED)
        );
        assert!(!running.load(Ordering::SeqCst));
        child.kill().unwrap();
        let _ = child.wait();
    }

    /// The loop ending first leaves the watch waiting on a parent that
    /// lives: nothing is marked gone.
    #[test]
    fn nothing_is_gone_while_the_parent_lives() {
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let b = bind_to(child.id() as i32, false).unwrap();
        let (running, gone) = flags();
        let _h = arm(b, running.clone(), gone.clone(), watch_thread()).unwrap();
        running.store(false, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(100));
        assert!(!gone.load(Ordering::SeqCst));
        child.kill().unwrap();
        let _ = child.wait();
    }
}
