//! `hopsense-agent stream [live] [recent]`: one long-lived process that
//! prints `<key> <json>` once at start and again each time the document
//! changes (spec/local-v1.md, *stream*). The shape of transport Nexthop's
//! bar widget reads today, over HopSense's own files.
//!
//! While it runs it keeps a mark for each file it reads
//! (`recent::READER_LIVE_FILE`, `recent::READER_RECENT_FILE`), and the
//! agent writes `live.json` every two seconds and `recent.json` every five
//! while the mark is fresh, as it does for the details window. The mark is
//! rewritten every [`MARK_EVERY_S`] and removed when the stream ends: its
//! reader closed the pipe, it was told to stop (SIGINT, SIGTERM, SIGHUP),
//! or a write failed. A stream killed outright leaves a mark that goes
//! stale within `recent::PANEL_OPEN_FRESH_S`, and the agent falls back.
//!
//! The files and the marks are where `statedir::live_dir` says: in memory
//! on Linux, the state folder elsewhere.
//!
//! It never polls busily. On Linux it sleeps in `poll(2)` on an inotify
//! watch of that folder (renames into it and removals: how the agent
//! replaces its files) and on standard output, so a reader that goes away
//! ends it at once; elsewhere it looks at the files' metadata every
//! `--interval` seconds. Either way a file is read only when its size,
//! time or identity changed, through the bounded door that refuses a link
//! (`Found::read`), and a line is written only when its document differs
//! from the last one written.

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use hopsense_core::recent::{READER_APPS_FILE, READER_LIVE_FILE, READER_RECENT_FILE};

use super::{Found, LIVE_MAX_BYTES, RECENT_MAX_BYTES};

/// How often the stream rewrites its mark: well inside the ten seconds the
/// agent takes it for (`recent::PANEL_OPEN_FRESH_S`), so one late wake
/// does not drop the agent back to its slow cadence.
pub const MARK_EVERY_S: f64 = 4.0;
/// The longest the stream sleeps on Linux with nothing changing: a reading
/// that went stale (an agent that died) is said within this.
#[cfg(target_os = "linux")]
const WAKE_EVERY_S: f64 = MARK_EVERY_S;
/// The bounds on `--interval`.
pub const MIN_INTERVAL_S: f64 = 0.25;
pub const MAX_INTERVAL_S: f64 = 60.0;

/// What a stream prints.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, clap::ValueEnum)]
pub enum Key {
    Live,
    Recent,
    /// The programs using the network and their timing (2026-12-25), from
    /// `live.json`; asked for by name only.
    Apps,
}

impl Key {
    pub fn name(self) -> &'static str {
        match self {
            Key::Live => "live",
            Key::Recent => "recent",
            Key::Apps => "apps",
        }
    }

    fn file(self) -> &'static str {
        match self {
            Key::Live | Key::Apps => "live.json",
            Key::Recent => "recent.json",
        }
    }

    fn max(self) -> usize {
        match self {
            Key::Live | Key::Apps => LIVE_MAX_BYTES,
            Key::Recent => RECENT_MAX_BYTES,
        }
    }

    fn mark(self) -> &'static str {
        match self {
            Key::Live => READER_LIVE_FILE,
            Key::Recent => READER_RECENT_FILE,
            Key::Apps => READER_APPS_FILE,
        }
    }
}

/// The keys a stream was asked for, each once, in the contract's order;
/// both when none was named.
pub fn keys_of(asked: &[Key]) -> Vec<Key> {
    let mut keys: Vec<Key> = if asked.is_empty() {
        vec![Key::Live, Key::Recent]
    } else {
        asked.to_vec()
    };
    keys.sort();
    keys.dedup();
    keys
}

/// What identifies a version of a file without reading it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Signature {
    len: u64,
    modified: Option<std::time::SystemTime>,
    #[cfg(unix)]
    ino: u64,
}

fn signature(path: &Path) -> Option<Signature> {
    let m = std::fs::symlink_metadata(path).ok()?;
    Some(Signature {
        len: m.len(),
        modified: m.modified().ok(),
        #[cfg(unix)]
        ino: std::os::unix::fs::MetadataExt::ino(&m),
    })
}

/// One key's file and the last document written for it.
struct Watched {
    key: Key,
    path: PathBuf,
    /// `None` until the file was first looked at; `Some(None)` while it is
    /// not there.
    seen: Option<Option<Signature>>,
    found: Found,
    last: Option<Doc>,
}

#[derive(Clone, Debug, PartialEq)]
enum Doc {
    Live(Box<super::Live>),
    Recent(super::Recent),
    Apps(Box<super::AppsStream>),
}

