//! ICMP echo over an unprivileged datagram socket
//! (`socket(AF_INET, SOCK_DGRAM, IPPROTO_ICMP)`), the path Apple's own
//! `ping` takes when not root and the one Linux permits through
//! `net.ipv4.ping_group_range`. No raw socket, no privilege, no listener.
//!
//! Timing is the reference's: one probe every `interval`, and a probe still
//! unanswered after `interval * 2.5 + 1.0` counted as lost at the time it
//! was sent. Matching is not the reference's, because the reference had one
//! `ping` process per target and we have several sockets in one process
//! that the kernel does not keep apart — see [`Reply`].
//!
//! A send the kernel refuses records **nothing**. It never reached the wire,
//! so it measured nothing; calling it a lost packet blames the subscriber's
//! router for this machine's refusal. See [`super::Blocked`].

use std::io;
use std::mem::MaybeUninit;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::{Duration, Instant};

use socket2::{Domain, Protocol, SockAddr, Socket, Type};

use super::{Pending, Pin, ProbeControl, pending_grace_s, wall_now};

const PAYLOAD_LEN: usize = 56;
/// The token this socket writes at the head of every payload, and the only
/// thing that reliably says a reply is ours. See [`Reply`].
pub(crate) const TOKEN_LEN: usize = 8;
const ICMP_ECHO_REQUEST: u8 = 8;
const ICMP_ECHO_REPLY: u8 = 0;
const ICMP_DEST_UNREACH: u8 = 3;
const ICMP_TIME_EXCEEDED: u8 = 11;

fn checksum(data: &[u8]) -> u16 {
    let mut sum: u32 = 0;
    let mut chunks = data.chunks_exact(2);
    for c in &mut chunks {
        sum += u16::from_be_bytes([c[0], c[1]]) as u32;
    }
    if let [last] = chunks.remainder() {
        sum += (*last as u32) << 8;
    }
    while (sum >> 16) != 0 {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    !(sum as u16)
}

pub(crate) fn echo_request(ident: u16, seq: u16, token: &[u8; TOKEN_LEN]) -> Vec<u8> {
    let mut pkt = vec![0u8; 8 + PAYLOAD_LEN];
    pkt[0] = ICMP_ECHO_REQUEST;
    pkt[4..6].copy_from_slice(&ident.to_be_bytes());
    pkt[6..8].copy_from_slice(&seq.to_be_bytes());
    // The token first: an echo reply must return the payload verbatim, so
    // this is what identifies the reply as this socket's. Then a
    // recognisable pattern; the kernel ignores it, middleboxes rarely do.
    pkt[8..8 + TOKEN_LEN].copy_from_slice(token);
    for (i, b) in pkt[8 + TOKEN_LEN..].iter_mut().enumerate() {
        *b = (i & 0xff) as u8;
    }
    let cs = checksum(&pkt);
    pkt[2..4].copy_from_slice(&cs.to_be_bytes());
    pkt
}

/// What a received datagram turned out to be.
///
/// The identifier is deliberately **not** how a reply is matched. Linux
/// rewrites it to the socket's own port on send; Darwin preserves what we
/// wrote, which means every probe in this process carries the same one
/// (`pid & 0xffff`). Worse, Darwin hands every ICMP datagram socket on the
/// host a copy of every ICMP message that arrives, so a socket probing the
/// gateway is also handed the replies meant for the socket probing
/// 1.1.1.1 — with the same identifier and a sequence counter running in
/// lockstep with its own. Matching on identifier and sequence therefore
/// lets two instruments swap RTTs, which is a result wrong in direction.
/// The identifier is still sent, because that is what a packet capture and
/// a middlebox expect to see; it is just never trusted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reply {
    /// An echo reply, with the first [`TOKEN_LEN`] payload bytes it echoed
    /// back. Ours only if that token is the one this socket writes.
    Echo {
        ident: u16,
        seq: u16,
        token: [u8; TOKEN_LEN],
    },
    /// An ICMP error quoting an echo request. A quote carries only the
    /// original IP header and the first eight bytes of the datagram — the
    /// ICMP header, no payload — so there is no token to check. The
    /// quoted **destination** stands in for it: an error about a request
    /// we did not address to our target is not about our probe.
    Error {
        ty: u8,
        quoted_dst: Ipv4Addr,
        ident: u16,
        seq: u16,
    },
}

