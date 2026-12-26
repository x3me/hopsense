//! Linux `NETLINK_SOCK_DIAG` (`inet_diag`) message builders and parsers:
//! every TCP connection on this computer with the kernel's `tcp_info`,
//! what `ss -ti` reads without privilege (the `apps` and `sockets`
//! modules, `design/apps.md`).
//!
//! Kept pure (no socket calls here) so the wire format is unit-tested and
//! fuzzed on every platform, as `nl80211.rs` is. The live socket and the
//! walk of `/proc` that names the programs are in `procsock.rs`.
//!
//! Constants are Linux UAPI `<linux/netlink.h>`, `<linux/sock_diag.h>`,
//! `<linux/inet_diag.h>` and `<linux/tcp.h>`. A connection's addresses are
//! read only to tell a loopback connection apart, and dropped as each
//! message is parsed: nothing here keeps or returns one.

pub const NLMSG_HDRLEN: usize = 16;
const NLA_HDRLEN: usize = 4;

pub const NLM_F_REQUEST: u16 = 0x0001;
const NLM_F_ROOT: u16 = 0x0100;
const NLM_F_MATCH: u16 = 0x0200;
pub const NLM_F_DUMP: u16 = NLM_F_ROOT | NLM_F_MATCH;

pub const NLMSG_ERROR: u16 = 0x0002;
pub const NLMSG_DONE: u16 = 0x0003;

/// `NETLINK_SOCK_DIAG`, the protocol of the socket asked.
pub const NETLINK_SOCK_DIAG: i32 = 4;
/// `SOCK_DIAG_BY_FAMILY`: the request and every answer.
pub const SOCK_DIAG_BY_FAMILY: u16 = 20;
/// `TCPDIAG_GETSOCK`: the older request (`struct inet_diag_req`), which the
/// kernel answers for both address families in one pass over its table
/// (`AF_UNSPEC`, its compatibility path) where the newer asks one family
/// at a time. Its answers are the same messages, typed as the request.
pub const TCPDIAG_GETSOCK: u16 = 18;
/// `struct inet_diag_req`: family, two lengths, extensions, the 48-byte
/// `inet_diag_sockid`, states and tables.
pub const COMPAT_REQ_LEN: usize = 60;

pub const AF_INET: u8 = 2;
pub const AF_INET6: u8 = 10;
pub const IPPROTO_TCP: u8 = 6;

/// `INET_DIAG_INFO`: the attribute that carries `struct tcp_info`.
pub const INET_DIAG_INFO: u16 = 2;

/// `struct inet_diag_req_v2`: family, protocol, extensions, pad, states,
/// and a 48-byte `inet_diag_sockid`.
pub const REQ_LEN: usize = 56;
/// `struct inet_diag_msg`.
pub const MSG_LEN: usize = 72;

/// The TCP states asked for: every connection that can carry data, so no
/// listening socket, no `TIME_WAIT` (a remnant with no counters, of which a
/// busy machine has thousands), no `SYN_RECV` request and no `CLOSE`.
/// `ESTABLISHED`, `SYN_SENT`, `FIN_WAIT1`, `FIN_WAIT2`, `CLOSE_WAIT`,
/// `LAST_ACK`, `CLOSING`.
pub const STATES: u32 = (1 << 1) | (1 << 2) | (1 << 4) | (1 << 5) | (1 << 8) | (1 << 9) | (1 << 11);

// `struct tcp_info` offsets, which have not moved since each field was
// added (`platform::tcpstats` holds libc's to the same numbers).
const TCPI_RTT: usize = 68;
const TCPI_BYTES_ACKED: usize = 120;
const TCPI_BYTES_RECEIVED: usize = 128;
const TCPI_MIN_RTT: usize = 148;
const TCPI_BYTES_RETRANS: usize = 208;

/// The most connections one dump is read for, loopback ones not among
/// them (they are never kept): far past any person's computer (a browser
/// with a hundred tabs holds a few hundred), and what keeps a pathological
/// table from growing the agent's memory. A table with more is cut
/// ([`Step::Cut`]), never taken for whole.
pub const MAX_SOCKETS: usize = 10_000;

