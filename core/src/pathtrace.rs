//! The path to a destination, hop by hop: the `trace` module (`trace@1`,
//! 2026-12-13), which says beside a route change whether the outbound path
//! moved.
//!
//! ICMP echoes with a rising time-to-live on the same unprivileged ICMP
//! datagram socket the latency probes use (`probe::icmp_unix`), so no
//! privilege, no raw socket and no listener. A router that drops an echo
//! whose time-to-live ran out answers *time exceeded*; on Linux a datagram
//! socket hears that only through its error queue, with `IP_RECVERR` set,
//! as `tracepath` does: the kernel quotes our echo's header (its sequence
//! number) and names the router that answered (`SO_EE_OFFENDER`). The
//! destination's own echo reply ends the trace.
//!
//! Three echoes a hop, a second's wait at most, thirty hops at most, and
//! eight unanswered hops in a row end it, so a trace costs a few seconds
//! and a few kilobytes. Every echo of one trace has the same checksum (a
//! word of its payload balances the sequence number, as Paris traceroute
//! does), and one socket a trace means one identifier: a router that
//! spreads flows across links by their first bytes keeps the whole trace
//! on one path instead of drawing a mixture of several.
//!
//! The engine ([`run_trace`]) runs over a [`TraceSocket`] and a clock it is
//! given, so its tests need neither a network nor time; the socket is
//! Linux's ([`PingSocket`]). The error queue's bytes are read by
//! [`parse_errqueue`], a parser over whatever the kernel hands back, held
//! by a fuzz target (`tests/fuzz.rs`).

use std::io;
use std::net::Ipv4Addr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::wire::TraceHop;

/// The most hops a trace tries.
pub const TRACE_MAX_HOPS: u8 = 30;
/// Echoes a hop.
pub const TRACE_ECHOES: u8 = 3;
/// How long a hop's echoes are waited for after the last is sent.
pub const TRACE_WAIT: Duration = Duration::from_millis(1000);
/// Unanswered hops in a row that end a trace short of its destination.
pub const TRACE_SILENT_STOP: u8 = 8;
/// The longest a receive waits before the stop flag is looked at again.
const STOP_LOOK: Duration = Duration::from_millis(200);

/// One trace: to `dest`, at most `max_hops`, `echoes` a hop, each hop's
/// answers waited for `wait`, ended by `silent_stop` silent hops in a row.
#[derive(Clone, Debug, PartialEq)]
pub struct TracePlan {
    pub dest: Ipv4Addr,
    pub max_hops: u8,
    pub echoes: u8,
    pub wait: Duration,
    pub silent_stop: u8,
}

impl TracePlan {
    /// The module's plan to `dest`.
    pub fn to(dest: Ipv4Addr) -> TracePlan {
        TracePlan {
            dest,
            max_hops: TRACE_MAX_HOPS,
            echoes: TRACE_ECHOES,
            wait: TRACE_WAIT,
            silent_stop: TRACE_SILENT_STOP,
        }
    }
}

/// What answered an echo.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Heard {
    /// The destination's echo reply.
    Reply,
    /// A router on the way: the echo's time-to-live ran out there.
    TimeExceeded,
    /// A router on the way could not forward it, with the ICMP code.
    Unreachable(u8),
}

/// One answer to one of this trace's echoes, by its sequence number.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Answer {
    pub seq: u16,
    pub from: Ipv4Addr,
    pub heard: Heard,
    pub at: Instant,
}

/// Where a trace's echoes go and its answers come from.
pub trait TraceSocket {
    /// Send one echo with `ttl` and `seq`.
    fn send(&mut self, ttl: u8, seq: u16) -> io::Result<()>;
    /// The next answer to one of this socket's echoes, waiting until
    /// `until` at most: `None` when nothing came by then.
    fn recv(&mut self, until: Instant) -> io::Result<Option<Answer>>;
}

/// Why a trace has no path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TraceFailure {
    /// This machine would not open the socket or send the echo
    /// (`net.ipv4.ping_group_range`, a firewall): it measured nothing.
    Refused,
    /// No socket for it on this platform or to this kind of address.
    Unsupported,
    /// Reading the answers failed.
    Receive,
    /// Stopped before it finished.
    Stopped,
}

impl TraceFailure {
    /// The record's `failure` word.
    pub fn word(self) -> &'static str {
        match self {
            TraceFailure::Refused => "refused",
            TraceFailure::Unsupported => "unsupported",
            TraceFailure::Receive => "receive",
            TraceFailure::Stopped => "stopped",
        }
    }
}

/// A trace's outcome: every hop tried from the first, unanswered ones
/// too (but none after the last answered one when the destination was
/// not reached), and whether it was; or why there is none.
#[derive(Clone, Debug, PartialEq)]
pub struct TraceResult {
    pub hops: Vec<TraceHop>,
    pub reached: bool,
    pub failure: Option<TraceFailure>,
}

impl TraceResult {
    pub fn failed(f: TraceFailure) -> TraceResult {
        TraceResult {
            hops: Vec::new(),
            reached: false,
            failure: Some(f),
        }
    }
}

