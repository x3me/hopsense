//! The paired probe: the leg past the router measured through the Wi-Fi
//! rather than despite it (2026-09-26, `design/paired-legs.md`).
//!
//! Every tick one ICMP echo goes to the router and one to the internet
//! anchor, back to back from one thread, and the sample kept is the
//! difference of the two round trips: internet minus router. Both packets
//! cross the Wi-Fi within the same instant, and on a bad Wi-Fi evening that
//! hop's delay is shared by the pair (correlation 0.95–0.98 in three
//! captures) and gone from their difference, where the medians of two
//! independent streams subtracted left mostly Wi-Fi noise and withheld a
//! quarter to a third of the five-second points as inversions. The sharing
//! lasts only within a burst: two packets 200 ms apart correlate at about
//! 0.1, which is why this is its own instrument with one scheduler and not
//! a pairing of the existing ones by nearest send time.
//!
//! What a tick writes into the series:
//! - both answered: `Some(internet − router)`, which may be slightly
//!   negative (the rules on the statistic, `score::paired_leg`, decide what
//!   that means; one pair never does);
//! - the router answered and the internet did not: `None`, a loss on the
//!   leg past the router;
//! - the router did not answer: nothing. That pair says nothing about the
//!   far leg (`wan-from-refused-v1`'s rule, per pair). It goes to a second
//!   series instead, with the anchor's round trip or `None`, so that every
//!   pair's two outcomes are counted for the near leg's loss (2026-10-14,
//!   `design/wifi-loss.md`);
//! - a send refused on this machine: nothing, and the refusal is reported
//!   the way every probe reports one. Nothing reached the wire;
//! - an answer read too late to time (Windows, where the system's own round
//!   trip shows it): nothing. A delay of our own is not the network's.
//!
//! No new destination: the router and the anchor are the ones already
//! probed. The instrument is observed only; it seats nowhere and scores
//! nothing. It derives the far leg and nothing else. Two loops drive the
//! same bookkeeping: datagram ICMP sockets on Unix, and on Windows
//! `IcmpSendEcho2`, the helper the single ICMP probe uses (2026-09-27).

use std::time::Instant;

use crate::round::round_half_even;

/// One leg of a pair while its answer is awaited.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Leg {
    Pending,
    Lost,
    Rtt(f64),
}

/// One tick's two echoes.
#[derive(Clone, Debug)]
struct Open {
    seq: u16,
    wall: f64,
    router_sent: Instant,
    anchor_sent: Instant,
    router: Leg,
    anchor: Leg,
}

/// Which of the two targets an answer came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Router,
    Anchor,
}

/// The pairs in flight. Pure bookkeeping, no sockets: the loop tells it what
/// was sent and what came back, and it says which pairs are finished and
/// what each one wrote.
#[derive(Debug, Default)]
pub struct Book {
    open: Vec<Open>,
    /// Pairs whose router did not answer, as `(send time, the anchor's
    /// round trip or None)`, until the loop takes them ([`Book::take_silent`]).
    silent: Vec<(f64, Option<f64>)>,
}

impl Book {
    pub fn sent(&mut self, seq: u16, wall: f64, router_sent: Instant, anchor_sent: Instant) {
        self.open.push(Open {
            seq,
            wall,
            router_sent,
            anchor_sent,
            router: Leg::Pending,
            anchor: Leg::Pending,
        });
    }

    /// An echo reply for `seq` from `side`, read at `at`. The round trip is
    /// that leg's own: from its own send to its own reply.
    pub fn answered(&mut self, side: Side, seq: u16, at: Instant) {
        if let Some(o) = self.open.iter_mut().find(|o| o.seq == seq) {
            match side {
                Side::Router if o.router == Leg::Pending => {
                    o.router =
                        Leg::Rtt(at.saturating_duration_since(o.router_sent).as_secs_f64() * 1000.0)
                }
                Side::Anchor if o.anchor == Leg::Pending => {
                    o.anchor =
                        Leg::Rtt(at.saturating_duration_since(o.anchor_sent).as_secs_f64() * 1000.0)
                }
                _ => {}
            }
        }
    }

    /// An ICMP error quoting our request to `side`: that leg is lost.
    pub fn failed(&mut self, side: Side, seq: u16) {
        if let Some(o) = self.open.iter_mut().find(|o| o.seq == seq) {
            match side {
                Side::Router if o.router == Leg::Pending => o.router = Leg::Lost,
                Side::Anchor if o.anchor == Leg::Pending => o.anchor = Leg::Lost,
                _ => {}
            }
        }
    }

    /// Drop every pair whose `side` leg is still pending when its socket
    /// cannot clear a `POLLERR`/`POLLHUP`/`POLLNVAL` condition. A fault in
    /// this machine's own socket is never network loss
    /// (`design/blocked-and-no-network.md`): the pair is not measured and
    /// writes nothing to either series (2026-12-05).
    #[cfg(unix)]
    pub fn drop_pending(&mut self, side: Side) {
        self.open.retain(|o| match side {
            Side::Router => o.router != Leg::Pending,
            Side::Anchor => o.anchor != Leg::Pending,
        });
    }

    /// Every pair whose two legs are known, or whose grace has run out (a
    /// leg still unanswered is then lost), as `(send time, sample)`:
    /// `Some(Some(d))` a difference, `Some(None)` a loss past the router,
    /// `None` nothing to write (the router did not answer).
    pub fn finished(&mut self, now: Instant, grace_s: f64) -> Vec<(f64, Option<Option<f64>>)> {
        let mut out = Vec::new();
        let silent = &mut self.silent;
        self.open.retain_mut(|o| {
            if now.saturating_duration_since(o.router_sent).as_secs_f64() > grace_s {
                if o.router == Leg::Pending {
                    o.router = Leg::Lost;
                }
                if o.anchor == Leg::Pending {
                    o.anchor = Leg::Lost;
                }
            }
            if o.router == Leg::Pending || o.anchor == Leg::Pending {
                return true;
            }
            out.push((o.wall, sample(o.router, o.anchor)));
            // The router did not answer: nothing for the far leg, but the pair
            // still says whether the anchor's echo, sent in the same instant
            // over the same link, got through (2026-10-14).
            if !matches!(o.router, Leg::Rtt(_)) {
                let anchor = match o.anchor {
                    Leg::Rtt(a) => Some(a),
                    _ => None,
                };
                silent.push((o.wall, anchor));
            }
            false
        });
        out
    }