/// One TCP connection as the kernel answered for it, its addresses gone.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Row {
    /// The socket's cookie: unique for the life of the boot, kept by the
    /// kernel when the socket is orphaned (its program closed it and the
    /// connection is still ending), which an inode is not.
    pub cookie: u64,
    /// The socket's inode, what a program's descriptor links to in
    /// `/proc/<pid>/fd` (`socket:[N]`); 0 once orphaned.
    pub inode: u32,
    /// The user whose socket it is.
    pub uid: u32,
    pub state: u8,
    /// Both ends are this computer: never on the network, never counted.
    pub loopback: bool,
    /// The kernel's figures, `None` from an answer without `tcp_info`.
    pub info: Option<TcpInfo>,
}

/// What `tcp_info` says, each field `None` where the kernel's answer stops
/// short of it or has not measured it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TcpInfo {
    /// The smoothed round trip, microseconds; `None` before one was timed.
    pub rtt_us: Option<u32>,
    /// The lowest round trip seen on the connection, microseconds; `None`
    /// before one was timed (the kernel's `~0`) and before kernel 4.6.
    pub min_rtt_us: Option<u32>,
    /// Bytes the peer acknowledged: this side's data delivered (4.1).
    pub bytes_acked: Option<u64>,
    /// Bytes received (4.1).
    pub bytes_received: Option<u64>,
    /// Bytes sent again (4.19).
    pub bytes_retrans: Option<u64>,
}

fn align4(n: usize) -> usize {
    (n + 3) & !3
}

fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_ne_bytes(b.get(at..at + 2)?.try_into().ok()?))
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_ne_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

fn u64_at(b: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_ne_bytes(b.get(at..at + 8)?.try_into().ok()?))
}

/// The dump request for one address family: every TCP connection in
/// [`STATES`], with `tcp_info`.
pub fn dump_request(family: u8, seq: u32) -> Vec<u8> {
    let len = NLMSG_HDRLEN + REQ_LEN;
    let mut m = Vec::with_capacity(len);
    m.extend_from_slice(&(len as u32).to_ne_bytes());
    m.extend_from_slice(&SOCK_DIAG_BY_FAMILY.to_ne_bytes());
    m.extend_from_slice(&(NLM_F_REQUEST | NLM_F_DUMP).to_ne_bytes());
    m.extend_from_slice(&seq.to_ne_bytes());
    m.extend_from_slice(&0u32.to_ne_bytes());
    m.push(family);
    m.push(IPPROTO_TCP);
    m.push(1 << (INET_DIAG_INFO - 1));
    m.push(0);
    m.extend_from_slice(&STATES.to_ne_bytes());
    m.extend_from_slice(&[0u8; 48]);
    m
}

/// The older dump request: every TCP connection of both families in
/// [`STATES`], with `tcp_info`, in one pass over the kernel's table. Half
/// the kernel's work of [`dump_request`] twice, since the table's every
/// bucket is walked once a request whatever the family (measured on a
/// laptop with 262,144 buckets: about a millisecond each walk).
pub fn compat_request(seq: u32) -> Vec<u8> {
    let len = NLMSG_HDRLEN + COMPAT_REQ_LEN;
    let mut m = Vec::with_capacity(len);
    m.extend_from_slice(&(len as u32).to_ne_bytes());
    m.extend_from_slice(&TCPDIAG_GETSOCK.to_ne_bytes());
    m.extend_from_slice(&(NLM_F_REQUEST | NLM_F_DUMP).to_ne_bytes());
    m.extend_from_slice(&seq.to_ne_bytes());
    m.extend_from_slice(&0u32.to_ne_bytes());
    m.extend_from_slice(&[0, 0, 0, 1 << (INET_DIAG_INFO - 1)]);
    m.extend_from_slice(&[0u8; 48]);
    m.extend_from_slice(&STATES.to_ne_bytes());
    m.extend_from_slice(&0u32.to_ne_bytes());
    m
}

/// What one datagram of the dump said.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// More datagrams follow.
    More,
    /// The dump is over, and every connection in it was read.
    Done,
    /// A connection past the cap was passed over: what was read is not the
    /// whole table, and the rest is not read.
    Cut,
    /// The kernel refused it, with its error code when it gave one.
    Error(Option<i32>),
}