/// The documents of a stream, compared with what it wrote last.
pub struct Stream {
    watched: Vec<Watched>,
}

impl Stream {
    pub fn new(live_dir: &Path, keys: &[Key]) -> Stream {
        Stream {
            watched: keys_of(keys)
                .into_iter()
                .map(|key| Watched {
                    key,
                    path: live_dir.join(key.file()),
                    seen: None,
                    found: Found::Missing,
                    last: None,
                })
                .collect(),
        }
    }

    /// Read what changed, and write a line for each document that differs
    /// from the last one written, at `now`. The first look writes a line
    /// for every key.
    pub fn look(&mut self, now: f64, out: &mut dyn Write) -> io::Result<()> {
        let mut wrote = false;
        for w in &mut self.watched {
            let sig = signature(&w.path);
            // Where there is no inode (Windows), two writes of one length
            // in the same timestamp tick look alike, and the stream missed
            // a new reading (CI, 2026-12-25). There the file, a few KB, is
            // read at every look; elsewhere a rename gives it a new inode.
            if cfg!(not(unix)) || w.seen.as_ref() != Some(&sig) {
                w.found = match &sig {
                    None => Found::Missing,
                    Some(_) => {
                        let dir = w.path.parent().unwrap_or(Path::new("."));
                        Found::read(dir, w.key.file(), w.key.max())
                    }
                };
                w.seen = Some(sig);
            }
            // Built again at every look, not only when the file changed:
            // `live`'s `running` turns false as the reading ages.
            let doc = match w.key {
                Key::Live => Doc::Live(Box::new(super::live(&w.found, now))),
                Key::Recent => Doc::Recent(super::recent(&w.found)),
                Key::Apps => Doc::Apps(Box::new(super::apps_stream(&w.found, now))),
            };
            if w.last.as_ref() == Some(&doc) {
                continue;
            }
            let json = match &doc {
                Doc::Live(d) => serde_json::to_string(d),
                Doc::Recent(d) => serde_json::to_string(d),
                Doc::Apps(d) => serde_json::to_string(d),
            }
            .map_err(io::Error::other)?;
            out.write_all(w.key.name().as_bytes())?;
            out.write_all(b" ")?;
            out.write_all(json.as_bytes())?;
            out.write_all(b"\n")?;
            w.last = Some(doc);
            wrote = true;
        }
        if wrote {
            out.flush()?;
        }
        Ok(())
    }
}

// ------------------------------------------------------------ the marks

/// The stream's marks, one per key, beside the files they ask for
/// (`statedir::live_dir`).
pub struct Marks {
    dir: PathBuf,
    paths: Vec<PathBuf>,
    written: f64,
}

impl Marks {
    pub fn new(live_dir: &Path, keys: &[Key]) -> Marks {
        Marks {
            dir: live_dir.to_path_buf(),
            paths: keys_of(keys)
                .into_iter()
                .map(|k| live_dir.join(k.mark()))
                .collect(),
            written: f64::NEG_INFINITY,
        }
    }

    pub fn paths(&self) -> &[PathBuf] {
        &self.paths
    }

    /// Write the time into every mark when [`MARK_EVERY_S`] has passed, or
    /// the clock went back. Never into a folder that is not there: with no
    /// agent there is nobody to tell, and a folder made here would be an
    /// agent's state nobody started.
    pub fn refresh(&mut self, now: f64) {
        // Half a second early is due: a wake a hair short of the four
        // seconds would otherwise leave the mark eight seconds old.
        if now - self.written < MARK_EVERY_S - 0.5 && now >= self.written {
            return;
        }
        if !std::fs::metadata(&self.dir).is_ok_and(|m| m.is_dir()) {
            return;
        }
        self.written = now;
        for p in &self.paths {
            if let Err(e) = write_mark(p, now) {
                log::debug!("stream: mark {}: {e}", p.display());
            }
        }
    }

    pub fn remove(&self) {
        remove_marks(&self.paths);
    }
}

/// Take the marks away. A mark that is not a regular file was not ours.
pub fn remove_marks(paths: &[PathBuf]) {
    for p in paths {
        if std::fs::symlink_metadata(p).is_ok_and(|m| m.is_file()) {
            let _ = std::fs::remove_file(p);
        }
    }
}

/// The time, into the mark: a file of this user's alone, written in place
/// and never through a link or into anything but a regular file.
fn write_mark(path: &Path, now: f64) -> io::Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_FLAG_OPEN_REPARSE_POINT: a link is opened as itself, and
        // then refused below.
        options.custom_flags(0x00200000);
    }
    let mut f = options.open(path)?;
    let meta = f.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::other("not a regular file"));
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return Err(io::Error::other("a link"));
        }
    }
    let text = format!("{now}");
    f.set_len(0)?;
    f.write_all(text.as_bytes())
}

