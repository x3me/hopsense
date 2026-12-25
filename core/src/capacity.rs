//! The capacity module's engine (a measurement module, 2026-12-09): TCP
//! throughput to Cloudflare's speed endpoint, up or down, over one
//! connection or several at once. Run once with one connection and once
//! with several, a ceiling per connection shows as the gap between the two
//! figures (on a real probe: about 70 Mbps on one connection from 0.14 %
//! retransmission, about 280 Mbps over four).
//!
//! Destination: `speed.cloudflare.com` (`/__up`, `/__down?bytes=N`), the
//! content check's, declared in `EGRESS.md`. The upload is zeros and the
//! download is discarded.
//!
//! What is timed, as the content check times it (`content.rs`,
//! `design/speed-check.md`): the data only. Every connection is
//! opened (lookup, TCP, TLS) before any of them sends, and the window runs
//! from the moment all are open and released to the last completed
//! transfer's answer.
//! Each connection is kept alive and carries the run in requests, each a
//! valid HTTP request with a declared length: a megabyte first, then about
//! a second of what that connection last showed ([`next_transfer`]: never
//! below [`MIN_TRANSFER`], never above the direction's chunk, never beyond
//! what is left of its share), until the run's `seconds` have passed, its
//! share is spent, it is stopped or something fails. The run's end and a
//! stop are asked about between every write and read inside a transfer
//! ([`Progress`]), and cut the transfer off there, so a stop lands within
//! a piece of a transfer and a run on a slow line ends on time. Only
//! completed requests count in the figure: an upload counts once the server
//! has answered it, so a request cut off mid-way never inflates it. All the
//! bytes over the one window cannot exceed the line; a figure wrong in the
//! flattering direction is not a result.
//!
//! **No round trip idles a connection** (decided 2026-12-10). A request waits
//! for its answer before the next is sent, so each transfer left the line
//! idle for about a round trip: with 8 MB requests, 7 % at a gigabit. An
//! upload request may now carry [`CAPACITY_UP_CHUNK`] (about a second at a
//! gigabit; one upload of 200 MB was answered from three probes by hand), so
//! the round trip is a few thousandths of it. A download keeps the content
//! check's 8 MB request ([`CAPACITY_DOWN_CHUNK`], the endpoint's per-address
//! quota refuses the largest request first) and asks [`DOWN_DEPTH`] requests
//! ahead instead (HTTP/1.1 pipelining, which the endpoint answers in order:
//! checked by hand on 2026-12-10), so the next body follows the last with
//! nothing between.
//!
//! **Several connections end on a common clock** (2026-12-10). The window
//! of a run on several connections ran to the last answer any of them
//! read, while the others' transfers in flight then were not counted:
//! the figure read about 3–7 % low. When the run's time is up, each of the
//! other connections now counts what its transfer in flight had delivered
//! when it stopped, and the window runs to the last of those: a download's
//! body bytes read, an upload's bytes written less those the server's end
//! has not acknowledged (Linux's `SIOCOUTQ`; none counted where the kernel
//! does not say). Each is what had crossed by the window's end, never
//! more.
//!
//! **One connection too** (2026-12-10, a probe's first 1 GB run). One
//! connection kept its window to its last answer, which held while
//! requests were 8 MB. With an upload request of up to
//! [`CAPACITY_UP_CHUNK`] sized from the last transfer, a line whose first
//! megabytes go fast into the buffers and whose loss then holds it far
//! lower asks for more than it can carry in the time: that probe's part
//! answered one 15 MB request in 0.2 s, the next was cut off, and the
//! figure read 497 Mbit/s on a line one connection holds near 70. One
//! connection now counts its transfer in flight the same way, its window
//! runs to the time, and the kernel's counters are read then.
//!
//! **The share is a bound on the wire** (2026-12-10). Every byte the
//! connection read or wrote is counted at the socket, its TLS handshake
//! and record framing included (`wire_bytes`, what the day's budget is
//! charged), and a request is asked only when the most it can put on the
//! wire ([`projected`]: its head, its data, its answer's head and body at
//! their bounds, and framing at one byte in 32) still fits in the
//! connection's share beside everything asked before it. A download cut
//! off still has bytes on their way, which nobody reads: they are counted
//! as the most its requests could still bring, and no more than the
//! connection's receive buffer holds. So a part never puts more on the wire
//! than the allowance it was charged, and a day never ends past
//! `daily_mb`.
//!
//! **A download's out-of-order share** (2026-12-11, [`ooo_pct`]). The
//! resends of a download are the server's and invisible here, so on Linux
//! a download part says instead what share of the data segments its first
//! connection received arrived out of order: a signal to compare sites and
//! hours by, never a loss rate.
//!
//! A run that failed, was stopped or completed nothing has its bytes and no
//! figure: neither the rate nor the kernel's counters.
//!
//! The clock handed in is read by the run's coordinating thread only; each
//! connection's thread tells it when a transfer starts and ends. A
//! connection sizes its next transfer on the monotonic clock, which times
//! nothing that is reported. The coordinator's waits go through [`Waits`]
//! and the connections' clock is handed in beside it, so the tests run the
//! engine on a virtual clock their fake lines advance (2026-12-11: fake
//! lines that slept in real time read 6–8 % low on a loaded release
//! runner); a run here waits and reads the time exactly as before.

use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Barrier, mpsc};
use std::time::{Duration, Instant};

use crate::content::{self, CLOUDFLARE_DOWN, CLOUDFLARE_UP, Failure, HttpStatus, READ_CHUNK};
use crate::platform::tcpstats::{TcpStats, receive_buffer, tcp_stats, unacked};
use crate::wire::Direction;

/// The most bytes in one upload request: about a second at a gigabit, so
/// the round trip a request waits for its answer is a few thousandths of
/// it. The endpoint answered single uploads of 200 MB from three probes.
pub const CAPACITY_UP_CHUNK: u64 = 125_000_000;
/// The most bytes in one download request: the content check's own cap,
/// under the endpoint's per-address quota on a single request
/// (`content::CONTENT_DOWN_STREAM_CAP`).
pub const CAPACITY_DOWN_CHUNK: u64 = 8_000_000;
/// Download requests a connection keeps asked before the answer it reads,
/// so the next body follows the last with no round trip between.
pub const DOWN_DEPTH: usize = 2;
/// A connection's first request, before it has shown a rate.
pub const FIRST_TRANSFER: u64 = 1_000_000;
/// The fewest bytes in a request after the first, however slow the line.
pub const MIN_TRANSFER: u64 = 256 * 1024;
/// The fewest bytes worth asking for at the end of a share.
const MIN_ASK: u64 = 64 * 1024;
/// How long a request after the first aims to take.
const TRANSFER_TARGET: Duration = Duration::from_secs(1);
/// Bytes written at a time, the run's end and a stop asked about before
/// each: 50 ms at 10 Mbps.
const WRITE_PIECE: usize = 64 * 1024;
/// How long opening a connection may take (connect and handshake), and
/// then how long one read or write may wait before the connection counts
/// as stalled.
const IDLE_TIMEOUT: Duration = Duration::from_secs(10);
/// The longest a run lasts whatever its plan says (the configuration's
/// own bound is 30 s).
const MAX_SECONDS: Duration = Duration::from_secs(300);
/// The most of an answer's head that is read before it is refused (the
/// endpoint's are about 1.2 kB).
const MAX_HEAD_BYTES: usize = 16 * 1024;
/// The longest request head this module writes.
const REQUEST_HEAD_MAX: u64 = 512;
/// The most an upload's answer may carry in its body (the endpoint's
/// carries none): more is refused.
const UP_ANSWER_BODY_MAX: u64 = 4096;

/// One run: which way, over how many connections at once, for how long,
/// and the most bytes it may put on the wire in all (each connection an
/// equal share).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CapacityPlan {
    pub direction: Direction,
    pub streams: u8,
    pub seconds: f64,
    pub max_bytes: u64,
}

/// What one run measured. `seconds` is the window the bytes crossed in,
/// the transfers' release to the last completion, or to the time when it
/// ran out with a transfer in flight, and `mbps` the bytes over it; `bytes`
/// counts completed transfers and what the transfers in flight had
/// delivered when the time was up, also when the run failed; `wire_bytes` every byte on the
/// connections' sockets, TLS included, with what cut-off downloads could
/// still bring: never more than the plan's `max_bytes`. `rtt_ms` and
/// `retrans_pct` are the first connection's kernel figures at its last
/// answered upload (Linux only), and `ooo_pct` its share of the data
/// segments it received that arrived out of order, on a download
/// ([`ooo_pct`], Linux 5.4 and later). A failed or stopped run, or one in
/// which nothing completed (`Failure::Timeout`), has a `failure` and no
/// `mbps`, `rtt_ms`, `retrans_pct` or `ooo_pct`.
#[derive(Clone, Debug, PartialEq)]
pub struct CapacityResult {
    pub direction: Direction,
    pub streams: u8,
    pub seconds: f64,
    pub mbps: Option<f64>,
    pub bytes: u64,
    pub wire_bytes: u64,
    pub retrans_pct: Option<f64>,
    pub rtt_ms: Option<f64>,
    pub ooo_pct: Option<f64>,
    pub failure: Option<Failure>,
}

/// One open connection. A transfer asks [`Progress::go_on`] before every
/// write and read, returning its error as soon as it is one, and tells
/// [`Progress::moved`] every byte of data (an upload's body written, a
/// download's body read).
pub trait CapacityStream: Send {
    /// Writes one request for `n` bytes: a `POST` of `n` zero bytes, whole,
    /// or a `GET` of `n`. Its answer is read by [`CapacityStream::answer`],
    /// answers in the order the requests were written.
    fn ask(&mut self, direction: Direction, n: u64, p: &mut Progress) -> io::Result<()>;
    /// Reads the oldest unread answer to its end, a request of `n` bytes:
    /// a download's body, refused when it declares more than `n`, or an
    /// upload's, at most [`UP_ANSWER_BODY_MAX`]. Returns the data it
    /// carried: a download's body length, nothing for an upload.
    fn answer(&mut self, direction: Direction, n: u64, p: &mut Progress) -> io::Result<u64>;
    /// Every byte the connection has written and read on its socket so
    /// far, its TLS handshake and framing included.
    fn wire(&self) -> u64;
    /// The kernel's counters for the connection, where it gives them.
    fn stats(&self) -> Option<TcpStats>;
    /// Bytes written that the other end has not yet acknowledged, where
    /// the kernel says.
    fn unacked(&self) -> Option<u64>;
    /// The most that can be on its way to this end unread: its receive
    /// buffer, where the kernel says.
    fn receive_buffer(&self) -> Option<u64>;
}