/// Run one trace over `sock`, timing on `now`. `stop` ends it within
/// [`STOP_LOOK`], as a failure.
pub fn run_trace(
    sock: &mut dyn TraceSocket,
    plan: &TracePlan,
    stop: &AtomicBool,
    now: &dyn Fn() -> Instant,
) -> TraceResult {
    let echoes = plan.echoes.max(1);
    // Every echo sent: its sequence number, hop and when.
    let mut sent: Vec<(u16, u8, Instant)> = Vec::new();
    // Every answer per hop: who, how long, what.
    let mut heard: Vec<Vec<(Ipv4Addr, f64, Heard)>> = Vec::new();
    let mut seq: u16 = 0;
    let mut silent = 0u8;
    let mut end: Option<u8> = None;
    for ttl in 1..=plan.max_hops.max(1) {
        if stop.load(Ordering::Relaxed) {
            return TraceResult::failed(TraceFailure::Stopped);
        }
        heard.push(Vec::new());
        for _ in 0..echoes {
            seq = seq.wrapping_add(1);
            if let Err(e) = sock.send(ttl, seq) {
                log::debug!("trace: send at ttl {ttl}: {e}");
                return TraceResult::failed(TraceFailure::Refused);
            }
            sent.push((seq, ttl, now()));
        }
        let deadline = now() + plan.wait;
        loop {
            if stop.load(Ordering::Relaxed) {
                return TraceResult::failed(TraceFailure::Stopped);
            }
            if heard[usize::from(ttl) - 1].len() >= usize::from(echoes) {
                break;
            }
            let t = now();
            if t >= deadline {
                break;
            }
            match sock.recv(deadline.min(t + STOP_LOOK)) {
                Ok(Some(a)) => {
                    // Only one of this trace's echoes, and each once.
                    let Some(i) = sent.iter().position(|(s, ..)| *s == a.seq) else {
                        continue;
                    };
                    let (_, at_ttl, at) = sent.swap_remove(i);
                    let ms = a.at.saturating_duration_since(at).as_secs_f64() * 1000.0;
                    heard[usize::from(at_ttl) - 1].push((
                        a.from,
                        crate::round::round_half_even(ms, 3),
                        a.heard,
                    ));
                }
                Ok(None) => {}
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => {
                    log::debug!("trace: receive: {e}");
                    return TraceResult::failed(TraceFailure::Receive);
                }
            }
        }
        // The destination, or a router that cannot go on, at this hop or
        // (an answer that came late) an earlier one.
        if let Some(i) = heard.iter().position(|h| {
            h.iter().any(|(from, _, k)| {
                (*k == Heard::Reply && *from == plan.dest) || matches!(k, Heard::Unreachable(_))
            })
        }) {
            end = Some(i as u8 + 1);
            break;
        }
        if heard[usize::from(ttl) - 1].is_empty() {
            silent += 1;
            if silent >= plan.silent_stop.max(1) {
                break;
            }
        } else {
            silent = 0;
        }
    }
    let reached = end.is_some_and(|e| {
        heard[usize::from(e) - 1]
            .iter()
            .any(|(from, _, k)| *k == Heard::Reply && *from == plan.dest)
    });
    let last = match end {
        Some(e) => usize::from(e),
        // Short of the destination: the hops after the last one answered
        // say nothing a dash would not.
        None => heard
            .iter()
            .rposition(|h| !h.is_empty())
            .map_or(0, |i| i + 1),
    };
    TraceResult {
        hops: heard[..last]
            .iter()
            .enumerate()
            .map(|(i, h)| hop(i as u8 + 1, h))
            .collect(),
        reached,
        failure: None,
    }
}

/// One hop from its answers: the address that answered most (the first
/// heard on a tie), the median of its round trips, and every other
/// address that answered, in order.
fn hop(ttl: u8, answers: &[(Ipv4Addr, f64, Heard)]) -> TraceHop {
    let mut by: Vec<(Ipv4Addr, Vec<f64>)> = Vec::new();
    for (from, ms, _) in answers {
        match by.iter_mut().find(|(a, _)| a == from) {
            Some((_, v)) => v.push(*ms),
            None => by.push((*from, vec![*ms])),
        }
    }
    let Some(best) =
        (0..by.len()).max_by(|&a, &b| by[a].1.len().cmp(&by[b].1.len()).then(b.cmp(&a)))
    else {
        return TraceHop {
            ttl,
            addr: None,
            ms: None,
            others: Vec::new(),
        };
    };
    let (addr, mut times) = by.remove(best);
    times.sort_by(f64::total_cmp);
    let n = times.len();
    let median = if n % 2 == 1 {
        times[n / 2]
    } else {
        (times[n / 2 - 1] + times[n / 2]) / 2.0
    };
    let mut others: Vec<Ipv4Addr> = by.into_iter().map(|(a, _)| a).collect();
    others.sort();
    TraceHop {
        ttl,
        addr: Some(addr.to_string()),
        ms: Some(crate::round::round_half_even(median, 3)),
        others: others.iter().map(Ipv4Addr::to_string).collect(),
    }
}