// ------------------------------------------------------------ waiting

/// Why the wait ended.
#[derive(Debug, PartialEq, Eq)]
pub enum Wake {
    /// Something may have changed, or it is time to look anyway.
    Look,
    /// Standard output's reader went away: nobody is left to tell.
    Closed,
}

pub trait Wait {
    fn wait(&mut self) -> Wake;
}

/// Serve `stream` until its reader goes away: `0` when it did, `1` when a
/// write failed otherwise. The marks are taken away either way.
pub fn serve(
    stream: &mut Stream,
    marks: &mut Marks,
    waiter: &mut dyn Wait,
    out: &mut dyn Write,
    clock: &mut dyn FnMut() -> f64,
) -> i32 {
    let code = loop {
        let now = clock();
        marks.refresh(now);
        match stream.look(now, out) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::BrokenPipe => break 0,
            Err(e) => {
                log::warn!("stream: {e}");
                break 1;
            }
        }
        if waiter.wait() == Wake::Closed {
            break 0;
        }
    };
    marks.remove();
    code
}

/// `hopsense-agent stream`.
pub fn run(state_dir: &Path, keys: &[Key], interval_s: f64, log_level: Option<&str>) -> i32 {
    crate::logger::init(log_level.unwrap_or("warn"), None);
    if !(MIN_INTERVAL_S..=MAX_INTERVAL_S).contains(&interval_s) {
        eprintln!(
            "stream: --interval must be between {MIN_INTERVAL_S} and {MAX_INTERVAL_S} seconds"
        );
        return 2;
    }
    let keys = keys_of(keys);
    let live_dir = hopsense_core::statedir::live_dir(state_dir);
    let mut marks = Marks::new(&live_dir, &keys);
    let paths = marks.paths().to_vec();
    // Told to stop: the marks go first, so the agent is not left writing
    // fast for nobody.
    if let Err(e) = ctrlc::set_handler(move || {
        remove_marks(&paths);
        std::process::exit(0);
    }) {
        log::warn!("stream: no stop handler: {e}");
    }
    let mut stream = Stream::new(&live_dir, &keys);
    let mut waiter = waiter(&live_dir, Duration::from_secs_f64(interval_s));
    let stdout = io::stdout();
    let mut out = stdout.lock();
    serve(
        &mut stream,
        &mut marks,
        waiter.as_mut(),
        &mut out,
        &mut hopsense_core::probe::wall_now,
    )
}

fn waiter(state_dir: &Path, interval: Duration) -> Box<dyn Wait> {
    #[cfg(target_os = "linux")]
    {
        Box::new(inotify::Watch::new(state_dir, interval))
    }
    #[cfg(target_os = "macos")]
    {
        let _ = state_dir;
        Box::new(Hangup { interval })
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = state_dir;
        Box::new(Sleep { interval })
    }
}

/// Whether standard output's reader went away, waiting up to `timeout_ms`
/// on it and on `extra` (readable). `(closed, extra_ready)`. Linux reports
/// a pipe's reader gone to a poll that asks for nothing; macOS does not
/// (`Hangup` below).
#[cfg(target_os = "linux")]
fn poll_stdout(extra: Option<libc::c_int>, timeout_ms: libc::c_int) -> (bool, bool) {
    let mut fds = [
        libc::pollfd {
            fd: libc::STDOUT_FILENO,
            // No event asked for: a pipe, a socket or a terminal reports
            // its reader gone (POLLERR, POLLHUP) all the same, and a file
            // reports nothing.
            events: 0,
            revents: 0,
        },
        libc::pollfd {
            fd: extra.unwrap_or(-1),
            events: libc::POLLIN,
            revents: 0,
        },
    ];
    let n: libc::nfds_t = if extra.is_some() { 2 } else { 1 };
    // SAFETY: `fds` is a valid array of `n` pollfd structures that lives
    // for the call.
    let r = unsafe { libc::poll(fds.as_mut_ptr(), n, timeout_ms) };
    if r <= 0 {
        return (false, false);
    }
    let closed = fds[0].revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0;
    (closed, extra.is_some() && fds[1].revents != 0)
}

#[cfg(target_os = "macos")]
struct Hangup {
    interval: Duration,
}