/// Opens one connection, completely set up, before it carries anything.
pub trait CapacityOpen: Send + Sync {
    fn open(&self) -> io::Result<Box<dyn CapacityStream>>;
}

/// A transfer's view of its run: whether to go on, the bytes of HTTP it
/// has written or read, and the data among them.
pub struct Progress<'a> {
    stop: &'a AtomicBool,
    halt: &'a AtomicBool,
    wire: u64,
    data: u64,
}

impl<'a> Progress<'a> {
    pub(crate) fn new(stop: &'a AtomicBool, halt: &'a AtomicBool) -> Progress<'a> {
        Progress {
            stop,
            halt,
            wire: 0,
            data: 0,
        }
    }

    /// An error once the run is stopped, over, or failed elsewhere: the
    /// transfer ends there and its connection is dropped.
    pub fn go_on(&self) -> io::Result<()> {
        if self.stop.load(Ordering::Relaxed) || self.halt.load(Ordering::Relaxed) {
            return Err(io::Error::other(Halted));
        }
        Ok(())
    }

    /// `n` more bytes of HTTP written or read.
    pub fn carried(&mut self, n: u64) {
        self.wire += n;
    }

    /// `n` more bytes of data: an upload's body written, a download's read.
    pub fn moved(&mut self, n: u64) {
        self.data += n;
    }

    /// The bytes of HTTP written or read so far.
    pub fn wire(&self) -> u64 {
        self.wire
    }

    /// The data written or read so far.
    pub fn data(&self) -> u64 {
        self.data
    }
}

/// The error a transfer cut off by [`Progress::go_on`] ends with.
#[derive(Debug)]
struct Halted;

impl std::fmt::Display for Halted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the run ended")
    }
}

impl std::error::Error for Halted {}

fn halted(e: &io::Error) -> bool {
    e.get_ref().is_some_and(|i| i.is::<Halted>())
}

/// About [`TRANSFER_TARGET`] at the rate the last transfer, `n` bytes in
/// `took`, showed; within [`MIN_TRANSFER`] and `chunk`.
fn next_transfer(n: u64, took: Duration, chunk: u64) -> u64 {
    let secs = took.as_secs_f64();
    if secs <= 0.0 {
        return chunk;
    }
    // `as u64` saturates at the top.
    let want = (n as f64 / secs * TRANSFER_TARGET.as_secs_f64()) as u64;
    want.clamp(MIN_TRANSFER.min(chunk), chunk)
}

/// The most bytes the answer to a request can bring besides a download's
/// data: its head, and an upload's body, at their bounds.
fn answer_bound(direction: Direction) -> u64 {
    MAX_HEAD_BYTES as u64
        + match direction {
            Direction::Up => UP_ANSWER_BODY_MAX,
            Direction::Down => 0,
        }
}

/// TLS's framing over `plain` bytes, with room to spare: a record's header
/// and tag are at most 29 bytes, so one byte in 32 holds for records of
/// about a kilobyte and more (ours are 16 kB), and 2 kB covers the short
/// records at the ends of each write.
fn framing(plain: u64) -> u64 {
    plain / 32 + 2048
}

/// The most a request of `n` bytes can put on the wire, both ways: its
/// head and data, its answer at [`answer_bound`], and their framing.
pub(crate) fn projected(direction: Direction, n: u64) -> u64 {
    let plain = REQUEST_HEAD_MAX + n + answer_bound(direction);
    plain + framing(plain)
}

/// The largest request whose [`projected`] bytes fit in `room`: 0 when
/// none does.
pub(crate) fn fitting(direction: Direction, room: u64) -> u64 {
    let fixed = projected(direction, 0);
    if room <= fixed + 1 {
        return 0;
    }
    // projected(n) ≤ n + n/32 + 1 + fixed, so this fits; the loop takes
    // back what rounding gave.
    let mut n = (room - fixed - 1) / 33 * 32;
    while n > 0 && projected(direction, n) > room {
        n -= 1;
    }
    n
}

/// What a connection's thread tells the coordinator, which timestamps it.
enum Note {
    Moved(u64),
    /// What a transfer in flight had delivered when the time was up, on a
    /// run of several connections.
    Partial(u64),
    Failed(Failure),
    Stopped,
}

/// Where the connections wait for each other and for the run's clock.
struct Gate {
    opened: Barrier,
    go: Barrier,
}

/// A connection's thread at its end: the bytes its completed transfers
/// moved, every byte it put on the wire with what may still arrive, and
/// (the first connection's) the kernel's counters at its last answer.
#[derive(Default)]
struct Ended {
    bytes: u64,
    wire: u64,
    stats: Option<TcpStats>,
}

/// How the transfers are sized and asked: the agent's constants, and in
/// tests the way it was before, measured beside them.
#[derive(Clone, Copy, Debug)]
struct Tuning {
    up_chunk: u64,
    down_chunk: u64,
    down_depth: usize,
    /// Count on several connections what the transfers in flight had
    /// delivered when the time was up.
    partials: bool,
}

const TUNING: Tuning = Tuning {
    up_chunk: CAPACITY_UP_CHUNK,
    down_chunk: CAPACITY_DOWN_CHUNK,
    down_depth: DOWN_DEPTH,
    partials: true,
};

/// How the run's coordinator reads the time and waits for its
/// connections' notes: the clock handed in and the channel's own timed
/// receive, or in tests a virtual clock.
trait Waits {
    fn now(&self) -> Instant;
    /// The next note, waiting at most until `deadline` when there is one.
    fn next(
        &self,
        rx: &mpsc::Receiver<Note>,
        deadline: Option<Instant>,
    ) -> Result<Note, mpsc::RecvTimeoutError>;
}

/// The run's real time: the clock handed in.
struct Wall<'a>(&'a dyn Fn() -> Instant);

impl Waits for Wall<'_> {
    fn now(&self) -> Instant {
        (self.0)()
    }

    fn next(
        &self,
        rx: &mpsc::Receiver<Note>,
        deadline: Option<Instant>,
    ) -> Result<Note, mpsc::RecvTimeoutError> {
        match deadline {
            Some(d) => rx.recv_timeout(d.saturating_duration_since(self.now())),
            None => rx.recv().map_err(|_| mpsc::RecvTimeoutError::Disconnected),
        }
    }
}

/// One run of `plan`: one thread per connection, all opened before any
/// sends. `stop` ends the run at once, cutting off the transfers in flight
/// (the result's failure is then [`Failure::Other`]); `now` is a monotonic
/// clock.
pub fn run_capacity(
    open: &dyn CapacityOpen,
    plan: &CapacityPlan,
    stop: &AtomicBool,
    now: &dyn Fn() -> Instant,
) -> CapacityResult {
    run_tuned(open, plan, stop, &Wall(now), &Instant::now, TUNING)
}