/// Whether an address is this computer's loopback: `127.0.0.0/8`, `::1`,
/// or `::ffff:127.x.x.x`.
pub fn loopback(family: u8, addr: &[u8]) -> bool {
    match family {
        AF_INET => addr.first() == Some(&127),
        AF_INET6 if addr.len() >= 16 => {
            let ones = addr[..15].iter().all(|&b| b == 0) && addr[15] == 1;
            let mapped = addr[..10].iter().all(|&b| b == 0)
                && addr[10] == 0xff
                && addr[11] == 0xff
                && addr[12] == 127;
            ones || mapped
        }
        _ => false,
    }
}

/// `struct tcp_info` as far as `b` holds it.
pub fn tcp_info(b: &[u8]) -> TcpInfo {
    let timed = |v: Option<u32>| v.filter(|&us| us != 0 && us != u32::MAX);
    TcpInfo {
        rtt_us: timed(u32_at(b, TCPI_RTT)),
        min_rtt_us: timed(u32_at(b, TCPI_MIN_RTT)),
        bytes_acked: u64_at(b, TCPI_BYTES_ACKED),
        bytes_received: u64_at(b, TCPI_BYTES_RECEIVED),
        bytes_retrans: u64_at(b, TCPI_BYTES_RETRANS),
    }
}

/// One `inet_diag_msg` and its attributes; `None` for a message too short
/// to be one or of a family that is not IP.
pub fn parse_message(p: &[u8]) -> Option<Row> {
    if p.len() < MSG_LEN {
        return None;
    }
    let family = p[0];
    if family != AF_INET && family != AF_INET6 {
        return None;
    }
    // inet_diag_sockid at 4: sport, dport (2 + 2), src (16), dst (16),
    // if (4), cookie (2 x 4).
    let dst = &p[24..40];
    let cookie = u64::from(u32_at(p, 44)?) | (u64::from(u32_at(p, 48)?) << 32);
    let mut row = Row {
        cookie,
        inode: u32_at(p, 68)?,
        uid: u32_at(p, 64)?,
        state: p[1],
        loopback: loopback(family, dst),
        info: None,
    };
    let mut at = MSG_LEN;
    while at + NLA_HDRLEN <= p.len() {
        let len = u16_at(p, at)? as usize;
        let kind = u16_at(p, at + 2)? & 0x3fff;
        // `p.len() - at` cannot underflow: the loop's own condition.
        if len < NLA_HDRLEN || len > p.len() - at {
            break;
        }
        if kind == INET_DIAG_INFO {
            row.info = Some(tcp_info(&p[at + NLA_HDRLEN..at + len]));
        }
        at += align4(len);
    }
    Some(row)
}

/// One datagram of the dump asked with `seq`: each connection appended to
/// `out`, a loopback one never (it counts nowhere, so it takes no room);
/// the first that would make `out` hold more than `max` ends the read as
/// [`Step::Cut`].
pub fn parse_packet(buf: &[u8], seq: u32, out: &mut Vec<Row>, max: usize) -> Step {
    let mut at = 0;
    while at + NLMSG_HDRLEN <= buf.len() {
        let Some(len) = u32_at(buf, at).map(|l| l as usize) else {
            return Step::Error(None);
        };
        // Compared with what is left, never summed: a length near the top
        // of a 32-bit `usize` would wrap past the check.
        if len < NLMSG_HDRLEN || len > buf.len() - at {
            return Step::Error(None);
        }
        let kind = u16_at(buf, at + 4).unwrap_or(0);
        let ours = u32_at(buf, at + 8) == Some(seq);
        let payload = &buf[at + NLMSG_HDRLEN..at + len];
        if ours {
            match kind {
                // The dump's own result rides on its end: below zero, it
                // stopped short.
                NLMSG_DONE => {
                    return match u32_at(payload, 0).map(|c| c as i32) {
                        Some(c) if c < 0 => Step::Error(Some(c)),
                        _ => Step::Done,
                    };
                }
                NLMSG_ERROR => {
                    let code = u32_at(payload, 0).map(|c| c as i32);
                    return match code {
                        Some(0) => Step::Done,
                        c => Step::Error(c),
                    };
                }
                SOCK_DIAG_BY_FAMILY | TCPDIAG_GETSOCK => {
                    if let Some(row) = parse_message(payload).filter(|r| !r.loopback) {
                        if out.len() >= max {
                            return Step::Cut;
                        }
                        out.push(row);
                    }
                }
                _ => {}
            }
        }
        at += align4(len);
    }
    Step::More
}