    /// The pairs finished since the last call whose router did not answer,
    /// with the anchor's round trip or `None` (`design/wifi-loss.md`):
    /// beside the written pairs they make every pair's two outcomes, which
    /// the near leg's loss is judged from.
    pub fn take_silent(&mut self) -> Vec<(f64, Option<f64>)> {
        std::mem::take(&mut self.silent)
    }

    /// Drop one pair: an answer to it came back, but was read too late to
    /// time (this thread did not run when it arrived). It writes nothing,
    /// and a later answer for it finds nothing.
    pub fn discard(&mut self, seq: u16) {
        self.open.retain(|o| o.seq != seq);
    }

    /// Forget everything in flight: a stall means nobody watched them.
    pub fn forget(&mut self) -> usize {
        let n = self.open.len();
        self.open.clear();
        n
    }

    pub fn in_flight(&self) -> usize {
        self.open.len()
    }

    /// When the oldest open pair's grace runs out and [`Book::finished`]
    /// closes it: how long a reply is worth waiting for.
    pub fn next_expiry(&self, grace_s: f64) -> Option<Instant> {
        let grace = std::time::Duration::from_secs_f64(grace_s.max(0.0));
        self.open.iter().map(|o| o.router_sent + grace).min()
    }
}

/// A pair whose router did not answer, into its own series: the anchor's
/// round trip or `None`, tagged with the link's load like every sample.
#[cfg(any(unix, windows))]
fn write_silent(
    silent: &super::SharedSeries,
    control: &super::ProbeControl,
    wall: f64,
    anchor: Option<f64>,
) {
    let loaded = control.is_loaded();
    if let Ok(mut s) = silent.lock() {
        s.add(wall, anchor, loaded);
    }
}

/// What one finished pair writes. `None`: nothing, because the router did
/// not answer.
pub fn sample(router: Leg, anchor: Leg) -> Option<Option<f64>> {
    match (router, anchor) {
        (Leg::Rtt(r), Leg::Rtt(a)) => Some(Some(round_half_even(a - r, 3))),
        (Leg::Rtt(_), _) => Some(None),
        _ => None,
    }
}

#[cfg(unix)]
pub use unix::{Sockets, open, run};