/// Parse a received datagram, if it is an echo reply or an error quoting an
/// echo request.
///
/// The two kernels hand a `SOCK_DGRAM`/`IPPROTO_ICMP` socket different
/// bytes: Linux delivers the ICMP message alone, Darwin delivers the IPv4
/// header followed by the ICMP message. An IPv4 header is recognised by its
/// version nibble and skipped by its IHL, so both shapes parse the same way.
pub fn parse_reply(data: &[u8]) -> Option<Reply> {
    let mut off = 0;
    if !data.is_empty() && data[0] >> 4 == 4 && data.len() >= 20 {
        off = ((data[0] & 0x0f) as usize) * 4;
    }
    if data.len() < off + 8 {
        return None;
    }
    let ty = data[off];
    match ty {
        ICMP_ECHO_REPLY => {
            // Everything we send carries a token, so a reply too short to
            // hold one cannot be an answer to one of our requests.
            let payload = off + 8;
            if data.len() < payload + TOKEN_LEN {
                return None;
            }
            let mut token = [0u8; TOKEN_LEN];
            token.copy_from_slice(&data[payload..payload + TOKEN_LEN]);
            Some(Reply::Echo {
                ident: u16::from_be_bytes([data[off + 4], data[off + 5]]),
                seq: u16::from_be_bytes([data[off + 6], data[off + 7]]),
                token,
            })
        }
        ICMP_DEST_UNREACH | ICMP_TIME_EXCEEDED => {
            // The original IP header and the first 8 bytes of our request.
            let inner = off + 8;
            if data.len() < inner + 20 {
                return None;
            }
            let ihl = ((data[inner] & 0x0f) as usize) * 4;
            let icmp = inner + ihl;
            if data.len() < icmp + 8 || data[icmp] != ICMP_ECHO_REQUEST {
                return None;
            }
            let dst: [u8; 4] = data[inner + 16..inner + 20].try_into().ok()?;
            Some(Reply::Error {
                ty,
                quoted_dst: Ipv4Addr::from(dst),
                ident: u16::from_be_bytes([data[icmp + 4], data[icmp + 5]]),
                seq: u16::from_be_bytes([data[icmp + 6], data[icmp + 7]]),
            })
        }
        _ => None,
    }
}

/// An echo socket, pinned to `pin`'s interface when there is one.
pub(crate) fn open(pin: Option<&Pin>) -> io::Result<Socket> {
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::ICMPV4))?;
    if let Some(p) = pin {
        pin_to(&socket, p)?;
    }
    Ok(socket)
}

/// Pin a socket's packets to one interface: they leave by it, and only what
/// arrives on it is read, whatever the routing table says about the
/// destination. A route lookup scoped to the interface finds its own
/// subnet's route, so a tunnel's route for the same subnet is passed over.
#[cfg(any(target_os = "linux", target_os = "android"))]
pub(crate) fn pin_to(socket: &Socket, pin: &Pin) -> io::Result<()> {
    if pin.iface.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "no interface name to pin to",
        ));
    }
    socket.bind_device(Some(pin.iface.as_bytes()))
}

#[cfg(target_vendor = "apple")]
pub(crate) fn pin_to(socket: &Socket, pin: &Pin) -> io::Result<()> {
    let index = std::num::NonZeroU32::new(pin.index).ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidInput, "no interface index to pin to")
    })?;
    socket.bind_device_by_index_v4(Some(index))
}

#[cfg(not(any(target_os = "linux", target_os = "android", target_vendor = "apple")))]
pub(crate) fn pin_to(_socket: &Socket, _pin: &Pin) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "pinning an echo to an interface is not built for this platform",
    ))
}

