//! One way to run a helper program: fixed argv, no shell, a deadline, a
//! bounded read, and a typed failure. The reference's subprocess hygiene
//! (terminate → kill → wait, capped output) for the few reads that only a
//! system tool can make (`iw`, `route`, `arp`, `networksetup`, `schtasks`,
//! `launchctl`).
//!
//! The deadline is the caller's, not the child's: at the deadline the child
//! is killed — on Unix together with its whole process group, because a
//! grandchild that inherited the pipe (a shell's `sleep`) would otherwise
//! hold it open and stall the reader for its own lifetime — and the call
//! returns whether or not the reader has seen EOF. On macOS (`kqueue` with
//! `EVFILT_PROC` + `EVFILT_READ`) and Linux (`pidfd_open` + `poll`) the
//! calling thread waits directly on both the child and stdout with no helper
//! threads and no polling sleep; Windows uses `WaitForSingleObject` on the
//! child handle and older/restricted Unix kernels fall back to a non-reaping
//! `waitid(WNOWAIT)` thread (2026-12-05).

#[cfg(unix)]
use std::io;
use std::io::Read;
#[cfg(any(target_os = "macos", target_os = "linux"))]
use std::process::ExitStatus;
use std::process::{Child, ChildStdout, Command, Stdio};
use std::time::Duration;
#[cfg(any(target_os = "macos", target_os = "linux", all(test, unix)))]
use std::time::Instant;

pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(2);
/// How long to wait for the reader to reach EOF once the child has exited
/// (or been killed) before giving up on its output.
const READER_GRACE: Duration = Duration::from_millis(500);

/// What a bounded run produced, when it produced anything.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Output {
    pub stdout: String,
    pub success: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum RunError {
    /// The binary is missing or could not be started.
    Spawn(String),
    /// The child (or something holding its pipe) outlived the deadline and
    /// was killed.
    Deadline,
    /// The child exited but its output never reached EOF within the grace
    /// (something else still holds the pipe).
    Unreadable,
    /// More than `max_bytes` of output: not parsed at all, because a
    /// truncated table would be read as a smaller table.
    TooLong,
}

impl std::fmt::Display for RunError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RunError::Spawn(e) => write!(f, "cannot start: {e}"),
            RunError::Deadline => write!(f, "killed at the deadline"),
            RunError::Unreadable => write!(f, "output never closed"),
            RunError::TooLong => write!(f, "output over the cap"),
        }
    }
}