#[cfg(unix)]
mod unix {
    use std::io;
    use std::mem::MaybeUninit;
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};
    use std::os::fd::AsRawFd;
    use std::time::{Duration, Instant};

    use socket2::{Domain, Protocol, SockAddr, Socket, Type};

    use super::super::icmp_unix::{
        Reply, TOKEN_LEN, echo_request, parse_reply, pin_to, replies_reach,
    };
    use super::super::{Pin, ProbeControl, SharedSeries, pending_grace_s, wall_now};
    use super::{Book, Side, write_silent};

    /// The two sockets, opened before the thread so a machine that cannot
    /// open them (a Linux without unprivileged ICMP) says so at once and
    /// keeps the subtraction.
    pub struct Sockets {
        router: One,
        anchor: One,
    }

    /// A socket, the address it probes, and the token it writes.
    type One = (Socket, Ipv4Addr, [u8; TOKEN_LEN]);

    /// With `router_pin` the router's socket is pinned to that interface
    /// ([`Pin`]); a pin this machine refuses refuses the pair.
    pub fn open(router: IpAddr, anchor: IpAddr, router_pin: Option<&Pin>) -> io::Result<Sockets> {
        let (IpAddr::V4(r), IpAddr::V4(a)) = (router, anchor) else {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "the paired probe is IPv4 only",
            ));
        };
        let one = |dst: Ipv4Addr, pin: Option<&Pin>| -> io::Result<One> {
            // One socket per destination: Darwin delivers a datagram ICMP
            // socket only the replies from the address it last sent to.
            let s = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::ICMPV4))?;
            if let Some(p) = pin {
                pin_to(&s, p)?;
            }
            s.set_nonblocking(true)?;
            Ok((s, dst, rand::random()))
        };
        if let Some(p) = router_pin {
            replies_reach(p)?;
        }
        Ok(Sockets {
            router: one(r, router_pin)?,
            anchor: one(a, None)?,
        })
    }

    #[cfg(target_os = "linux")]
    fn drain_errqueue(fd: libc::c_int) {
        let mut discard = [0u8; 256];
        loop {
            // SAFETY: `fd` is an open owned socket and `discard` is writable.
            let rc = unsafe {
                libc::recv(
                    fd,
                    discard.as_mut_ptr().cast(),
                    discard.len(),
                    libc::MSG_ERRQUEUE | libc::MSG_DONTWAIT,
                )
            };
            if rc < 0 {
                if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                break;
            }
        }
    }

    fn error_persists(fd: libc::c_int) -> bool {
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one valid pollfd for an open owned descriptor, 0 ms probe.
        let rc = unsafe { libc::poll(&mut pfd, 1, 0) };
        rc > 0 && pfd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0
    }

    /// Drain readable replies and clear `POLLERR`/`POLLHUP`/`POLLNVAL` on one
    /// pair socket. Returns `Some(reason)` when an unrecoverable error or
    /// hangup stays asserted after draining, dropping pending pairs on `side`
    /// as unmeasured (never lost) so the caller mutes this fd until the next
    /// send and reports the fault through [`ProbeControl`] instead of spinning
    /// `poll(2)` or charging the network for a local socket fault (2026-12-05).
    fn handle_poll_event(
        s: &One,
        side: Side,
        revents: libc::c_short,
        buf: &mut [MaybeUninit<u8>; 1500],
        book: &mut Book,
    ) -> Option<String> {
        if revents & (libc::POLLIN | libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) == 0 {
            return None;
        }
        if revents & libc::POLLNVAL != 0 {
            book.drop_pending(side);
            return Some("socket closed or invalid (POLLNVAL)".into());
        }
        let has_err = revents & (libc::POLLERR | libc::POLLHUP) != 0;
        let mut sock_err: Option<io::Error> = None;
        if has_err {
            if let Ok(Some(e)) = s.0.take_error() {
                log::debug!("paired probe socket error: {e}");
                sock_err = Some(e);
            }
            #[cfg(target_os = "linux")]
            if revents & libc::POLLERR != 0 {
                drain_errqueue(s.0.as_raw_fd());
            }
        }
        loop {
            match s.0.recv_from(buf) {
                Ok((0, _)) => break,
                Ok((len, from)) => {
                    let at = Instant::now();
                    // SAFETY: recv_from initialised the first `len` bytes.
                    let data: &[u8] =
                        unsafe { std::slice::from_raw_parts(buf.as_ptr() as *const u8, len) };
                    let src = from.as_socket_ipv4().map(|a| *a.ip());
                    match parse_reply(data) {
                        Some(Reply::Echo { seq: r, token, .. })
                            if src == Some(s.1) && token == s.2 =>
                        {
                            book.answered(side, r, at)
                        }
                        Some(Reply::Error {
                            quoted_dst, seq: r, ..
                        }) if quoted_dst == s.1 => book.failed(side, r),
                        _ => {}
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    log::debug!("paired probe recv: {e}");
                    sock_err.get_or_insert(e);
                    break;
                }
            }
        }
        if has_err && (revents & libc::POLLHUP != 0 || error_persists(s.0.as_raw_fd())) {
            book.drop_pending(side);
            let reason = match sock_err {
                Some(e) => e.to_string(),
                None if revents & libc::POLLHUP != 0 => "socket hung up (POLLHUP)".into(),
                None => "persistent socket error (POLLERR)".into(),
            };
            return Some(reason);
        }
        None
    }

    fn report_socket_error(control: &ProbeControl, wall: f64, reason: &str) {
        if control.refused(wall, reason) {
            log::warn!("paired probe: socket error ({reason}); no pairs until it clears");
        }
    }

    pub fn run(sockets: &Sockets, control: &ProbeControl, silent: &SharedSeries) -> io::Result<()> {
        let ident = (std::process::id() & 0xffff) as u16;
        let mut seq: u16 = 0;
        let mut book = Book::default();
        let mut muted = [false; 2];
        let mut next_send = Instant::now();
        let mut buf = [MaybeUninit::<u8>::uninit(); 1500];
        let mut last_pass = crate::awake::awake_now();
        let target = |s: &One| SockAddr::from(SocketAddr::new(IpAddr::V4(s.1), 0));
        while !control.stopped() {
            let interval = control.interval();
            let awake = crate::awake::awake_now();
            if super::super::thread_stalled(last_pass, awake, interval) {
                let n = book.forget();
                if n > 0 {
                    log::debug!("paired probe: {n} pair(s) outstanding across a stall, forgotten");
                }
                muted = [false; 2];
                next_send = Instant::now();
            }
            last_pass = awake;
            if Instant::now() >= next_send {
                // Keep any refusal run alive across the send when a socket was
                // muted on the previous tick, so a still-broken socket reaches
                // `ProbeControl::blocked()` even if `send_to` itself returns Ok.
                let was_muted = muted[0] || muted[1];
                muted = [false; 2];
                seq = seq.wrapping_add(1);
                let wall = wall_now();
                // Neither side always first: the order alternates by tick.
                let order: [(&One, Side); 2] = if seq % 2 == 0 {
                    [
                        (&sockets.router, Side::Router),
                        (&sockets.anchor, Side::Anchor),
                    ]
                } else {
                    [
                        (&sockets.anchor, Side::Anchor),
                        (&sockets.router, Side::Router),
                    ]
                };
                let mut sent = [None, None];
                let mut refused = None;
                for (i, (s, side)) in order.iter().enumerate() {
                    match s.0.send_to(&echo_request(ident, seq, &s.2), &target(s)) {
                        Ok(_) => sent[i] = Some((*side, Instant::now())),
                        Err(e) => refused = Some(e),
                    }
                }
                match (sent, refused) {
                    ([Some(x), Some(y)], None) => {
                        if !was_muted {
                            control.transmitted();
                        }
                        let at = |want: Side| if x.0 == want { x.1 } else { y.1 };
                        book.sent(seq, wall, at(Side::Router), at(Side::Anchor));
                    }
                    // A pair with a half nobody sent is not a pair.
                    (_, Some(e)) if control.refused(wall, &e.to_string()) => {
                        log::warn!(
                            "paired probe: a send was refused ({e}); no pairs until it is not"
                        );
                    }
                    _ => {}
                }
                let step = Duration::from_secs_f64(interval);
                next_send += step;
                if next_send < Instant::now() {
                    next_send = Instant::now() + step;
                }
            }
            // With no pair in flight there is nothing to read: sleep to the
            // next send, which a stop ends at once, as `icmp_unix` does.
            // Whatever arrives meanwhile is not ours and is read and
            // dropped after that send. Polling between pairs too woke this
            // thread twenty times a second (2026-10-08).
            if book.in_flight() == 0 {
                control.sleep(next_send.saturating_duration_since(Instant::now()));
                continue;
            }
            // Wait on both sockets at once, until a reply, the next send or
            // the oldest pair's grace (`reply_wait`): a reply is timed when
            // it arrives, not when a loop gets to it.
            let wait = crate::probe::reply_wait(
                Instant::now(),
                next_send,
                book.next_expiry(pending_grace_s(interval)),
            );
            if muted[0] && muted[1] {
                control.sleep(wait);
            } else {
                let mut fds = [
                    libc::pollfd {
                        fd: if muted[0] {
                            -1
                        } else {
                            sockets.router.0.as_raw_fd()
                        },
                        events: libc::POLLIN,
                        revents: 0,
                    },
                    libc::pollfd {
                        fd: if muted[1] {
                            -1
                        } else {
                            sockets.anchor.0.as_raw_fd()
                        },
                        events: libc::POLLIN,
                        revents: 0,
                    },
                ];
                // SAFETY: two valid pollfd entries (or -1 when muted), owned for the call.
                let n = unsafe { libc::poll(fds.as_mut_ptr(), 2, wait.as_millis() as libc::c_int) };
                if n > 0 {
                    for (i, (s, side)) in [
                        (&sockets.router, Side::Router),
                        (&sockets.anchor, Side::Anchor),
                    ]
                    .into_iter()
                    .enumerate()
                    {
                        if let Some(reason) =
                            handle_poll_event(s, side, fds[i].revents, &mut buf, &mut book)
                        {
                            muted[i] = true;
                            report_socket_error(control, wall_now(), &reason);
                        }
                    }
                }
            }
            let finished = book.finished(Instant::now(), pending_grace_s(interval));
            if !finished.is_empty() && !muted[0] && !muted[1] {
                control.transmitted();
            }
            for (wall, written) in finished {
                if let Some(v) = written {
                    control.add(wall, v);
                }
            }
            for (wall, anchor) in book.take_silent() {
                write_silent(silent, control, wall, anchor);
            }
        }
        Ok(())
    }

    #[cfg(test)]
    mod poll_tests {
        use super::*;

        #[test]
        fn pollerr_and_pollhup_without_pollin_do_not_spin() {
            // 1. Real POLLHUP without POLLIN: Unix socketpair with peer closed.
            let (sock, peer) = Socket::pair(Domain::UNIX, Type::STREAM, None).unwrap();
            sock.set_nonblocking(true).unwrap();
            drop(peer);
            let one: One = (sock, Ipv4Addr::LOCALHOST, [0u8; TOKEN_LEN]);
            let mut buf = [MaybeUninit::<u8>::uninit(); 1500];
            let series =
                std::sync::Arc::new(std::sync::Mutex::new(crate::series::Series::new(60.0)));
            let control = ProbeControl::new(
                series.clone(),
                0.5,
                std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            );
            let mut book = Book::default();
            let now = Instant::now();
            // An already-answered pair stays; the pending one on the broken
            // socket is dropped unmeasured (neither answered nor lost).
            book.sent(0, 99.0, now, now);
            book.answered(Side::Router, 0, now + Duration::from_millis(2));
            book.answered(Side::Anchor, 0, now + Duration::from_millis(5));
            book.sent(1, 100.0, now, now);
            book.answered(Side::Router, 1, now + Duration::from_millis(2));

            let mut muted = false;
            let mut wakeups = 0;
            for _ in 0..10 {
                let mut pfd = libc::pollfd {
                    fd: if muted { -1 } else { one.0.as_raw_fd() },
                    events: libc::POLLIN,
                    revents: 0,
                };
                // SAFETY: valid owned descriptor or -1.
                let n = unsafe { libc::poll(&mut pfd, 1, 0) };
                if n == 0 {
                    break;
                }
                wakeups += 1;
                // Force the pure POLLHUP case even on kernels that also set POLLIN on EOF.
                let revents = pfd.revents & !libc::POLLIN;
                assert_ne!(
                    revents & libc::POLLHUP,
                    0,
                    "closed peer should report POLLHUP (got {:#x})",
                    pfd.revents
                );
                if let Some(reason) =
                    handle_poll_event(&one, Side::Anchor, revents, &mut buf, &mut book)
                {
                    muted = true;
                    report_socket_error(&control, 100.0, &reason);
                }
            }
            assert_eq!(wakeups, 1, "POLLHUP without POLLIN spun {wakeups} times");
            assert!(muted, "persistent POLLHUP must mute the fd for the tick");
            let done = book.finished(now + Duration::from_secs(20), 10.0);
            assert_eq!(
                done,
                vec![(99.0, Some(Some(3.0)))],
                "already-complete pair stays; broken socket's pending anchor pair must not be counted lost: {done:?}"
            );
            assert!(
                book.take_silent().is_empty(),
                "broken socket must not write to silent series"
            );
            assert!(
                series.lock().unwrap().is_empty(),
                "socket fault must not record a loss sample"
            );
            assert!(
                control.blocked().is_none(),
                "one socket error is a hiccup, not yet blocked"
            );

            // Second tick still broken (router side, and POLLNVAL): pending
            // pairs dropped unmeasured and ProbeControl reports blocked.
            book.sent(2, 101.0, now, now);
            book.answered(Side::Anchor, 2, now + Duration::from_millis(4));
            let reason = handle_poll_event(&one, Side::Router, libc::POLLNVAL, &mut buf, &mut book)
                .expect("POLLNVAL must mute and return a reason");
            report_socket_error(&control, 101.0, &reason);
            assert!(
                book.finished(now + Duration::from_secs(20), 10.0)
                    .is_empty()
            );
            assert!(book.take_silent().is_empty());
            assert!(
                control.blocked().is_some(),
                "persistent socket error must surface via ProbeControl::blocked()"
            );
            assert!(series.lock().unwrap().is_empty());

            // 2. Real POLLERR on a connected UDP socket hitting a closed loopback port.
            let unused = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP)).unwrap();
            unused
                .bind(&SockAddr::from(SocketAddr::new(
                    IpAddr::V4(Ipv4Addr::LOCALHOST),
                    0,
                )))
                .unwrap();
            let closed_addr = unused.local_addr().unwrap();
            drop(unused);

            let udp = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP)).unwrap();
            udp.set_nonblocking(true).unwrap();
            udp.connect(&closed_addr).unwrap();
            let _ = udp.send(b"probe");

            let mut pfd = libc::pollfd {
                fd: udp.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // Wait up to 200 ms for loopback ICMP Port Unreachable -> POLLERR.
            let n = unsafe { libc::poll(&mut pfd, 1, 200) };
            let udp_one: One = (udp, Ipv4Addr::LOCALHOST, [0u8; TOKEN_LEN]);
            let mut book2 = Book::default();
            book2.sent(2, 101.0, now, now);
            let err_revents = if n > 0 && pfd.revents & libc::POLLERR != 0 {
                pfd.revents & !libc::POLLIN
            } else {
                libc::POLLERR
            };
            let _ = handle_poll_event(&udp_one, Side::Anchor, err_revents, &mut buf, &mut book2);
            assert!(
                udp_one.0.take_error().unwrap().is_none(),
                "SO_ERROR must be cleared after POLLERR without POLLIN"
            );
            let mut after = libc::pollfd {
                fd: udp_one.0.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            let n_after = unsafe { libc::poll(&mut after, 1, 0) };
            assert_eq!(
                n_after, 0,
                "POLLERR remained asserted after drain (revents={:#x})",
                after.revents
            );
        }
    }
}