/// Whether the router's replies can reach an echo pinned to `pin`'s
/// interface. On Linux they cannot under strict reverse-path filtering
/// (`rp_filter` 1): the reply arrives on the physical link while the
/// tunnel's route claims the router, so the kernel drops every one, and
/// the router's leg would read as total loss, the fault blamed on the
/// router (a network namespace showed it on 2026-10-11: 40 echoes pinned,
/// none answered; 45 of 45 with the link loose). Refused then, so the
/// router stays unprobed instead. Elsewhere there is no such filter.
#[cfg(any(target_os = "linux", target_os = "android"))]
pub(crate) fn replies_reach(pin: &Pin) -> io::Result<()> {
    let name = pin.iface.as_str();
    if name.is_empty() || name == "." || name == ".." || name.contains('/') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not an interface name",
        ));
    }
    match (rp_filter("all"), rp_filter(name)) {
        (Some(all), Some(own)) if !strict_reverse_path(all, own) => Ok(()),
        (Some(_), Some(_)) => Err(io::Error::other(format!(
            "strict reverse-path filtering on {name} would drop the router's replies"
        ))),
        _ => Err(io::Error::other(format!(
            "reverse-path filtering on {name} could not be read"
        ))),
    }
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
pub(crate) fn replies_reach(_pin: &Pin) -> io::Result<()> {
    Ok(())
}

/// One interface's `rp_filter`, read bounded from `/proc`.
#[cfg(any(target_os = "linux", target_os = "android"))]
fn rp_filter(conf: &str) -> Option<u8> {
    use std::io::Read;
    let mut s = String::new();
    std::fs::File::open(format!("/proc/sys/net/ipv4/conf/{conf}/rp_filter"))
        .ok()?
        .take(8)
        .read_to_string(&mut s)
        .ok()?;
    s.trim().parse().ok()
}

/// The kernel filters by the larger of `all` and the interface's own
/// setting (`Documentation/networking/ip-sysctl.rst`); 1 is strict, 2
/// loose, 0 off.
#[cfg(any(target_os = "linux", target_os = "android"))]
fn strict_reverse_path(all: u8, own: u8) -> bool {
    all.max(own) == 1
}