/// A kernel-shaped answer for one connection, for tests: the message with
/// `tcp_info` holding `info`'s fields at their offsets, `info_len` long.
pub fn diag_message(seq: u32, r: &Row, dst: [u8; 16], family: u8, info_len: usize) -> Vec<u8> {
    let mut msg = vec![0u8; MSG_LEN];
    msg[0] = family;
    msg[1] = r.state;
    msg[24..40].copy_from_slice(&dst);
    msg[44..48].copy_from_slice(&(r.cookie as u32).to_ne_bytes());
    msg[48..52].copy_from_slice(&((r.cookie >> 32) as u32).to_ne_bytes());
    msg[64..68].copy_from_slice(&r.uid.to_ne_bytes());
    msg[68..72].copy_from_slice(&r.inode.to_ne_bytes());
    if let Some(i) = r.info {
        let mut ti = vec![0u8; info_len.max(TCPI_BYTES_RETRANS + 8)];
        let put32 = |b: &mut Vec<u8>, at: usize, v: Option<u32>| {
            b[at..at + 4].copy_from_slice(&v.unwrap_or(0).to_ne_bytes())
        };
        let put64 = |b: &mut Vec<u8>, at: usize, v: Option<u64>| {
            b[at..at + 8].copy_from_slice(&v.unwrap_or(0).to_ne_bytes())
        };
        put32(&mut ti, TCPI_RTT, i.rtt_us);
        put32(
            &mut ti,
            TCPI_MIN_RTT,
            Some(i.min_rtt_us.unwrap_or(u32::MAX)),
        );
        put64(&mut ti, TCPI_BYTES_ACKED, i.bytes_acked);
        put64(&mut ti, TCPI_BYTES_RECEIVED, i.bytes_received);
        put64(&mut ti, TCPI_BYTES_RETRANS, i.bytes_retrans);
        ti.truncate(info_len);
        let len = NLA_HDRLEN + ti.len();
        msg.extend_from_slice(&(len as u16).to_ne_bytes());
        msg.extend_from_slice(&INET_DIAG_INFO.to_ne_bytes());
        msg.extend_from_slice(&ti);
        msg.resize(align4(msg.len()), 0);
    }
    let mut out = Vec::with_capacity(NLMSG_HDRLEN + msg.len());
    out.extend_from_slice(&((NLMSG_HDRLEN + msg.len()) as u32).to_ne_bytes());
    out.extend_from_slice(&SOCK_DIAG_BY_FAMILY.to_ne_bytes());
    out.extend_from_slice(&0x2u16.to_ne_bytes()); // NLM_F_MULTI
    out.extend_from_slice(&seq.to_ne_bytes());
    out.extend_from_slice(&0u32.to_ne_bytes());
    out.extend_from_slice(&msg);
    out
}

