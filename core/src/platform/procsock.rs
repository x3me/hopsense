//! The live half of the `apps` and `sockets` modules on Linux
//! (`design/apps.md`): the system's TCP table over `NETLINK_SOCK_DIAG`,
//! and the walk of `/proc` that names a connection's program.
//!
//! Both are in-process: no program is started, as `ss -tinp` was for the
//! reference. The table is every user's and needs no privilege. Its owners
//! are found by matching a socket's inode to a descriptor's link in
//! `/proc/<pid>/fd` (`socket:[N]`), only for processes running as this
//! user, only for connections not named before, and within a deadline and
//! a count of entries. Every file is opened relative to a descriptor
//! already held (`openat`), with `O_NOFOLLOW`; a descriptor's link is read
//! (`readlinkat`), never followed; and the user a process runs as is asked
//! of its opened folder (`fstat`), never of a path.

use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::CStr;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::time::{Duration, Instant};

use super::sockdiag::{self, Row, Step};
use crate::sockets::{Owner, WalkStats};

/// The longest one datagram of the dump is read for; one longer is a
/// failed read, never a cut one.
const DUMP_BUF: usize = 64 * 1024;
/// The most datagrams one family's dump is read for.
const MAX_PACKETS: usize = 512;
/// The longest a whole table may take to read, every request and receive
/// in it: each receive waits at most a second ([`open_diag`]), and a dump
/// that is still answering past this is given up as failed.
const DUMP_DEADLINE: Duration = Duration::from_secs(2);

fn open_diag() -> io::Result<OwnedFd> {
    // SAFETY: a plain socket call; the descriptor is owned from here on.
    let raw = unsafe {
        libc::socket(
            libc::AF_NETLINK,
            libc::SOCK_RAW | libc::SOCK_CLOEXEC,
            sockdiag::NETLINK_SOCK_DIAG,
        )
    };
    if raw < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a newly opened descriptor nothing else owns.
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };
    let timeout = libc::timeval {
        tv_sec: 1,
        tv_usec: 0,
    };
    // SAFETY: a valid descriptor and a live timeval of the size given.
    let set = unsafe {
        libc::setsockopt(
            fd.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_RCVTIMEO,
            &timeout as *const _ as *const libc::c_void,
            std::mem::size_of::<libc::timeval>() as libc::socklen_t,
        )
    };
    // Without it a receive could wait for ever, and the thread with it.
    if set != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(fd)
}

fn send(fd: RawFd, msg: &[u8]) -> io::Result<()> {
    loop {
        // SAFETY: an open netlink socket; an unbound send goes to the kernel.
        let n = unsafe { libc::send(fd, msg.as_ptr() as *const libc::c_void, msg.len(), 0) };
        if n < 0 {
            let e = io::Error::last_os_error();
            if e.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(e);
        }
        if n as usize != msg.len() {
            return Err(io::Error::other("the request was not sent whole"));
        }
        return Ok(());
    }
}

/// One datagram and the port it came from (0 is the kernel), its true
/// length asked (`MSG_TRUNC`) so a cut one is refused rather than parsed.
fn recv(fd: RawFd, buf: &mut [u8]) -> io::Result<(usize, u32)> {
    loop {
        // SAFETY: an all-zero sockaddr_nl is valid, and recvfrom fills it.
        let mut from: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
        let mut from_len = std::mem::size_of::<libc::sockaddr_nl>() as libc::socklen_t;
        // SAFETY: an open netlink socket, a writable buffer of that length,
        // and an address of the size given.
        let n = unsafe {
            libc::recvfrom(
                fd,
                buf.as_mut_ptr() as *mut libc::c_void,
                buf.len(),
                libc::MSG_TRUNC,
                &mut from as *mut libc::sockaddr_nl as *mut libc::sockaddr,
                &mut from_len,
            )
        };
        if n < 0 {
            let e = io::Error::last_os_error();
            if e.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(e);
        }
        if n as usize > buf.len() {
            return Err(io::Error::other("a datagram longer than its buffer"));
        }
        return Ok((n as usize, sender(&from, from_len)));
    }
}

/// The port a datagram came from, taken only from a whole netlink address:
/// the address starts zeroed, so one the kernel did not fill would read as
/// port 0, the kernel's own. Anything short or of another family is given
/// a port no kernel uses, and its datagram is skipped.
fn sender(from: &libc::sockaddr_nl, len: libc::socklen_t) -> u32 {
    let whole = len as usize == std::mem::size_of::<libc::sockaddr_nl>();
    if whole && i32::from(from.nl_family) == libc::AF_NETLINK {
        from.nl_pid
    } else {
        u32::MAX
    }
}

/// The kernel refused the older request once: the newer, a family at a
/// time, from then on.
static COMPAT_REFUSED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// What one dump ended in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Dumped {
    Whole,
    /// Past `max` or the datagrams' bound: the rest was not read.
    Cut,
    Refused(Option<i32>),
}

/// One datagram into the buffer: its length, and the port it came from.
type Receive<'a> = dyn FnMut(&mut [u8]) -> io::Result<(usize, u32)> + 'a;
/// One family's dump: the family, the request's sequence, the rows so far.
type AskFamily<'a> = dyn FnMut(u8, u32, &mut Vec<Row>) -> io::Result<Dumped> + 'a;