/// A run on the coordinator's `clock`, its connections sizing their
/// transfers on `ticks`.
fn run_tuned(
    open: &dyn CapacityOpen,
    plan: &CapacityPlan,
    stop: &AtomicBool,
    clock: &dyn Waits,
    ticks: &(dyn Fn() -> Instant + Sync),
    tuning: Tuning,
) -> CapacityResult {
    let now = || clock.now();
    let mut result = CapacityResult {
        direction: plan.direction,
        streams: plan.streams,
        seconds: 0.0,
        mbps: None,
        bytes: 0,
        wire_bytes: 0,
        retrans_pct: None,
        rtt_ms: None,
        ooo_pct: None,
        failure: None,
    };
    if stop.load(Ordering::Relaxed) {
        result.failure = Some(Failure::Other);
        return result;
    }
    let n = usize::from(plan.streams.max(1));
    let share = plan.max_bytes / n as u64;
    let in_flight = tuning.partials;
    let halt = AtomicBool::new(false);
    // Every connection and this thread: once when all are open, once to
    // release the transfers.
    let gate = Gate {
        opened: Barrier::new(n + 1),
        go: Barrier::new(n + 1),
    };
    let (tx, rx) = mpsc::channel();
    let mut first: Option<Instant> = None;
    let mut last: Option<Instant> = None;
    let mut stopped = false;
    // Whether any transfer completed: a run in which none did has no
    // figure, whatever its transfers in flight had moved.
    let mut completed = false;
    let ended: Vec<Ended> = std::thread::scope(|s| {
        let threads: Vec<_> = (0..n)
            .map(|i| {
                let tx = tx.clone();
                let (halt, gate) = (&halt, &gate);
                let way = Way {
                    direction: plan.direction,
                    share,
                    // The kernel's counters are the first connection's: an
                    // upload's as its sender, a download's as its receiver
                    // (the server's resends are the server's to count).
                    counted: i == 0,
                    in_flight,
                    tuning,
                };
                s.spawn(move || carry(open, way, stop, halt, gate, ticks, &tx))
            })
            .collect();
        drop(tx);
        // The window opens between the two waits, while every connection
        // is open and none has sent: never after the first byte, so the
        // window is never shorter than the transfers took.
        gate.opened.wait();
        let t = now();
        first = Some(t);
        // A length that is none (negative, NaN, endless) is no time.
        let length = Duration::try_from_secs_f64(plan.seconds)
            .unwrap_or(Duration::ZERO)
            .min(MAX_SECONDS);
        let deadline = Some(t + length);
        gate.go.wait();
        loop {
            let note = clock.next(&rx, deadline.filter(|_| !halt.load(Ordering::Relaxed)));
            match note {
                Ok(Note::Moved(b)) => {
                    result.bytes += b;
                    last = Some(now());
                    completed = true;
                }
                Ok(Note::Partial(b)) => {
                    // Taken by its connection before it said so: what had
                    // crossed by this moment, never more.
                    result.bytes += b;
                    last = Some(now());
                }
                Ok(Note::Failed(f)) => {
                    result.failure.get_or_insert(f);
                }
                Ok(Note::Stopped) => stopped = true,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
            if deadline.is_some_and(|d| now() >= d) {
                halt.store(true, Ordering::Relaxed);
            }
        }
        threads
            .into_iter()
            .map(|t| {
                t.join().unwrap_or_else(|_| {
                    result.failure.get_or_insert(Failure::Other);
                    Ended::default()
                })
            })
            .collect()
    });
    result.wire_bytes = ended.iter().map(|e| e.wire).sum();
    if stopped {
        result.failure.get_or_insert(Failure::Other);
    }
    if !completed {
        // The time ran out before any transfer completed: on a line too
        // slow for the run's first megabyte, say so rather than nothing.
        result.failure.get_or_insert(Failure::Timeout);
    }
    if let (Some(first), Some(last)) = (first, last) {
        result.seconds = last.saturating_duration_since(first).as_secs_f64();
    }
    if result.failure.is_some() {
        return result;
    }
    result.mbps = content::mbps(result.bytes, Duration::from_secs_f64(result.seconds));
    if let Some(first) = ended.first()
        && let Some(stats) = first.stats
    {
        match plan.direction {
            Direction::Up => {
                result.rtt_ms = Some(stats.rtt_ms);
                result.retrans_pct = retrans_pct(&stats, first.bytes);
            }
            // A receiver's smoothed round trip is timed on the few
            // segments it sent, its requests: not the line's.
            Direction::Down => result.ooo_pct = ooo_pct(&stats),
        }
    }
    result
}

/// What one connection carries and how.
#[derive(Clone, Copy)]
struct Way {
    direction: Direction,
    /// The most this connection may put on the wire.
    share: u64,
    /// Read the kernel's counters after each answered transfer.
    counted: bool,
    /// Count the transfer in flight when the time is up (one connection
    /// or several, 2026-12-10, below).
    in_flight: bool,
    tuning: Tuning,
}

/// One connection's thread: open, wait until every connection is open,
/// then carry its share in transfers sized to the line (timed on `ticks`)
/// until told to halt or the share is spent.
fn carry(
    open: &dyn CapacityOpen,
    way: Way,
    stop: &AtomicBool,
    halt: &AtomicBool,
    gate: &Gate,
    ticks: &(dyn Fn() -> Instant + Sync),
    tx: &mpsc::Sender<Note>,
) -> Ended {
    // A panic here would leave the others waiting at the barrier for good.
    let opened = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| open.open()))
        .unwrap_or_else(|_| Err(io::Error::other("opening a connection panicked")));
    if opened.is_err() {
        // Before the barrier, so no other connection starts sending.
        halt.store(true, Ordering::Relaxed);
    }
    gate.opened.wait();
    gate.go.wait();
    let mut ended = Ended::default();
    let mut stream = match opened {
        Ok(s) => s,
        Err(e) => {
            let _ = tx.send(Note::Failed(Failure::of(&e)));
            return ended;
        }
    };
    let direction = way.direction;
    let (chunk, depth) = match direction {
        Direction::Up => (way.tuning.up_chunk, 1),
        Direction::Down => (way.tuning.down_chunk, way.tuning.down_depth.max(1)),
    };
    let mut p = Progress::new(stop, halt);
    // Requests written whose answers are unread, oldest first: the bytes
    // each asked for and when it was written.
    let mut asked: VecDeque<(u64, Instant)> = VecDeque::new();
    let mut size = FIRST_TRANSFER.min(chunk);
    // The data carried when the last answer was read, and when.
    let mut data_done = 0u64;
    let mut answered_at: Option<Instant> = None;
    let outcome: Option<io::Error> = 'run: loop {
        // Keep `depth` requests asked, each only while the most it can put
        // on the wire fits in what the share has left.
        while asked.len() < depth {
            if let Err(e) = p.go_on() {
                break 'run Some(e);
            }
            let committed = stream.wire()
                + asked
                    .iter()
                    .map(|&(n, _)| projected(direction, n))
                    .sum::<u64>();
            let n = fitting(direction, way.share.saturating_sub(committed)).min(size);
            if n < MIN_ASK.min(size) {
                break;
            }
            let at = ticks();
            if let Err(e) = stream.ask(direction, n, &mut p) {
                break 'run Some(e);
            }
            asked.push_back((n, at));
        }
        // Nothing asked: the share is spent.
        let Some(&(n, at)) = asked.front() else {
            break None;
        };
        match stream.answer(direction, n, &mut p) {
            Ok(body) => {
                asked.pop_front();
                // What was asked for is what the share was charged, so a
                // short download cannot keep a connection asking forever.
                let m = match direction {
                    Direction::Up => n,
                    Direction::Down => body,
                };
                ended.bytes += m;
                data_done = p.data();
                let done = ticks();
                // From when this one was asked or the last answer ended,
                // whichever was later: a download asked ahead is timed on
                // its own body.
                let since = answered_at.map_or(at, |a| a.max(at));
                size = next_transfer(m, done.saturating_duration_since(since), chunk);
                answered_at = Some(done);
                let _ = tx.send(Note::Moved(m));
                if way.counted {
                    // After the answer, so every byte asked for was sent.
                    ended.stats = stream.stats();
                }
            }
            Err(e) => break Some(e),
        }
    };
    match outcome {
        // The share is spent and every answer read.
        None => {}
        Some(e) if halted(&e) => {
            if stop.load(Ordering::Relaxed) {
                let _ = tx.send(Note::Stopped);
            } else if way.in_flight {
                // The time is up: what the transfer in flight had
                // delivered by now. A download's body read; an upload's
                // bytes written less those not yet acknowledged, none
                // where the kernel does not say. Said even when nothing
                // was: the window then runs to now, so a figure without
                // the transfer in flight reads low, never high.
                let since = p.data() - data_done;
                let delivered = match direction {
                    Direction::Down => since,
                    Direction::Up => stream.unacked().map_or(0, |u| since.saturating_sub(u)),
                };
                let _ = tx.send(Note::Partial(delivered));
                if way.counted {
                    // The kernel's counters over the whole part, not only
                    // to its last answer.
                    if let Some(stats) = stream.stats() {
                        ended.stats = Some(stats);
                    }
                }
            }
        }
        Some(e) => {
            halt.store(true, Ordering::Relaxed);
            let _ = tx.send(Note::Failed(Failure::of(&e)));
        }
    }
    // What can still arrive for the answers nobody will read: at most what
    // their requests could bring, less what of the oldest was read, and no
    // more than the connection's receive buffer holds.
    let read_of_oldest = match direction {
        Direction::Down => p.data() - data_done,
        Direction::Up => 0,
    };
    let to_come = asked
        .iter()
        .map(|&(n, _)| {
            let plain = answer_bound(direction)
                + match direction {
                    Direction::Down => n,
                    Direction::Up => 0,
                };
            plain + framing(plain)
        })
        .sum::<u64>()
        .saturating_sub(read_of_oldest);
    let late = to_come.min(stream.receive_buffer().unwrap_or(u64::MAX));
    ended.wire = stream.wire() + late;
    ended
}

/// The share of the bytes sent that were sent again, percent: the kernel's
/// own bytes when it counts them (Linux 4.19 and later), else segments sent
/// again at the sending segment size over the bytes this connection
/// completed, an estimate that counts every resent segment as a full one.
/// `None` with nothing sent to compare against.
fn retrans_pct(stats: &TcpStats, bytes: u64) -> Option<f64> {
    // Each a single division of exact integers, so `0.14` is `0.14`.
    match (stats.bytes_sent, stats.bytes_retrans) {
        (Some(sent), Some(again)) if sent > 0 => Some((again as f64 * 100.0) / sent as f64),
        _ if bytes > 0 => {
            let again = u64::from(stats.total_retrans) * u64::from(stats.snd_mss);
            Some((again as f64 * 100.0) / bytes as f64)
        }
        _ => None,
    }
}

/// The share of the data segments received that arrived out of order,
/// percent (decided 2026-12-11): the kernel's `tcpi_rcv_ooopack` over
/// `tcpi_data_segs_in` (Linux 5.4 and later). A comparative signal of a
/// download's path, never a loss rate: one segment lost makes every
/// segment behind it arrive out of order until the resend fills the gap,
/// and a path that reorders without losing counts too.
///
/// Over the connection's life, which is the part's: each part opens its
/// own connections, so the counters hold its TLS handshake (a few
/// segments, in order) and its transfers, nothing before them. `None`
/// when the kernel keeps either counter not, nothing arrived, or the count
/// out of order exceeds what arrived, which the kernel's accounting never
/// gives (a figure over 100 % would be wrong in direction).
fn ooo_pct(stats: &TcpStats) -> Option<f64> {
    match (stats.data_segs_in, stats.rcv_ooopack) {
        (Some(segs), Some(ooo)) if segs > 0 && ooo <= segs => {
            // One division of exact integers, as `retrans_pct`.
            Some((f64::from(ooo) * 100.0) / f64::from(segs))
        }
        _ => None,
    }
}