/// How a path differs from the one kept before it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Difference {
    /// The first hop whose addresses differ, and the kept path's address
    /// there. `None` when only whether the destination answered changed.
    pub ttl: Option<(u8, String)>,
}

/// Whether `now` differs from the path `kept`: a hop both heard from
/// whose addresses have none in common (an unanswered hop on either side
/// is no difference, since a router may ration its answers), or the
/// destination answering on one and not the other. `None`: the same.
pub fn differs(
    kept: &[TraceHop],
    kept_reached: bool,
    now: &[TraceHop],
    now_reached: bool,
) -> Option<Difference> {
    let addrs =
        |h: &TraceHop| -> Vec<String> { h.addr.iter().chain(h.others.iter()).cloned().collect() };
    for (k, n) in kept.iter().zip(now.iter()) {
        let (a, b) = (addrs(k), addrs(n));
        if !a.is_empty() && !b.is_empty() && !a.iter().any(|x| b.contains(x)) {
            return Some(Difference {
                ttl: Some((n.ttl, k.addr.clone().unwrap_or_default())),
            });
        }
    }
    // Both reached: one path longer than the other has, at the shorter's
    // end, the destination against a router, which is a difference of
    // addresses above unless that router stayed silent; say where.
    if kept_reached && now_reached && kept.len() != now.len() {
        let at = kept.len().min(now.len());
        let from = kept.get(at.saturating_sub(1)).and_then(|h| h.addr.clone());
        if let Some(from) = from {
            return Some(Difference {
                ttl: Some((at as u8, from)),
            });
        }
        return Some(Difference { ttl: None });
    }
    (kept_reached != now_reached).then_some(Difference { ttl: None })
}

/// The ICMP sum of `data`, as the kernel computes it for an echo.
pub fn icmp_checksum(data: &[u8]) -> u16 {
    let mut sum: u32 = 0;
    let mut chunks = data.chunks_exact(2);
    for c in &mut chunks {
        sum += u32::from(u16::from_be_bytes([c[0], c[1]]));
    }
    if let [last] = chunks.remainder() {
        sum += u32::from(*last) << 8;
    }
    while (sum >> 16) != 0 {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    !(sum as u16)
}

/// The bytes after an echo's header: the socket's token, a word that
/// balances `seq` so every echo's checksum is the same, and a pattern.
pub const TRACE_PAYLOAD_LEN: usize = 16;
pub const TOKEN_LEN: usize = 8;

/// An echo request for a trace: identifier `ident` (Linux writes the
/// socket's own over it), sequence `seq`, the token, and the balancing
/// word `!seq`, so `seq + !seq` is the same `0xffff` in every echo and the
/// checksum never moves. The checksum is filled in.
pub fn echo_request(ident: u16, seq: u16, token: &[u8; TOKEN_LEN]) -> Vec<u8> {
    let mut pkt = vec![0u8; 8 + TRACE_PAYLOAD_LEN];
    pkt[0] = 8;
    pkt[4..6].copy_from_slice(&ident.to_be_bytes());
    pkt[6..8].copy_from_slice(&seq.to_be_bytes());
    pkt[8..8 + TOKEN_LEN].copy_from_slice(token);
    pkt[8 + TOKEN_LEN..10 + TOKEN_LEN].copy_from_slice(&(!seq).to_be_bytes());
    for (i, b) in pkt[10 + TOKEN_LEN..].iter_mut().enumerate() {
        *b = 0xa0 | (i as u8 & 0x0f);
    }
    let cs = icmp_checksum(&pkt);
    pkt[2..4].copy_from_slice(&cs.to_be_bytes());
    pkt
}

/// `IPPROTO_IP` and `IP_RECVERR` as Linux numbers them, and
/// `SO_EE_ORIGIN_ICMP`: written out so the parser builds and is tested on
/// every platform.
pub const SOL_IP: i32 = 0;
pub const IP_RECVERR: i32 = 11;
pub const SO_EE_ORIGIN_ICMP: u8 = 2;
const AF_INET: u16 = 2;
const ICMP_ECHO_REQUEST: u8 = 8;
const ICMP_DEST_UNREACH: u8 = 3;
const ICMP_TIME_EXCEEDED: u8 = 11;

/// What an error-queue message says, before the caller checks that it is
/// about its own destination.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Queued {
    pub seq: u16,
    pub from: Ipv4Addr,
    pub heard: Heard,
}