/// Kill the child and, on Unix, everything in its process group.
fn kill_tree(child: &mut Child) {
    #[cfg(unix)]
    {
        let pid = child.id() as libc::pid_t;
        if pid > 0 {
            // The child was started as its own group leader (`process_group(0)`),
            // so its pid is the pgid. SAFETY: kill(2) with a pgid we created.
            unsafe {
                libc::kill(-pid, libc::SIGKILL);
            }
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
enum PipeState {
    Open,
    Eof,
    TooLong,
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn set_nonblocking(fd: std::os::fd::RawFd) -> bool {
    // SAFETY: valid owned stdout pipe descriptor.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        if flags < 0 {
            return false;
        }
        libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) == 0
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn drain_pipe(stdout: &mut ChildStdout, buf: &mut Vec<u8>, max_bytes: usize) -> PipeState {
    let mut chunk = [0u8; 8192];
    loop {
        match stdout.read(&mut chunk) {
            Ok(0) => return PipeState::Eof,
            Ok(n) => {
                if buf.len().saturating_add(n) > max_bytes {
                    return PipeState::TooLong;
                }
                buf.extend_from_slice(&chunk[..n]);
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => return PipeState::Open,
            Err(_) => return PipeState::Eof,
        }
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn poll_timeout_ms(deadline: Instant) -> libc::c_int {
    let rem = deadline.saturating_duration_since(Instant::now());
    if rem.is_zero() {
        return 0;
    }
    rem.as_millis().clamp(1, i32::MAX as u128) as libc::c_int
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn drain_pipe_for(
    stdout: &mut ChildStdout,
    buf: &mut Vec<u8>,
    max_bytes: usize,
    grace: Duration,
) -> PipeState {
    use std::os::fd::AsRawFd;
    match drain_pipe(stdout, buf, max_bytes) {
        PipeState::Open => {}
        done => return done,
    }
    let deadline = Instant::now() + grace;
    loop {
        let ms = poll_timeout_ms(deadline);
        if ms == 0 {
            return drain_pipe(stdout, buf, max_bytes);
        }
        let mut pfd = libc::pollfd {
            fd: stdout.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: `pfd` points to one live `pollfd` for the open pipe fd.
        let n = unsafe { libc::poll(&mut pfd, 1, ms) };
        if n < 0 {
            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return PipeState::Open;
        }
        if n == 0 {
            return drain_pipe(stdout, buf, max_bytes);
        }
        match drain_pipe(stdout, buf, max_bytes) {
            PipeState::Open => {}
            done => return done,
        }
    }
}

/// The child is gone; finish reading its stdout within `READER_GRACE`. If a
/// grandchild still holds the pipe open, kill the process group and allow one
/// more grace before giving up.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn drain_with_grace(
    child: &mut Child,
    mut stdout: ChildStdout,
    buf: &mut Vec<u8>,
    max_bytes: usize,
    pipe_eof: bool,
) -> Result<(), RunError> {
    if pipe_eof {
        return Ok(());
    }
    match drain_pipe_for(&mut stdout, buf, max_bytes, READER_GRACE) {
        PipeState::Eof => Ok(()),
        PipeState::TooLong => {
            drop(stdout);
            kill_tree(child);
            Err(RunError::TooLong)
        }
        PipeState::Open => {
            kill_tree(child);
            match drain_pipe_for(&mut stdout, buf, max_bytes, READER_GRACE) {
                PipeState::Eof => Ok(()),
                PipeState::TooLong => {
                    drop(stdout);
                    Err(RunError::TooLong)
                }
                PipeState::Open => {
                    drop(stdout);
                    Err(RunError::Unreadable)
                }
            }
        }
    }
}

#[cfg(target_os = "macos")]
fn try_wait_kqueue(
    child: &mut Child,
    mut stdout: ChildStdout,
    timeout: Duration,
    max_bytes: usize,
) -> Result<Result<Output, RunError>, ChildStdout> {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    if !set_nonblocking(stdout.as_raw_fd()) {
        return Err(stdout);
    }
    // SAFETY: kqueue(2) returns a new fd or -1.
    let kq_raw = unsafe { libc::kqueue() };
    if kq_raw < 0 {
        return Err(stdout);
    }
    // SAFETY: `kq_raw` is a valid newly opened kqueue fd.
    let kq = unsafe { OwnedFd::from_raw_fd(kq_raw) };
    // SAFETY: sets FD_CLOEXEC on our owned kqueue fd.
    unsafe {
        libc::fcntl(kq.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC);
    }

    let mut changes = [
        libc::kevent {
            ident: child.id() as usize,
            filter: libc::EVFILT_PROC,
            flags: libc::EV_ADD | libc::EV_ONESHOT,
            fflags: libc::NOTE_EXIT,
            data: 0,
            udata: std::ptr::null_mut(),
        },
        libc::kevent {
            ident: stdout.as_raw_fd() as usize,
            filter: libc::EVFILT_READ,
            flags: libc::EV_ADD,
            fflags: 0,
            data: 0,
            udata: std::ptr::null_mut(),
        },
    ];
    let mut n_changes: libc::c_int = 2;
    let mut events: [libc::kevent; 2] = unsafe { std::mem::zeroed() };
    let deadline = Instant::now() + timeout;
    let mut buf = Vec::new();
    let mut pipe_eof = false;
    let mut status: Option<ExitStatus> = None;

    while status.is_none() {
        let rem = deadline.saturating_duration_since(Instant::now());
        let ts = libc::timespec {
            tv_sec: rem.as_secs().min(libc::time_t::MAX as u64) as libc::time_t,
            tv_nsec: rem.subsec_nanos() as libc::c_long,
        };
        let change_ptr = if n_changes > 0 {
            changes.as_ptr()
        } else {
            std::ptr::null()
        };
        // SAFETY: `kq` is open; `changes` and `events` hold valid `kevent` buffers.
        let n = unsafe {
            libc::kevent(
                kq.as_raw_fd(),
                change_ptr,
                n_changes,
                events.as_mut_ptr(),
                events.len() as libc::c_int,
                &ts,
            )
        };
        if n < 0 {
            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            drop(stdout);
            kill_tree(child);
            return Ok(Err(RunError::Deadline));
        }
        n_changes = 0;

        for ev in &events[..n as usize] {
            if ev.filter == libc::EVFILT_READ {
                match drain_pipe(&mut stdout, &mut buf, max_bytes) {
                    PipeState::Open => {}
                    PipeState::Eof => {
                        pipe_eof = true;
                        changes[0] = libc::kevent {
                            ident: stdout.as_raw_fd() as usize,
                            filter: libc::EVFILT_READ,
                            flags: libc::EV_DELETE,
                            fflags: 0,
                            data: 0,
                            udata: std::ptr::null_mut(),
                        };
                        n_changes = 1;
                    }
                    PipeState::TooLong => {
                        drop(stdout);
                        kill_tree(child);
                        return Ok(Err(RunError::TooLong));
                    }
                }
            } else if ev.filter == libc::EVFILT_PROC {
                if let Ok(Some(st)) = child.try_wait() {
                    status = Some(st);
                } else if ev.flags & libc::EV_ERROR != 0 {
                    // Registration failed for a live child (not ESRCH on zombie).
                    // Unexpected, so revert to the threaded waiter.
                    return Err(stdout);
                }
            }
        }

        if status.is_none() && (n == 0 || Instant::now() >= deadline) {
            if let Ok(Some(st)) = child.try_wait() {
                status = Some(st);
            } else {
                drop(stdout);
                kill_tree(child);
                return Ok(Err(RunError::Deadline));
            }
        }
    }

    let status = status.expect("loop exits with status");
    if let Err(e) = drain_with_grace(child, stdout, &mut buf, max_bytes, pipe_eof) {
        return Ok(Err(e));
    }
    Ok(Ok(Output {
        stdout: String::from_utf8_lossy(&buf).into_owned(),
        success: status.success(),
    }))
}

#[cfg(target_os = "linux")]
fn try_wait_pidfd(
    child: &mut Child,
    mut stdout: ChildStdout,
    timeout: Duration,
    max_bytes: usize,
) -> Result<Result<Output, RunError>, ChildStdout> {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    // SAFETY: pidfd_open(2) takes our unreaped child's pid and flags=0;
    // returns an O_CLOEXEC fd on Linux >= 5.3 or -1 (e.g. ENOSYS/EPERM).
    let pidfd_raw = unsafe {
        libc::syscall(
            libc::SYS_pidfd_open,
            child.id() as libc::pid_t,
            0 as libc::c_uint,
        )
    };
    if pidfd_raw < 0 {
        return Err(stdout);
    }
    // SAFETY: `pidfd_raw` is a valid newly opened pidfd.
    let pidfd = unsafe { OwnedFd::from_raw_fd(pidfd_raw as std::os::fd::RawFd) };
    if !set_nonblocking(stdout.as_raw_fd()) {
        return Err(stdout);
    }

    let deadline = Instant::now() + timeout;
    let mut buf = Vec::new();
    let mut pipe_eof = false;
    let mut status: Option<ExitStatus> = None;

    while status.is_none() {
        let ms = poll_timeout_ms(deadline);
        let mut fds = [
            libc::pollfd {
                fd: pidfd.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: stdout.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        let nfds: libc::nfds_t = if pipe_eof { 1 } else { 2 };
        // SAFETY: `fds` holds `nfds` valid pollfd entries for open descriptors.
        let n = unsafe { libc::poll(fds.as_mut_ptr(), nfds, ms) };
        if n < 0 {
            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            drop(stdout);
            kill_tree(child);
            return Ok(Err(RunError::Deadline));
        }
        if !pipe_eof && fds[1].revents != 0 {
            match drain_pipe(&mut stdout, &mut buf, max_bytes) {
                PipeState::Open => {}
                PipeState::Eof => pipe_eof = true,
                PipeState::TooLong => {
                    drop(stdout);
                    kill_tree(child);
                    return Ok(Err(RunError::TooLong));
                }
            }
        }
        if fds[0].revents != 0 {
            status = child.try_wait().ok().flatten();
        }
        if status.is_none() && (n == 0 || Instant::now() >= deadline) {
            if let Ok(Some(st)) = child.try_wait() {
                status = Some(st);
            } else {
                drop(stdout);
                kill_tree(child);
                return Ok(Err(RunError::Deadline));
            }
        }
    }

    let status = status.expect("loop exits with status");
    if let Err(e) = drain_with_grace(child, stdout, &mut buf, max_bytes, pipe_eof) {
        return Ok(Err(e));
    }
    Ok(Ok(Output {
        stdout: String::from_utf8_lossy(&buf).into_owned(),
        success: status.success(),
    }))
}

#[cfg(unix)]
fn wait_unix_threaded(
    child: &mut Child,
    mut stdout: ChildStdout,
    timeout: Duration,
    max_bytes: usize,
) -> Result<Output, RunError> {
    use std::os::fd::AsRawFd;
    use std::sync::mpsc;
    // Clear O_NONBLOCK in case the direct watcher set it before falling back.
    // SAFETY: valid owned pipe fd.
    unsafe {
        let flags = libc::fcntl(stdout.as_raw_fd(), libc::F_GETFL);
        if flags >= 0 && (flags & libc::O_NONBLOCK) != 0 {
            let _ = libc::fcntl(stdout.as_raw_fd(), libc::F_SETFL, flags & !libc::O_NONBLOCK);
        }
    }
    // The reader owns the pipe and reports through a channel; it is never
    // joined, so a pipe someone else keeps open cannot stall the caller.
    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout
            .by_ref()
            .take(max_bytes as u64 + 1)
            .read_to_end(&mut buf);
        let _ = tx.send(buf);
    });
    // Wait on the child without reaping (`WNOWAIT`), so only this thread
    // ever calls `child.wait()` or `kill_tree()`.
    let pid = child.id() as libc::id_t;
    let (done_tx, done_rx) = mpsc::channel::<()>();
    std::thread::spawn(move || {
        loop {
            let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
            // SAFETY: non-reaping wait on our child pid.
            let rc =
                unsafe { libc::waitid(libc::P_PID, pid, &mut info, libc::WEXITED | libc::WNOWAIT) };
            if rc < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            break;
        }
        let _ = done_tx.send(());
    });
    let status = match done_rx.recv_timeout(timeout) {
        Ok(()) => match child.wait() {
            Ok(st) => st,
            Err(_) => {
                kill_tree(child);
                let _ = rx.recv_timeout(READER_GRACE);
                return Err(RunError::Deadline);
            }
        },
        Err(_) => {
            kill_tree(child);
            let _ = rx.recv_timeout(READER_GRACE);
            return Err(RunError::Deadline);
        }
    };
    let buf = match rx.recv_timeout(READER_GRACE) {
        Ok(b) => b,
        Err(_) => {
            kill_tree(child);
            rx.recv_timeout(READER_GRACE)
                .map_err(|_| RunError::Unreadable)?
        }
    };
    if buf.len() > max_bytes {
        return Err(RunError::TooLong);
    }
    Ok(Output {
        stdout: String::from_utf8_lossy(&buf).into_owned(),
        success: status.success(),
    })
}

#[cfg(windows)]
fn wait_windows(
    child: &mut Child,
    mut stdout: ChildStdout,
    timeout: Duration,
    max_bytes: usize,
) -> Result<Output, RunError> {
    use std::os::windows::io::AsRawHandle;
    use std::sync::mpsc;
    use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
    use windows::Win32::System::Threading::WaitForSingleObject;

    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout
            .by_ref()
            .take(max_bytes as u64 + 1)
            .read_to_end(&mut buf);
        let _ = tx.send(buf);
    });
    // Clamp below u32::MAX (INFINITE) so a long Duration never waits forever.
    let ms = timeout.as_millis().min(u32::MAX as u128 - 1) as u32;
    // SAFETY: `child` owns the process handle for the duration of this call.
    let waited = unsafe { WaitForSingleObject(HANDLE(child.as_raw_handle()), ms) };
    let status = if waited == WAIT_OBJECT_0 {
        match child.wait() {
            Ok(st) => st,
            Err(_) => {
                kill_tree(child);
                let _ = rx.recv_timeout(READER_GRACE);
                return Err(RunError::Deadline);
            }
        }
    } else {
        kill_tree(child);
        let _ = rx.recv_timeout(READER_GRACE);
        return Err(RunError::Deadline);
    };
    let buf = match rx.recv_timeout(READER_GRACE) {
        Ok(b) => b,
        Err(_) => {
            kill_tree(child);
            rx.recv_timeout(READER_GRACE)
                .map_err(|_| RunError::Unreadable)?
        }
    };
    if buf.len() > max_bytes {
        return Err(RunError::TooLong);
    }
    Ok(Output {
        stdout: String::from_utf8_lossy(&buf).into_owned(),
        success: status.success(),
    })
}

/// Run `argv[0]` with `argv[1..]`, wait at most `timeout`, read at most
/// `max_bytes` of stdout. The exit status is reported rather than folded
/// in, so a caller can accept a non-zero exit where the tool uses one for
/// "not connected".
pub fn run_bounded(argv: &[&str], timeout: Duration, max_bytes: usize) -> Result<Output, RunError> {
    if argv.is_empty() {
        return Err(RunError::Spawn("empty argv".into()));
    }
    let mut cmd = Command::new(argv[0]);
    cmd.args(&argv[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // schtasks is a console helper; registering startup must not flash a
        // console window beside the installer or tray.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = cmd.spawn().map_err(|e| RunError::Spawn(e.to_string()))?;
    let Some(stdout) = child.stdout.take() else {
        kill_tree(&mut child);
        return Err(RunError::Spawn("no stdout pipe".into()));
    };
    #[cfg(target_os = "macos")]
    {
        match try_wait_kqueue(&mut child, stdout, timeout, max_bytes) {
            Ok(res) => res,
            Err(stdout) => wait_unix_threaded(&mut child, stdout, timeout, max_bytes),
        }
    }
    #[cfg(target_os = "linux")]
    {
        match try_wait_pidfd(&mut child, stdout, timeout, max_bytes) {
            Ok(res) => res,
            Err(stdout) => wait_unix_threaded(&mut child, stdout, timeout, max_bytes),
        }
    }
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "linux"))))]
    {
        wait_unix_threaded(&mut child, stdout, timeout, max_bytes)
    }
    #[cfg(windows)]
    {
        wait_windows(&mut child, stdout, timeout, max_bytes)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn output_beyond_the_cap_is_a_failure_not_a_truncation() {
        // 300 KB of 'y' against a 256 KB cap.
        let out = run_bounded(
            &["sh", "-c", "head -c 300000 /dev/zero | tr '\\0' y"],
            Duration::from_secs(5),
            256 * 1024,
        );
        assert_eq!(
            out,
            Err(RunError::TooLong),
            "an over-long answer must not be parsed at all"
        );
        let small = run_bounded(
            &["sh", "-c", "printf abc"],
            Duration::from_secs(5),
            256 * 1024,
        )
        .unwrap();
        assert_eq!(small.stdout, "abc");
        assert!(small.success);
    }

    #[test]
    fn a_hung_child_is_killed_at_the_deadline() {
        let started = Instant::now();
        let out = run_bounded(&["sh", "-c", "sleep 30"], Duration::from_millis(300), 1024);
        assert_eq!(out, Err(RunError::Deadline));
        assert!(
            started.elapsed() < Duration::from_millis(300 + 500 + 200),
            "the deadline, not the child's sleep, bounds the call: {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn a_child_that_ignores_term_and_keeps_a_grandchild_is_still_killed_at_the_deadline() {
        // `sleep` is not the last command, so the shell keeps it as a child
        // holding the pipe; the shell itself ignores SIGTERM. Only killing
        // the whole group ends the pipe, and the call must return on the
        // deadline regardless.
        let started = Instant::now();
        let out = run_bounded(
            &["sh", "-c", "trap '' TERM; sleep 30; echo done"],
            Duration::from_millis(300),
            1024,
        );
        assert_eq!(out, Err(RunError::Deadline));
        assert!(
            started.elapsed() < Duration::from_millis(300 + 500),
            "returned only after {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn a_grandchild_holding_the_pipe_after_the_child_exits_does_not_stall_the_output() {
        // The shell exits at once; its backgrounded sleep inherited the
        // pipe. The output is still delivered inside the grace, because
        // the lingering group is killed.
        let started = Instant::now();
        let out = run_bounded(
            &["sh", "-c", "sleep 30 & echo hi"],
            Duration::from_secs(5),
            1024,
        )
        .unwrap();
        assert_eq!(out.stdout, "hi\n");
        assert!(out.success);
        assert!(
            started.elapsed() < Duration::from_millis(1500),
            "took {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn a_missing_binary_is_an_error_and_a_failing_exit_is_reported() {
        assert!(matches!(
            run_bounded(&["/nonexistent/binary-xyz"], DEFAULT_TIMEOUT, 1024),
            Err(RunError::Spawn(_))
        ));
        // A failing exit is an answer with its status, so a caller may
        // accept it.
        let out = run_bounded(&["sh", "-c", "echo hi; exit 1"], DEFAULT_TIMEOUT, 1024).unwrap();
        assert!(!out.success);
        assert_eq!(out.stdout, "hi\n");
    }

    /// Whether this test binary runs translated (Rosetta): macOS says so in
    /// `sysctl.proc_translated`; elsewhere, never.
    fn running_translated() -> bool {
        cfg!(target_os = "macos")
            && Command::new("/usr/sbin/sysctl")
                .args(["-n", "sysctl.proc_translated"])
                .output()
                .is_ok_and(|o| o.stdout.starts_with(b"1"))
    }

    #[test]
    fn fast_commands_do_not_wait_for_a_twenty_millisecond_poll() {
        // Under Rosetta (the Intel build's tests on Apple silicon) launching
        // a process costs what the translator decides, not our code: the
        // 0.1.88 and 0.1.90 release runs read 223 ms and then 2.1 s over 25
        // calls against the same baseline. The native runs measure it.
        if running_translated() {
            eprintln!("skipped under Rosetta: the timing is the translator's");
            return;
        }
        const RUNS: u32 = 25;
        // Compare against plain process spawning rather than a fixed wall
        // budget: slow spawn environments (such as Intel binaries tested under
        // Rosetta) raise both sides equally, while a 20 ms poll loop adds
        // ~20 ms per call above baseline (2026-12-05).
        let _ = Command::new("/bin/echo").arg("ok").output().unwrap();
        let _ = run_bounded(&["/bin/echo", "ok"], DEFAULT_TIMEOUT, 1024).unwrap();

        let base_started = Instant::now();
        for _ in 0..RUNS {
            let out = Command::new("/bin/echo").arg("ok").output().unwrap();
            assert!(out.status.success());
            assert_eq!(out.stdout, b"ok\n");
        }
        let baseline = base_started.elapsed();

        let started = Instant::now();
        for _ in 0..RUNS {
            let out = run_bounded(&["/bin/echo", "ok"], DEFAULT_TIMEOUT, 1024).unwrap();
            assert!(out.success);
            assert_eq!(out.stdout, "ok\n");
        }
        let elapsed = started.elapsed();

        // 16 ms a call: under the 20 ms a poll loop would add, with room for
        // a slow Rosetta runner's noise (25 calls 223 ms over at 8 ms a call,
        // the 0.1.88 release run, 2026-12-10).
        let margin = Duration::from_millis(u64::from(RUNS) * 16);
        assert!(
            elapsed < baseline + margin,
            "{RUNS} trivial run_bounded calls took {elapsed:?} vs {baseline:?} baseline \
             (allowed at most {margin:?} overhead)"
        );
    }

    #[test]
    fn closing_stdout_early_does_not_end_the_wait_before_the_child_exits() {
        let started = Instant::now();
        let out = run_bounded(
            &["sh", "-c", "exec 1>&-; sleep 30"],
            Duration::from_millis(200),
            1024,
        );
        assert_eq!(out, Err(RunError::Deadline));
        assert!(
            started.elapsed() >= Duration::from_millis(180),
            "returned before deadline: {:?}",
            started.elapsed()
        );
    }
}