/// Read the answers to the request sent with `seq` into `rows`, each
/// datagram from `recv` (its bytes, and the port it came from): only the
/// kernel's are read, and all of them by `deadline`, or the dump failed.
fn read_dump(
    recv: &mut Receive<'_>,
    seq: u32,
    buf: &mut [u8],
    rows: &mut Vec<Row>,
    max: usize,
    deadline: Instant,
) -> io::Result<Dumped> {
    for _ in 0..MAX_PACKETS {
        let (n, from) = recv(buf)?;
        if Instant::now() > deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "the table took longer than its deadline",
            ));
        }
        // Not the kernel's: passed over, whoever sent it.
        if from != 0 {
            continue;
        }
        match sockdiag::parse_packet(&buf[..n], seq, rows, max) {
            Step::More => continue,
            Step::Done => return Ok(Dumped::Whole),
            Step::Cut => return Ok(Dumped::Cut),
            Step::Error(code) => return Ok(Dumped::Refused(code)),
        }
    }
    Ok(Dumped::Cut)
}

/// Every TCP connection in [`sockdiag::STATES`], both families, at most
/// `max`; `true` beside them when the table had more. Asked in one pass
/// over the kernel's table ([`sockdiag::compat_request`]), or, on a kernel
/// that refuses that, a family at a time; a family refused then (IPv6
/// switched off) gives none and the other's still count. A dump cut short
/// cannot be followed by another on its socket, so the rest goes with it.
pub fn tcp_table(max: usize) -> io::Result<Table> {
    use std::sync::atomic::Ordering;
    let deadline = Instant::now() + DUMP_DEADLINE;
    if !COMPAT_REFUSED.load(Ordering::Relaxed) {
        match one_pass(max, deadline)? {
            Ok(table) => return Ok(table),
            Err(code) => {
                log::info!(
                    "apps: the kernel refused the one-pass dump ({code:?}); asking a family at a time"
                );
                COMPAT_REFUSED.store(true, Ordering::Relaxed);
            }
        }
    }
    by_family_live(max, deadline)
}

/// [`by_family`] over a socket of its own.
fn by_family_live(max: usize, deadline: Instant) -> io::Result<Table> {
    let fd = open_diag()?;
    let mut buf = vec![0u8; DUMP_BUF];
    by_family(&mut |family, seq, rows| {
        send(fd.as_raw_fd(), &sockdiag::dump_request(family, seq))?;
        read_dump(
            &mut |b| recv(fd.as_raw_fd(), b),
            seq,
            &mut buf,
            rows,
            max,
            deadline,
        )
    })
}

/// A table read: the connections, and whether it had more.
type Table = (Vec<Row>, bool);

/// Both families in one request; `Err` inside with the kernel's code when
/// it refused the request.
fn one_pass(max: usize, deadline: Instant) -> io::Result<Result<Table, Option<i32>>> {
    let fd = open_diag()?;
    let mut buf = vec![0u8; DUMP_BUF];
    let mut rows = Vec::new();
    send(fd.as_raw_fd(), &sockdiag::compat_request(1))?;
    let mut from_kernel = |b: &mut [u8]| recv(fd.as_raw_fd(), b);
    Ok(
        match read_dump(&mut from_kernel, 1, &mut buf, &mut rows, max, deadline)? {
            Dumped::Whole => Ok((rows, false)),
            Dumped::Cut => Ok((rows, true)),
            Dumped::Refused(code) => Err(code),
        },
    )
}

/// A family at a time, each asked through `ask` (the family, the request's
/// sequence, the rows so far). IPv6 refused before it gave anything is
/// IPv6 switched off, and the table is IPv4's whole; refused after it gave
/// rows, the table is cut.
fn by_family(ask: &mut AskFamily<'_>) -> io::Result<Table> {
    let mut rows = Vec::new();
    for (seq, family) in [(2u32, sockdiag::AF_INET), (3, sockdiag::AF_INET6)] {
        let before = rows.len();
        match ask(family, seq, &mut rows)? {
            Dumped::Whole => {}
            Dumped::Refused(_) if family == sockdiag::AF_INET6 && rows.len() == before => {}
            Dumped::Refused(_) if family == sockdiag::AF_INET6 => return Ok((rows, true)),
            Dumped::Refused(code) => {
                return Err(io::Error::other(format!(
                    "the kernel refused the dump ({code:?})"
                )));
            }
            Dumped::Cut => return Ok((rows, true)),
        }
    }
    Ok((rows, false))
}

// ------------------------------------------------------------ the owners

/// How far one walk of `/proc` may go.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// The whole walk's bound: Nexthop's 1.5 s, which bounded `ss -p`'s own
    /// walk.
    pub deadline: Duration,
    /// This user's processes looked into; another user's do not count
    /// against it, so they cannot use it up.
    pub max_processes: usize,
    /// Each process's own budget of descriptors: one with more is passed
    /// over and the walk goes on, so one process holding hundreds of
    /// thousands cannot cut every walk. About 36 ms at the 1.8 µs a
    /// descriptor measured here.
    pub max_fds: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            deadline: Duration::from_millis(1500),
            max_processes: 8192,
            max_fds: 20_000,
        }
    }
}