/// Read one message from a socket's error queue (`recvmsg` with
/// `MSG_ERRQUEUE`): `control` is its control buffer as the kernel filled
/// it (`cmsghdr`s, native byte order, aligned to the platform's word), and
/// `payload` the bytes it returned, which for an ICMP datagram socket are
/// the quoted header of our own echo. An answer only when an `IP_RECVERR`
/// message from ICMP says *time exceeded* or *unreachable*, names an IPv4
/// router, and quotes an echo request; `None` for anything else, and never
/// a read past either buffer.
pub fn parse_errqueue(control: &[u8], payload: &[u8]) -> Option<Queued> {
    const WORD: usize = std::mem::size_of::<usize>();
    let align = |n: usize| n.checked_add(WORD - 1).map(|n| n & !(WORD - 1));
    let header = align(WORD + 8)?;
    if payload.len() < 8 || payload[0] != ICMP_ECHO_REQUEST {
        return None;
    }
    let seq = u16::from_be_bytes([payload[6], payload[7]]);
    let mut at = 0usize;
    while at.checked_add(header)? <= control.len() {
        let len_bytes: [u8; WORD] = control[at..at + WORD].try_into().ok()?;
        let len = usize::from_ne_bytes(len_bytes);
        let level = i32::from_ne_bytes(control[at + WORD..at + WORD + 4].try_into().ok()?);
        let ty = i32::from_ne_bytes(control[at + WORD + 4..at + WORD + 8].try_into().ok()?);
        if len < header || at.checked_add(len)? > control.len() {
            return None;
        }
        if level == SOL_IP && ty == IP_RECVERR {
            let data = &control[at + header..at + len];
            // sock_extended_err (16 bytes), then the offender's
            // sockaddr_in (16 bytes).
            if data.len() < 32 {
                return None;
            }
            let origin = data[4];
            let icmp_type = data[5];
            let code = data[6];
            if origin != SO_EE_ORIGIN_ICMP {
                return None;
            }
            let heard = match icmp_type {
                ICMP_TIME_EXCEEDED => Heard::TimeExceeded,
                ICMP_DEST_UNREACH => Heard::Unreachable(code),
                _ => return None,
            };
            if u16::from_ne_bytes([data[16], data[17]]) != AF_INET {
                return None;
            }
            let from = Ipv4Addr::new(data[20], data[21], data[22], data[23]);
            return Some(Queued { seq, from, heard });
        }
        at = at.checked_add(align(len)?)?;
    }
    None
}

/// Linux's trace socket: an ICMP datagram socket with `IP_RECVERR` on, its
/// identifier fixed when the kernel lets it be (so traces a run apart
/// share one, and a router that spreads flows keeps them on one path), its
/// time-to-live set before each echo.
#[cfg(target_os = "linux")]
pub struct PingSocket {
    socket: socket2::Socket,
    dest: Ipv4Addr,
    token: [u8; TOKEN_LEN],
}

#[cfg(target_os = "linux")]
impl PingSocket {
    /// A socket for a trace to `dest`, its identifier `ident` when that is
    /// free (any other one otherwise).
    pub fn open(dest: Ipv4Addr, ident: u16) -> io::Result<PingSocket> {
        use socket2::{Domain, Protocol, SockAddr, Socket, Type};
        use std::os::fd::AsRawFd;
        let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::ICMPV4))?;
        let on: libc::c_int = 1;
        // SAFETY: an open owned socket, a c_int option of its own size.
        let rc = unsafe {
            libc::setsockopt(
                socket.as_raw_fd(),
                libc::IPPROTO_IP,
                libc::IP_RECVERR,
                (&on as *const libc::c_int).cast(),
                std::mem::size_of::<libc::c_int>() as libc::socklen_t,
            )
        };
        if rc != 0 {
            return Err(io::Error::last_os_error());
        }
        let fixed = SockAddr::from(std::net::SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, ident));
        if let Err(e) = socket.bind(&fixed) {
            log::debug!("trace: identifier {ident} taken ({e}); the kernel picks one");
        }
        socket.set_nonblocking(true)?;
        Ok(PingSocket {
            socket,
            dest,
            token: rand::random(),
        })
    }

    /// One message from the error queue, if any.
    fn read_errqueue(&self, at: Instant) -> io::Result<Option<Option<Answer>>> {
        use std::os::fd::AsRawFd;
        let mut name: libc::sockaddr_in = unsafe { std::mem::zeroed() };
        let mut data = [0u8; 576];
        let mut control = [0u8; 512];
        let mut iov = libc::iovec {
            iov_base: data.as_mut_ptr().cast(),
            iov_len: data.len(),
        };
        // SAFETY: a zeroed msghdr is valid; every pointer set below is to a
        // live buffer of the length given beside it.
        let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
        msg.msg_name = (&mut name as *mut libc::sockaddr_in).cast();
        msg.msg_namelen = std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t;
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = control.as_mut_ptr().cast();
        msg.msg_controllen = control.len() as _;
        // SAFETY: an open owned socket and the msghdr above.
        let n = unsafe {
            libc::recvmsg(
                self.socket.as_raw_fd(),
                &mut msg,
                libc::MSG_ERRQUEUE | libc::MSG_DONTWAIT,
            )
        };
        if n < 0 {
            let e = io::Error::last_os_error();
            return match e.kind() {
                io::ErrorKind::WouldBlock => Ok(None),
                _ => Err(e),
            };
        }
        let len = (n as usize).min(data.len());
        let clen = (msg.msg_controllen as usize).min(control.len());
        let quoted_dst = Ipv4Addr::from(u32::from_be(name.sin_addr.s_addr));
        Ok(Some(
            parse_errqueue(&control[..clen], &data[..len])
                .filter(|_| quoted_dst == self.dest)
                .map(|q| Answer {
                    seq: q.seq,
                    from: q.from,
                    heard: q.heard,
                    at,
                }),
        ))
    }
}