#[cfg(target_os = "macos")]
impl Wait for Hangup {
    fn wait(&mut self) -> Wake {
        // macOS reports a pipe's reader gone (POLLHUP) only to a poll that
        // asks for POLLOUT, and a writable pipe answers POLLOUT at once, so
        // the wait cannot sleep in poll: it sleeps the interval and then
        // asks once without waiting. Measured on a Mac: events 0 on a pipe
        // whose reader closed reports nothing; POLLOUT reports POLLHUP.
        if stdout_hung_up() {
            return Wake::Closed;
        }
        std::thread::sleep(self.interval);
        if stdout_hung_up() {
            Wake::Closed
        } else {
            Wake::Look
        }
    }
}

/// Whether standard output's reader is gone, asked without waiting.
#[cfg(target_os = "macos")]
fn stdout_hung_up() -> bool {
    let mut fd = libc::pollfd {
        fd: libc::STDOUT_FILENO,
        events: libc::POLLOUT,
        revents: 0,
    };
    // SAFETY: one valid pollfd that lives for the call; a zero timeout.
    let r = unsafe { libc::poll(&mut fd, 1, 0) };
    r > 0 && fd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0
}

/// Where neither is available (Windows): a look every interval, and a
/// reader that went away is noticed at the next line written.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
struct Sleep {
    interval: Duration,
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
impl Wait for Sleep {
    fn wait(&mut self) -> Wake {
        std::thread::sleep(self.interval);
        Wake::Look
    }
}

#[cfg(target_os = "linux")]
mod inotify {
    use std::ffi::CString;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use super::{WAKE_EVERY_S, Wait, Wake, poll_stdout};

    /// What the agent's writes look like in the folder: a file renamed
    /// over its name (`atomic::write_snapshot`) or removed (an agent that
    /// stopped). Writes in place, the window's own mark among them, and
    /// the database's log are not watched, so they wake nothing.
    const MASK: u32 =
        libc::IN_MOVED_TO | libc::IN_DELETE | libc::IN_DELETE_SELF | libc::IN_MOVE_SELF;

    pub struct Watch {
        dir: PathBuf,
        fd: Option<OwnedFd>,
        interval: Duration,
    }

    impl Watch {
        pub fn new(dir: &Path, interval: Duration) -> Watch {
            let mut w = Watch {
                dir: dir.to_path_buf(),
                fd: None,
                interval,
            };
            w.fd = w.open();
            w
        }

        fn open(&self) -> Option<OwnedFd> {
            let path = CString::new(self.dir.as_os_str().as_bytes()).ok()?;
            // SAFETY: no pointer is passed; the result is checked.
            let raw = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
            if raw < 0 {
                return None;
            }
            // SAFETY: `raw` is a descriptor just returned to us, owned from
            // here on and closed on every path.
            let fd = unsafe { OwnedFd::from_raw_fd(raw) };
            // SAFETY: `path` is a valid C string for the call.
            let wd = unsafe {
                libc::inotify_add_watch(fd.as_raw_fd(), path.as_ptr(), MASK | libc::IN_ONLYDIR)
            };
            (wd >= 0).then_some(fd)
        }

        /// Read every queued event, and say whether the watch is gone (the
        /// folder removed or moved: `IN_IGNORED`).
        fn drain(&self, fd: &OwnedFd) -> bool {
            let mut buf = [0u8; 4096];
            let mut gone = false;
            loop {
                // SAFETY: `buf` is valid for `buf.len()` bytes for the call.
                let n = unsafe { libc::read(fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
                if n <= 0 {
                    return gone;
                }
                let n = n as usize;
                let head = std::mem::size_of::<libc::inotify_event>();
                let mut off = 0;
                while off + head <= n {
                    // SAFETY: the kernel writes whole events; `off` is at
                    // the start of one with its header inside `n`, read
                    // unaligned.
                    let e: libc::inotify_event =
                        unsafe { std::ptr::read_unaligned(buf.as_ptr().add(off).cast()) };
                    if e.mask & libc::IN_IGNORED != 0 {
                        gone = true;
                    }
                    off += head + e.len as usize;
                }
            }
        }
    }

    impl Wait for Watch {
        fn wait(&mut self) -> Wake {
            if self.fd.is_none() {
                self.fd = self.open();
            }
            // With a watch, the longest sleep is the mark's; without one
            // (no folder yet), the interval, to see it appear.
            let (raw, ms) = match &self.fd {
                Some(fd) => (Some(fd.as_raw_fd()), (WAKE_EVERY_S * 1000.0) as libc::c_int),
                None => (
                    None,
                    self.interval.as_millis().min(i32::MAX as u128) as libc::c_int,
                ),
            };
            let (closed, ready) = poll_stdout(raw, ms);
            if closed {
                return Wake::Closed;
            }
            if ready {
                if let Some(fd) = self.fd.take() {
                    if !self.drain(&fd) {
                        self.fd = Some(fd);
                    }
                }
            }
            Wake::Look
        }
    }
}