/// Reads one answer from `s`: its head, refused unless it is a `2xx` with
/// one declared length of at most `max_body` (an answer outside `2xx` is an
/// [`HttpStatus`] error), then exactly the body it declares, discarded.
/// Returns the body's length. Never reads past the body, so the connection
/// can carry the next request. Asks `p` before every read and tells it what
/// was read, the body as data when `data`.
fn read_answer(s: &mut impl Read, p: &mut Progress, max_body: u64, data: bool) -> io::Result<u64> {
    let invalid = |what: &str| io::Error::new(io::ErrorKind::InvalidData, what.to_string());
    let mut head = Vec::with_capacity(2048);
    let mut piece = [0u8; 2048];
    let end = loop {
        if let Some(i) = head.windows(4).position(|w| w == b"\r\n\r\n") {
            break i + 4;
        }
        if head.len() >= MAX_HEAD_BYTES {
            return Err(invalid("an answer's head too long"));
        }
        let room = (MAX_HEAD_BYTES - head.len()).min(piece.len());
        p.go_on()?;
        let got = s.read(&mut piece[..room])?;
        p.carried(got as u64);
        if got == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "closed before an answer",
            ));
        }
        head.extend_from_slice(&piece[..got]);
    };
    let code =
        crate::probe::http::parse_status(&head).ok_or_else(|| invalid("not a status line"))?;
    if !(200..=299).contains(&code) {
        return Err(io::Error::other(HttpStatus(code)));
    }
    let text = std::str::from_utf8(&head[..end]).map_err(|_| invalid("a head not text"))?;
    let mut length: Option<u64> = None;
    for line in text.split("\r\n").skip(1) {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let (name, value) = (name.trim(), value.trim());
        if name.eq_ignore_ascii_case("transfer-encoding") {
            return Err(invalid("a body without a declared length"));
        }
        if name.eq_ignore_ascii_case("content-length") {
            if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
                return Err(invalid("a length that is not one"));
            }
            let v: u64 = value.parse().map_err(|_| invalid("a length too large"))?;
            if length.is_some_and(|l| l != v) {
                return Err(invalid("two lengths"));
            }
            length = Some(v);
        }
    }
    let length = length.ok_or_else(|| invalid("a body without a declared length"))?;
    if length > max_body {
        return Err(invalid("a body longer than was asked for"));
    }
    let early = (head.len() - end) as u64;
    if early > length {
        return Err(invalid("more than the declared body"));
    }
    if data {
        p.moved(early);
    }
    let mut left = length - early;
    let mut sink = vec![0u8; READ_CHUNK.min(usize::try_from(left).unwrap_or(READ_CHUNK))];
    while left > 0 {
        let k = left.min(sink.len() as u64) as usize;
        p.go_on()?;
        let got = s.read(&mut sink[..k])?;
        p.carried(got as u64);
        if got == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "closed before the body ended",
            ));
        }
        if data {
            p.moved(got as u64);
        }
        left -= got as u64;
    }
    Ok(length)
}

/// The real connections: keep-alive HTTPS to the content check's host,
/// through the uploads' own client (`content::connect_tls`): one TLS
/// connection per stream, kept for the run, every request on it with a
/// declared length and its answer read to the end.
pub struct CloudflareOpen;

impl CapacityOpen for CloudflareOpen {
    fn open(&self) -> io::Result<Box<dyn CapacityStream>> {
        let (host, up) = content::https_parts(CLOUDFLARE_UP)?;
        let (down_host, down) = content::https_parts(CLOUDFLARE_DOWN)?;
        if down_host != host {
            return Err(io::Error::other("one host for both directions"));
        }
        let tls = crate::probe::http::platform_tls()?;
        let (sock, conn, handshake) =
            content::connect_tls_counted(host, 443, &tls, Instant::now() + IDLE_TIMEOUT)?;
        // From here every read or write waits at most the idle timeout,
        // however long the connection then lasts.
        sock.set_read_timeout(Some(IDLE_TIMEOUT))?;
        sock.set_write_timeout(Some(IDLE_TIMEOUT))?;
        Ok(Box::new(Keepalive {
            host,
            up,
            down,
            user_agent: format!(
                "hopsense-agent/{} ({}; {})",
                env!("CARGO_PKG_VERSION"),
                crate::platform::os_name(),
                crate::platform::arch()
            ),
            sock: Counted {
                sock,
                bytes: handshake,
            },
            conn,
        }))
    }
}

/// A socket that counts every byte read from it and written to it.
struct Counted {
    sock: TcpStream,
    bytes: u64,
}

impl Read for Counted {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.sock.read(buf)?;
        self.bytes += n as u64;
        Ok(n)
    }
}

impl Write for Counted {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.sock.write(buf)?;
        self.bytes += n as u64;
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.sock.flush()
    }
}

/// One kept-alive connection to the endpoint.
struct Keepalive {
    host: &'static str,
    up: &'static str,
    /// `/__down?bytes=`, the count appended.
    down: &'static str,
    user_agent: String,
    /// The socket, its handshake counted.
    sock: Counted,
    conn: rustls::ClientConnection,
}

impl CapacityStream for Keepalive {
    fn ask(&mut self, direction: Direction, n: u64, p: &mut Progress) -> io::Result<()> {
        let head = match direction {
            Direction::Up => format!(
                "POST {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: {}\r\nContent-Type: application/octet-stream\r\nContent-Length: {n}\r\n\r\n",
                self.up, self.host, self.user_agent
            ),
            // No `Accept-Encoding`: the bytes counted are the bytes carried.
            Direction::Down => format!(
                "GET {}{n} HTTP/1.1\r\nHost: {}\r\nUser-Agent: {}\r\n\r\n",
                self.down, self.host, self.user_agent
            ),
        };
        if head.len() as u64 > REQUEST_HEAD_MAX {
            return Err(io::Error::other("a request head too long"));
        }
        let mut s = rustls::Stream::new(&mut self.conn, &mut self.sock);
        p.go_on()?;
        s.write_all(head.as_bytes())?;
        p.carried(head.len() as u64);
        if direction == Direction::Up {
            let piece = [0u8; WRITE_PIECE];
            let mut left = n;
            while left > 0 {
                let k = left.min(WRITE_PIECE as u64) as usize;
                p.go_on()?;
                s.write_all(&piece[..k])?;
                p.carried(k as u64);
                p.moved(k as u64);
                left -= k as u64;
            }
        }
        s.flush()
    }

    fn answer(&mut self, direction: Direction, n: u64, p: &mut Progress) -> io::Result<u64> {
        let mut s = rustls::Stream::new(&mut self.conn, &mut self.sock);
        match direction {
            Direction::Up => read_answer(&mut s, p, UP_ANSWER_BODY_MAX, false).map(|_| 0),
            Direction::Down => read_answer(&mut s, p, n, true),
        }
    }

    fn wire(&self) -> u64 {
        self.sock.bytes
    }

    fn stats(&self) -> Option<TcpStats> {
        tcp_stats(&self.sock.sock)
    }

    fn unacked(&self) -> Option<u64> {
        // Records rustls still holds are written and not on the socket:
        // the kernel's queue would not count them.
        if self.conn.wants_write() {
            return None;
        }
        unacked(&self.sock.sock)
    }

    fn receive_buffer(&self) -> Option<u64> {
        receive_buffer(&self.sock.sock)
    }
}

impl Drop for Keepalive {
    fn drop(&mut self) {
        self.conn.send_close_notify();
        let _ = self.conn.write_tls(&mut self.sock);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::{Arc, Condvar, Mutex, MutexGuard};

    /// Never stopped, never halted.
    static NEVER: AtomicBool = AtomicBool::new(false);

    fn free() -> Progress<'static> {
        Progress::new(&NEVER, &NEVER)
    }

    /// The bytes of head the fake writes with each request and reads with
    /// each answer.
    const HEAD: u64 = 200;

    /// The virtual clock the engine and its fake lines run on (2026-12-11).
    /// The fake lines on the real clock slept, and on a loaded release
    /// runner they overslept: figures read 6–8 % low and windows ran long,
    /// four release runs in one day. Here nothing sleeps. A fake line says
    /// when it is next due and waits for the clock to get there; the clock
    /// moves only inside the coordinator's wait ([`Waits::next`]), only
    /// once every fake line is waiting and no note is unread, and straight
    /// to the earliest time anything is due: a line, a timer, or the
    /// coordinator's own deadline, which is up only then too, so what a
    /// line does at the deadline's own moment is always done before it.
    /// Work between two waits takes no time, so
    /// every figure and window is exact on any machine, and a run of
    /// seconds takes milliseconds.
    struct Virtual {
        base: Instant,
        state: Mutex<Moments>,
        /// Told when the clock moves, and when a line waits or ends.
        changed: Condvar,
    }

    #[derive(Default)]
    struct Moments {
        /// How far the clock has moved from its base.
        at: Duration,
        next_line: u64,
        /// Each fake line on the clock and the time it waits for: `None`
        /// while it works, and working too once its time has come.
        lines: HashMap<u64, Option<Duration>>,
        /// What happens when the clock reaches a time.
        timers: Vec<(Duration, Box<dyn FnOnce() + Send>)>,
    }

    impl Virtual {
        fn new() -> Arc<Virtual> {
            Arc::new(Virtual {
                base: Instant::now(),
                state: Mutex::default(),
                changed: Condvar::new(),
            })
        }

        fn lock(&self) -> MutexGuard<'_, Moments> {
            self.state.lock().unwrap_or_else(|p| p.into_inner())
        }

        /// How far the clock has moved since it was made.
        fn elapsed(&self) -> Duration {
            self.lock().at
        }

        /// A line that keeps time on this clock, working until it waits.
        fn line(self: &Arc<Self>) -> OnClock {
            let mut m = self.lock();
            let id = m.next_line;
            m.next_line += 1;
            m.lines.insert(id, None);
            OnClock {
                clock: self.clone(),
                id,
            }
        }

        /// `then` once the clock is `after` past now.
        fn after(&self, after: Duration, then: impl FnOnce() + Send + 'static) {
            let mut m = self.lock();
            let at = m.at + after;
            m.timers.push((at, Box::new(then)));
        }