/// The dump's end, as the kernel sends it.
pub fn done_message(seq: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity(NLMSG_HDRLEN + 4);
    out.extend_from_slice(&((NLMSG_HDRLEN + 4) as u32).to_ne_bytes());
    out.extend_from_slice(&NLMSG_DONE.to_ne_bytes());
    out.extend_from_slice(&0x2u16.to_ne_bytes());
    out.extend_from_slice(&seq.to_ne_bytes());
    out.extend_from_slice(&0u32.to_ne_bytes());
    out.extend_from_slice(&0i32.to_ne_bytes());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const V4_PEER: [u8; 16] = [198, 51, 100, 7, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    const V4_LOOP: [u8; 16] = [127, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];

    fn row(cookie: u64, inode: u32) -> Row {
        Row {
            cookie,
            inode,
            uid: 1000,
            state: 1,
            loopback: false,
            info: Some(TcpInfo {
                rtt_us: Some(12_800),
                min_rtt_us: Some(8_412),
                bytes_acked: Some(1_000_000),
                bytes_received: Some(2_724_692),
                bytes_retrans: Some(108),
            }),
        }
    }

    #[test]
    fn the_request_is_the_kernels_shape() {
        let r = dump_request(AF_INET6, 7);
        assert_eq!(r.len(), 72);
        assert_eq!(u32_at(&r, 0), Some(72));
        assert_eq!(u16_at(&r, 4), Some(SOCK_DIAG_BY_FAMILY));
        assert_eq!(u16_at(&r, 6), Some(NLM_F_REQUEST | NLM_F_DUMP));
        assert_eq!(u32_at(&r, 8), Some(7));
        assert_eq!(&r[16..20], &[AF_INET6, IPPROTO_TCP, 2, 0]);
        // No listening socket, no TIME_WAIT, no request socket.
        let states = u32_at(&r, 20).unwrap();
        for absent in [3, 6, 7, 10] {
            assert_eq!(states & (1 << absent), 0, "state {absent}");
        }
        assert_ne!(states & (1 << 1), 0, "established");
        assert!(r[24..].iter().all(|&b| b == 0));
    }

    #[test]
    fn the_older_request_asks_both_families_at_once() {
        let r = compat_request(9);
        assert_eq!(r.len(), 76);
        assert_eq!(u32_at(&r, 0), Some(76));
        assert_eq!(u16_at(&r, 4), Some(TCPDIAG_GETSOCK));
        assert_eq!(u32_at(&r, 8), Some(9));
        // No family: both. Extensions: tcp_info.
        assert_eq!(&r[16..20], &[0, 0, 0, 2]);
        assert!(r[20..68].iter().all(|&b| b == 0));
        assert_eq!(u32_at(&r, 68), Some(STATES));
        // Its answers are typed as the request, and read alike.
        let mut msg = diag_message(9, &row(7, 8), V4_PEER, AF_INET, 232);
        msg[4..6].copy_from_slice(&TCPDIAG_GETSOCK.to_ne_bytes());
        let mut out = Vec::new();
        parse_packet(&msg, 9, &mut out, 10);
        assert_eq!(out, [row(7, 8)]);
    }

    #[test]
    fn a_dump_reads_each_connection_and_drops_its_addresses() {
        let mut buf = diag_message(3, &row(0x1_0000_0002, 41), V4_PEER, AF_INET, 232);
        buf.extend(diag_message(3, &row(5, 42), V4_LOOP, AF_INET, 232));
        let mut out = Vec::new();
        assert_eq!(parse_packet(&buf, 3, &mut out, 100), Step::More);
        // The loopback connection is told apart and not kept.
        assert_eq!(out, [row(0x1_0000_0002, 41)]);
        assert!(
            parse_message(&diag_message(3, &row(5, 42), V4_LOOP, AF_INET, 232)[16..])
                .is_some_and(|r| r.loopback)
        );
        assert_eq!(parse_packet(&done_message(3), 3, &mut out, 100), Step::Done);
        // Another request's answer is not ours.
        let mut other = Vec::new();
        assert_eq!(
            parse_packet(
                &diag_message(4, &row(9, 9), V4_PEER, AF_INET, 232),
                3,
                &mut other,
                10
            ),
            Step::More
        );
        assert!(other.is_empty());
    }

    #[test]
    fn an_older_kernels_shorter_tcp_info_says_none_past_its_end() {
        // 4.2's tcp_info ends with tcpi_segs_in (offset 140): no floor, no
        // bytes sent again.
        let buf = diag_message(1, &row(1, 1), V4_PEER, AF_INET, 144);
        let mut out = Vec::new();
        parse_packet(&buf, 1, &mut out, 10);
        let i = out[0].info.unwrap();
        assert_eq!(i.rtt_us, Some(12_800));
        assert_eq!(i.bytes_received, Some(2_724_692));
        assert_eq!((i.min_rtt_us, i.bytes_retrans), (None, None));
    }

    #[test]
    fn an_untimed_connection_has_no_round_trip_rather_than_zero() {
        let mut r = row(1, 1);
        r.info = Some(TcpInfo {
            rtt_us: None,
            min_rtt_us: None,
            ..r.info.unwrap()
        });
        let buf = diag_message(1, &r, V4_PEER, AF_INET, 232);
        let mut out = Vec::new();
        parse_packet(&buf, 1, &mut out, 10);
        let i = out[0].info.unwrap();
        assert_eq!((i.rtt_us, i.min_rtt_us), (None, None));
    }

    #[test]
    fn loopback_is_told_in_both_families() {
        let mut v6 = [0u8; 16];
        v6[15] = 1;
        assert!(loopback(AF_INET6, &v6));
        let mut mapped = [0u8; 16];
        mapped[10] = 0xff;
        mapped[11] = 0xff;
        mapped[12..].copy_from_slice(&[127, 0, 0, 53]);
        assert!(loopback(AF_INET6, &mapped));
        let mut global = [0u8; 16];
        global[0] = 0x20;
        global[1] = 0x01;
        assert!(!loopback(AF_INET6, &global));
        assert!(!loopback(AF_INET, &V4_PEER));
    }

    /// Five connections and the dump's end in one datagram, read with room
    /// for three: three of five is never the whole table.
    #[test]
    fn a_table_past_the_cap_is_never_done() {
        let mut buf = Vec::new();
        for c in 0..5 {
            buf.extend(diag_message(2, &row(c, c as u32), V4_PEER, AF_INET, 232));
        }
        buf.extend(done_message(2));
        let mut out = Vec::new();
        let step = parse_packet(&buf, 2, &mut out, 3);
        assert_ne!(
            step,
            Step::Done,
            "three of five read is not the whole table"
        );
        assert_eq!(step, Step::Cut);
        assert_eq!(out.len(), 3);
    }

    /// A loopback connection never counts, so it takes no room under the
    /// cap: three of them cannot push a real connection out.
    #[test]
    fn loopback_takes_no_room_under_the_cap() {
        let mut buf = Vec::new();
        for c in 0..3 {
            buf.extend(diag_message(2, &row(c, c as u32), V4_LOOP, AF_INET, 232));
        }
        buf.extend(diag_message(2, &row(9, 9), V4_PEER, AF_INET, 232));
        buf.extend(done_message(2));
        let mut out = Vec::new();
        let step = parse_packet(&buf, 2, &mut out, 3);
        assert_eq!(
            out.iter().map(|r| r.cookie).collect::<Vec<_>>(),
            [9],
            "the real connection is kept and no loopback one is stored"
        );
        assert_eq!(step, Step::Done);
    }

    /// A message length past the datagram, however large, is refused
    /// without arithmetic that could wrap on a 32-bit target.
    #[test]
    fn a_length_that_would_wrap_is_refused() {
        for len in [u32::MAX, u32::MAX - 15, 0x8000_0000] {
            let mut bad = diag_message(2, &row(1, 1), V4_PEER, AF_INET, 232);
            bad[0..4].copy_from_slice(&len.to_ne_bytes());
            assert_eq!(parse_packet(&bad, 2, &mut Vec::new(), 1), Step::Error(None));
            // And after a whole message, at an offset into the datagram.
            let mut two = diag_message(2, &row(1, 1), V4_PEER, AF_INET, 232);
            let at = two.len();
            two.extend(diag_message(2, &row(2, 2), V4_PEER, AF_INET, 232));
            two[at..at + 4].copy_from_slice(&len.to_ne_bytes());
            let mut out = Vec::new();
            assert_eq!(parse_packet(&two, 2, &mut out, 10), Step::Error(None));
        }
    }

    #[test]
    fn errors_and_bounds() {
        let mut err = done_message(2);
        err[4..6].copy_from_slice(&NLMSG_ERROR.to_ne_bytes());
        err[16..20].copy_from_slice(&(-13i32).to_ne_bytes());
        assert_eq!(
            parse_packet(&err, 2, &mut Vec::new(), 1),
            Step::Error(Some(-13))
        );
        // A length past the datagram is no answer.
        let mut bad = diag_message(2, &row(1, 1), V4_PEER, AF_INET, 232);
        bad[0..4].copy_from_slice(&10_000u32.to_ne_bytes());
        assert_eq!(parse_packet(&bad, 2, &mut Vec::new(), 1), Step::Error(None));
        // Past the cap, the read is cut.
        let mut buf = Vec::new();
        for c in 0..5 {
            buf.extend(diag_message(2, &row(c, c as u32), V4_PEER, AF_INET, 232));
        }
        let mut out = Vec::new();
        assert_eq!(parse_packet(&buf, 2, &mut out, 3), Step::Cut);
        assert_eq!(out.len(), 3);
    }
}