/// After a walk cut short by its limits, how long before another is tried:
/// 30 s, doubled after each walk cut in a row, at most 16 minutes; a whole
/// walk starts it again.
const RETRY_AFTER: Duration = Duration::from_secs(30);

/// The wait after `cuts` walks cut short in a row (one or more).
fn retry_delay(cuts: u32) -> Duration {
    RETRY_AFTER * (1u32 << cuts.clamp(1, 6).saturating_sub(1))
}
/// The least time between two walks of every process: in between, a new
/// connection is looked for among the processes that owned connections
/// lately, and one not found there waits for the next whole walk, counted
/// with the remainder meanwhile. A browser opens connections all the time,
/// nearly all from processes already known; a new program is named within
/// this.
const WHOLE_WALK_EVERY: Duration = Duration::from_secs(15);
/// How many processes that owned connections lately are looked at first.
const RECENT_PIDS: usize = 16;

/// The names found so far, by socket cookie, kept for the connections
/// still in the table: only a connection not seen before is looked for.
pub struct Owners {
    uid: u32,
    by_cookie: HashMap<u64, Owner>,
    recent: VecDeque<u32>,
    retry_at: Option<Instant>,
    /// Walks cut short in a row.
    cuts: u32,
    /// When every process was last walked.
    whole_at: Option<Instant>,
    pub limits: Limits,
}

impl Default for Owners {
    fn default() -> Self {
        Owners {
            // SAFETY: getuid cannot fail.
            uid: unsafe { libc::getuid() },
            by_cookie: HashMap::new(),
            recent: VecDeque::new(),
            retry_at: None,
            cuts: 0,
            whole_at: None,
            limits: Limits::default(),
        }
    }
}

impl Owners {
    /// Each row's owner, in order: another user's connection without a
    /// walk, a known one from before, and the rest looked for.
    pub fn name(&mut self, rows: &[Row]) -> (Vec<Owner>, WalkStats) {
        let mut stats = WalkStats::default();
        let mut wanted: HashMap<u32, Vec<u64>> = HashMap::new();
        for r in rows {
            if r.uid != self.uid || self.by_cookie.contains_key(&r.cookie) {
                continue;
            }
            if r.inode == 0 {
                // Orphaned before it was ever named: its program closed it.
                self.by_cookie.insert(r.cookie, Owner::Unnamed);
                continue;
            }
            wanted.entry(r.inode).or_default().push(r.cookie);
        }
        stats.wanted = wanted.values().map(Vec::len).sum();
        let may_walk = self.retry_at.is_none_or(|t| Instant::now() >= t);
        if wanted.is_empty() || !may_walk {
            stats.skipped = true;
        } else {
            let inodes: HashSet<u32> = wanted.keys().copied().collect();
            let mut found: HashMap<u32, (u32, String)> = HashMap::new();
            let whole_due = self
                .whole_at
                .is_none_or(|t| t.elapsed() >= WHOLE_WALK_EVERY);
            let walked = walk(
                self.uid,
                &inodes,
                &mut found,
                &self.recent,
                self.limits,
                whole_due,
                &mut stats,
            );
            if stats.whole {
                self.whole_at = Some(Instant::now());
            }
            let complete = walked == Walked::Whole;
            stats.complete = complete;
            stats.cut = walked == Walked::Cut;
            match walked {
                Walked::Cut => {
                    self.cuts = self.cuts.saturating_add(1);
                    self.retry_at = Some(Instant::now() + retry_delay(self.cuts));
                }
                Walked::Whole => {
                    self.cuts = 0;
                    self.retry_at = None;
                }
                Walked::Pending => {}
            }
            for (inode, cookies) in wanted {
                let owner = match found.get(&inode) {
                    Some((_, name)) => {
                        stats.found += cookies.len();
                        Owner::Program(name.clone())
                    }
                    None if complete => Owner::Unnamed,
                    // Cut short, or waiting for the next whole walk: looked
                    // for again.
                    None => continue,
                };
                for c in cookies {
                    self.by_cookie.insert(c, owner.clone());
                }
            }
            for (pid, _) in found.values() {
                self.recent.retain(|p| p != pid);
                self.recent.push_front(*pid);
            }
            self.recent.truncate(RECENT_PIDS);
        }
        let keep: HashSet<u64> = rows.iter().map(|r| r.cookie).collect();
        self.by_cookie.retain(|c, _| keep.contains(c));
        let owners = rows
            .iter()
            .map(|r| {
                if r.uid != self.uid {
                    Owner::OtherUser
                } else {
                    self.by_cookie
                        .get(&r.cookie)
                        .cloned()
                        .unwrap_or(Owner::Unnamed)
                }
            })
            .collect();
        (owners, stats)
    }
}

/// A folder opened under a descriptor already held, never through a link,
/// and read entry by entry.
struct Dir(*mut libc::DIR);