        /// Runs every timer whose time has come.
        fn fire(m: &mut Moments) {
            let at = m.at;
            let (due, later): (Vec<_>, Vec<_>) = std::mem::take(&mut m.timers)
                .into_iter()
                .partition(|t| t.0 <= at);
            m.timers = later;
            for (_, then) in due {
                then();
            }
        }
    }

    impl Waits for Virtual {
        fn now(&self) -> Instant {
            self.base + self.lock().at
        }

        fn next(
            &self,
            rx: &mpsc::Receiver<Note>,
            deadline: Option<Instant>,
        ) -> Result<Note, mpsc::RecvTimeoutError> {
            let due = deadline.map(|d| d.saturating_duration_since(self.base));
            let mut m = self.lock();
            loop {
                // A line says when it waits under the lock, after the notes
                // it sent: once every line waits, the notes are all here.
                match rx.try_recv() {
                    Ok(note) => return Ok(note),
                    Err(mpsc::TryRecvError::Disconnected) => {
                        return Err(mpsc::RecvTimeoutError::Disconnected);
                    }
                    Err(mpsc::TryRecvError::Empty) => {}
                }
                let at = m.at;
                // Every line's work at this moment is done before the time
                // is up or moves on, so a line due at the deadline itself
                // always finishes what it was doing then.
                let working = m.lines.values().any(|w| w.is_none_or(|w| w <= at));
                if !working {
                    if due.is_some_and(|d| at >= d) {
                        return Err(mpsc::RecvTimeoutError::Timeout);
                    }
                    // With no line on the clock, nothing is due: a thread
                    // past its line's end, or whose connection did not
                    // open, still has its note or its end on the way.
                    if !m.lines.is_empty() {
                        let next = m
                            .lines
                            .values()
                            .flatten()
                            .copied()
                            .chain(m.timers.iter().map(|t| t.0))
                            .chain(due)
                            .min()
                            .unwrap_or(at);
                        m.at = next.max(at);
                        Virtual::fire(&mut m);
                        self.changed.notify_all();
                        continue;
                    }
                }
                m = self
                    .changed
                    .wait_timeout(m, Duration::from_millis(1))
                    .unwrap_or_else(|p| p.into_inner())
                    .0;
            }
        }
    }

    /// One fake line's hold on the clock, given up when it is dropped.
    struct OnClock {
        clock: Arc<Virtual>,
        id: u64,
    }

    impl OnClock {
        fn now(&self) -> Instant {
            self.clock.now()
        }

        /// Waits until the clock reaches `t`. A clock that stops moving
        /// (an engine that waits outside [`Waits::next`]) fails the test
        /// rather than hanging it.
        fn sleep_until(&self, t: Instant) {
            let want = t.saturating_duration_since(self.clock.base);
            let mut m = self.clock.lock();
            if want <= m.at {
                return;
            }
            m.lines.insert(self.id, Some(want));
            self.clock.changed.notify_all();
            let stuck = Instant::now() + Duration::from_secs(60);
            while m.at < want {
                assert!(Instant::now() < stuck, "the virtual clock stopped");
                m = self
                    .clock
                    .changed
                    .wait_timeout(m, Duration::from_secs(1))
                    .unwrap_or_else(|p| p.into_inner())
                    .0;
            }
            m.lines.insert(self.id, None);
        }
    }

    impl Drop for OnClock {
        fn drop(&mut self) {
            self.clock.lock().lines.remove(&self.id);
            self.clock.changed.notify_all();
        }
    }

    /// A stream that moves `rate` bytes a second (infinite: at once) in
    /// 64 KiB pieces on the virtual clock, asking before each whether to go
    /// on, each piece done when its bytes are due from the transfer's
    /// start, `rtt` between a request's last byte and its answer: an
    /// upload is written at the rate and answered a round trip after it
    /// ends; a download's body starts a round trip after it was asked, or
    /// as the body before it ends, whichever is later, so a download asked
    /// ahead waits for nothing. While it waits for an answer it asks
    /// whether to go on every 5 ms. A refused transfer is refused after its
    /// bytes crossed, as a `429` to a whole upload is. Every byte written
    /// is delivered: nothing is left unacknowledged.
    struct FakeStream {
        rate: f64,
        rtt: Duration,
        fail_on: Option<(usize, u16)>,
        stats: Option<TcpStats>,
        receive_buffer: Option<u64>,
        /// Downloads asked and not yet answered, and when.
        asked: VecDeque<Instant>,
        /// When the last download's body ended, or the last upload's
        /// write.
        line_free: Option<Instant>,
        answers: usize,
        wire: u64,
        sizes: Arc<Mutex<Vec<u64>>>,
        /// Bytes the line still takes at once, into its buffers, before
        /// its rate applies.
        burst: u64,
        clock: OnClock,
    }

    const PIECE: u64 = 64 * 1024;

    impl FakeStream {
        /// Moves `n` bytes from `start` at the rate, a piece at a time.
        fn pace(&mut self, start: Instant, n: u64, p: &mut Progress) -> io::Result<()> {
            let mut done = 0;
            // Of `done`, what the burst took: no time on the line.
            let mut at_once = 0;
            while done < n {
                p.go_on()?;
                let k = (n - done).min(PIECE);
                done += k;
                if self.burst >= k {
                    self.burst -= k;
                    at_once += k;
                } else if self.rate.is_finite() {
                    let due = start + Duration::from_secs_f64((done - at_once) as f64 / self.rate);
                    self.clock.sleep_until(due);
                }
                self.wire += k;
                p.carried(k);
                p.moved(k);
            }
            Ok(())
        }

        fn wait_until(&self, at: Instant, p: &Progress) -> io::Result<()> {
            loop {
                p.go_on()?;
                let now = self.clock.now();
                if now >= at {
                    return Ok(());
                }
                self.clock
                    .sleep_until(at.min(now + Duration::from_millis(5)));
            }
        }

        fn refused(&mut self) -> io::Result<()> {
            self.answers += 1;
            if let Some((op, code)) = self.fail_on
                && op == self.answers
            {
                return Err(io::Error::other(HttpStatus(code)));
            }
            Ok(())
        }
    }

    impl CapacityStream for FakeStream {
        fn ask(&mut self, direction: Direction, n: u64, p: &mut Progress) -> io::Result<()> {
            self.sizes.lock().unwrap().push(n);
            p.go_on()?;
            self.wire += HEAD;
            p.carried(HEAD);
            match direction {
                Direction::Up => {
                    let start = self.clock.now();
                    self.pace(start, n, p)?;
                    self.line_free = Some(self.clock.now());
                }
                Direction::Down => self.asked.push_back(self.clock.now()),
            }
            Ok(())
        }
        fn answer(&mut self, direction: Direction, n: u64, p: &mut Progress) -> io::Result<u64> {
            match direction {
                Direction::Up => {
                    let written = self.line_free.unwrap_or_else(|| self.clock.now());
                    self.wait_until(written + self.rtt, p)?;
                    self.wire += HEAD;
                    p.carried(HEAD);
                    self.refused()?;
                    Ok(0)
                }
                Direction::Down => {
                    let asked = self
                        .asked
                        .front()
                        .copied()
                        .unwrap_or_else(|| self.clock.now());
                    let mut start = asked + self.rtt;
                    if let Some(free) = self.line_free {
                        start = start.max(free);
                    }
                    self.wait_until(start, p)?;
                    self.wire += HEAD;
                    p.carried(HEAD);
                    self.pace(start, n, p)?;
                    self.asked.pop_front();
                    self.line_free = Some(self.clock.now());
                    self.refused()?;
                    Ok(n)
                }
            }
        }
        fn wire(&self) -> u64 {
            self.wire
        }
        fn stats(&self) -> Option<TcpStats> {
            self.stats
        }
        fn unacked(&self) -> Option<u64> {
            Some(0)
        }
        fn receive_buffer(&self) -> Option<u64> {
            self.receive_buffer
        }
    }

    struct FakeOpen {
        rate: f64,
        /// Each connection's own rate, in the order opened, where given.
        rates: Vec<f64>,
        rtt: Duration,
        /// The connection (in the order opened), the answer (from 1) and
        /// the status it is refused with.
        fail_on: Option<(usize, usize, u16)>,
        refuse: bool,
        opened: std::sync::atomic::AtomicUsize,
        stats: Option<TcpStats>,
        receive_buffer: Option<u64>,
        sizes: Arc<Mutex<Vec<u64>>>,
        burst: u64,
        /// The time its lines keep, and the run's.
        clock: Arc<Virtual>,
    }

    impl FakeOpen {
        fn at(rate: f64) -> FakeOpen {
            FakeOpen {
                rate,
                rates: Vec::new(),
                rtt: Duration::ZERO,
                fail_on: None,
                refuse: false,
                opened: Default::default(),
                stats: None,
                receive_buffer: None,
                sizes: Arc::default(),
                burst: 0,
                clock: Virtual::new(),
            }
        }
    }

    impl CapacityOpen for FakeOpen {
        fn open(&self) -> io::Result<Box<dyn CapacityStream>> {
            if self.refuse {
                return Err(io::ErrorKind::ConnectionRefused.into());
            }
            let index = self.opened.fetch_add(1, Ordering::Relaxed);
            Ok(Box::new(FakeStream {
                rate: self.rates.get(index).copied().unwrap_or(self.rate),
                rtt: self.rtt,
                fail_on: self.fail_on.filter(|f| f.0 == index).map(|f| (f.1, f.2)),
                stats: self.stats,
                receive_buffer: self.receive_buffer,
                asked: VecDeque::new(),
                line_free: None,
                answers: 0,
                wire: 0,
                sizes: self.sizes.clone(),
                burst: self.burst,
                clock: self.clock.line(),
            }))
        }
    }

    fn plan(direction: Direction, streams: u8, seconds: f64, max_bytes: u64) -> CapacityPlan {
        CapacityPlan {
            direction,
            streams,
            seconds,
            max_bytes,
        }
    }

    const MB: f64 = 1_000_000.0;

    /// How long a line at `rate` bytes a second takes over one piece: the
    /// most a window runs past its time, the piece in flight then finished.
    fn piece_at(rate: f64) -> f64 {
        PIECE as f64 / rate
    }

    /// The sizes asked for so far.
    fn sizes(open: &FakeOpen) -> Vec<u64> {
        open.sizes.lock().unwrap().clone()
    }

    /// A run on the fake's virtual clock.
    fn run_on(
        open: &FakeOpen,
        plan: &CapacityPlan,
        stop: &AtomicBool,
        tuning: Tuning,
    ) -> CapacityResult {
        let clock = &*open.clock;
        run_tuned(open, plan, stop, clock, &|| clock.now(), tuning)
    }

    fn run(open: &FakeOpen, plan: &CapacityPlan) -> CapacityResult {
        run_on(open, plan, &AtomicBool::new(false), TUNING)
    }

    /// A run, and how long it took on the virtual clock.
    fn timed_run(open: &FakeOpen, plan: &CapacityPlan) -> (CapacityResult, f64) {
        let started = open.clock.elapsed();
        let r = run(open, plan);
        (r, (open.clock.elapsed() - started).as_secs_f64())
    }

    #[test]
    fn one_stream_measures_its_line_to_the_time() {
        let open = FakeOpen::at(10.0 * MB);
        let r = run(&open, &plan(Direction::Up, 1, 2.0, 1_000_000_000));
        assert_eq!(r.failure, None);
        assert_eq!(r.direction, Direction::Up);
        assert_eq!(r.streams, 1);
        let mbps = r.mbps.expect("a rate");
        assert!((mbps - 80.0).abs() <= 0.01, "{mbps}");
        // A megabyte, then a second's ten, then the next ten cut off at two
        // seconds.
        let asked = sizes(&open);
        assert_eq!(asked, [1_000_000, 10_000_000, 10_000_000]);
        // The transfers answered, and of the one in flight at two seconds
        // what it had delivered then (2026-12-10: one connection counts it
        // too), never more than it asked.
        let (cut, whole) = asked.split_last().unwrap();
        let answered = whole.iter().sum::<u64>();
        assert!(
            r.bytes > answered && r.bytes < answered + cut,
            "{asked:?}: {}",
            r.bytes
        );
        // On the wire: every byte counted and every head, the cut
        // transfer's answer never read.
        let heads = (2 * whole.len() as u64 + 1) * HEAD;
        assert_eq!(r.wire_bytes, r.bytes + heads);
        // The figure is the bytes over the window it reports.
        let again = r.bytes as f64 * 8.0 / r.seconds / MB;
        assert!((again - mbps).abs() < 1e-9);
        // The window runs to the time and the piece in flight then.
        assert!(
            r.seconds >= 2.0 && r.seconds <= 2.0 + piece_at(10.0 * MB),
            "{}",
            r.seconds
        );
        // Off Linux and for a fake, no kernel figures.
        assert_eq!(r.rtt_ms, None);
        assert_eq!(r.retrans_pct, None);
    }

    /// 2026-12-10, a probe's first 1 GB run: the first megabytes went at
    /// once into the buffers, the next request was sized from them, could
    /// not be carried in the time and was cut off, and one connection,
    /// counting answered transfers only, read 497 Mbit/s from 15 MB in 0.2
    /// s on a line it holds near 70. Its window now runs to the time with
    /// the transfer in flight counted: never above what crossed.
    #[test]
    fn one_connection_counts_its_transfer_in_flight_when_the_time_is_up() {
        let mut open = FakeOpen::at(2.0 * MB);
        open.burst = 8_000_000;
        let seconds = 3.0;
        let r = run(&open, &plan(Direction::Up, 1, seconds, 1_000_000_000));
        assert_eq!(r.failure, None);
        assert!(
            r.seconds >= seconds && r.seconds <= seconds + piece_at(2.0 * MB),
            "{}",
            r.seconds
        );
        // At most the burst and the line's rate over the time.
        let most = (8.0 * MB + seconds * 2.0 * MB) * 8.0 / seconds / MB;
        let mbps = r.mbps.expect("a rate");
        assert!(mbps <= most, "{mbps} above {most}");
        assert!(mbps >= most * 0.99, "{mbps} of {most}");
        // Without it the same line flatters, or has no figure at all.
        let mut open = FakeOpen::at(2.0 * MB);
        open.burst = 8_000_000;
        let old = run_on(
            &open,
            &plan(Direction::Up, 1, seconds, 1_000_000_000),
            &AtomicBool::new(false),
            Tuning {
                partials: false,
                ..TUNING
            },
        );
        assert!(old.mbps.is_none_or(|m| m > most), "{:?}", old.mbps);
    }

    #[test]
    fn n_streams_split_max_bytes_and_stop_at_seconds() {
        // The bytes bind: four streams share 40 MB, each its 10 MB as a
        // first megabyte, a whole chunk and what is left once each
        // request's most is set aside.
        let open = FakeOpen::at(f64::INFINITY);
        let r = run(&open, &plan(Direction::Down, 4, 10.0, 40_000_000));
        assert_eq!(r.failure, None);
        assert!(r.wire_bytes <= 40_000_000, "{}", r.wire_bytes);
        assert!(
            r.bytes > 39_500_000 && r.bytes < r.wire_bytes,
            "{}",
            r.bytes
        );
        // Each connection two first megabytes (the second asked ahead of
        // the first's answer), then what fits beside the second's most,
        // under the chunk, then what that left once its answer was read.
        let mut asked = sizes(&open);
        asked.sort_unstable();
        assert_eq!(asked.len(), 16, "{asked:?}");
        assert!(asked[..4].iter().all(|&n| n < FIRST_TRANSFER), "{asked:?}");
        assert_eq!(asked[4..12], [FIRST_TRANSFER; 8]);
        assert!(
            asked[12..]
                .iter()
                .all(|&n| n > 7_000_000 && n < CAPACITY_DOWN_CHUNK),
            "{asked:?}"
        );
        // The time binds: four streams at 100 MB/s each with bytes to
        // spare end at 0.5 s, the transfers in flight cut off there.
        let open = FakeOpen::at(100.0 * MB);
        let (r, took) = timed_run(&open, &plan(Direction::Down, 4, 0.5, 4_000_000_000));
        assert_eq!(r.failure, None);
        let piece = piece_at(100.0 * MB);
        assert!(took >= 0.5 && took <= 0.5 + piece, "{took}");
        // The window runs to the last count when the time was up.
        assert!(
            r.seconds >= 0.5 && r.seconds <= 0.5 + piece,
            "{}",
            r.seconds
        );
        assert!(r.bytes <= 4_000_000_000);
        // Four streams at 100 MB/s read 3.2 Gbps, and never above.
        let mbps = r.mbps.expect("a rate");
        assert!((3200.0 * 0.995..=3200.0 + 1e-6).contains(&mbps), "{mbps}");
    }

    #[test]
    fn chunks_follow_the_observed_rate() {
        // A megabyte first, then a second of what the line showed: two
        // megabytes at 2 MB/s, never the chunk.
        let open = FakeOpen::at(2.0 * MB);
        let r = run(&open, &plan(Direction::Up, 1, 3.4, 1_000_000_000));
        assert_eq!(r.failure, None);
        // 0.5 s, 1 s, 1 s, and the fourth cut off at 3.4 s.
        assert_eq!(sizes(&open), [1_000_000, 2_000_000, 2_000_000, 2_000_000]);
    }

    #[test]
    fn a_transfer_is_a_second_of_the_last_one_within_bounds() {
        let ms = Duration::from_millis;
        let up = CAPACITY_UP_CHUNK;
        assert_eq!(next_transfer(1_000_000, ms(500), up), 2_000_000);
        assert_eq!(next_transfer(2_000_000, ms(1000), up), 2_000_000);
        // Never below the floor, however slow the line.
        assert_eq!(next_transfer(1_000_000, ms(5000), up), MIN_TRANSFER);
        // Never above the chunk, however fast; a transfer that took no
        // time at all asks for the chunk.
        assert_eq!(next_transfer(8_000_000, ms(10), up), up);
        assert_eq!(next_transfer(1_000_000, Duration::ZERO, up), up);
        // A download's chunk is the quota's 8 MB: a second at a gigabit
        // is asked as 8 MB, an upload's as the 125 MB the second needs.
        assert_eq!(
            next_transfer(125_000_000, ms(1000), CAPACITY_DOWN_CHUNK),
            CAPACITY_DOWN_CHUNK
        );
        assert_eq!(next_transfer(125_000_000, ms(1000), up), 125_000_000);
    }

    #[test]
    fn the_deadline_bounds_a_slow_run() {
        let open = FakeOpen::at(MB);
        let (r, took) = timed_run(&open, &plan(Direction::Up, 1, 3.0, 1_000_000_000));
        let piece = piece_at(MB);
        assert!(took >= 3.0 && took <= 3.0 + piece, "{took}");
        assert_eq!(r.failure, None);
        let mbps = r.mbps.expect("a rate");
        assert!((mbps - 8.0).abs() <= 0.001, "{mbps}");
        assert!(
            r.seconds >= 3.0 && r.seconds <= 3.0 + piece,
            "{}",
            r.seconds
        );
    }

    #[test]
    fn a_run_in_which_nothing_completed_says_it_timed_out() {
        // At 0.25 MB/s the first megabyte needs four seconds of a two
        // second run: no figure, and a reason.
        let open = FakeOpen::at(0.25 * MB);
        let r = run(&open, &plan(Direction::Up, 1, 2.0, 1_000_000_000));
        assert_eq!(r.failure, Some(Failure::Timeout));
        assert_eq!(r.mbps, None);
        // What the cut transfer had delivered is counted, as on several
        // connections: two seconds of the line and the piece in flight
        // then. It makes no figure.
        assert!(
            r.bytes >= 500_000 && r.bytes <= 500_000 + PIECE,
            "{}",
            r.bytes
        );
        assert_eq!(r.wire_bytes, r.bytes + HEAD);
    }

    #[test]
    fn a_refused_post_ends_the_run_with_its_failure_and_counts_its_bytes() {
        let mut open = FakeOpen::at(f64::INFINITY);
        open.fail_on = Some((0, 3, 429));
        open.stats = Some(TcpStats {
            rtt_ms: 4.8,
            total_retrans: 1,
            snd_mss: 1448,
            bytes_sent: Some(16_000_000),
            bytes_retrans: Some(1448),
            data_segs_in: Some(40),
            rcv_ooopack: Some(0),
        });
        let r = run(&open, &plan(Direction::Up, 1, 10.0, 400_000_000));
        assert_eq!(r.failure, Some(Failure::Status(429)));
        assert_eq!(r.mbps, None);
        // The two answered posts, a megabyte and a chunk.
        let asked = sizes(&open);
        assert_eq!(asked[..2], [1_000_000, CAPACITY_UP_CHUNK]);
        assert_eq!(r.bytes, 1_000_000 + CAPACITY_UP_CHUNK);
        // The refused one crossed too, and is on the wire with every head,
        // with room for the rest of its answer, which nobody read.
        let crossed = asked.iter().sum::<u64>() + 6 * HEAD;
        assert!(r.wire_bytes >= crossed && r.wire_bytes <= crossed + 32 * 1024);
        // A failed run carries no figure of the kernel's either.
        assert_eq!(r.rtt_ms, None);
        assert_eq!(r.retrans_pct, None);
    }

    #[test]
    fn a_refusal_on_one_stream_ends_the_others() {
        // One connection of four refused at its second transfer, a second's
        // 50 MB answered at 1.02 s; the other three, with ten seconds and
        // 250 MB each to go, are cut off there.
        let mut open = FakeOpen::at(50.0 * MB);
        open.fail_on = Some((0, 2, 429));
        let (r, took) = timed_run(&open, &plan(Direction::Up, 4, 10.0, 1_000_000_000));
        assert!(took >= 1.02 && took <= 1.02 + piece_at(50.0 * MB), "{took}");
        assert_eq!(r.failure, Some(Failure::Status(429)));
        assert_eq!(r.mbps, None);
        assert!(r.wire_bytes > r.bytes);
    }

    #[test]
    fn a_connection_that_does_not_open_fails_the_run() {
        let mut open = FakeOpen::at(f64::INFINITY);
        open.refuse = true;
        let r = run(&open, &plan(Direction::Up, 2, 10.0, 100_000_000));
        assert_eq!(r.failure, Some(Failure::Connect));
        assert_eq!(r.mbps, None);
        assert_eq!(r.bytes, 0);
        assert_eq!(r.wire_bytes, 0);
        assert!(sizes(&open).is_empty());
    }

    /// `stop`, set when the fake's clock is `after` past now.
    fn stop_after(open: &FakeOpen, after: Duration) -> Arc<AtomicBool> {
        let stop = Arc::new(AtomicBool::new(false));
        let setter = stop.clone();
        open.clock
            .after(after, move || setter.store(true, Ordering::Relaxed));
        stop
    }

    #[test]
    fn stop_flag_ends_the_run_early() {
        // A megabyte in 0.1 s, then a second's ten cut off at 0.5 s.
        let open = FakeOpen::at(10.0 * MB);
        let stop = stop_after(&open, Duration::from_millis(500));
        let r = run_on(
            &open,
            &plan(Direction::Up, 1, 5.0, 1_000_000_000),
            &stop,
            TUNING,
        );
        let took = open.clock.elapsed().as_secs_f64();
        assert!(took >= 0.5 && took <= 0.5 + piece_at(10.0 * MB), "{took}");
        assert_eq!(r.failure, Some(Failure::Other));
        assert_eq!(r.mbps, None);
        assert_eq!(r.bytes, 1_000_000);
        // The megabyte, four tenths of a second's bytes and the piece in
        // flight then, and three heads.
        let crossed = 5_000_000 + 3 * HEAD;
        assert!(
            r.wire_bytes >= crossed && r.wire_bytes <= crossed + PIECE,
            "{}",
            r.wire_bytes
        );

        // Stopped before it began: nothing is opened.
        let opened = open.opened.load(Ordering::Relaxed);
        let r = run_on(
            &open,
            &plan(Direction::Up, 1, 5.0, 1_000_000_000),
            &stop,
            TUNING,
        );
        assert_eq!(r.failure, Some(Failure::Other));
        assert_eq!(r.bytes, 0);
        assert_eq!(r.wire_bytes, 0);
        assert_eq!(open.opened.load(Ordering::Relaxed), opened);
    }

    #[test]
    fn a_stop_lands_mid_transfer_on_a_slow_line() {
        // The first megabyte takes a second at 1 MB/s; the stop lands
        // inside it.
        let open = FakeOpen::at(MB);
        let stop = stop_after(&open, Duration::from_millis(500));
        let r = run_on(
            &open,
            &plan(Direction::Up, 1, 10.0, 1_000_000_000),
            &stop,
            TUNING,
        );
        let took = open.clock.elapsed().as_secs_f64();
        assert!(took >= 0.5 && took <= 0.5 + piece_at(MB), "{took}");
        assert_eq!(r.failure, Some(Failure::Other));
        assert_eq!(r.bytes, 0);
        // Half a megabyte and the piece in flight, and the head.
        assert!(
            r.wire_bytes >= 500_000 + HEAD && r.wire_bytes <= 500_000 + HEAD + PIECE,
            "{}",
            r.wire_bytes
        );
    }

    #[test]
    fn a_plan_with_no_time_in_it_ends_at_once() {
        // 100 ms for the first megabyte: time enough to be cut off.
        let open = FakeOpen::at(10.0 * MB);
        for seconds in [f64::NAN, -1.0, f64::INFINITY, 0.0] {
            let (r, took) = timed_run(&open, &plan(Direction::Up, 2, seconds, 100_000_000));
            // The clock starts as the transfers are released and the time is
            // up at once: what had begun is cut off within its first piece.
            assert!(took <= piece_at(10.0 * MB), "{seconds}: {took}");
            assert_eq!(r.failure, Some(Failure::Timeout), "{seconds}");
        }
    }

    /// 2026-12-10, a day past `daily_mb`: what a part puts on the wire,
    /// heads and every request's most included, and the downloads it cut
    /// off that may still arrive, never exceeds the bytes it was planned
    /// (the allowance charged for it), however the share and the time
    /// fall, either way, on one connection or eight.
    #[test]
    fn a_part_never_puts_more_on_the_wire_than_its_allowance() {
        for direction in [Direction::Up, Direction::Down] {
            for streams in [1u8, 3, 8] {
                for max in [700_000u64, 3_000_000, 9_999_999, 41_000_000] {
                    // Unbounded and instant: the share binds.
                    let open = FakeOpen::at(f64::INFINITY);
                    let r = run(&open, &plan(direction, streams, 10.0, max));
                    assert!(
                        r.wire_bytes <= max,
                        "{direction:?} x{streams} share-bound: {} > {max}",
                        r.wire_bytes
                    );
                }
                // The time binds, with downloads asked ahead and cut off:
                // what they could still bring is counted and still fits.
                let mut open = FakeOpen::at(20.0 * MB);
                open.rtt = Duration::from_millis(20);
                let max = 30_000_000;
                let r = run(&open, &plan(direction, streams, 0.4, max));
                assert!(
                    r.wire_bytes <= max,
                    "{direction:?} x{streams} time-bound: {} > {max}",
                    r.wire_bytes
                );
                assert!(r.wire_bytes >= r.bytes);
            }
        }
        // The receive buffer bounds what a cut-off download can still
        // bring: with one of 64 kB, the part is charged far less than its
        // two pipelined 8 MB requests could carry.
        let mut open = FakeOpen::at(20.0 * MB);
        open.receive_buffer = Some(64 * 1024);
        let r = run(&open, &plan(Direction::Down, 1, 0.3, 200_000_000));
        let asked: u64 = sizes(&open).iter().sum();
        assert!(r.wire_bytes < asked, "{} of {asked}", r.wire_bytes);
    }

    #[test]
    fn fitting_is_the_largest_request_that_fits() {
        for direction in [Direction::Up, Direction::Down] {
            assert_eq!(fitting(direction, 0), 0);
            assert_eq!(fitting(direction, projected(direction, 0)), 0);
            for room in [
                projected(direction, 0) + 2,
                100_000,
                1_000_000,
                8_765_432,
                1_000_000_000,
            ] {
                let n = fitting(direction, room);
                assert!(projected(direction, n) <= room, "{room}");
                assert!(projected(direction, n + 33) > room, "{room}: {n}");
            }
        }
    }

    /// 2026-12-10: on several connections the window closed at the last
    /// answer any of them read, while the others' transfers in flight
    /// were left out: four connections at 10, 11, 12 and 13 MB/s (368
    /// Mbit/s together) read low. Counted when the time is up, each by
    /// what it had delivered, the figure is the line's, and never above it.
    #[test]
    fn several_connections_count_what_was_in_flight_when_the_time_was_up() {
        let line = (10.0 + 11.0 + 12.0 + 13.0) * 8.0;
        for direction in [Direction::Down, Direction::Up] {
            let at = |partials: bool| {
                let mut open = FakeOpen::at(0.0);
                open.rates = vec![10.0 * MB, 11.0 * MB, 12.0 * MB, 13.0 * MB];
                let tuning = Tuning { partials, ..TUNING };
                let r = run_on(
                    &open,
                    &plan(direction, 4, 2.5, 4_000_000_000),
                    &AtomicBool::new(false),
                    tuning,
                );
                assert_eq!(r.failure, None);
                r.mbps.expect("a rate")
            };
            let before = at(false);
            let after = at(true);
            println!("{direction:?}: {before:.1} then {after:.1} Mbit/s of {line}");
            assert!(after <= line + 1e-9, "{direction:?}: {after} above {line}");
            assert!(after >= line * 0.995, "{direction:?}: {after} of {line}");
            assert!(before < after, "{direction:?}: {before} then {after}");
        }
    }

    /// 2026-12-10: a request waited for its answer before the next was
    /// sent, idling the line a round trip each time. At 50 MB/s with a
    /// 20 ms round trip, 8 MB requests left about 11 % of a download and
    /// of an upload unused; asked ahead (downloads) or a second long
    /// (uploads), the figure is within a few per cent of the line.
    #[test]
    fn no_round_trip_idles_a_connection_between_transfers() {
        let line = 50.0 * 8.0;
        let at = |direction: Direction, tuning: Tuning| {
            let mut open = FakeOpen::at(50.0 * MB);
            open.rtt = Duration::from_millis(20);
            let r = run_on(
                &open,
                &plan(direction, 1, 3.0, 4_000_000_000),
                &AtomicBool::new(false),
                tuning,
            );
            assert_eq!(r.failure, None);
            r.mbps.expect("a rate")
        };
        let before = Tuning {
            up_chunk: CAPACITY_DOWN_CHUNK,
            down_depth: 1,
            ..TUNING
        };
        for direction in [Direction::Down, Direction::Up] {
            let old = at(direction, before);
            let new = at(direction, TUNING);
            println!("{direction:?}: {old:.1} then {new:.1} Mbit/s of {line}");
            assert!(old < line * 0.93, "{direction:?} before: {old} of {line}");
            assert!(new > old, "{direction:?}: {old} then {new}");
            assert!(new > line * 0.95, "{direction:?} after: {new} of {line}");
            assert!(new <= line + 1e-9, "{direction:?}: {new} above {line}");
        }
    }

    fn stats(total_retrans: u32, bytes: Option<(u64, u64)>) -> TcpStats {
        TcpStats {
            rtt_ms: 4.8,
            total_retrans,
            snd_mss: 1448,
            bytes_sent: bytes.map(|b| b.0),
            bytes_retrans: bytes.map(|b| b.1),
            data_segs_in: None,
            rcv_ooopack: None,
        }
    }

    /// A receiver's counters: data segments in, and those out of order.
    fn received(segs: Option<u32>, ooo: Option<u32>) -> TcpStats {
        TcpStats {
            data_segs_in: segs,
            rcv_ooopack: ooo,
            ..stats(3, Some((2_000, 0)))
        }
    }

    fn run_with(stats: Option<TcpStats>, direction: Direction, max: u64) -> CapacityResult {
        let mut open = FakeOpen::at(f64::INFINITY);
        open.stats = stats;
        run(&open, &plan(direction, 1, 5.0, max))
    }

    #[test]
    fn retrans_pct_is_retrans_times_mss_over_bytes() {
        let r = run_with(Some(stats(10, None)), Direction::Up, 15_000_000);
        let want = 10.0 * 1448.0 * 100.0 / r.bytes as f64;
        assert!((r.retrans_pct.unwrap() - want).abs() < 1e-12, "{r:?}");
        assert_eq!(r.rtt_ms, Some(4.8));

        let r = run_with(None, Direction::Up, 15_000_000);
        assert_eq!(r.retrans_pct, None);
        assert_eq!(r.rtt_ms, None);

        // A download's sender is the server: the kernel's counters here
        // say nothing about it.
        let r = run_with(Some(stats(10, None)), Direction::Down, 15_000_000);
        assert_eq!(r.retrans_pct, None);
        assert_eq!(r.rtt_ms, None);
    }

    /// A download's out-of-order share is the receiver's segments out of
    /// order over its data segments in, one division of exact integers; an
    /// upload, whose receiver is the server, never has one.
    #[test]
    fn ooo_pct_is_segments_out_of_order_over_data_segments_in_on_a_download() {
        let r = run_with(
            Some(received(Some(6_906), Some(29))),
            Direction::Down,
            15_000_000,
        );
        assert_eq!(r.failure, None);
        assert_eq!(r.ooo_pct, Some(29.0 * 100.0 / 6_906.0));
        // The download's kernel figures are this one alone.
        assert_eq!((r.retrans_pct, r.rtt_ms), (None, None));

        let r = run_with(
            Some(received(Some(4), Some(4))),
            Direction::Down,
            15_000_000,
        );
        assert_eq!(r.ooo_pct, Some(100.0));
        let r = run_with(
            Some(received(Some(4), Some(0))),
            Direction::Down,
            15_000_000,
        );
        assert_eq!(r.ooo_pct, Some(0.0));

        let r = run_with(
            Some(received(Some(6_906), Some(29))),
            Direction::Up,
            15_000_000,
        );
        assert_eq!(r.ooo_pct, None);
        assert!(r.retrans_pct.is_some());
    }

    /// Absent, never zero, when the kernel keeps a counter not (before 5.4,
    /// off Linux), when nothing arrived, and when the count out of order
    /// exceeds what arrived: a share over 100 % is wrong in direction.
    #[test]
    fn ooo_pct_is_absent_without_its_counters_or_a_segment_in() {
        for (segs, ooo) in [
            (Some(6_906), None),
            (None, Some(29)),
            (None, None),
            (Some(0), Some(0)),
            (Some(10), Some(11)),
        ] {
            let r = run_with(Some(received(segs, ooo)), Direction::Down, 15_000_000);
            assert_eq!(r.failure, None);
            assert_eq!(r.ooo_pct, None, "{segs:?} {ooo:?}");
        }
        let r = run_with(None, Direction::Down, 15_000_000);
        assert_eq!(r.ooo_pct, None);
    }

    /// Bounded by construction: whatever the counters, a share is in
    /// 0..=100 or absent.
    #[test]
    fn ooo_pct_is_a_share_or_nothing() {
        for segs in [0u32, 1, 2, 7, 1448, u32::MAX] {
            for ooo in [0u32, 1, 3, 1448, u32::MAX] {
                match ooo_pct(&received(Some(segs), Some(ooo))) {
                    Some(p) => {
                        assert!(
                            p.is_finite() && (0.0..=100.0).contains(&p),
                            "{segs} {ooo}: {p}"
                        )
                    }
                    None => assert!(segs == 0 || ooo > segs, "{segs} {ooo}"),
                }
            }
        }
    }

    /// A download refused carries no kernel figure either.
    #[test]
    fn a_failed_download_has_no_out_of_order_share() {
        let mut open = FakeOpen::at(f64::INFINITY);
        open.fail_on = Some((0, 2, 429));
        open.stats = Some(received(Some(6_906), Some(29)));
        let r = run(&open, &plan(Direction::Down, 1, 10.0, 400_000_000));
        assert_eq!(r.failure, Some(Failure::Status(429)));
        assert_eq!(r.ooo_pct, None);
    }

    #[test]
    fn retrans_pct_prefers_exact_bytes_resent() {
        let r = run_with(
            Some(stats(10, Some((10_000_000, 14_000)))),
            Direction::Up,
            15_000_000,
        );
        assert_eq!(r.retrans_pct, Some(0.14));
        // A kernel that sent nothing has no ratio; the estimate stands in.
        let r = run_with(Some(stats(10, Some((0, 0)))), Direction::Up, 15_000_000);
        let want = 10.0 * 1448.0 * 100.0 / r.bytes as f64;
        assert!((r.retrans_pct.unwrap() - want).abs() < 1e-12, "{r:?}");
    }

    #[test]
    fn an_answer_is_read_to_the_end_of_its_body() {
        let head = "HTTP/1.1 200 OK\r\nContent-Type: x\r\ncontent-length: 5\r\nConnection: keep-alive\r\n\r\n";
        let mut s = io::Cursor::new(format!("{head}hello").into_bytes());
        let mut p = free();
        assert_eq!(read_answer(&mut s, &mut p, 5, true).unwrap(), 5);
        assert_eq!(s.position() as usize, head.len() + 5);
        assert_eq!(p.data(), 5, "the body is data");

        // A body longer than one read.
        let big = vec![b'x'; 3 * READ_CHUNK + 7];
        let mut bytes = b"HTTP/1.1 200 OK\r\nContent-Length: 786439\r\n\r\n".to_vec();
        bytes.extend_from_slice(&big);
        assert_eq!(
            read_answer(&mut io::Cursor::new(bytes), &mut free(), u64::MAX, true).unwrap(),
            786_439
        );
        // An upload's answer counts no data.
        let mut p = free();
        let mut s = io::Cursor::new(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok".to_vec());
        assert_eq!(read_answer(&mut s, &mut p, 4096, false).unwrap(), 2);
        assert_eq!(p.data(), 0);
    }

    #[test]
    fn an_answer_that_is_not_one_is_refused() {
        let of = |s: &str| {
            read_answer(
                &mut io::Cursor::new(s.as_bytes().to_vec()),
                &mut free(),
                u64::MAX,
                true,
            )
            .unwrap_err()
        };
        assert_eq!(
            Failure::of(&of("HTTP/1.1 429 Too Many\r\nContent-Length: 0\r\n\r\n")),
            Failure::Status(429)
        );
        // Closed before the body ended.
        assert_eq!(
            of("HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\nabc").kind(),
            io::ErrorKind::UnexpectedEof
        );
        // Closed before the head ended.
        assert_eq!(
            of("HTTP/1.1 200 OK\r\nContent-Le").kind(),
            io::ErrorKind::UnexpectedEof
        );
        for bad in [
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n",
            "HTTP/1.1 200 OK\r\n\r\n",
            "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nContent-Length: 3\r\n\r\nabc",
            "HTTP/1.1 200 OK\r\nContent-Length: -1\r\n\r\n",
            "HTTP/1.1 200 OK\r\nContent-Length: 1\r\n\r\nab",
            "SSH-2.0-x\r\n\r\n",
        ] {
            assert_eq!(of(bad).kind(), io::ErrorKind::InvalidData, "{bad}");
        }
        let mut long = "HTTP/1.1 200 OK\r\n".to_string();
        long.push_str(&"X: y\r\n".repeat(MAX_HEAD_BYTES / 6 + 1));
        assert_eq!(of(&long).kind(), io::ErrorKind::InvalidData);
        // A body longer than was asked for is refused before it is read,
        // so it can never spend past the share.
        let mut s =
            io::Cursor::new(b"HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\n123456789".to_vec());
        let mut p = free();
        let e = read_answer(&mut s, &mut p, 8, true).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::InvalidData);
        assert_eq!(p.data(), 0);
    }

    proptest::proptest! {
        #[test]
        fn arbitrary_answers_never_panic_or_read_past_their_body(
            raw in proptest::collection::vec(proptest::prelude::any::<u8>(), 0..4096),
            max in proptest::prelude::any::<u64>(),
        ) {
            let mut s = io::Cursor::new(raw.clone());
            let mut p = free();
            if let Ok(n) = read_answer(&mut s, &mut p, max, true) {
                proptest::prop_assert_eq!(p.wire(), s.position());
                // What was read is the head and exactly the body it declared.
                proptest::prop_assert!(s.position() as usize <= raw.len());
                proptest::prop_assert!(n <= raw.len() as u64);
                proptest::prop_assert!(n <= max);
                proptest::prop_assert_eq!(p.data(), n);
            }
        }
    }

    /// By hand, never in CI: 20 MB each way to Cloudflare on one
    /// connection and on four.
    #[test]
    #[ignore]
    fn live() {
        let stop = AtomicBool::new(false);
        for streams in [1, 4] {
            for direction in [Direction::Up, Direction::Down] {
                let r = run_capacity(
                    &CloudflareOpen,
                    &plan(direction, streams, 10.0, 20_000_000),
                    &stop,
                    &Instant::now,
                );
                println!("{r:?}");
                assert_eq!(r.failure, None);
                assert!(r.wire_bytes <= 20_000_000);
                // Every Linux this runs on is 5.4 or newer.
                if cfg!(target_os = "linux") {
                    assert_eq!(r.ooo_pct.is_some(), direction == Direction::Down);
                }
            }
        }
    }
}