pub fn run(target: IpAddr, pin: Option<&Pin>, control: &ProbeControl) -> io::Result<()> {
    let IpAddr::V4(v4) = target else {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "IPv6 ICMP is not implemented yet",
        ));
    };
    let socket = open(pin)?;
    socket.set_read_timeout(Some(super::REPLY_WAIT_MAX))?;
    let dest = SockAddr::from(SocketAddr::new(IpAddr::V4(v4), 0));
    let ident = (std::process::id() & 0xffff) as u16;
    // Fresh per socket, so no other instrument in this process — nor a
    // previous incarnation of this one after a restart — can be mistaken
    // for it. See [`Reply`] for why the identifier cannot do this job.
    let token: [u8; TOKEN_LEN] = rand::random();
    let mut seq: u16 = 0;
    let mut pending = Pending::new();
    let mut next_send = Instant::now();
    let mut buf = [MaybeUninit::<u8>::uninit(); 1500];

    let mut last_pass = crate::awake::awake_now();
    while !control.stopped() {
        let interval = control.interval();
        let awake = crate::awake::awake_now();
        if super::thread_stalled(last_pass, awake, interval) {
            // This thread did not run: see `thread_stalled`. Before the
            // receive below, so a reply buffered during the freeze finds
            // nothing pending and is not timed across it.
            let n = pending.forget();
            if n > 0 {
                log::debug!("icmp to {target}: {n} probe(s) outstanding across a stall, forgotten");
            }
            next_send = Instant::now();
        }
        last_pass = awake;
        let now = Instant::now();
        if now >= next_send {
            seq = seq.wrapping_add(1);
            let pkt = echo_request(ident, seq, &token);
            let wall = wall_now();
            match socket.send_to(&pkt, &dest) {
                Ok(_) => {
                    control.transmitted();
                    pending.push(seq, Instant::now(), wall);
                }
                Err(e) => {
                    // Nothing reached the wire, so nothing was asked and
                    // nothing can be called lost. Recording a loss here
                    // reports the subscriber's router as 100 % packet loss
                    // when the refusal was ours — a macOS Local Network
                    // denial answers `sendto` to an on-link address with
                    // EHOSTUNREACH while the internet keeps working — and
                    // the arbiter then opens "Router stopped answering
                    // pings" about a router that never heard from us. The
                    // reference records nothing here; so do we, and we say
                    // why through `blocked`.
                    if control.refused(wall, &e.to_string()) {
                        log::warn!(
                            "icmp to {target}: the send was refused ({e}); this machine is not \
                             putting probes on the wire, so the leg reads unknown — it is not \
                             packet loss and not the router"
                        );
                    } else {
                        log::debug!("icmp send to {target}: {e}");
                    }
                }
            }
            // Keep the cadence absolute; never let a slow tick pile up sends.
            let step = Duration::from_secs_f64(interval);
            next_send += step;
            if next_send < Instant::now() {
                next_send = Instant::now() + step;
            }
        }
        // With no echo outstanding there is nothing to read: whatever
        // arrives meanwhile is another socket's (Darwin hands every ICMP
        // datagram socket a copy) or a late duplicate, and is read and
        // dropped after the next send. So sleep to that send, which a stop
        // ends at once, and read the socket only while a reply is awaited.
        // Polling between probes too woke this thread twenty times a second
        // (2026-10-08).
        if pending.is_empty() {
            control.sleep(next_send.saturating_duration_since(Instant::now()));
            continue;
        }
        // Until the reply, the next send or the oldest echo's grace, not in
        // 50 ms steps (`reply_wait`).
        let wait = super::reply_wait(
            Instant::now(),
            next_send,
            pending.next_expiry(pending_grace_s(interval)),
        );
        if let Err(e) = socket.set_read_timeout(Some(wait)) {
            log::debug!("icmp to {target}: read timeout: {e}");
        }
        match socket.recv_from(&mut buf) {
            Ok((n, from)) => {
                // SAFETY: recv_from initialised the first `n` bytes.
                let data: &[u8] =
                    unsafe { std::slice::from_raw_parts(buf.as_ptr() as *const u8, n) };
                let src = from.as_socket_ipv4().map(|s| *s.ip());
                match parse_reply(data) {
                    // Ours only if it came from the address we probed and
                    // carries the token this socket writes. Both checks
                    // matter: the source alone lets a second instrument
                    // probing the same target steal replies, and the token
                    // alone would accept a reply forwarded from elsewhere.
                    Some(Reply::Echo {
                        seq: rseq,
                        token: t,
                        ..
                    }) if src == Some(v4) && t == token => {
                        if let Some((sent, _)) = pending.take(rseq) {
                            let rtt = sent.elapsed().as_secs_f64() * 1000.0;
                            control.add(wall_now(), Some(crate::round::round_half_even(rtt, 3)));
                        }
                    }
                    // An error is ours if the request it quotes was
                    // addressed to our target. The quoting router's own
                    // address is some intermediate hop and is not ours to
                    // check.
                    Some(Reply::Error {
                        quoted_dst,
                        seq: rseq,
                        ..
                    }) if quoted_dst == v4 => {
                        if let Some((_, wall_sent)) = pending.take(rseq) {
                            control.add(wall_sent, None);
                        }
                    }
                    // Somebody else's: this kernel hands every ICMP
                    // datagram socket on the host a copy of every ICMP
                    // message that arrives.
                    _ => {}
                }
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) => {}
            Err(e) if matches!(e.kind(), io::ErrorKind::Interrupted) => {}
            Err(e) => {
                // A queued ICMP error (host unreachable) surfaces here on
                // some kernels; the probe it belongs to expires below.
                log::debug!("icmp recv: {e}");
            }
        }
        pending.expire(pending_grace_s(interval), control);
    }
    pending.drain_as_lost(control);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN: [u8; TOKEN_LEN] = [0xde, 0xad, 0xbe, 0xef, 0x01, 0x02, 0x03, 0x04];
    const OTHER_TOKEN: [u8; TOKEN_LEN] = [0x99; TOKEN_LEN];

    /// Strict is 1 by the larger of the two: this laptop's `all` 1 with
    /// `wlo1` 2 is loose and its pinned router answered; a fresh network
    /// namespace's 1 and 1 dropped every reply.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    #[test]
    fn reverse_path_filtering_is_strict_only_at_one() {
        assert!(!strict_reverse_path(1, 2), "the Zenbook's wlo1");
        assert!(strict_reverse_path(1, 1), "a fresh namespace");
        assert!(strict_reverse_path(1, 0), "all decides when larger");
        assert!(strict_reverse_path(0, 1));
        assert!(!strict_reverse_path(0, 0));
        assert!(!strict_reverse_path(2, 1), "loose anywhere is loose");
    }

    /// A name that could walk out of `/proc/sys/net/ipv4/conf` is refused
    /// before any read; a real interface reads (Linux).
    #[cfg(any(target_os = "linux", target_os = "android"))]
    #[test]
    fn only_an_interface_name_is_read() {
        for bad in ["", ".", "..", "../all", "a/b"] {
            let pin = Pin {
                iface: bad.into(),
                index: 1,
            };
            let e = replies_reach(&pin).unwrap_err();
            assert_eq!(e.kind(), io::ErrorKind::InvalidInput, "{bad:?}");
        }
        assert!(rp_filter("lo").is_some(), "lo's rp_filter reads");
        assert!(rp_filter("hs-nowhere0").is_none());
    }

    /// An echo reply carrying `token`, in the Linux shape: the ICMP message
    /// alone, identifier rewritten by the kernel to the socket's port
    /// (0x9c41 here), our sequence kept.
    fn linux_echo(seq: u16, token: &[u8; TOKEN_LEN]) -> Vec<u8> {
        let mut v = vec![ICMP_ECHO_REPLY, 0, 0x3e, 0x9d, 0x9c, 0x41, 0, 0];
        v[6..8].copy_from_slice(&seq.to_be_bytes());
        v.extend_from_slice(token);
        v
    }

    /// The Darwin shape: a 20-byte IPv4 header (version 4, IHL 5, proto 1)
    /// then the same ICMP message, with the identifier we sent preserved.
    fn darwin_echo(src: Ipv4Addr, seq: u16, token: &[u8; TOKEN_LEN]) -> Vec<u8> {
        let mut ip = vec![
            0x45, 0x00, 0x00, 0x24, 0xab, 0xcd, 0x00, 0x00, 0x40, 0x01, 0x00, 0x00,
        ];
        ip.extend_from_slice(&src.octets());
        ip.extend_from_slice(&Ipv4Addr::new(192, 168, 1, 20).octets());
        let mut icmp = vec![ICMP_ECHO_REPLY, 0, 0x3e, 0x9d, 0x12, 0x34, 0, 0];
        icmp[6..8].copy_from_slice(&seq.to_be_bytes());
        icmp.extend_from_slice(token);
        ip.extend(icmp);
        ip
    }

    /// An ICMP error quoting an echo request that was addressed to `dst`.
    fn error_quoting(ty: u8, dst: Ipv4Addr, ident: u16, seq: u16) -> Vec<u8> {
        let mut out = vec![ty, 1, 0, 0, 0, 0, 0, 0];
        let mut inner_ip = vec![0u8; 20];
        inner_ip[0] = 0x45;
        inner_ip[12..16].copy_from_slice(&Ipv4Addr::new(192, 168, 1, 20).octets());
        inner_ip[16..20].copy_from_slice(&dst.octets());
        out.extend(inner_ip);
        let mut req = vec![ICMP_ECHO_REQUEST, 0, 0, 0, 0, 0, 0, 0];
        req[4..6].copy_from_slice(&ident.to_be_bytes());
        req[6..8].copy_from_slice(&seq.to_be_bytes());
        out.extend(req);
        out
    }

    #[test]
    fn request_checksum_verifies() {
        let pkt = echo_request(0x1234, 7, &TOKEN);
        assert_eq!(checksum(&pkt), 0);
        let mut r = pkt.clone();
        r[0] = ICMP_ECHO_REPLY;
        assert_eq!(
            parse_reply(&r),
            Some(Reply::Echo {
                ident: 0x1234,
                seq: 7,
                token: TOKEN
            })
        );
    }

    #[test]
    fn parses_the_linux_shape() {
        assert_eq!(
            parse_reply(&linux_echo(42, &TOKEN)),
            Some(Reply::Echo {
                ident: 0x9c41,
                seq: 42,
                token: TOKEN
            })
        );
    }

    #[test]
    fn parses_the_darwin_shape_with_ip_header() {
        let src = Ipv4Addr::new(192, 168, 1, 1);
        assert_eq!(
            parse_reply(&darwin_echo(src, 42, &TOKEN)),
            Some(Reply::Echo {
                ident: 0x1234,
                seq: 42,
                token: TOKEN
            })
        );
        // An IHL of 6 (options present) moves the ICMP message by four bytes.
        let mut with_options = darwin_echo(src, 42, &TOKEN);
        with_options[0] = 0x46;
        with_options.splice(20..20, [0u8; 4]);
        assert_eq!(
            parse_reply(&with_options),
            Some(Reply::Echo {
                ident: 0x1234,
                seq: 42,
                token: TOKEN
            })
        );
        // A header claiming more than the datagram holds parses nothing.
        assert_eq!(parse_reply(&darwin_echo(src, 42, &TOKEN)[..22]), None);
    }

    /// The token is the whole point: on Darwin every ICMP datagram socket
    /// on the host is handed every reply, every probe in the process sends
    /// the same identifier, and the sequence counters run in lockstep — so
    /// without it the gateway instrument accepts the internet anchor's
    /// reply and reports the anchor's RTT as the Wi-Fi leg's.
    #[test]
    fn an_echo_reply_carrying_another_probes_token_is_not_ours() {
        let ours = TOKEN;
        let seen = parse_reply(&linux_echo(42, &OTHER_TOKEN)).unwrap();
        match seen {
            Reply::Echo { token, seq, ident } => {
                assert_eq!((seq, ident), (42, 0x9c41), "same seq and ident as ours");
                assert_ne!(token, ours, "and yet it is a different probe's reply");
            }
            other => panic!("expected an echo reply, got {other:?}"),
        }
        // A reply too short to carry a token cannot be an answer to one of
        // our requests, which always carry one.
        assert_eq!(parse_reply(&linux_echo(42, &TOKEN)[..12]), None);
    }

    #[test]
    fn parses_errors_quoting_our_request_in_both_shapes() {
        let dst = Ipv4Addr::new(1, 1, 1, 1);
        let unreach = error_quoting(ICMP_DEST_UNREACH, dst, 0x1234, 9);
        assert_eq!(
            parse_reply(&unreach),
            Some(Reply::Error {
                ty: ICMP_DEST_UNREACH,
                quoted_dst: dst,
                ident: 0x1234,
                seq: 9
            })
        );
        let mut darwin = vec![0u8; 20];
        darwin[0] = 0x45;
        darwin.extend(&unreach);
        assert_eq!(
            parse_reply(&darwin),
            Some(Reply::Error {
                ty: ICMP_DEST_UNREACH,
                quoted_dst: dst,
                ident: 0x1234,
                seq: 9
            })
        );
        assert_eq!(parse_reply(&[1, 2, 3]), None);
        assert_eq!(parse_reply(&[]), None);
    }

    /// An error has no payload to carry a token — a quote is only the IP
    /// header and eight bytes — so the quoted destination is what says
    /// whose probe it was about. Without that check a "destination
    /// unreachable" about the internet anchor is recorded as a lost
    /// gateway probe.
    #[test]
    fn an_error_quoting_another_targets_request_is_not_ours() {
        let ours = Ipv4Addr::new(192, 168, 10, 1);
        let theirs = Ipv4Addr::new(1, 1, 1, 1);
        let e = error_quoting(ICMP_TIME_EXCEEDED, theirs, 0x1234, 9);
        match parse_reply(&e).unwrap() {
            Reply::Error {
                quoted_dst, seq, ..
            } => {
                assert_eq!(seq, 9, "a sequence we do have outstanding");
                assert_ne!(quoted_dst, ours, "but about somebody else's target");
            }
            other => panic!("expected an error, got {other:?}"),
        }
    }
}