#[cfg(windows)]
pub use win::{Handles, open, run};

/// The same instrument on Windows. Each echo is its own `IcmpSendEcho2`
/// request with its own event and reply buffer, so a pair's two go out back
/// to back and each is timed on our clock, from its own send to the moment
/// its event fires, which is finer than the system's whole milliseconds.
/// The system's figure is kept as a witness instead: a reply our clock
/// read well after it is a delay of this thread, not of the network.
#[cfg(windows)]
mod win {
    use std::io;
    use std::net::{IpAddr, Ipv4Addr};
    use std::time::{Duration, Instant};

    use windows::Win32::Foundation::{
        CloseHandle, ERROR_IO_PENDING, GetLastError, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT,
    };
    use windows::Win32::NetworkManagement::IpHelper::{
        ICMP_ECHO_REPLY, IcmpCloseHandle, IcmpCreateFile, IcmpParseReplies, IcmpSendEcho2,
    };
    use windows::Win32::System::Threading::{
        CreateEventW, ResetEvent, SetEvent, WaitForMultipleObjects,
    };
    use windows::core::PCWSTR;

    use super::super::echo_ring::{HELD_PAST_GRACE_S, REPLY_WORDS, helper_timeout_ms};
    use super::super::{Pin, ProbeControl, SharedSeries, pending_grace_s, wall_now};
    use super::{Book, Side, write_silent};