#[cfg(target_os = "linux")]
impl TraceSocket for PingSocket {
    fn send(&mut self, ttl: u8, seq: u16) -> io::Result<()> {
        self.socket.set_ttl_v4(u32::from(ttl))?;
        let pkt = echo_request(0, seq, &self.token);
        let to = socket2::SockAddr::from(std::net::SocketAddrV4::new(self.dest, 0));
        self.socket.send_to(&pkt, &to).map(|_| ())
    }

    fn recv(&mut self, until: Instant) -> io::Result<Option<Answer>> {
        use std::mem::MaybeUninit;
        use std::os::fd::AsRawFd;
        loop {
            let wait = until.saturating_duration_since(Instant::now());
            let mut pfd = libc::pollfd {
                fd: self.socket.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            let ms = wait.as_millis().min(i32::MAX as u128) as libc::c_int;
            // SAFETY: one valid pollfd for an open owned socket.
            let rc = unsafe { libc::poll(&mut pfd, 1, ms) };
            if rc < 0 {
                let e = io::Error::last_os_error();
                if e.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(e);
            }
            if rc == 0 {
                return Ok(None);
            }
            let at = Instant::now();
            if pfd.revents & libc::POLLERR != 0 {
                match self.read_errqueue(at)? {
                    Some(Some(a)) => return Ok(Some(a)),
                    // Someone else's, or not an answer: read on.
                    Some(None) => continue,
                    None => {}
                }
            }
            if pfd.revents & libc::POLLIN != 0 {
                let mut buf = [MaybeUninit::<u8>::uninit(); 1500];
                match self.socket.recv_from(&mut buf) {
                    Ok((n, from)) => {
                        // SAFETY: recv_from initialised the first `n` bytes.
                        let data: &[u8] =
                            unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), n) };
                        let src = from.as_socket_ipv4().map(|s| *s.ip());
                        if let Some(crate::probe::icmp_unix::Reply::Echo { seq, token, .. }) =
                            crate::probe::icmp_unix::parse_reply(data)
                            && src == Some(self.dest)
                            && token == self.token
                        {
                            return Ok(Some(Answer {
                                seq,
                                from: self.dest,
                                heard: Heard::Reply,
                                at,
                            }));
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                    Err(e) => return Err(e),
                }
            }
            if Instant::now() >= until {
                return Ok(None);
            }
        }
    }
}