impl Dir {
    fn open_at(at: RawFd, name: &CStr) -> Option<Dir> {
        // SAFETY: a valid descriptor (or AT_FDCWD) and a NUL-terminated name.
        let fd = unsafe {
            libc::openat(
                at,
                name.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            return None;
        }
        // SAFETY: a descriptor of a folder we own; fdopendir takes it over.
        let dir = unsafe { libc::fdopendir(fd) };
        if dir.is_null() {
            // SAFETY: still ours, since fdopendir failed.
            unsafe { libc::close(fd) };
            return None;
        }
        Some(Dir(dir))
    }

    fn fd(&self) -> RawFd {
        // SAFETY: a live DIR.
        unsafe { libc::dirfd(self.0) }
    }

    /// The next entry whose name is a number (a process, a descriptor);
    /// every other name is passed over.
    fn next_number(&mut self) -> Option<u32> {
        loop {
            // SAFETY: a live DIR; the entry is read before the next call.
            let ent = unsafe { libc::readdir(self.0) };
            if ent.is_null() {
                return None;
            }
            // SAFETY: readdir's entry holds a NUL-terminated name.
            let name = unsafe { CStr::from_ptr((*ent).d_name.as_ptr()) };
            if let Some(n) = number(name.to_bytes()) {
                return Some(n);
            }
        }
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        // SAFETY: a live DIR, closed once.
        unsafe { libc::closedir(self.0) };
    }
}

fn number(b: &[u8]) -> Option<u32> {
    if b.is_empty() || b.len() > 10 || !b.iter().all(u8::is_ascii_digit) {
        return None;
    }
    std::str::from_utf8(b).ok()?.parse().ok()
}

/// `n` as a NUL-terminated name, without an allocation.
fn decimal(n: u32, buf: &mut [u8; 12]) -> &CStr {
    let mut digits = [0u8; 10];
    let mut len = 0;
    let mut v = n;
    loop {
        digits[len] = b'0' + (v % 10) as u8;
        len += 1;
        v /= 10;
        if v == 0 {
            break;
        }
    }
    for i in 0..len {
        buf[i] = digits[len - 1 - i];
    }
    buf[len] = 0;
    CStr::from_bytes_with_nul(&buf[..=len]).expect("digits and one NUL")
}

/// The socket inode a descriptor's link names (`socket:[N]`).
fn socket_inode(link: &[u8]) -> Option<u32> {
    number(link.strip_prefix(b"socket:[")?.strip_suffix(b"]")?)
}

/// `name` under `at`, opened without following a link and without waiting
/// (`O_NONBLOCK`: a FIFO in its place opens at once), and read for at most
/// `max` bytes only if it is a regular file.
fn read_at(at: RawFd, name: &CStr, max: usize) -> Option<Vec<u8>> {
    // SAFETY: a valid descriptor and a NUL-terminated name.
    let fd = unsafe {
        libc::openat(
            at,
            name.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return None;
    }
    // SAFETY: a descriptor we just opened and own.
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    // SAFETY: an all-zero stat is valid, and fstat fills it.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: a valid descriptor and a stat to fill.
    if unsafe { libc::fstat(fd.as_raw_fd(), &mut st) } != 0
        || st.st_mode & libc::S_IFMT != libc::S_IFREG
    {
        return None;
    }
    let mut buf = vec![0u8; max];
    // SAFETY: a writable buffer of `max` bytes.
    let n = unsafe { libc::read(fd.as_raw_fd(), buf.as_mut_ptr() as *mut libc::c_void, max) };
    if n < 0 {
        return None;
    }
    buf.truncate(n as usize);
    Some(buf)
}

enum Visit {
    Done,
    /// Past a limit: the walk stops here.
    Cut,
}

/// `/proc`'s file system (`PROC_SUPER_MAGIC`).
const PROC_SUPER_MAGIC: i64 = 0x9fa0;

/// `path` opened as a folder, and only if it is the proc file system: a
/// `/proc` someone mounted something else on is not walked.
fn open_proc(path: &CStr) -> Option<Dir> {
    let dir = Dir::open_at(libc::AT_FDCWD, path)?;
    // SAFETY: an all-zero statfs is valid, and fstatfs fills it.
    let mut fs: libc::statfs = unsafe { std::mem::zeroed() };
    // SAFETY: the folder's live descriptor and a statfs to fill.
    if unsafe { libc::fstatfs(dir.fd(), &mut fs) } != 0 || fs.f_type as i64 != PROC_SUPER_MAGIC {
        return None;
    }
    Some(dir)
}

/// What every process of one walk is looked at with.
struct Walk<'a> {
    proc_fd: RawFd,
    uid: u32,
    wanted: &'a HashSet<u32>,
    limits: Limits,
    started: Instant,
}

/// One process: if it runs as the walk's user, each descriptor's link
/// read, and its name read once a wanted socket is found among them.
fn visit(
    w: &Walk<'_>,
    pid: u32,
    found: &mut HashMap<u32, (u32, String)>,
    stats: &mut WalkStats,
) -> Visit {
    let (proc_fd, uid, wanted, limits, started) = (w.proc_fd, w.uid, w.wanted, w.limits, w.started);
    let mut name = [0u8; 12];
    let name = decimal(pid, &mut name);
    // SAFETY: the open /proc folder and a NUL-terminated name.
    let raw = unsafe {
        libc::openat(
            proc_fd,
            name.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if raw < 0 {
        return Visit::Done;
    }
    // SAFETY: a descriptor we just opened and own. It holds this process:
    // a pid reused after it ends is another folder.
    let pid_fd = unsafe { OwnedFd::from_raw_fd(raw) };
    // SAFETY: an all-zero stat is valid, and fstat fills it.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: a valid descriptor and a stat to fill.
    if unsafe { libc::fstat(pid_fd.as_raw_fd(), &mut st) } != 0 {
        return Visit::Done;
    }
    if st.st_uid != uid {
        // Another user's: passed over unread, against no bound but time.
        stats.others += 1;
        return Visit::Done;
    }
    stats.processes += 1;
    if stats.processes > limits.max_processes {
        return Visit::Cut;
    }
    let Some(mut fds) = Dir::open_at(pid_fd.as_raw_fd(), c"fd") else {
        return Visit::Done;
    };
    let mut comm: Option<String> = None;
    let mut link = [0u8; 64];
    let mut entry = [0u8; 12];
    let mut here = 0usize;
    while let Some(fd) = fds.next_number() {
        here += 1;
        if here > limits.max_fds {
            // Past its own budget: this process is passed over, the walk
            // goes on. A connection of its counts with the remainder.
            stats.heavy += 1;
            return Visit::Done;
        }
        stats.entries += 1;
        if stats.entries % 64 == 0 && started.elapsed() > limits.deadline {
            return Visit::Cut;
        }
        // SAFETY: the open fd folder, a NUL-terminated name, a buffer of
        // its length. The link is read, never followed.
        let n = unsafe {
            libc::readlinkat(
                fds.fd(),
                decimal(fd, &mut entry).as_ptr(),
                link.as_mut_ptr() as *mut libc::c_char,
                link.len(),
            )
        };
        if n <= 0 {
            continue;
        }
        let Some(inode) = socket_inode(&link[..n as usize]) else {
            continue;
        };
        if !wanted.contains(&inode) || found.contains_key(&inode) {
            continue;
        }
        if comm.is_none() {
            comm = read_at(pid_fd.as_raw_fd(), c"comm", 64)
                .and_then(|raw| crate::sockets::program_name(&raw));
        }
        let Some(program) = comm.clone() else {
            // A process with no readable name names nothing.
            return Visit::Done;
        };
        found.insert(inode, (pid, program));
        if found.len() == wanted.len() {
            return Visit::Done;
        }
    }
    Visit::Done
}

/// How a walk ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Walked {
    /// Every connection found, or every process looked at.
    Whole,
    /// The processes known lately looked at, and the rest not yet.
    Pending,
    /// Stopped at a limit.
    Cut,
}

/// Look for `wanted` among this user's processes, those that owned
/// connections lately first, and then, when `whole_due`, every other.
fn walk(
    uid: u32,
    wanted: &HashSet<u32>,
    found: &mut HashMap<u32, (u32, String)>,
    recent: &VecDeque<u32>,
    limits: Limits,
    whole_due: bool,
    stats: &mut WalkStats,
) -> Walked {
    let started = Instant::now();
    let finish = |stats: &mut WalkStats, walked: Walked| {
        stats.elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
        walked
    };
    let Some(mut proc) = open_proc(c"/proc") else {
        return finish(stats, Walked::Cut);
    };
    let w = Walk {
        proc_fd: proc.fd(),
        uid,
        wanted,
        limits,
        started,
    };
    let mut seen = HashSet::new();
    for &pid in recent {
        seen.insert(pid);
        if let Visit::Cut = visit(&w, pid, found, stats) {
            return finish(stats, Walked::Cut);
        }
        if found.len() == wanted.len() {
            return finish(stats, Walked::Whole);
        }
    }
    if !whole_due {
        return finish(stats, Walked::Pending);
    }
    stats.whole = true;
    while let Some(pid) = proc.next_number() {
        if seen.contains(&pid) {
            continue;
        }
        if let Visit::Cut = visit(&w, pid, found, stats) {
            return finish(stats, Walked::Cut);
        }
        if found.len() == wanted.len() {
            return finish(stats, Walked::Whole);
        }
        if started.elapsed() > limits.deadline {
            return finish(stats, Walked::Cut);
        }
    }
    finish(stats, Walked::Whole)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_whole_netlink_address_names_its_sender() {
        // SAFETY: an all-zero sockaddr_nl is valid.
        let mut from: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of::<libc::sockaddr_nl>() as libc::socklen_t;
        assert_eq!(sender(&from, size), u32::MAX, "no family: not the kernel");
        from.nl_family = libc::AF_NETLINK as libc::sa_family_t;
        assert_eq!(sender(&from, size), 0, "the kernel");
        assert_eq!(sender(&from, 0), u32::MAX, "an address never filled");
        assert_eq!(sender(&from, size - 1), u32::MAX, "a short one");
        from.nl_pid = 4242;
        assert_eq!(
            sender(&from, size),
            4242,
            "another sender, skipped by the caller"
        );
    }
    use std::os::fd::AsFd;

    #[test]
    fn names_and_links_are_read_strictly() {
        assert_eq!(socket_inode(b"socket:[123456]"), Some(123456));
        for not in [
            &b"socket:[]"[..],
            b"socket:[12a]",
            b"pipe:[123]",
            b"/dev/null",
            b"socket:[99999999999]",
        ] {
            assert_eq!(socket_inode(not), None, "{not:?}");
        }
        let mut buf = [0u8; 12];
        assert_eq!(decimal(0, &mut buf).to_bytes(), b"0");
        assert_eq!(decimal(u32::MAX, &mut buf).to_bytes(), b"4294967295");
        assert_eq!(number(b"self"), None);
        assert_eq!(number(b"0042"), Some(42));
    }

    /// The kernel answers this user's own table without privilege, and the
    /// walk finds this test's own connection and names it.
    #[test]
    fn this_processs_own_connection_is_found_and_named() {
        use std::io::{Read, Write};
        // To this computer's own address on its network, not loopback: a
        // loopback connection is never kept. The address the kernel would
        // send from, asked of a datagram socket that sends nothing.
        let probe = std::net::UdpSocket::bind("0.0.0.0:0").unwrap();
        let Ok(()) = probe.connect("192.0.2.1:9") else {
            eprintln!("no route: nothing to connect to but loopback");
            return;
        };
        let own = probe.local_addr().unwrap().ip();
        let listener = std::net::TcpListener::bind((own, 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let mut client = std::net::TcpStream::connect(addr).unwrap();
        let (mut server, _) = listener.accept().unwrap();
        client.write_all(&[7u8; 10_000]).unwrap();
        let mut got = vec![0u8; 10_000];
        server.read_exact(&mut got).unwrap();
        // The client's own inode, asked of its descriptor.
        let inode = {
            // SAFETY: an all-zero stat is valid, and fstat fills it.
            let mut st: libc::stat = unsafe { std::mem::zeroed() };
            // SAFETY: the live stream's descriptor and a stat to fill.
            assert_eq!(unsafe { libc::fstat(client.as_raw_fd(), &mut st) }, 0);
            st.st_ino as u32
        };
        // Both ways of asking find it, as the same row.
        let soon = Instant::now() + DUMP_DEADLINE;
        let (by_family, _) = by_family_live(sockdiag::MAX_SOCKETS, soon).unwrap();
        let (rows, cut) = one_pass(sockdiag::MAX_SOCKETS, soon)
            .unwrap()
            .expect("this kernel answers the one-pass dump");
        assert!(!cut);
        let i = rows
            .iter()
            .position(|r| r.inode == inode)
            .expect("this test's connection is in the table");
        let j = by_family
            .iter()
            .position(|r| r.inode == inode)
            .expect("and in the table asked a family at a time");
        assert_eq!(
            (rows[i].cookie, rows[i].uid, rows[i].state),
            (by_family[j].cookie, by_family[j].uid, by_family[j].state)
        );
        // Not loopback, so a module counts it, and timed by the kernel.
        assert!(!rows[i].loopback);
        let info = rows[i].info.expect("tcp_info");
        assert!(info.bytes_acked >= Some(10_000), "{info:?}");
        assert!(info.rtt_us.is_some(), "{info:?}");
        let mut owners = Owners::default();
        let (names, stats) = owners.name(&rows);
        let me = crate::sockets::program_name(&std::fs::read("/proc/self/comm").unwrap()).unwrap();
        assert_eq!(names[i], Owner::Program(me), "{stats:?}");
        assert!(stats.complete && stats.found >= 1, "{stats:?}");
        // Named once: the same table again walks nothing.
        let (again, next) = owners.name(&rows);
        assert_eq!(again[i], names[i]);
        assert!(next.skipped && next.wanted == 0, "{next:?}");
        // Between whole walks only the processes known lately are looked
        // at: with none known, it waits for the next whole walk.
        let wanted: HashSet<u32> = [inode].into();
        let mut found = HashMap::new();
        let mut stats = WalkStats::default();
        let none = VecDeque::new();
        let limits = Limits::default();
        let waits = walk(
            rows[i].uid,
            &wanted,
            &mut found,
            &none,
            limits,
            false,
            &mut stats,
        );
        assert_eq!(
            (waits, found.len(), stats.whole),
            (Walked::Pending, 0, false)
        );
        let whole = walk(
            rows[i].uid,
            &wanted,
            &mut found,
            &none,
            limits,
            true,
            &mut stats,
        );
        assert_eq!((whole, found.len(), stats.whole), (Walked::Whole, 1, true));
        // And a limit cuts it short: no process of this user's at all.
        let tight = Limits {
            max_processes: 0,
            ..limits
        };
        let mut found = HashMap::new();
        let mut stats = WalkStats::default();
        let cut = walk(
            rows[i].uid,
            &wanted,
            &mut found,
            &none,
            tight,
            true,
            &mut stats,
        );
        assert_eq!(cut, Walked::Cut, "{stats:?}");
        drop((client, server));
    }

    /// The processes in `/proc` by whether they run as `uid`.
    fn processes(uid: u32) -> (usize, usize) {
        let (mut mine, mut others) = (0, 0);
        for e in std::fs::read_dir("/proc").unwrap().flatten() {
            if e.file_name()
                .to_str()
                .and_then(|n| number(n.as_bytes()))
                .is_none()
            {
                continue;
            }
            match e.metadata() {
                Ok(m) if std::os::unix::fs::MetadataExt::uid(&m) == uid => mine += 1,
                Ok(_) => others += 1,
                Err(_) => {}
            }
        }
        (mine, others)
    }

    /// A listening socket of this process's, and its inode.
    fn own_socket() -> (std::net::TcpListener, u32) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        // SAFETY: an all-zero stat is valid, and fstat fills it.
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: the live listener's descriptor and a stat to fill.
        assert_eq!(unsafe { libc::fstat(listener.as_raw_fd(), &mut st) }, 0);
        (listener, st.st_ino as u32)
    }

    /// Only this user's processes count against the walk's bound: another
    /// user holding many processes cannot keep it from this user's.
    #[test]
    fn other_users_processes_do_not_use_up_the_walk() {
        // SAFETY: getuid cannot fail.
        let uid = unsafe { libc::getuid() };
        let (_listener, inode) = own_socket();
        let (mine, others) = processes(uid);
        let limits = Limits {
            max_processes: mine + 32,
            ..Limits::default()
        };
        let wanted: HashSet<u32> = [inode].into();
        let mut found = HashMap::new();
        let mut stats = WalkStats::default();
        let walked = walk(
            uid,
            &wanted,
            &mut found,
            &VecDeque::new(),
            limits,
            true,
            &mut stats,
        );
        assert_eq!(
            (walked, found.len()),
            (Walked::Whole, 1),
            "{mine} of this user's processes and {others} of others', a bound of {}: {stats:?}",
            limits.max_processes
        );
    }

    /// A process with more descriptors than its budget is passed over, and
    /// the walk goes on to the next: here this test's own process, holding
    /// 2,000 descriptors and the socket past them, and a child of it that
    /// holds the same socket among a few.
    #[test]
    fn a_process_past_its_descriptor_budget_is_passed_over_not_the_walk() {
        // SAFETY: getuid cannot fail.
        let uid = unsafe { libc::getuid() };
        let null = std::fs::File::open("/dev/null").unwrap();
        let held: Vec<OwnedFd> = (0..2000)
            .map(|_| null.as_fd().try_clone_to_owned().unwrap())
            .collect();
        let (listener, inode) = own_socket();
        // The socket moves past every held copy: tests running beside this
        // one close descriptors, and a low number would be read within
        // this process's budget. The copy F_DUPFD makes is not closed when
        // the child starts, so the child keeps the socket.
        let top = held.iter().map(|f| f.as_raw_fd()).max().unwrap();
        // SAFETY: the listener's live descriptor, copied to the lowest free
        // number above `top`.
        let moved = unsafe { libc::fcntl(listener.as_raw_fd(), libc::F_DUPFD, top + 1) };
        assert!(moved > top);
        // SAFETY: a descriptor F_DUPFD just made, owned here alone.
        let moved = unsafe { OwnedFd::from_raw_fd(moved) };
        drop(listener);
        let mut child = std::process::Command::new("sleep")
            .arg("20")
            .spawn()
            .unwrap();
        // SAFETY: as above, closed again for anything else this process starts.
        unsafe { libc::fcntl(moved.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) };
        std::thread::sleep(Duration::from_millis(200));
        let limits = Limits {
            max_fds: 1000,
            ..Limits::default()
        };
        let wanted: HashSet<u32> = [inode].into();
        let mut found = HashMap::new();
        let mut stats = WalkStats::default();
        let recent: VecDeque<u32> = [std::process::id(), child.id()].into();
        let walked = walk(uid, &wanted, &mut found, &recent, limits, true, &mut stats);
        let _ = child.kill();
        let _ = child.wait();
        drop((held, moved));
        assert_eq!(walked, Walked::Whole, "{stats:?}");
        assert_eq!(
            found.get(&inode).map(|f| f.1.as_str()),
            Some("sleep"),
            "{stats:?}"
        );
    }

    /// A `comm` that is a FIFO (a namespace someone built) is opened
    /// without waiting for a writer: the read never blocks the thread.
    #[test]
    fn a_fifo_in_the_way_never_blocks_the_read() {
        let dir = tempfile::tempdir().unwrap();
        let fifo =
            std::ffi::CString::new(dir.path().join("comm").as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: a NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        let folder = std::fs::File::open(dir.path()).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let at = folder.as_raw_fd();
        std::thread::spawn(move || {
            let _ = tx.send(read_at(at, c"comm", 64));
        });
        let got = rx.recv_timeout(Duration::from_secs(2));
        assert!(got.is_ok(), "read_at blocked on a FIFO");
        drop(folder);
    }

    /// A walk cut short waits longer after each in a row, at most 16
    /// minutes.
    #[test]
    fn walks_cut_in_a_row_back_off() {
        let secs: Vec<u64> = (1..=8).map(|n| retry_delay(n).as_secs()).collect();
        assert_eq!(secs, [30, 60, 120, 240, 480, 960, 960, 960]);
        assert_eq!(retry_delay(0), RETRY_AFTER);
    }

    /// Only the proc file system is walked.
    #[test]
    fn only_the_proc_file_system_is_walked() {
        assert!(open_proc(c"/proc").is_some());
        let dir = tempfile::tempdir().unwrap();
        let path = std::ffi::CString::new(dir.path().as_os_str().as_encoded_bytes()).unwrap();
        assert!(open_proc(&path).is_none(), "a folder that is not /proc");
    }

    /// A kernel-shaped answer, and the end of the dump.
    fn answer(seq: u32, cookies: std::ops::Range<u64>) -> Vec<u8> {
        let peer = [198, 51, 100, 7, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        let mut out = Vec::new();
        for c in cookies {
            let row = Row {
                cookie: c,
                inode: c as u32,
                uid: 1000,
                state: 1,
                loopback: false,
                info: Some(Default::default()),
            };
            out.extend(sockdiag::diag_message(
                seq,
                &row,
                peer,
                sockdiag::AF_INET,
                232,
            ));
        }
        out
    }

    /// Datagrams handed to `read_dump` one by one, each from `from`.
    fn feed(datagrams: Vec<(Vec<u8>, u32)>) -> impl FnMut(&mut [u8]) -> io::Result<(usize, u32)> {
        let mut left = std::collections::VecDeque::from(datagrams);
        move |buf: &mut [u8]| match left.pop_front() {
            Some((d, from)) => {
                buf[..d.len()].copy_from_slice(&d);
                Ok((d.len(), from))
            }
            None => Err(io::Error::new(io::ErrorKind::WouldBlock, "nothing more")),
        }
    }

    /// Only the kernel's datagrams are read: one from another port, even
    /// shaped as an answer, is passed over.
    #[test]
    fn a_datagram_not_from_the_kernel_is_passed_over() {
        let mut buf = vec![0u8; DUMP_BUF];
        let mut rows = Vec::new();
        let soon = Instant::now() + Duration::from_secs(5);
        let mut recv = feed(vec![
            (answer(1, 100..103), 4242),
            (answer(1, 0..2), 0),
            (sockdiag::done_message(1), 0),
        ]);
        let got = read_dump(&mut recv, 1, &mut buf, &mut rows, 10, soon).unwrap();
        assert_eq!(got, Dumped::Whole);
        assert_eq!(rows.iter().map(|r| r.cookie).collect::<Vec<_>>(), [0, 1]);
    }

    /// The whole dump has a deadline, not only each receive: a kernel that
    /// goes on answering slowly fails the reading.
    #[test]
    fn a_dump_past_its_deadline_fails() {
        let mut buf = vec![0u8; DUMP_BUF];
        let mut rows = Vec::new();
        let deadline = Instant::now() + Duration::from_millis(60);
        let mut n = 0u64;
        let mut slow = |b: &mut [u8]| -> io::Result<(usize, u32)> {
            std::thread::sleep(Duration::from_millis(20));
            n += 1;
            let d = answer(1, n..n + 1);
            b[..d.len()].copy_from_slice(&d);
            Ok((d.len(), 0))
        };
        let started = Instant::now();
        let err = read_dump(&mut slow, 1, &mut buf, &mut rows, 10_000, deadline).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        assert!(started.elapsed() < Duration::from_millis(500));
    }

    /// IPv6 refused before it gave anything is IPv6 switched off, and the
    /// table IPv4's whole; refused after it gave rows, the table is cut.
    #[test]
    fn ipv6_refused_part_way_is_a_cut_table() {
        for (v6_rows, cut) in [(0u64, false), (2, true)] {
            let mut ask = |family: u8, _seq: u32, rows: &mut Vec<Row>| -> io::Result<Dumped> {
                let from = rows.len() as u64;
                if family == sockdiag::AF_INET {
                    rows.extend((0..3).map(|c| Row {
                        cookie: c,
                        ..Row::default()
                    }));
                    return Ok(Dumped::Whole);
                }
                rows.extend((0..v6_rows).map(|c| Row {
                    cookie: from + c,
                    ..Row::default()
                }));
                Ok(Dumped::Refused(Some(-libc::ENOENT)))
            };
            let (rows, was_cut) = by_family(&mut ask).unwrap();
            assert_eq!((rows.len() as u64, was_cut), (3 + v6_rows, cut));
        }
    }

    /// What one reading costs on this machine, run by hand
    /// (`--ignored --nocapture`), as the agent reads: the dump, the
    /// connections a module counts, a first walk that names them all, and
    /// readings after it, each naming only what is new. `HOPSENSE_READS`
    /// sets how many (5), a second apart.
    #[test]
    #[ignore = "a measurement of this machine, run by hand"]
    fn what_a_reading_costs_here() {
        let reads: usize = std::env::var("HOPSENSE_READS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(5);
        let mut owners = Owners::default();
        for i in 0..reads {
            let t0 = Instant::now();
            let (mut rows, cut) = tcp_table(sockdiag::MAX_SOCKETS).unwrap();
            let dump = t0.elapsed();
            let all = rows.len();
            rows.retain(|r| !r.loopback && r.info.is_some());
            let (_, walk) = owners.name(&rows);
            println!(
                "read {i}: rows {all} (counted {}, cut {cut}); dump {:.2} ms; walk {walk:?}",
                rows.len(),
                dump.as_secs_f64() * 1000.0,
            );
            std::thread::sleep(Duration::from_secs(1));
        }
    }
}