    const PAYLOAD_LEN: usize = 32;
    const IP_SUCCESS: u32 = 0;
    /// Requests in flight at once: two a pair, and enough pairs for answers
    /// as slow as the grace allows at the fastest cadence (1.5 s at 0.2 s is
    /// eight pairs), twice over. `WaitForMultipleObjects` takes up to 64.
    const SLOTS: usize = 32;
    /// How much later than the system's own round trip our clock may read an
    /// answer before the reading is this thread's delay. Generous, because
    /// the system's figure is whole milliseconds; a freeze is longer.
    const LATE_READ_MS: f64 = 20.0;

    /// The ICMP helper handle and the two addresses, opened before the
    /// thread so a machine that cannot have them says so at once.
    pub struct Handles {
        icmp: HANDLE,
        router: Ipv4Addr,
        anchor: Ipv4Addr,
    }

    // SAFETY: the ICMP helper handle is a kernel handle, valid on any
    // thread; once moved into the probe's thread, only that thread uses it.
    unsafe impl Send for Handles {}

    impl Drop for Handles {
        fn drop(&mut self) {
            // SAFETY: opened by `IcmpCreateFile` in `open`, closed once here.
            unsafe {
                let _ = IcmpCloseHandle(self.icmp);
            }
        }
    }

    /// The ICMP helper has no interface to pin to (`IcmpSendEcho2Ex`
    /// takes a source address, and whether that passes over a tunnel's
    /// route for the router's subnet is unchecked), so a pinned pair is
    /// refused and the router stays unprobed (2026-10-11).
    pub fn open(router: IpAddr, anchor: IpAddr, router_pin: Option<&Pin>) -> io::Result<Handles> {
        if router_pin.is_some() {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "pinning an echo to an interface is not built for this platform",
            ));
        }
        let (IpAddr::V4(router), IpAddr::V4(anchor)) = (router, anchor) else {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "the paired probe is IPv4 only",
            ));
        };
        // SAFETY: a plain API call; `Drop` closes the handle.
        let icmp = unsafe { IcmpCreateFile() }.map_err(|e| io::Error::other(e.to_string()))?;
        Ok(Handles {
            icmp,
            router,
            anchor,
        })
    }

    /// One request's event and reply buffer, and whose request it is while
    /// the system holds it.
    struct Slot {
        event: HANDLE,
        buf: Vec<u64>,
        flight: Option<Flight>,
    }

    #[derive(Clone, Copy)]
    struct Flight {
        seq: u16,
        side: Side,
        sent: Instant,
    }

    pub fn run(h: &Handles, control: &ProbeControl, silent: &SharedSeries) -> io::Result<()> {
        let mut slots: Vec<Slot> = Vec::with_capacity(SLOTS);
        for _ in 0..SLOTS {
            // SAFETY: a manual-reset event with default security; `close`
            // closes it.
            match unsafe { CreateEventW(None, true, false, PCWSTR::null()) } {
                Ok(event) => slots.push(Slot {
                    event,
                    buf: vec![0; REPLY_WORDS],
                    flight: None,
                }),
                Err(e) => {
                    close(slots);
                    return Err(io::Error::other(e.to_string()));
                }
            }
        }
        drive(h, &mut slots, control, silent);
        close(slots);
        Ok(())
    }

    /// Close the events. A request still in flight keeps its buffer: the
    /// system may yet write its answer there, so that buffer is leaked
    /// rather than freed (256 bytes a request, at a stop).
    fn close(slots: Vec<Slot>) {
        for slot in slots {
            // SAFETY: created in `run` and closed once, here. The system
            // holds its own reference to an event it will still signal.
            unsafe {
                let _ = CloseHandle(slot.event);
            }
            if slot.flight.is_some() {
                std::mem::forget(slot.buf);
            }
        }
    }

    fn drive(h: &Handles, slots: &mut [Slot], control: &ProbeControl, silent: &SharedSeries) {
        let payload: Vec<u8> = (0..PAYLOAD_LEN).map(|i| (i & 0xff) as u8).collect();
        let mut seq: u16 = 0;
        let mut book = Book::default();
        let mut next_send = Instant::now();
        let mut last_pass = crate::awake::awake_now();
        while !control.stopped() {
            let interval = control.interval();
            let grace = pending_grace_s(interval);
            let awake = crate::awake::awake_now();
            if super::super::thread_stalled(last_pass, awake, interval) {
                // The pairs are forgotten; their requests keep their slots
                // until the system answers them, and those answers find no
                // pair.
                let n = book.forget();
                if n > 0 {
                    log::debug!("paired probe: {n} pair(s) outstanding across a stall, forgotten");
                }
                next_send = Instant::now();
            }
            last_pass = awake;
            if Instant::now() >= next_send {
                seq = seq.wrapping_add(1);
                send_pair(h, slots, control, &mut book, seq, grace, &payload);
                let step = Duration::from_secs_f64(interval);
                next_send += step;
                if next_send < Instant::now() {
                    next_send = Instant::now() + step;
                }
            }
            // Wait on every request in flight at once, never longer than
            // the next send: an answer is timed when it arrives, not when a
            // loop gets to it.
            let busy: Vec<usize> = (0..slots.len())
                .filter(|&i| slots[i].flight.is_some())
                .collect();
            let to_send = next_send.saturating_duration_since(Instant::now());
            let wait = crate::probe::reply_wait(Instant::now(), next_send, book.next_expiry(grace));
            if busy.is_empty() {
                // Nothing in flight: one sleep to the next send, which a
                // stop ends at once. Capped at 50 ms it woke this thread
                // twenty times a second between pairs (2026-10-08).
                control.sleep(to_send);
            } else {
                let events: Vec<HANDLE> = busy.iter().map(|&i| slots[i].event).collect();
                // SAFETY: every handle is a live event owned by a slot.
                let w = unsafe { WaitForMultipleObjects(&events, false, wait.as_millis() as u32) };
                let k = w.0.wrapping_sub(WAIT_OBJECT_0.0) as usize;
                if w == WAIT_TIMEOUT {
                } else if k < busy.len() {
                    complete(&mut slots[busy[k]], &mut book, Instant::now());
                } else {
                    // WAIT_FAILED, which live events never give: do not spin.
                    control.sleep(wait);
                }
            }
            // The documentation promises the event when an answer arrives
            // and says nothing of a timeout. A request still held a second
            // past the grace is let go, or every lost echo would keep its
            // slot until none were left for a pair. Its pair was already
            // closed by the grace.
            let now = Instant::now();
            for slot in slots.iter_mut() {
                let held = slot.flight.is_some_and(|f| {
                    now.saturating_duration_since(f.sent).as_secs_f64() > grace + HELD_PAST_GRACE_S
                });
                if held {
                    log::debug!("paired probe: a request the system never completed was let go");
                    retire(slot);
                }
            }
            for (wall, written) in book.finished(Instant::now(), grace) {
                if let Some(v) = written {
                    control.add(wall, v);
                }
            }
            for (wall, anchor) in book.take_silent() {
                write_silent(silent, control, wall, anchor);
            }
        }
    }

    /// One tick: an echo to each side, back to back, the order alternating.
    fn send_pair(
        h: &Handles,
        slots: &mut [Slot],
        control: &ProbeControl,
        book: &mut Book,
        seq: u16,
        grace: f64,
        payload: &[u8],
    ) {
        let wall = wall_now();
        let free: Vec<usize> = (0..slots.len())
            .filter(|&i| slots[i].flight.is_none())
            .take(2)
            .collect();
        let [a, b] = free[..] else {
            log::debug!("paired probe: every request slot is still in flight; tick skipped");
            return;
        };
        // The system's own wait ends inside the pair's grace, so a request
        // is answered or timed out before the pair is closed without it.
        let timeout_ms = helper_timeout_ms(grace);
        // Neither side always first: the order alternates by tick.
        let order = if seq % 2 == 0 {
            [(Side::Router, h.router, a), (Side::Anchor, h.anchor, b)]
        } else {
            [(Side::Anchor, h.anchor, a), (Side::Router, h.router, b)]
        };
        let mut sent = [None, None];
        let mut refused = None;
        for (k, (side, dst, i)) in order.into_iter().enumerate() {
            match request(h.icmp, &mut slots[i], dst, payload, timeout_ms) {
                Ok(at) => {
                    slots[i].flight = Some(Flight {
                        seq,
                        side,
                        sent: at,
                    });
                    sent[k] = Some((side, at));
                }
                Err(reason) => refused = Some(reason),
            }
        }
        match (sent, refused) {
            ([Some(x), Some(y)], None) => {
                control.transmitted();
                let at = |want: Side| if x.0 == want { x.1 } else { y.1 };
                book.sent(seq, wall, at(Side::Router), at(Side::Anchor));
            }
            // A pair with a half nobody sent is not a pair. The half that
            // went out keeps its slot until the system answers it, and the
            // answer finds no pair.
            (_, Some(reason)) if control.refused(wall, &reason) => {
                log::warn!("paired probe: a send was refused ({reason}); no pairs until it is not");
            }
            _ => {}
        }
    }

    /// Put one echo on the wire: `Ok` with the moment it left, or the
    /// system's refusal when nothing was sent.
    fn request(
        icmp: HANDLE,
        slot: &mut Slot,
        dst: Ipv4Addr,
        payload: &[u8],
        timeout_ms: u32,
    ) -> Result<Instant, String> {
        // SAFETY: a live event, not in use by any request.
        unsafe {
            let _ = ResetEvent(slot.event);
        }
        let at = Instant::now();
        // SAFETY: the payload outlives the call, and the reply buffer
        // belongs to the slot, which stays in flight until the event fires
        // (or is leaked at a stop), so the system never writes to memory
        // that was given back. Completion signals `slot.event`.
        let rc = unsafe {
            IcmpSendEcho2(
                icmp,
                Some(slot.event),
                None,
                None,
                u32::from_ne_bytes(dst.octets()),
                payload.as_ptr() as *const _,
                payload.len() as u16,
                None,
                slot.buf.as_mut_ptr() as *mut _,
                (slot.buf.len() * 8) as u32,
                timeout_ms,
            )
        };
        let last = unsafe { GetLastError() };
        if rc == 0 && last == ERROR_IO_PENDING {
            return Ok(at);
        }
        if rc > 0 {
            // Answered before the call returned (a loopback reply): signal
            // the event so the answer is read like any other.
            unsafe {
                let _ = SetEvent(slot.event);
            }
            return Ok(at);
        }
        Err(format!("IcmpSendEcho2 failed (error {})", last.0))
    }

    /// Free a slot whose request the system still holds. Should the system
    /// complete it after all, it would write into this buffer and signal
    /// this event, so the slot gets new ones: the old buffer is leaked and
    /// the old event's handle closed (the system keeps its own reference to
    /// an event it will signal). Without a new event the slot stays held.
    fn retire(slot: &mut Slot) {
        // SAFETY: a manual-reset event with default security, owned by the
        // slot from here on and closed by `close`.
        let Ok(fresh) = (unsafe { CreateEventW(None, true, false, PCWSTR::null()) }) else {
            return;
        };
        let old = std::mem::replace(&mut slot.event, fresh);
        // SAFETY: our handle to the old event, closed once.
        unsafe {
            let _ = CloseHandle(old);
        }
        std::mem::forget(std::mem::replace(&mut slot.buf, vec![0; REPLY_WORDS]));
        slot.flight = None;
    }

    /// A request's event fired: read the answer and tell the book.
    fn complete(slot: &mut Slot, book: &mut Book, at: Instant) {
        let Some(f) = slot.flight.take() else {
            return;
        };
        // SAFETY: the request completed, so the buffer is ours again.
        let n = unsafe {
            IcmpParseReplies(slot.buf.as_mut_ptr() as *mut _, (slot.buf.len() * 8) as u32)
        };
        if n == 0 {
            // Timed out, or failed without an answer attached.
            book.failed(f.side, f.seq);
        } else {
            // SAFETY: at least one reply, at the start of an 8-byte-aligned
            // buffer large enough for it.
            let reply = unsafe { &*(slot.buf.as_ptr() as *const ICMP_ECHO_REPLY) };
            let ours = at.saturating_duration_since(f.sent).as_secs_f64() * 1000.0;
            if reply.Status != IP_SUCCESS {
                // An ICMP error about our echo: that side is lost.
                book.failed(f.side, f.seq);
            } else if ours > reply.RoundTripTime as f64 + LATE_READ_MS {
                // The answer waited for this thread: the pair's difference
                // would be our delay, not the network's.
                book.discard(f.seq);
            } else {
                book.answered(f.side, f.seq, at);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn a_pair_writes_its_difference_and_each_leg_is_timed_from_its_own_send() {
        let t0 = Instant::now();
        let mut b = Book::default();
        // The anchor's echo left 1 ms after the router's.
        b.sent(1, 100.0, t0, t0 + ms(1));
        b.answered(Side::Router, 1, t0 + ms(77));
        assert!(
            b.finished(t0 + ms(78), 2.25).is_empty(),
            "half a pair is not finished"
        );
        b.answered(Side::Anchor, 1, t0 + ms(83));
        let done = b.finished(t0 + ms(84), 2.25);
        assert_eq!(done.len(), 1);
        let (wall, v) = done[0];
        assert_eq!(wall, 100.0);
        // Router 77 ms, internet 82 ms from its own send: 5 ms past the router.
        assert!((v.unwrap().unwrap() - 5.0).abs() < 0.01, "{v:?}");
        assert_eq!(b.in_flight(), 0);
    }

    #[test]
    fn a_silent_internet_is_a_loss_and_a_silent_router_says_nothing() {
        let t0 = Instant::now();
        let mut b = Book::default();
        b.sent(1, 1.0, t0, t0);
        b.sent(2, 1.5, t0, t0);
        b.sent(3, 2.0, t0, t0);
        b.answered(Side::Router, 1, t0 + ms(4)); // internet never answers
        b.answered(Side::Anchor, 2, t0 + ms(9)); // router never answers
        b.failed(Side::Anchor, 3); // an ICMP error about the anchor
        b.answered(Side::Router, 3, t0 + ms(4));
        let mut done = b.finished(t0 + ms(3000), 2.25);
        done.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
        assert_eq!(
            done,
            vec![(1.0, Some(None)), (1.5, None), (2.0, Some(None))]
        );
    }

    /// The loop waits for replies until the oldest open pair's grace runs
    /// out, when `finished` closes it, rather than in 50 ms steps.
    #[test]
    fn waiting_ends_when_the_oldest_open_pairs_grace_does() {
        let t0 = Instant::now();
        let mut b = Book::default();
        assert_eq!(b.next_expiry(2.25), None);
        b.sent(1, 1.0, t0, t0 + ms(1));
        b.sent(2, 1.5, t0 + ms(500), t0 + ms(501));
        assert_eq!(b.next_expiry(2.25), Some(t0 + ms(2250)));
        b.answered(Side::Router, 1, t0 + ms(4));
        b.answered(Side::Anchor, 1, t0 + ms(9));
        b.finished(t0 + ms(10), 2.25);
        assert_eq!(
            b.next_expiry(2.25),
            Some(t0 + ms(2750)),
            "the answered pair is closed"
        );
    }

    /// A pair whose router did not answer writes nothing for the far leg,
    /// and is kept apart with its anchor's outcome: beside the written pairs
    /// that is every pair's two outcomes (design/wifi-loss.md).
    #[test]
    fn a_silent_router_keeps_its_anchors_outcome_apart() {
        let t0 = Instant::now();
        let mut b = Book::default();
        b.sent(1, 1.0, t0, t0);
        b.sent(2, 1.5, t0, t0);
        b.sent(3, 2.0, t0, t0);
        b.answered(Side::Router, 1, t0 + ms(4));
        b.answered(Side::Anchor, 1, t0 + ms(9));
        b.answered(Side::Anchor, 2, t0 + ms(9)); // router silent, anchor through
        b.failed(Side::Router, 3); // router lost, anchor never answers
        let done = b.finished(t0 + ms(3000), 2.25);
        assert_eq!(done.len(), 3);
        let mut silent = b.take_silent();
        silent.sort_by(|a, b| a.0.total_cmp(&b.0));
        assert_eq!(silent.len(), 2);
        assert_eq!(silent[0].0, 1.5);
        assert!((silent[0].1.unwrap() - 9.0).abs() < 0.01);
        assert_eq!(silent[1], (2.0, None));
        assert!(b.take_silent().is_empty(), "taken once");
    }

    #[test]
    fn a_late_or_repeated_answer_changes_nothing() {
        let t0 = Instant::now();
        let mut b = Book::default();
        b.sent(7, 1.0, t0, t0);
        b.answered(Side::Router, 7, t0 + ms(3));
        b.answered(Side::Router, 7, t0 + ms(90)); // a duplicate
        b.answered(Side::Anchor, 8, t0 + ms(5)); // not ours
        b.answered(Side::Anchor, 7, t0 + ms(8));
        let done = b.finished(t0 + ms(10), 2.25);
        assert!((done[0].1.unwrap().unwrap() - 5.0).abs() < 0.01);
        // Nothing is left to answer: a reply after the pair closed is dropped.
        b.answered(Side::Anchor, 7, t0 + ms(20));
        assert!(b.finished(t0 + ms(30), 2.25).is_empty());
    }

    #[test]
    fn a_stall_forgets_what_was_in_flight() {
        let t0 = Instant::now();
        let mut b = Book::default();
        b.sent(1, 1.0, t0, t0);
        b.sent(2, 1.5, t0, t0);
        assert_eq!(b.forget(), 2);
        assert!(b.finished(t0 + ms(5000), 2.25).is_empty());
    }

    #[test]
    fn an_answer_read_too_late_drops_its_pair() {
        let t0 = Instant::now();
        let mut b = Book::default();
        b.sent(1, 1.0, t0, t0);
        b.sent(2, 1.5, t0, t0);
        b.answered(Side::Router, 1, t0 + ms(4));
        // The anchor's answer to pair 1 waited for the thread: the pair goes.
        b.discard(1);
        // Its other answer, or a repeat, finds nothing.
        b.answered(Side::Anchor, 1, t0 + ms(9));
        b.answered(Side::Router, 2, t0 + ms(4));
        b.answered(Side::Anchor, 2, t0 + ms(8));
        let done = b.finished(t0 + ms(10), 2.25);
        assert_eq!(done.len(), 1, "{done:?}");
        assert_eq!(done[0].0, 1.5);
        // Nor is it closed as a loss when its grace runs out.
        assert!(b.finished(t0 + ms(5000), 2.25).is_empty());
    }

    /// The whole instrument against loopback, where both halves of a pair
    /// are this machine: every echo is answered, and the differences are
    /// about nothing. On Windows this is `IcmpSendEcho2` itself, and CI's
    /// native job is where it first meets a real Windows. A Unix kernel
    /// that refuses unprivileged ICMP has nothing to run.
    #[test]
    fn pairs_against_loopback_are_answered_and_about_zero() {
        pairs_on_loopback(None);
    }

    /// The same with the router's echo pinned to the loopback interface,
    /// the route's own: a pinned socket is answered as before (Linux by
    /// name, macOS by index). Windows has no pin, so the pair is refused
    /// there and the router stays unprobed (2026-10-11).
    #[test]
    fn a_pinned_pair_against_loopback_is_answered_and_refused_on_windows() {
        #[cfg(unix)]
        {
            let name = if cfg!(target_os = "linux") {
                "lo"
            } else {
                "lo0"
            };
            let c = std::ffi::CString::new(name).unwrap();
            // SAFETY: a NUL-terminated name; the call reads nothing else.
            let index = unsafe { libc::if_nametoindex(c.as_ptr()) };
            let pin = super::super::Pin {
                iface: name.into(),
                index,
            };
            if super::super::icmp_unix::replies_reach(&pin).is_err() {
                // A machine filtering loopback strictly: the pin is refused.
                let refused = super::super::spawn_pair(
                    "loopback",
                    std::net::Ipv4Addr::LOCALHOST.into(),
                    std::net::Ipv4Addr::LOCALHOST.into(),
                    Some(&pin),
                    std::sync::Arc::new(std::sync::Mutex::new(crate::series::Series::new(60.0))),
                    std::sync::Arc::new(std::sync::Mutex::new(crate::series::Series::new(60.0))),
                    0.2,
                    std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
                );
                assert!(refused.is_err(), "strict reverse-path filtering refuses");
                return;
            }
            pairs_on_loopback(Some(&pin));
        }
        #[cfg(windows)]
        {
            use std::net::{IpAddr, Ipv4Addr};
            use std::sync::atomic::AtomicBool;
            use std::sync::{Arc, Mutex};
            let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
            let pin = super::super::Pin {
                iface: "Loopback".into(),
                index: 1,
            };
            let refused = super::super::spawn_pair(
                "loopback",
                lo,
                lo,
                Some(&pin),
                Arc::new(Mutex::new(crate::series::Series::new(60.0))),
                Arc::new(Mutex::new(crate::series::Series::new(60.0))),
                0.2,
                Arc::new(AtomicBool::new(false)),
            );
            assert_eq!(
                refused.err().map(|e| e.kind()),
                Some(std::io::ErrorKind::Unsupported)
            );
        }
    }

    fn pairs_on_loopback(pin: Option<&super::super::Pin>) {
        use std::net::{IpAddr, Ipv4Addr};
        use std::sync::atomic::AtomicBool;
        use std::sync::{Arc, Mutex};

        let series = Arc::new(Mutex::new(crate::series::Series::new(60.0)));
        let silent = Arc::new(Mutex::new(crate::series::Series::new(60.0)));
        let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
        let started = super::super::spawn_pair(
            "loopback",
            lo,
            lo,
            pin,
            series.clone(),
            silent.clone(),
            0.2,
            Arc::new(AtomicBool::new(false)),
        );
        let mut probe = match started {
            Ok(p) => p,
            // A pin refused for any other reason is a failure, not a skip.
            Err(e)
                if cfg!(unix)
                    && (pin.is_none() || e.kind() == std::io::ErrorKind::PermissionDenied) =>
            {
                eprintln!("no unprivileged ICMP here ({e}); nothing to run");
                return;
            }
            Err(e) => panic!("the paired probe did not start: {e}"),
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        while series.lock().unwrap().len() < 10 && Instant::now() < deadline {
            std::thread::sleep(ms(50));
        }
        probe.stop();
        let samples = series.lock().unwrap().all();
        assert!(samples.len() >= 10, "{} pairs in 10 s", samples.len());
        let mut d: Vec<f64> = samples
            .iter()
            .map(|s| s.rtt.expect("loopback answers every echo"))
            .collect();
        d.sort_by(f64::total_cmp);
        let median = d[d.len() / 2];
        assert!(median.abs() < 2.0, "median {median} ms of {d:?}");
        assert_eq!(
            silent.lock().unwrap().len(),
            0,
            "loopback answers every router echo"
        );
    }

    #[test]
    fn the_sample_rule() {
        assert_eq!(sample(Leg::Rtt(3.0), Leg::Rtt(7.5)), Some(Some(4.5)));
        assert_eq!(
            sample(Leg::Rtt(9.0), Leg::Rtt(8.0)),
            Some(Some(-1.0)),
            "one pair never decides"
        );
        assert_eq!(sample(Leg::Rtt(3.0), Leg::Lost), Some(None));
        assert_eq!(sample(Leg::Lost, Leg::Rtt(8.0)), None);
        assert_eq!(sample(Leg::Lost, Leg::Lost), None);
    }
}