/// One trace to `dest` on this machine's own socket: Linux only, IPv4
/// only. A socket this machine refuses is a failure that measured nothing.
pub fn trace(dest: std::net::IpAddr, ident: u16, stop: &AtomicBool) -> TraceResult {
    let std::net::IpAddr::V4(v4) = dest else {
        return TraceResult::failed(TraceFailure::Unsupported);
    };
    #[cfg(target_os = "linux")]
    {
        match PingSocket::open(v4, ident) {
            Ok(mut s) => run_trace(&mut s, &TracePlan::to(v4), stop, &Instant::now),
            Err(e) => {
                log::info!("trace: no socket for it: {e}");
                TraceResult::failed(TraceFailure::Refused)
            }
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (v4, ident, stop);
        TraceResult::failed(TraceFailure::Unsupported)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::collections::VecDeque;
    use std::rc::Rc;

    fn v4(a: u8, b: u8, c: u8, d: u8) -> Ipv4Addr {
        Ipv4Addr::new(a, b, c, d)
    }

    /// A fake clock, moved by the fake socket.
    #[derive(Clone)]
    struct Clock {
        base: Instant,
        ms: Rc<Cell<f64>>,
    }
    impl Clock {
        fn new() -> Clock {
            Clock {
                base: Instant::now(),
                ms: Rc::new(Cell::new(0.0)),
            }
        }
        fn now(&self) -> Instant {
            self.base + Duration::from_secs_f64(self.ms.get() / 1000.0)
        }
        fn advance(&self, ms: f64) {
            self.ms.set(self.ms.get() + ms);
        }
    }

    /// A network in a table: who answers an echo sent at each ttl, after
    /// how many milliseconds, and how; a hop absent from the table is
    /// silent. Each recv moves the clock to the next answer due, or to the
    /// deadline.
    struct Net {
        clock: Clock,
        dest: Ipv4Addr,
        /// ttl -> answers for its echoes in order: (from, ms, heard), or
        /// None for an echo nobody answers.
        path: Vec<Vec<Option<(Ipv4Addr, f64, Heard)>>>,
        sent_at_ttl: Vec<usize>,
        due: VecDeque<(f64, Answer)>,
        sent: Vec<(u8, u16)>,
        refuse_at: Option<u8>,
    }

    impl Net {
        fn new(
            clock: Clock,
            dest: Ipv4Addr,
            path: Vec<Vec<Option<(Ipv4Addr, f64, Heard)>>>,
        ) -> Net {
            Net {
                clock,
                dest,
                path,
                sent_at_ttl: vec![0; 64],
                due: VecDeque::new(),
                sent: Vec::new(),
                refuse_at: None,
            }
        }
    }

    impl TraceSocket for Net {
        fn send(&mut self, ttl: u8, seq: u16) -> io::Result<()> {
            if self.refuse_at == Some(ttl) {
                return Err(io::Error::from(io::ErrorKind::PermissionDenied));
            }
            self.sent.push((ttl, seq));
            let k = self.sent_at_ttl[usize::from(ttl)];
            self.sent_at_ttl[usize::from(ttl)] += 1;
            let answer = self
                .path
                .get(usize::from(ttl) - 1)
                .and_then(|r| r.get(k).copied().flatten());
            if let Some((from, ms, heard)) = answer {
                let at_ms = self.clock.ms.get() + ms;
                let a = Answer {
                    seq,
                    from,
                    heard,
                    at: self.clock.base + Duration::from_secs_f64(at_ms / 1000.0),
                };
                let i = self
                    .due
                    .iter()
                    .position(|(t, _)| *t > at_ms)
                    .unwrap_or(self.due.len());
                self.due.insert(i, (at_ms, a));
            }
            let _ = self.dest;
            Ok(())
        }
        fn recv(&mut self, until: Instant) -> io::Result<Option<Answer>> {
            let until_ms = until
                .saturating_duration_since(self.clock.base)
                .as_secs_f64()
                * 1000.0;
            match self.due.front() {
                Some((t, _)) if *t <= until_ms => {
                    let (t, a) = self.due.pop_front().unwrap();
                    let now = self.clock.ms.get();
                    if t > now {
                        self.clock.advance(t - now);
                    }
                    Ok(Some(a))
                }
                _ => {
                    let now = self.clock.ms.get();
                    if until_ms > now {
                        self.clock.advance(until_ms - now);
                    }
                    Ok(None)
                }
            }
        }
    }

    const DEST: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 9);

    fn te(a: Ipv4Addr, ms: f64) -> Option<(Ipv4Addr, f64, Heard)> {
        Some((a, ms, Heard::TimeExceeded))
    }
    fn reply(ms: f64) -> Option<(Ipv4Addr, f64, Heard)> {
        Some((DEST, ms, Heard::Reply))
    }

    fn run(net: &mut Net, clock: &Clock) -> TraceResult {
        let c = clock.clone();
        run_trace(
            net,
            &TracePlan::to(DEST),
            &AtomicBool::new(false),
            &move || c.now(),
        )
    }

    #[test]
    fn a_trace_names_each_hop_by_its_median_and_stops_at_the_destination() {
        let clock = Clock::new();
        let r1 = v4(198, 51, 100, 1);
        let r2 = v4(198, 51, 100, 2);
        let mut net = Net::new(
            clock.clone(),
            DEST,
            vec![
                vec![te(r1, 0.4), te(r1, 0.3), te(r1, 0.5)],
                vec![None, None, None],
                vec![te(r2, 4.0), None, te(r2, 6.0)],
                vec![reply(4.8), reply(4.9), reply(5.1)],
                vec![reply(9.0); 3],
            ],
        );
        let r = run(&mut net, &clock);
        assert_eq!(r.failure, None);
        assert!(r.reached);
        assert_eq!(r.hops.len(), 4, "{:?}", r.hops);
        assert_eq!(r.hops[0].addr.as_deref(), Some("198.51.100.1"));
        assert_eq!(r.hops[0].ms, Some(0.4));
        assert_eq!(
            r.hops[1],
            TraceHop {
                ttl: 2,
                addr: None,
                ms: None,
                others: vec![]
            }
        );
        assert_eq!(r.hops[2].ms, Some(5.0), "the median of two");
        assert_eq!(r.hops[3].addr.as_deref(), Some("192.0.2.9"));
        assert_eq!(r.hops[3].ms, Some(4.9));
        // Three echoes a hop, none at the fifth: the trace stopped.
        assert_eq!(net.sent.len(), 12);
        assert!(net.sent.iter().all(|(ttl, _)| *ttl <= 4));
        // The silent hop and the third's unanswered echo each cost the
        // wait; the others only their answers.
        let spent = clock.ms.get();
        assert!((2000.0..2100.0).contains(&spent), "{spent} ms");
    }

    #[test]
    fn a_split_hop_names_the_address_most_echoes_found_and_the_others() {
        let clock = Clock::new();
        let a = v4(198, 51, 100, 7);
        let b = v4(198, 51, 100, 3);
        let mut net = Net::new(
            clock.clone(),
            DEST,
            vec![
                vec![te(a, 1.0), te(b, 2.0), te(b, 3.0)],
                vec![reply(5.0); 3],
            ],
        );
        let r = run(&mut net, &clock);
        assert_eq!(r.hops[0].addr.as_deref(), Some("198.51.100.3"));
        assert_eq!(r.hops[0].ms, Some(2.5));
        assert_eq!(r.hops[0].others, vec!["198.51.100.7".to_string()]);
    }

    #[test]
    fn eight_silent_hops_end_a_trace_short_of_its_destination_without_their_dashes() {
        let clock = Clock::new();
        let r1 = v4(198, 51, 100, 1);
        let mut path = vec![vec![te(r1, 0.5); 3]];
        path.extend(std::iter::repeat_n(vec![None, None, None], 29));
        let mut net = Net::new(clock.clone(), DEST, path);
        let r = run(&mut net, &clock);
        assert_eq!(r.failure, None);
        assert!(!r.reached);
        assert_eq!(
            r.hops.len(),
            1,
            "the dashes after the last answer are left off"
        );
        assert_eq!(net.sent.len(), 3 * 9, "one answered hop and eight silent");
        let spent = clock.ms.get();
        assert!((8000.0..8100.0).contains(&spent), "{spent} ms");
    }

    #[test]
    fn an_unreachable_router_ends_the_trace_there_unreached() {
        let clock = Clock::new();
        let r1 = v4(198, 51, 100, 1);
        let mut net = Net::new(
            clock.clone(),
            DEST,
            vec![
                vec![te(r1, 0.5); 3],
                vec![Some((v4(198, 51, 100, 2), 3.0, Heard::Unreachable(1))); 3],
                vec![reply(5.0); 3],
            ],
        );
        let r = run(&mut net, &clock);
        assert!(!r.reached);
        assert_eq!(r.hops.len(), 2);
        assert_eq!(r.hops[1].addr.as_deref(), Some("198.51.100.2"));
    }

    #[test]
    fn a_refused_send_or_a_stop_is_a_failure_with_no_path() {
        let clock = Clock::new();
        let mut net = Net::new(clock.clone(), DEST, vec![vec![reply(1.0); 3]]);
        net.refuse_at = Some(1);
        let r = run(&mut net, &clock);
        assert_eq!(r.failure, Some(TraceFailure::Refused));
        assert!(r.hops.is_empty() && !r.reached);

        let mut net = Net::new(clock.clone(), DEST, vec![vec![reply(1.0); 3]]);
        let c = clock.clone();
        let r = run_trace(
            &mut net,
            &TracePlan::to(DEST),
            &AtomicBool::new(true),
            &move || c.now(),
        );
        assert_eq!(r.failure, Some(TraceFailure::Stopped));
        assert_eq!(TraceFailure::Stopped.word(), "stopped");
    }

    #[test]
    fn an_answer_to_an_echo_of_another_trace_or_a_second_answer_is_not_counted() {
        let clock = Clock::new();
        let mut net = Net::new(clock.clone(), DEST, vec![vec![reply(1.0); 3]]);
        // An answer to a sequence number this trace never sent, due first.
        net.due.push_back((
            0.1,
            Answer {
                seq: 999,
                from: v4(203, 0, 113, 5),
                heard: Heard::TimeExceeded,
                at: clock.now(),
            },
        ));
        let r = run(&mut net, &clock);
        assert!(r.reached);
        assert_eq!(r.hops.len(), 1);
        assert!(r.hops[0].others.is_empty());
    }

    fn hop_at(ttl: u8, addr: Option<&str>) -> TraceHop {
        TraceHop {
            ttl,
            addr: addr.map(str::to_string),
            ms: addr.map(|_| 1.0),
            others: vec![],
        }
    }

    #[test]
    fn a_path_differs_at_the_first_hop_both_heard_with_no_address_in_common() {
        let kept = vec![
            hop_at(1, Some("10.9.0.1")),
            hop_at(2, Some("198.51.100.1")),
            hop_at(3, Some("198.51.100.2")),
            hop_at(4, Some("192.0.2.9")),
        ];
        assert_eq!(differs(&kept, true, &kept, true), None);
        // A hop silent this time is no change.
        let mut quiet = kept.clone();
        quiet[1].addr = None;
        assert_eq!(differs(&kept, true, &quiet, true), None);
        // A hop moved.
        let mut moved = kept.clone();
        moved[2].addr = Some("198.51.100.66".into());
        assert_eq!(
            differs(&kept, true, &moved, true),
            Some(Difference {
                ttl: Some((3, "198.51.100.2".into()))
            })
        );
        // A split hop seen on its other link is the same hop.
        let mut split = moved.clone();
        split[2].others = vec!["198.51.100.2".into()];
        assert_eq!(differs(&kept, true, &split, true), None);
        // One hop longer: at the old destination's hop, a router.
        let mut longer = kept.clone();
        longer[3].addr = Some("198.51.100.3".into());
        longer.push(hop_at(5, Some("192.0.2.9")));
        assert_eq!(
            differs(&kept, true, &longer, true).unwrap().ttl,
            Some((4, "192.0.2.9".into()))
        );
        // The destination no longer answers.
        assert_eq!(
            differs(&kept, true, &kept[..2], false),
            Some(Difference { ttl: None })
        );
    }

    #[test]
    fn every_echo_of_a_trace_has_the_same_checksum() {
        let token = [7u8; TOKEN_LEN];
        let sums: Vec<u16> = (0..2000u16)
            .map(|s| {
                let p = echo_request(0x4854, s.wrapping_mul(97), &token);
                assert_eq!(icmp_checksum(&p), 0, "the filled-in checksum verifies");
                u16::from_be_bytes([p[2], p[3]])
            })
            .collect();
        assert!(sums.iter().all(|s| *s == sums[0]));
        let p = echo_request(1, 2, &token);
        assert_eq!(p.len(), 8 + TRACE_PAYLOAD_LEN);
        assert_eq!(&p[8..16], &token);
    }

    /// The control buffer Linux fills for a time-exceeded answer: one
    /// cmsghdr (IPPROTO_IP, IP_RECVERR), the extended error and the
    /// offender.
    pub(crate) fn control(
        origin: u8,
        icmp_type: u8,
        code: u8,
        family: u16,
        from: [u8; 4],
    ) -> Vec<u8> {
        const WORD: usize = std::mem::size_of::<usize>();
        let header = (WORD + 8).div_ceil(WORD) * WORD;
        let mut data = vec![0u8; 32];
        data[0..4].copy_from_slice(&113u32.to_ne_bytes());
        data[4] = origin;
        data[5] = icmp_type;
        data[6] = code;
        data[16..18].copy_from_slice(&family.to_ne_bytes());
        data[20..24].copy_from_slice(&from);
        let len = header + data.len();
        let mut out = Vec::new();
        out.extend_from_slice(&len.to_ne_bytes());
        out.extend_from_slice(&SOL_IP.to_ne_bytes());
        out.extend_from_slice(&IP_RECVERR.to_ne_bytes());
        out.resize(header, 0);
        out.extend_from_slice(&data);
        out
    }

    #[test]
    fn the_error_queue_names_the_router_and_the_echo_it_quotes() {
        let quote = echo_request(0, 0x0102, &[1; TOKEN_LEN]);
        let c = control(SO_EE_ORIGIN_ICMP, 11, 0, 2, [198, 51, 100, 1]);
        assert_eq!(
            parse_errqueue(&c, &quote[..8]),
            Some(Queued {
                seq: 0x0102,
                from: v4(198, 51, 100, 1),
                heard: Heard::TimeExceeded
            })
        );
        let un = control(SO_EE_ORIGIN_ICMP, 3, 1, 2, [198, 51, 100, 2]);
        assert_eq!(
            parse_errqueue(&un, &quote).unwrap().heard,
            Heard::Unreachable(1)
        );
        // Not ICMP's, not IPv4, not an error we read, not our echo.
        assert_eq!(
            parse_errqueue(&control(1, 11, 0, 2, [1, 2, 3, 4]), &quote),
            None
        );
        assert_eq!(
            parse_errqueue(&control(2, 11, 0, 10, [1, 2, 3, 4]), &quote),
            None
        );
        assert_eq!(
            parse_errqueue(&control(2, 0, 0, 2, [1, 2, 3, 4]), &quote),
            None
        );
        let mut reply = quote.clone();
        reply[0] = 0;
        assert_eq!(parse_errqueue(&c, &reply), None);
        // Cut anywhere, it reads nothing past the end.
        for n in 0..c.len() {
            assert_eq!(parse_errqueue(&c[..n], &quote), None, "cut at {n}");
        }
        // A message of another level before ours is stepped over.
        let mut two = Vec::new();
        const WORD: usize = std::mem::size_of::<usize>();
        let header = (WORD + 8).div_ceil(WORD) * WORD;
        two.extend_from_slice(&(header + 4).to_ne_bytes());
        two.extend_from_slice(&1i32.to_ne_bytes());
        two.extend_from_slice(&29i32.to_ne_bytes());
        two.resize(header + 4, 0);
        two.resize((header + 4).div_ceil(WORD) * WORD, 0);
        two.extend_from_slice(&c);
        assert_eq!(
            parse_errqueue(&two, &quote).unwrap().from,
            v4(198, 51, 100, 1)
        );
    }

    /// The real thing, by hand: `cargo test -p hopsense-core pathtrace::tests::live -- --ignored --nocapture`.
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "sends echoes to a public address"]
    fn live() {
        let dest: std::net::IpAddr = std::env::var("TRACE_TO")
            .unwrap_or_else(|_| [1, 1, 1, 1].map(|b: u8| b.to_string()).join("."))
            .parse()
            .unwrap();
        let t0 = Instant::now();
        let r = trace(dest, 0x4854, &AtomicBool::new(false));
        println!(
            "{:.2} s, reached {}, failure {:?}",
            t0.elapsed().as_secs_f64(),
            r.reached,
            r.failure
        );
        for h in &r.hops {
            println!(
                "{:>2} {:<16} {:?} {:?}",
                h.ttl,
                h.addr.as_deref().unwrap_or("-"),
                h.ms,
                h.others
            );
        }
        assert!(r.failure.is_none());
    }
}
