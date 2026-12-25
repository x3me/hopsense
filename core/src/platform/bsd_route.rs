//! macOS per-destination route reads, as pure byte builders and parsers so
//! the layouts are unit-tested on every platform (the macOS backend is only
//! type-checked off a Mac). The live calls are in `macos.rs`.
//!
//! - `RTM_GET` on a `PF_ROUTE` socket is what `route -n get <dst>` sends
//!   (`route.c`, `rtmsg()`): an `rt_msghdr`, then `RTA_DST` and an empty
//!   `RTA_IFP` `sockaddr_dl`, which asks the kernel to name the interface in
//!   its answer. Each address is padded to a 4-byte boundary (`ROUNDUP` with
//!   `sizeof(u_int32_t)` in `route.c` and `bsd/net/rtsock.c`).
//! - `NET_RT_IFLIST2`'s `RTM_IFINFO2` messages carry each interface's
//!   `ifm_flags` and `if_data64.ifi_type`, the structural half of the tunnel
//!   decision (`crate::vpn::macos_tunnel`).
//!
//! The offsets are `<net/route.h>`'s and `<net/if.h>`'s; `macos.rs` asserts
//! them against libc's own struct layouts at compile time.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::time::{Duration, Instant};

use super::IfaceKind;

pub const AF_INET: u8 = 2;
pub const AF_LINK: u8 = 18;
pub const AF_INET6: u8 = 30;

pub const RTM_VERSION: u8 = 5;
pub const RTM_GET: u8 = 4;
pub const RTM_IFINFO2: u8 = 0x12;

pub const RTF_UP: i32 = 0x1;
pub const RTF_GATEWAY: i32 = 0x2;
pub const RTF_HOST: i32 = 0x4;
pub const RTF_STATIC: i32 = 0x800;
/// `RTF_WASCLONED` (`W` in `netstat -rn`): cloned by the kernel for a destination.
pub const RTF_WASCLONED: i32 = 0x20000;
/// `RTF_IFSCOPE` (`I` in `netstat -rn`): scoped to a specific interface.
pub const RTF_IFSCOPE: i32 = 0x1000000;

pub const RTA_DST: i32 = 0x1;
pub const RTA_GATEWAY: i32 = 0x2;
pub const RTA_NETMASK: i32 = 0x4;
pub const RTA_IFP: i32 = 0x10;
/// `RTAX_MAX`: the address slots a routing message can carry, in bit order.
pub const RTAX_MAX: usize = 8;

/// `sizeof(struct rt_msghdr)`: 32 bytes of header then `rt_metrics`, fourteen
/// `u_int32_t`s.
pub const RT_MSGHDR_LEN: usize = 92;
pub const RTM_MSGLEN: usize = 0;
pub const RTM_VERSION_AT: usize = 2;
pub const RTM_TYPE_AT: usize = 3;
pub const RTM_INDEX_AT: usize = 4;
pub const RTM_FLAGS_AT: usize = 8;
pub const RTM_ADDRS_AT: usize = 12;
pub const RTM_PID_AT: usize = 16;
pub const RTM_SEQ_AT: usize = 20;
pub const RTM_ERRNO_AT: usize = 24;

/// `sizeof(struct sockaddr_dl)`.
pub const SOCKADDR_DL_LEN: usize = 20;

/// `if_msghdr2.ifm_flags` and `if_msghdr2.ifm_data` (whose first byte is
/// `if_data64.ifi_type`).
pub const IFM_FLAGS_AT: usize = 8;
pub const IFM_INDEX_AT: usize = 12;
pub const IFM_DATA_AT: usize = 32;
/// `sizeof(struct if_msghdr2)`: the `sockaddr_dl` naming the interface
/// follows it.
pub const IF_MSGHDR2_LEN: usize = 160;
/// `IFF_POINTOPOINT` (`<net/if.h>`).
pub const IFF_POINTOPOINT: i32 = 0x10;

/// `ROUNDUP` from `route.c`: a socket address occupies its length rounded up
/// to a multiple of four, and a zero length still takes four.
pub fn roundup(len: usize) -> usize {
    if len == 0 { 4 } else { 1 + ((len - 1) | 3) }
}

fn u16_at(buf: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_ne_bytes(buf.get(at..at + 2)?.try_into().ok()?))
}

fn i32_at(buf: &[u8], at: usize) -> Option<i32> {
    Some(i32::from_ne_bytes(buf.get(at..at + 4)?.try_into().ok()?))
}

/// One `RTM_GET` request for `dest`: header, `RTA_DST`, empty `RTA_IFP`.
pub fn route_get_request(dest: IpAddr, pid: i32, seq: i32) -> Vec<u8> {
    let mut dst = match dest {
        IpAddr::V4(v4) => {
            // struct sockaddr_in: len, family, port, addr, zero[8]
            let mut sa = vec![0u8; 16];
            sa[0] = 16;
            sa[1] = AF_INET;
            sa[4..8].copy_from_slice(&v4.octets());
            sa
        }
        IpAddr::V6(v6) => {
            // struct sockaddr_in6: len, family, port, flowinfo, addr, scope
            let mut sa = vec![0u8; 28];
            sa[0] = 28;
            sa[1] = AF_INET6;
            sa[8..24].copy_from_slice(&v6.octets());
            sa
        }
    };
    dst.resize(roundup(dst.len()), 0);
    let mut ifp = vec![0u8; roundup(SOCKADDR_DL_LEN)];
    ifp[0] = SOCKADDR_DL_LEN as u8;
    ifp[1] = AF_LINK;
    let len = RT_MSGHDR_LEN + dst.len() + ifp.len();
    let mut msg = vec![0u8; RT_MSGHDR_LEN];
    msg[RTM_MSGLEN..RTM_MSGLEN + 2].copy_from_slice(&(len as u16).to_ne_bytes());
    msg[RTM_VERSION_AT] = RTM_VERSION;
    msg[RTM_TYPE_AT] = RTM_GET;
    msg[RTM_FLAGS_AT..RTM_FLAGS_AT + 4]
        .copy_from_slice(&(RTF_UP | RTF_HOST | RTF_STATIC).to_ne_bytes());
    msg[RTM_ADDRS_AT..RTM_ADDRS_AT + 4].copy_from_slice(&(RTA_DST | RTA_IFP).to_ne_bytes());
    msg[RTM_PID_AT..RTM_PID_AT + 4].copy_from_slice(&pid.to_ne_bytes());
    msg[RTM_SEQ_AT..RTM_SEQ_AT + 4].copy_from_slice(&seq.to_ne_bytes());
    msg.extend(dst);
    msg.extend(ifp);
    msg
}

/// What an `RTM_GET` answer says about the route.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RouteAnswer {
    /// `rtm_index`, or the `RTA_IFP` address's `sdl_index`.
    pub index: u32,
    /// The interface's name from `RTA_IFP`, when the kernel sent one.
    pub name: Option<String>,
    /// `RTA_IFP`'s `sdl_type`: the interface's `ifi_type`.
    pub sdl_type: Option<u8>,
    /// An IP next hop; a link-level gateway (a `ppp0` or `utun` default's
    /// `link#N`) is `None`.
    pub gateway: Option<IpAddr>,
}

fn ip_of(sa: &[u8]) -> Option<IpAddr> {
    match *sa.get(1)? {
        AF_INET if sa.len() >= 8 => {
            let o: [u8; 4] = sa[4..8].try_into().ok()?;
            Some(IpAddr::V4(Ipv4Addr::from(o)))
        }
        AF_INET6 if sa.len() >= 24 => {
            let o: [u8; 16] = sa[8..24].try_into().ok()?;
            Some(IpAddr::V6(Ipv6Addr::from(o)))
        }
        _ => None,
    }
}

/// Parse one routing message as the answer to `(pid, seq)`. Another
/// process's message, another request's, an error answer or a truncated one
/// is `None`.
pub fn parse_route_answer(buf: &[u8], pid: i32, seq: i32) -> Option<RouteAnswer> {
    let len = u16_at(buf, RTM_MSGLEN)? as usize;
    if len < RT_MSGHDR_LEN || len > buf.len() {
        return None;
    }
    let buf = &buf[..len];
    if buf[RTM_VERSION_AT] != RTM_VERSION
        || buf[RTM_TYPE_AT] != RTM_GET
        || i32_at(buf, RTM_PID_AT)? != pid
        || i32_at(buf, RTM_SEQ_AT)? != seq
        || i32_at(buf, RTM_ERRNO_AT)? != 0
    {
        return None;
    }
    let addrs = i32_at(buf, RTM_ADDRS_AT)?;
    let mut answer = RouteAnswer {
        index: u16_at(buf, RTM_INDEX_AT)? as u32,
        name: None,
        sdl_type: None,
        gateway: None,
    };
    let mut off = RT_MSGHDR_LEN;
    for bit in 0..RTAX_MAX {
        let flag = 1 << bit;
        if addrs & flag == 0 {
            continue;
        }
        let sa_len = *buf.get(off)? as usize;
        let sa = buf.get(off..off + sa_len.max(2))?;
        if flag == RTA_GATEWAY {
            answer.gateway = ip_of(sa);
        } else if flag == RTA_IFP && sa.get(1) == Some(&AF_LINK) && sa.len() >= 8 {
            let index = u16::from_ne_bytes([sa[2], sa[3]]) as u32;
            if index != 0 {
                answer.index = index;
            }
            answer.sdl_type = Some(sa[4]);
            let nlen = sa[5] as usize;
            if let Some(name) = sa.get(8..8 + nlen) {
                if !name.is_empty() {
                    answer.name = Some(String::from_utf8_lossy(name).into_owned());
                }
            }
        }
        off += roundup(sa_len);
    }
    (answer.index != 0).then_some(answer)
}

/// Whether `buf` is an `RTM_GET` error reply (`rtm_errno != 0`) for `(pid, seq)`.
/// Reusing a `PF_ROUTE` socket across multiple `RTM_GET` queries needs to
/// distinguish an explicit kernel error reply (no route; socket stays clean)
/// from an unrelated broadcast message so it never waits for `SO_RCVTIMEO`.
pub fn is_route_error(buf: &[u8], pid: i32, seq: i32) -> bool {
    let Some(len) = u16_at(buf, RTM_MSGLEN).map(usize::from) else {
        return false;
    };
    if len < RT_MSGHDR_LEN || len > buf.len() {
        return false;
    }
    buf[RTM_VERSION_AT] == RTM_VERSION
        && buf[RTM_TYPE_AT] == RTM_GET
        && i32_at(buf, RTM_PID_AT) == Some(pid)
        && i32_at(buf, RTM_SEQ_AT) == Some(seq)
        && i32_at(buf, RTM_ERRNO_AT).is_some_and(|e| e != 0)
}

/// One interface of a `NET_RT_IFLIST2` dump.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    pub index: u16,
    /// `ifi_type`.
    pub ty: u8,
    /// `IFF_POINTOPOINT`.
    pub p2p: bool,
    /// `None` when the message does not end in a name that reads as one.
    pub name: Option<String>,
}

/// The name in the `sockaddr_dl` at the start of `sa`, when it is interface
/// `index`'s.
fn dl_name(sa: &[u8], index: u16) -> Option<String> {
    if *sa.get(1)? != AF_LINK || u16_at(sa, 2)? != index {
        return None;
    }
    let name = sa.get(8..8 + *sa.get(5)? as usize)?;
    if name.is_empty() || !name.iter().all(u8::is_ascii_graphic) {
        return None;
    }
    Some(String::from_utf8_lossy(name).into_owned())
}

/// Every `RTM_IFINFO2` interface in one `NET_RT_IFLIST2` dump, parsed in a
/// single pass, with its name: `if_indextoname` walks the whole list again
/// for each. Truncated trailing messages stop the walk cleanly just as
/// [`parse_iflist2_link`] does.
pub fn parse_iflist2_links(buf: &[u8]) -> Vec<Link> {
    let mut out = Vec::new();
    let mut off = 0usize;
    while off + IFM_DATA_AT < buf.len() {
        let Some(len) = u16_at(buf, off).map(usize::from) else {
            break;
        };
        if len < 16 || off + len > buf.len() {
            break;
        }
        if buf[off + 3] == RTM_IFINFO2 && len > IFM_DATA_AT {
            if let (Some(idx), Some(flags)) = (
                u16_at(buf, off + IFM_INDEX_AT),
                i32_at(buf, off + IFM_FLAGS_AT),
            ) {
                out.push(Link {
                    index: idx,
                    ty: buf[off + IFM_DATA_AT],
                    p2p: flags & IFF_POINTOPOINT != 0,
                    name: buf[off..off + len]
                        .get(IF_MSGHDR2_LEN..)
                        .and_then(|sa| dl_name(sa, idx)),
                });
            }
        }
        off += len;
    }
    out
}

/// Sorted `(ifm_index, ifi_type)` signature of non-point-to-point interfaces
/// from a parsed `NET_RT_IFLIST2` table. Point-to-point tunnels (`utun`, `ppp`)
/// are excluded because `networksetup -listallhardwareports` never lists them
/// and VPN connect/disconnect churn should not trigger subprocess refreshes.
pub fn hardware_signature(links: &[Link]) -> Vec<(u16, u8)> {
    let mut sig: Vec<(u16, u8)> = links
        .iter()
        .filter(|l| !l.p2p)
        .map(|l| (l.index, l.ty))
        .collect();
    sig.sort_unstable();
    sig
}

/// Retry cooldown after a failed `networksetup -listallhardwareports` call so
/// a broken subprocess cannot spin at 1 Hz.
pub const PORTS_RETRY_TTL: Duration = Duration::from_secs(60);

/// Cache for `networksetup -listallhardwareports`, invalidated by kernel
/// interface-list changes instead of a fixed 60 s timer.
///
/// Refreshes when:
/// 1. Empty (first call at startup),
/// 2. The non-point-to-point `(ifm_index, ifi_type)` signature from
///    `NET_RT_IFLIST2` changed (adapter attached, detached, or re-indexed), or
/// 3. The queried `(name, index)` is absent from the cached map and has not
///    already been checked since the last refresh (catches a USB adapter whose
///    kernel attach arrived before `configd` wrote its hardware port, without
///    re-running on virtual interfaces like `utun`/`ppp`).
///
/// Failed refreshes are rate-limited to [`PORTS_RETRY_TTL`] unless the
/// interface signature changes.
#[derive(Default)]
pub struct PortsCache {
    ports: Option<Vec<(String, IfaceKind)>>,
    sig: Option<Vec<(u16, u8)>>,
    checked_unknown: Option<(String, u32)>,
    failed_at: Option<Instant>,
}

impl PortsCache {
    fn find(&self, name: &str) -> Option<IfaceKind> {
        self.ports
            .as_ref()?
            .iter()
            .find(|(d, _)| d == name)
            .map(|(_, k)| *k)
    }

    pub fn lookup(
        &mut self,
        name: &str,
        index: u32,
        sig: Option<&[(u16, u8)]>,
        now: Instant,
        fetch: impl FnOnce() -> Option<Vec<(String, IfaceKind)>>,
    ) -> IfaceKind {
        let sig_changed = match (sig, self.sig.as_deref()) {
            (Some(cur), Some(prev)) => cur != prev,
            (Some(_), None) => self.ports.is_some(),
            _ => false,
        };
        let in_ports = self.find(name);
        let unseen_unknown = in_ports.is_none()
            && self
                .checked_unknown
                .as_ref()
                .is_none_or(|(n, i)| n != name || *i != index);
        let need_refresh = self.ports.is_none() || sig_changed || unseen_unknown;
        let can_try = sig_changed
            || self
                .failed_at
                .is_none_or(|t| now.saturating_duration_since(t) >= PORTS_RETRY_TTL);
        if need_refresh && can_try {
            match fetch() {
                Some(ports) => {
                    self.ports = Some(ports);
                    self.sig = sig.map(|s| s.to_vec());
                    self.failed_at = None;
                    self.checked_unknown = if self.find(name).is_none() {
                        Some((name.to_string(), index))
                    } else {
                        None
                    };
                }
                None => {
                    self.failed_at = Some(now);
                }
            }
        }
        self.find(name).unwrap_or(IfaceKind::Other)
    }
}

/// `(ifi_type, IFF_POINTOPOINT)` for interface `index`, from a
/// `NET_RT_IFLIST2` dump.
pub fn parse_iflist2_link(buf: &[u8], index: u16) -> Option<(u8, bool)> {
    let mut off = 0usize;
    while off + IFM_DATA_AT < buf.len() {
        let len = u16_at(buf, off)? as usize;
        if len < 16 || off + len > buf.len() {
            return None;
        }
        if buf[off + 3] == RTM_IFINFO2
            && u16_at(buf, off + IFM_INDEX_AT)? == index
            && len > IFM_DATA_AT
        {
            let flags = i32_at(buf, off + IFM_FLAGS_AT)?;
            return Some((buf[off + IFM_DATA_AT], flags & IFF_POINTOPOINT != 0));
        }
        off += len;
    }
    None
}

/// `RTF_LLINFO`: a route that carries a link-layer address, an ARP entry,
/// the flag `arp -a` dumps the table by (`NET_RT_FLAGS`, `arp.c`).
pub const RTF_LLINFO: i32 = 0x400;

/// The hardware address of `ip` from a `NET_RT_FLAGS`/`RTF_LLINFO` dump,
/// lowercase and zero-padded as `macos::parse_arp` gives it from `arp -n`.
/// An entry still resolving has no address and is `None`, never a made-up
/// one. With more than one entry for the address (one per interface
/// scope), the one on interface `index` wins.
///
/// Each message is an `rt_msghdr`, then its `RTA_DST` (a `sockaddr_inarp`)
/// and `RTA_GATEWAY` (the `sockaddr_dl` whose data is the interface's name
/// followed by the link address), each padded to four bytes.
pub fn parse_arp_dump(buf: &[u8], ip: Ipv4Addr, index: u32) -> Option<String> {
    let mut off = 0usize;
    let mut first = None;
    while off + RT_MSGHDR_LEN <= buf.len() {
        let len = u16_at(buf, off + RTM_MSGLEN)? as usize;
        if len < RT_MSGHDR_LEN || off + len > buf.len() {
            break;
        }
        let msg = &buf[off..off + len];
        off += len;
        if msg[RTM_VERSION_AT] != RTM_VERSION || i32_at(msg, RTM_FLAGS_AT)? & RTF_LLINFO == 0 {
            continue;
        }
        let addrs = i32_at(msg, RTM_ADDRS_AT)?;
        let mut dst = None;
        let mut link = None;
        let mut at = RT_MSGHDR_LEN;
        for bit in 0..RTAX_MAX {
            let flag = 1 << bit;
            if addrs & flag == 0 {
                continue;
            }
            let Some(&sa_len) = msg.get(at) else { break };
            let sa_len = sa_len as usize;
            let Some(sa) = msg.get(at..at + sa_len.max(2)) else {
                break;
            };
            if flag == RTA_DST && sa[1] == AF_INET && sa.len() >= 8 {
                dst = Some(Ipv4Addr::new(sa[4], sa[5], sa[6], sa[7]));
            } else if flag == RTA_GATEWAY && sa[1] == AF_LINK && sa.len() >= 8 {
                let (nlen, alen) = (sa[5] as usize, sa[6] as usize);
                let sdl_index = u16::from_ne_bytes([sa[2], sa[3]]) as u32;
                link = Some((sdl_index, sa.get(8 + nlen..8 + nlen + alen)));
            }
            at += roundup(sa_len);
        }
        let (Some(found), Some((sdl_index, addr))) = (dst, link) else {
            continue;
        };
        if found != ip {
            continue;
        }
        let mac = addr.filter(|a| a.len() == 6).map(|a| {
            a.iter()
                .map(|b| format!("{b:02x}"))
                .collect::<Vec<_>>()
                .join(":")
        });
        let rtm_index = u16_at(msg, RTM_INDEX_AT)? as u32;
        if index != 0 && (sdl_index == index || rtm_index == index) {
            return mac;
        }
        if first.is_none() {
            first = Some(mac);
        }
    }
    first.flatten()
}

/// One default (`0.0.0.0/0`) or host (`RTF_HOST`) row from an IPv4
/// `NET_RT_DUMP` sysctl dump, in kernel table order — the same order
/// `netstat -rn -f inet` prints (2026-12-05).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DumpRoute {
    pub iface_index: u32,
    /// `0` for `default`, `32` for a host route (`RTF_HOST`).
    pub prefix_len: u8,
    /// IPv4 next hop when `RTF_GATEWAY` is set or `prefix_len == 0` and
    /// `RTA_GATEWAY` carries an `AF_INET` address (`AF_LINK` is `None`).
    pub gateway: Option<IpAddr>,
    /// `RTF_WASCLONED` (`W` in `netstat`).
    pub cloned: bool,
    /// `RTF_IFSCOPE` (`I` in `netstat`).
    pub scoped: bool,
}

/// Prefix length of an IPv4 `RTA_NETMASK` slot from XNU's radix tree.
///
/// BSD trims trailing zero bytes off masks (`sa_len == 0` for `/0`, `5..=8`
/// for non-zero IPv4 masks) and may leave `sa_family` as `0` or `0xff` rather
/// than `AF_INET`, so only bytes `4..sa_len.min(8)` carry the mask octets.
fn ipv4_mask_prefix_len(slot: &[u8], sa_len: usize) -> Option<u8> {
    if sa_len == 0 {
        return Some(0);
    }
    let mut mask = [0u8; 4];
    for (i, byte) in mask.iter_mut().enumerate() {
        let idx = 4 + i;
        if idx < sa_len && idx < slot.len() {
            *byte = slot[idx];
        }
    }
    let bits = u32::from_be_bytes(mask);
    let ones = bits.leading_ones();
    (bits.count_ones() == ones).then_some(ones as u8)
}

/// Parse an `AF_INET` `NET_RT_DUMP` sysctl buffer into its usable (`RTF_UP`)
/// default and host routes, preserving table order. Malformed or truncated
/// trailing messages stop the walk cleanly instead of failing the table.
pub fn parse_route_dump(buf: &[u8]) -> Vec<DumpRoute> {
    let mut out = Vec::new();
    let mut off = 0usize;
    while off + RT_MSGHDR_LEN <= buf.len() {
        let Some(len) = u16_at(buf, off + RTM_MSGLEN).map(usize::from) else {
            break;
        };
        if len < RT_MSGHDR_LEN || off + len > buf.len() {
            break;
        }
        let msg = &buf[off..off + len];
        off += len;
        if msg[RTM_VERSION_AT] != RTM_VERSION {
            continue;
        }
        let Some(flags) = i32_at(msg, RTM_FLAGS_AT) else {
            continue;
        };
        if flags & RTF_UP == 0 {
            continue;
        }
        let Some(iface_index) = u16_at(msg, RTM_INDEX_AT).map(u32::from) else {
            continue;
        };
        if iface_index == 0 {
            continue;
        }
        let Some(addrs) = i32_at(msg, RTM_ADDRS_AT) else {
            continue;
        };
        let mut dst: Option<Ipv4Addr> = None;
        let mut gw: Option<IpAddr> = None;
        let mut mask_len: Option<u8> = None;
        let mut at = RT_MSGHDR_LEN;
        let mut ok = true;
        for bit in 0..RTAX_MAX {
            let flag = 1 << bit;
            if addrs & flag == 0 {
                continue;
            }
            let Some(&sa_len_byte) = msg.get(at) else {
                ok = false;
                break;
            };
            let sa_len = sa_len_byte as usize;
            let step = roundup(sa_len);
            let Some(slot) = msg.get(at..at + step) else {
                ok = false;
                break;
            };
            if flag == RTA_DST && sa_len >= 8 && slot[1] == AF_INET {
                dst = Some(Ipv4Addr::new(slot[4], slot[5], slot[6], slot[7]));
            } else if flag == RTA_GATEWAY && sa_len >= 8 && slot[1] == AF_INET {
                gw = Some(IpAddr::V4(Ipv4Addr::new(
                    slot[4], slot[5], slot[6], slot[7],
                )));
            } else if flag == RTA_NETMASK {
                mask_len = ipv4_mask_prefix_len(slot, sa_len);
            }
            at += step;
        }
        if !ok {
            continue;
        }
        let Some(dst) = dst else {
            continue;
        };
        let is_host = flags & RTF_HOST != 0;
        let prefix_len = if !is_host && dst == Ipv4Addr::UNSPECIFIED && mask_len == Some(0) {
            0
        } else if is_host {
            32
        } else {
            continue;
        };
        out.push(DumpRoute {
            iface_index,
            prefix_len,
            gateway: gw.filter(|_| flags & RTF_GATEWAY != 0 || prefix_len == 0),
            cloned: flags & RTF_WASCLONED != 0,
            scoped: flags & RTF_IFSCOPE != 0,
        });
    }
    out
}

/// Choose the physical default route `(iface_name, gateway)` from a parsed
/// `NET_RT_DUMP` table. `resolve` maps an interface index to
/// `(iface_name, is_tunnel)` and is cached per unique index across the call.
///
/// The primary default is the first unscoped (`!RTF_IFSCOPE`) default route
/// with an IP gateway whose interface is not a tunnel — matching `route -n get
/// default` filtered by `!is_tunnel`. When there is none (VPN, tunnel
/// default, or PPPoE link-level default), falls back to
/// [`crate::vpn::line_route`] over the same table (2026-12-05).
pub fn choose_default_route<F>(
    dump: &[DumpRoute],
    mut resolve: F,
) -> Option<(String, Option<IpAddr>)>
where
    F: FnMut(u32) -> Option<(String, bool)>,
{
    let mut cache: Vec<(u32, Option<(String, bool)>)> = Vec::new();
    let mut lookup = |idx: u32| -> Option<(String, bool)> {
        if let Some((_, entry)) = cache.iter().find(|(k, _)| *k == idx) {
            return entry.clone();
        }
        let entry = resolve(idx);
        cache.push((idx, entry.clone()));
        entry
    };

    if let Some((name, gw)) = dump
        .iter()
        .filter(|r| r.prefix_len == 0 && !r.scoped)
        .filter_map(|r| r.gateway.map(|gw| (r.iface_index, gw)))
        .find_map(|(idx, gw)| {
            let (name, tunnel) = lookup(idx)?;
            (!tunnel).then_some((name, gw))
        })
    {
        return Some((name, Some(gw)));
    }

    let routes: Vec<crate::vpn::TableRoute> = dump
        .iter()
        .enumerate()
        .filter_map(|(order, r)| {
            let (iface, tunnel) = lookup(r.iface_index)?;
            Some(crate::vpn::TableRoute {
                iface,
                prefix_len: r.prefix_len,
                gateway: r.gateway,
                metric: order as u32,
                tunnel,
                cloned: r.cloned,
            })
        })
        .collect();
    crate::vpn::line_route(&routes)
}

/// One row of `netstat -rn -f inet` that [`crate::vpn::line_route`] reads:
/// a `default` or a host route (`H`). Retained in tests for parity checks
/// against `parse_route_dump`.
#[cfg(test)]
#[derive(Clone, Debug, PartialEq)]
pub struct NetstatRoute {
    pub iface: String,
    /// 0 for `default`, 32 for a host route.
    pub prefix_len: u8,
    /// The gateway column when it is an IP address (`link#26` is not).
    pub gateway: Option<IpAddr>,
    /// `W`: cloned by the kernel for a destination it carried.
    pub cloned: bool,
}

/// Parse `netstat -rn -f inet`: the `default` rows and host routes, in the
/// order the table lists them, which is the order macOS prefers them in.
/// The columns are found from the header (`Flags`, `Netif`), because older
/// releases print `Refs` and `Use` between them.
#[cfg(test)]
pub fn parse_netstat_routes(text: &str) -> Vec<NetstatRoute> {
    let mut at = None;
    let mut out = Vec::new();
    for line in text.lines() {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.first() == Some(&"Destination") {
            let flags = cols.iter().position(|c| *c == "Flags");
            let netif = cols.iter().position(|c| *c == "Netif");
            at = flags.zip(netif);
            continue;
        }
        let Some((flags_at, netif_at)) = at else {
            continue;
        };
        if cols.len() <= netif_at.max(flags_at) {
            continue;
        }
        let flags = cols[flags_at];
        let prefix_len = if cols[0] == "default" {
            0
        } else if flags.contains('H') && cols[0].parse::<IpAddr>().is_ok() {
            32
        } else {
            continue;
        };
        out.push(NetstatRoute {
            iface: cols[netif_at].to_string(),
            prefix_len,
            gateway: cols[1]
                .parse::<IpAddr>()
                .ok()
                .filter(|_| flags.contains('G') || prefix_len == 0),
            cloned: flags.contains('W'),
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A reply the way `rtsock.c` writes one: the header, then each address
    /// present in `rtm_addrs`, each padded to four bytes.
    fn reply(pid: i32, seq: i32, index: u16, addrs: &[(i32, Vec<u8>)]) -> Vec<u8> {
        let mut body = Vec::new();
        let mut mask = 0;
        for (flag, sa) in addrs {
            mask |= flag;
            let mut sa = sa.clone();
            sa.resize(roundup(sa[0] as usize), 0);
            body.extend(sa);
        }
        let mut msg = vec![0u8; RT_MSGHDR_LEN];
        let len = (RT_MSGHDR_LEN + body.len()) as u16;
        msg[0..2].copy_from_slice(&len.to_ne_bytes());
        msg[RTM_VERSION_AT] = RTM_VERSION;
        msg[RTM_TYPE_AT] = RTM_GET;
        msg[RTM_INDEX_AT..RTM_INDEX_AT + 2].copy_from_slice(&index.to_ne_bytes());
        msg[RTM_ADDRS_AT..RTM_ADDRS_AT + 4].copy_from_slice(&mask.to_ne_bytes());
        msg[RTM_PID_AT..RTM_PID_AT + 4].copy_from_slice(&pid.to_ne_bytes());
        msg[RTM_SEQ_AT..RTM_SEQ_AT + 4].copy_from_slice(&seq.to_ne_bytes());
        msg.extend(body);
        msg
    }

    fn sin(ip: [u8; 4]) -> Vec<u8> {
        let mut sa = vec![0u8; 16];
        sa[0] = 16;
        sa[1] = AF_INET;
        sa[4..8].copy_from_slice(&ip);
        sa
    }

    fn sdl(index: u16, ifi_type: u8, name: &str) -> Vec<u8> {
        let mut sa = vec![0u8; SOCKADDR_DL_LEN];
        sa[0] = SOCKADDR_DL_LEN as u8;
        sa[1] = AF_LINK;
        sa[2..4].copy_from_slice(&index.to_ne_bytes());
        sa[4] = ifi_type;
        sa[5] = name.len() as u8;
        sa[8..8 + name.len()].copy_from_slice(name.as_bytes());
        sa
    }

    /// One `NET_RT_FLAGS` entry as `sysctl_dumpentry` writes it: an
    /// `RTF_LLINFO` route to `ip`, its link address in the gateway's
    /// `sockaddr_dl` after the interface's name (none while resolving).
    fn arp_entry(index: u16, ip: [u8; 4], name: &str, mac: Option<[u8; 6]>) -> Vec<u8> {
        let alen = mac.map_or(0, |m| m.len());
        let mut dl = vec![0u8; (8 + name.len() + alen).max(SOCKADDR_DL_LEN)];
        dl[0] = dl.len() as u8;
        dl[1] = AF_LINK;
        dl[2..4].copy_from_slice(&index.to_ne_bytes());
        dl[4] = 6; // IFT_ETHER
        dl[5] = name.len() as u8;
        dl[6] = alen as u8;
        dl[8..8 + name.len()].copy_from_slice(name.as_bytes());
        if let Some(m) = mac {
            dl[8 + name.len()..8 + name.len() + 6].copy_from_slice(&m);
        }
        let mut msg = reply(0, 0, index, &[(RTA_DST, sin(ip)), (RTA_GATEWAY, dl)]);
        let flags = RTF_UP | RTF_HOST | RTF_LLINFO;
        msg[RTM_FLAGS_AT..RTM_FLAGS_AT + 4].copy_from_slice(&flags.to_ne_bytes());
        msg
    }

    #[test]
    fn the_arp_dump_gives_the_gateways_address_as_arp_prints_it_padded() {
        let mut dump = arp_entry(4, [192, 168, 10, 7], "en0", Some([1, 2, 3, 4, 5, 6]));
        dump.extend(arp_entry(
            4,
            [192, 168, 10, 1],
            "en0",
            Some([0xa4, 0xb1, 0x0c, 0xd2, 0xe3, 0x0f]),
        ));
        let gw = Ipv4Addr::new(192, 168, 10, 1);
        assert_eq!(
            parse_arp_dump(&dump, gw, 4).as_deref(),
            Some("a4:b1:0c:d2:e3:0f")
        );
        assert_eq!(
            parse_arp_dump(&dump, gw, 0).as_deref(),
            Some("a4:b1:0c:d2:e3:0f"),
            "no index given"
        );
        assert_eq!(
            parse_arp_dump(&dump, Ipv4Addr::new(192, 168, 10, 9), 4),
            None,
            "no entry"
        );
    }

    #[test]
    fn an_entry_still_resolving_has_no_address() {
        let dump = arp_entry(4, [192, 168, 10, 1], "en0", None);
        assert_eq!(
            parse_arp_dump(&dump, Ipv4Addr::new(192, 168, 10, 1), 4),
            None
        );
    }

    #[test]
    fn the_entry_on_the_routes_interface_wins_over_another_scope() {
        let mut dump = arp_entry(9, [192, 168, 10, 1], "en7", Some([9, 9, 9, 9, 9, 9]));
        dump.extend(arp_entry(
            4,
            [192, 168, 10, 1],
            "en0",
            Some([4, 4, 4, 4, 4, 4]),
        ));
        let gw = Ipv4Addr::new(192, 168, 10, 1);
        assert_eq!(
            parse_arp_dump(&dump, gw, 4).as_deref(),
            Some("04:04:04:04:04:04")
        );
        assert_eq!(
            parse_arp_dump(&dump, gw, 9).as_deref(),
            Some("09:09:09:09:09:09")
        );
        assert_eq!(
            parse_arp_dump(&dump, gw, 2).as_deref(),
            Some("09:09:09:09:09:09"),
            "else the first"
        );
    }

    #[test]
    fn a_route_without_link_information_or_a_cut_dump_is_not_an_address() {
        let mut plain = arp_entry(4, [192, 168, 10, 1], "en0", Some([1, 2, 3, 4, 5, 6]));
        plain[RTM_FLAGS_AT..RTM_FLAGS_AT + 4].copy_from_slice(&(RTF_UP | RTF_HOST).to_ne_bytes());
        let gw = Ipv4Addr::new(192, 168, 10, 1);
        assert_eq!(parse_arp_dump(&plain, gw, 4), None, "not RTF_LLINFO");
        let whole = arp_entry(4, [192, 168, 10, 1], "en0", Some([1, 2, 3, 4, 5, 6]));
        for cut in 0..whole.len() {
            assert_eq!(parse_arp_dump(&whole[..cut], gw, 4), None, "cut at {cut}");
        }
        assert_eq!(parse_arp_dump(&[0xff; 7], gw, 4), None);
    }

    #[test]
    fn roundup_is_route_c() {
        assert_eq!(roundup(0), 4);
        assert_eq!(roundup(1), 4);
        assert_eq!(roundup(16), 16);
        assert_eq!(roundup(20), 20);
        assert_eq!(roundup(17), 20);
    }

    #[test]
    fn the_request_is_header_destination_and_an_empty_link_address() {
        let req = route_get_request("1.1.1.1".parse().unwrap(), 42, 7);
        assert_eq!(req.len(), RT_MSGHDR_LEN + 16 + 20);
        assert_eq!(u16_at(&req, 0), Some(req.len() as u16));
        assert_eq!(req[RTM_TYPE_AT], RTM_GET);
        assert_eq!(i32_at(&req, RTM_ADDRS_AT), Some(RTA_DST | RTA_IFP));
        assert_eq!(
            &req[RT_MSGHDR_LEN..RT_MSGHDR_LEN + 8],
            &[16, AF_INET, 0, 0, 1, 1, 1, 1]
        );
        assert_eq!(req[RT_MSGHDR_LEN + 16 + 1], AF_LINK);
        let v6 = route_get_request("2606:4700::1111".parse().unwrap(), 42, 7);
        assert_eq!(v6.len(), RT_MSGHDR_LEN + 28 + 20);
    }

    #[test]
    fn the_m4_shapes_parse() {
        // `route -n get 1.1.1.1` → ppp0, a link-level gateway.
        let mut link_gw = sdl(26, 0x17, "");
        link_gw[5] = 0;
        let ppp = reply(
            42,
            7,
            26,
            &[
                (RTA_DST, sin([1, 1, 1, 1])),
                (RTA_GATEWAY, link_gw),
                (RTA_IFP, sdl(26, 0x17, "ppp0")),
            ],
        );
        let a = parse_route_answer(&ppp, 42, 7).unwrap();
        assert_eq!(a.index, 26);
        assert_eq!(a.name.as_deref(), Some("ppp0"));
        assert_eq!(a.sdl_type, Some(0x17));
        assert_eq!(a.gateway, None, "a link#N gateway is not an address");
        // `route -n get 192.168.10.1` → en0, with the router as gateway.
        let en0 = reply(
            42,
            8,
            12,
            &[
                (RTA_DST, sin([192, 168, 10, 1])),
                (RTA_GATEWAY, sin([192, 168, 10, 1])),
                (RTA_IFP, sdl(12, 0x06, "en0")),
            ],
        );
        let b = parse_route_answer(&en0, 42, 8).unwrap();
        assert_eq!((b.index, b.name.as_deref()), (12, Some("en0")));
        assert_eq!(b.gateway, Some("192.168.10.1".parse().unwrap()));
        // Negative: another process's message and another request's.
        assert_eq!(parse_route_answer(&en0, 43, 8), None);
        assert_eq!(parse_route_answer(&en0, 42, 9), None);
        // Negative: an error answer ("not in table") and a truncated one.
        let mut err = en0.clone();
        err[RTM_ERRNO_AT..RTM_ERRNO_AT + 4].copy_from_slice(&3i32.to_ne_bytes());
        assert_eq!(parse_route_answer(&err, 42, 8), None);
        assert_eq!(parse_route_answer(&en0[..60], 42, 8), None);
    }

    #[test]
    fn iflist2_gives_type_and_point_to_point() {
        fn msg(index: u16, ifi_type: u8, flags: i32) -> Vec<u8> {
            let len = 32 + 80;
            let mut m = vec![0u8; len];
            m[0..2].copy_from_slice(&(len as u16).to_ne_bytes());
            m[2] = RTM_VERSION;
            m[3] = RTM_IFINFO2;
            m[IFM_FLAGS_AT..IFM_FLAGS_AT + 4].copy_from_slice(&flags.to_ne_bytes());
            m[IFM_INDEX_AT..IFM_INDEX_AT + 2].copy_from_slice(&index.to_ne_bytes());
            m[IFM_DATA_AT] = ifi_type;
            m
        }
        let mut buf = msg(12, 0x06, 0x8843);
        buf.extend(msg(26, 0x17, 0x8851));
        buf.extend(msg(25, 0x01, 0x8051));
        assert_eq!(parse_iflist2_link(&buf, 12), Some((0x06, false)));
        assert_eq!(parse_iflist2_link(&buf, 26), Some((0x17, true)));
        assert_eq!(parse_iflist2_link(&buf, 25), Some((0x01, true)));
        assert_eq!(parse_iflist2_link(&buf, 9), None);
    }

    /// A MacBook Air's table on 2026-09-14 with its system PPP VPN up, verbatim
    /// but for the rows cut for length and the public addresses (the VPN
    /// server's among them), which are documentation addresses here: the unscoped default on `ppp0` with
    /// a link-level gateway, `en0`'s scoped default via the router, the
    /// static host route to the VPN server (`UGHS`), a host route through the
    /// tunnel's own peer (`UH`, no gateway) and routes the kernel cloned for
    /// destinations (`W`), one with an `Expire` column.
    const M4_VPN: &str = "Routing tables\n\nInternet:\n\
        Destination        Gateway            Flags               Netif Expire\n\
        default            link#26            UCSg                 ppp0       \n\
        default            192.168.10.1       UGScIg                en0       \n\
        default            link#25            UCSIg               utun8       \n\
        1.1.1.1            link#26            UHWIig               ppp0       \n\
        10                 ppp0               USc                  ppp0       \n\
        10.20.30.254       10.20.30.129       UH                   ppp0       \n\
        203.0.113.44       link#26            UHW3Ig               ppp0      9\n\
        198.51.100.7       192.168.10.1       UGHS                  en0       \n\
        127                127.0.0.1          UCS                   lo0       \n";

    #[test]
    fn netstat_routes_read_defaults_and_host_routes_in_order() {
        let routes = parse_netstat_routes(M4_VPN);
        let brief: Vec<(&str, u8, Option<String>, bool)> = routes
            .iter()
            .map(|r| {
                (
                    r.iface.as_str(),
                    r.prefix_len,
                    r.gateway.map(|g| g.to_string()),
                    r.cloned,
                )
            })
            .collect();
        assert_eq!(
            brief,
            [
                ("ppp0", 0, None, false),
                ("en0", 0, Some("192.168.10.1".into()), false),
                ("utun8", 0, None, false),
                ("ppp0", 32, None, true),
                ("ppp0", 32, None, false),
                ("ppp0", 32, None, true),
                ("en0", 32, Some("192.168.10.1".into()), false),
            ]
        );
        // Through the shared rule, with the link types the MacBook Air reported: the
        // router is the line, and still is if macOS drops `en0`'s scoped
        // default, found then by the static route to the VPN server.
        let table = |rows: &[NetstatRoute]| -> Vec<crate::vpn::TableRoute> {
            rows.iter()
                .enumerate()
                .map(|(order, r)| crate::vpn::TableRoute {
                    iface: r.iface.clone(),
                    prefix_len: r.prefix_len,
                    gateway: r.gateway,
                    metric: order as u32,
                    tunnel: r.iface != "en0",
                    cloned: r.cloned,
                })
                .collect()
        };
        let router = Some(("en0".to_string(), Some("192.168.10.1".parse().unwrap())));
        assert_eq!(crate::vpn::line_route(&table(&routes)), router);
        let unscoped: Vec<NetstatRoute> = routes
            .iter()
            .filter(|r| !(r.iface == "en0" && r.prefix_len == 0))
            .cloned()
            .collect();
        assert_eq!(crate::vpn::line_route(&table(&unscoped)), router);
        // An older release with Refs and Use between Flags and Netif.
        let old = "Destination        Gateway            Flags        Refs      Use   Netif Expire\n\
            default            192.168.1.1        UGSc           23        0     en0\n";
        assert_eq!(parse_netstat_routes(old)[0].iface, "en0");
        assert!(parse_netstat_routes("").is_empty());
    }

    /// Build one synthetic `NET_RT_DUMP` (`AF_INET`) routing message with the
    /// exact padding and compressed-netmask layout XNU writes in `rtsock.c`.
    fn dump_entry(index: u16, flags: i32, addrs: &[(i32, Vec<u8>)]) -> Vec<u8> {
        let mut body = Vec::new();
        let mut mask = 0;
        for (flag, sa) in addrs {
            mask |= flag;
            let mut slot = sa.clone();
            let sa_len = slot.first().copied().unwrap_or(0) as usize;
            slot.resize(roundup(sa_len), 0);
            body.extend(slot);
        }
        let mut msg = vec![0u8; RT_MSGHDR_LEN];
        let len = (RT_MSGHDR_LEN + body.len()) as u16;
        msg[0..2].copy_from_slice(&len.to_ne_bytes());
        msg[RTM_VERSION_AT] = RTM_VERSION;
        msg[RTM_TYPE_AT] = RTM_GET;
        msg[RTM_INDEX_AT..RTM_INDEX_AT + 2].copy_from_slice(&index.to_ne_bytes());
        msg[RTM_FLAGS_AT..RTM_FLAGS_AT + 4].copy_from_slice(&flags.to_ne_bytes());
        msg[RTM_ADDRS_AT..RTM_ADDRS_AT + 4].copy_from_slice(&mask.to_ne_bytes());
        msg.extend(body);
        msg
    }

    #[test]
    fn route_dump_parses_xnu_compressed_masks_and_picks_primary_default() {
        // Mirrors a real macOS NET_RT_DUMP: unscoped en0 default with sa_len=0
        // netmask, scoped utun4 default with AF_LINK gateway, /10 subnet with
        // 0xff-filled compressed mask header, /32 subnet (not RTF_HOST), host
        // route without RTF_GATEWAY, and static host route with RTF_GATEWAY.
        let mut buf = Vec::new();
        buf.extend(dump_entry(
            11,
            RTF_UP | RTF_GATEWAY | RTF_STATIC,
            &[
                (RTA_DST, sin([0, 0, 0, 0])),
                (RTA_GATEWAY, sin([192, 0, 2, 1])),
                (RTA_NETMASK, vec![0]),
            ],
        ));
        buf.extend(dump_entry(
            31,
            RTF_UP | RTF_STATIC | RTF_IFSCOPE,
            &[
                (RTA_DST, sin([0, 0, 0, 0])),
                (RTA_GATEWAY, sdl(31, 53, "")),
                (RTA_NETMASK, vec![0]),
            ],
        ));
        // 100.64.0.0/10 with XNU's 0xff bytes in sa[1..4]: ignored (not /0 or host).
        buf.extend(dump_entry(
            31,
            RTF_UP | RTF_STATIC,
            &[
                (RTA_DST, sin([100, 64, 0, 0])),
                (RTA_GATEWAY, sdl(31, 53, "")),
                (RTA_NETMASK, vec![6, 0xff, 0xff, 0xff, 0xff, 0xc0]),
            ],
        ));
        // 198.51.100.7/32 subnet route without RTF_HOST: ignored like netstat.
        buf.extend(dump_entry(
            31,
            RTF_UP | RTF_STATIC,
            &[
                (RTA_DST, sin([198, 51, 100, 7])),
                (RTA_GATEWAY, sdl(31, 53, "")),
                (
                    RTA_NETMASK,
                    vec![8, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff],
                ),
            ],
        ));
        // Host route without RTF_GATEWAY: gateway stays None.
        buf.extend(dump_entry(
            1,
            RTF_UP | RTF_HOST,
            &[
                (RTA_DST, sin([127, 0, 0, 1])),
                (RTA_GATEWAY, sin([127, 0, 0, 1])),
            ],
        ));
        // Down route: ignored.
        buf.extend(dump_entry(
            12,
            RTF_GATEWAY,
            &[
                (RTA_DST, sin([0, 0, 0, 0])),
                (RTA_GATEWAY, sin([192, 0, 2, 9])),
                (RTA_NETMASK, vec![0]),
            ],
        ));

        let rows = parse_route_dump(&buf);
        assert_eq!(rows.len(), 3, "{rows:?}");
        assert_eq!(
            rows[0],
            DumpRoute {
                iface_index: 11,
                prefix_len: 0,
                gateway: Some(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1))),
                cloned: false,
                scoped: false,
            }
        );
        assert_eq!(
            rows[1],
            DumpRoute {
                iface_index: 31,
                prefix_len: 0,
                gateway: None,
                cloned: false,
                scoped: true,
            }
        );
        assert_eq!(
            rows[2],
            DumpRoute {
                iface_index: 1,
                prefix_len: 32,
                gateway: None,
                cloned: false,
                scoped: false,
            }
        );

        let resolve = |idx| match idx {
            11 => Some(("en0".into(), false)),
            31 => Some(("utun4".into(), true)),
            1 => Some(("lo0".into(), false)),
            _ => None,
        };
        assert_eq!(
            choose_default_route(&rows, resolve),
            Some(("en0".into(), Some(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1)))))
        );
    }

    #[test]
    fn route_dump_falls_back_through_line_route_for_vpn_and_pppoe() {
        let resolve = |idx| match idx {
            11 => Some(("en0".into(), false)),
            26 => Some(("ppp0".into(), true)),
            _ => None,
        };
        // Full-tunnel VPN: unscoped ppp0 default + scoped en0 default.
        let mut vpn_scoped = Vec::new();
        vpn_scoped.extend(dump_entry(
            26,
            RTF_UP | RTF_STATIC,
            &[
                (RTA_DST, sin([0, 0, 0, 0])),
                (RTA_GATEWAY, sdl(26, 23, "")),
                (RTA_NETMASK, vec![0]),
            ],
        ));
        vpn_scoped.extend(dump_entry(
            11,
            RTF_UP | RTF_GATEWAY | RTF_STATIC | RTF_IFSCOPE,
            &[
                (RTA_DST, sin([0, 0, 0, 0])),
                (RTA_GATEWAY, sin([192, 0, 2, 1])),
                (RTA_NETMASK, vec![0]),
            ],
        ));
        assert_eq!(
            choose_default_route(&parse_route_dump(&vpn_scoped), resolve),
            Some(("en0".into(), Some(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1)))))
        );

        // Full-tunnel VPN without a scoped en0 default: uses uncloned host
        // route to the VPN server, skipping cloned host routes.
        let mut vpn_host = Vec::new();
        vpn_host.extend(dump_entry(
            26,
            RTF_UP | RTF_GATEWAY,
            &[
                (RTA_DST, sin([0, 0, 0, 0])),
                (RTA_GATEWAY, sin([10, 0, 0, 1])),
                (RTA_NETMASK, vec![0]),
            ],
        ));
        vpn_host.extend(dump_entry(
            11,
            RTF_UP | RTF_HOST | RTF_GATEWAY | RTF_WASCLONED,
            &[
                (RTA_DST, sin([203, 0, 113, 9])),
                (RTA_GATEWAY, sin([192, 0, 2, 99])),
            ],
        ));
        vpn_host.extend(dump_entry(
            11,
            RTF_UP | RTF_HOST | RTF_GATEWAY | RTF_STATIC,
            &[
                (RTA_DST, sin([198, 51, 100, 7])),
                (RTA_GATEWAY, sin([192, 0, 2, 1])),
            ],
        ));
        assert_eq!(
            choose_default_route(&parse_route_dump(&vpn_host), resolve),
            Some(("en0".into(), Some(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1)))))
        );

        // Direct PPPoE (no physical underlay route): keeps ppp0 with gateway None.
        let pppoe = dump_entry(
            26,
            RTF_UP | RTF_STATIC,
            &[
                (RTA_DST, sin([0, 0, 0, 0])),
                (RTA_GATEWAY, sdl(26, 23, "")),
                (RTA_NETMASK, vec![0]),
            ],
        );
        assert_eq!(
            choose_default_route(&parse_route_dump(&pppoe), resolve),
            Some(("ppp0".into(), None))
        );

        // Primary unscoped default wins over an earlier scoped physical default.
        let mut two_phys = Vec::new();
        two_phys.extend(dump_entry(
            11,
            RTF_UP | RTF_GATEWAY | RTF_IFSCOPE,
            &[
                (RTA_DST, sin([0, 0, 0, 0])),
                (RTA_GATEWAY, sin([192, 0, 2, 2])),
                (RTA_NETMASK, vec![0]),
            ],
        ));
        two_phys.extend(dump_entry(
            12,
            RTF_UP | RTF_GATEWAY,
            &[
                (RTA_DST, sin([0, 0, 0, 0])),
                (RTA_GATEWAY, sin([192, 0, 2, 1])),
                (RTA_NETMASK, vec![0]),
            ],
        ));
        assert_eq!(
            choose_default_route(&parse_route_dump(&two_phys), |idx| match idx {
                11 => Some(("en1".into(), false)),
                12 => Some(("en0".into(), false)),
                _ => None,
            }),
            Some(("en0".into(), Some(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1)))))
        );

        // Empty and truncated dumps produce no routes and never panic.
        assert!(parse_route_dump(&[]).is_empty());
        assert!(parse_route_dump(&pppoe[..50]).is_empty());
        assert!(parse_route_dump(&pppoe[..RT_MSGHDR_LEN + 2]).is_empty());
    }

    #[test]
    fn parse_iflist2_links_matches_single_lookup_and_hardware_signature_skips_p2p() {
        fn ifinfo(index: u16, ifi_type: u8, flags: i32) -> Vec<u8> {
            let len = 32 + 80;
            let mut m = vec![0u8; len];
            m[0..2].copy_from_slice(&(len as u16).to_ne_bytes());
            m[2] = RTM_VERSION;
            m[3] = RTM_IFINFO2;
            m[IFM_FLAGS_AT..IFM_FLAGS_AT + 4].copy_from_slice(&flags.to_ne_bytes());
            m[IFM_INDEX_AT..IFM_INDEX_AT + 2].copy_from_slice(&index.to_ne_bytes());
            m[IFM_DATA_AT] = ifi_type;
            m
        }
        let mut buf = ifinfo(12, 0x06, 0x8843); // en0 ethernet
        buf.extend(ifinfo(26, 0x17, 0x8851)); // ppp0 p2p
        buf.extend(ifinfo(25, 0x01, 0x8051)); // utun0 p2p
        buf.extend(ifinfo(4, 0x06, 0x8843)); // en5 ethernet
        // Trailing truncated message stops the walk cleanly.
        buf.extend_from_slice(&ifinfo(99, 0x06, 0x8843)[..24]);

        let links = parse_iflist2_links(&buf);
        for idx in [1u16, 4, 12, 25, 26, 99] {
            let from_all = links.iter().find(|l| l.index == idx).map(|l| (l.ty, l.p2p));
            assert_eq!(from_all, parse_iflist2_link(&buf, idx), "index {idx}");
        }
        // Hardware signature is sorted and omits point-to-point tunnels.
        assert_eq!(hardware_signature(&links), vec![(4, 0x06), (12, 0x06)]);
    }

    #[test]
    fn an_interface_is_named_by_the_address_its_message_ends_in() {
        let msg = |index: u16, family: u8, dl_index: u16, name: &[u8], nlen: u8| {
            let mut dl = vec![0u8; 20.max(8 + name.len())];
            dl[0] = dl.len() as u8;
            dl[1] = family;
            dl[2..4].copy_from_slice(&dl_index.to_ne_bytes());
            dl[5] = nlen;
            dl[8..8 + name.len()].copy_from_slice(name);
            let mut m = vec![0u8; IF_MSGHDR2_LEN];
            m.extend(dl);
            let len = m.len() as u16;
            m[0..2].copy_from_slice(&len.to_ne_bytes());
            m[3] = RTM_IFINFO2;
            m[IFM_INDEX_AT..IFM_INDEX_AT + 2].copy_from_slice(&index.to_ne_bytes());
            m
        };
        let name = |m: Vec<u8>| parse_iflist2_links(&m)[0].name.clone();
        assert_eq!(name(msg(4, AF_LINK, 4, b"en0", 3)).as_deref(), Some("en0"));
        // The link address follows the name, and is not part of it.
        assert_eq!(
            name(msg(4, AF_LINK, 4, b"en0\x02\x00\x00", 3)).as_deref(),
            Some("en0")
        );
        // Another family, another interface, no name, one that runs past the
        // message, one that is not text: no name rather than a wrong one.
        assert_eq!(name(msg(4, AF_INET, 4, b"en0", 3)), None);
        assert_eq!(name(msg(4, AF_LINK, 5, b"en0", 3)), None);
        assert_eq!(name(msg(4, AF_LINK, 4, b"", 0)), None);
        assert_eq!(name(msg(4, AF_LINK, 4, b"en0", 200)), None);
        assert_eq!(name(msg(4, AF_LINK, 4, b"\xff\x00n", 3)), None);
        // Nothing after the header: still an interface.
        let mut bare = msg(4, AF_LINK, 4, b"en0", 3);
        bare.truncate(IF_MSGHDR2_LEN);
        bare[0..2].copy_from_slice(&(IF_MSGHDR2_LEN as u16).to_ne_bytes());
        assert_eq!(parse_iflist2_links(&bare).len(), 1);
        assert_eq!(name(bare), None);
    }

    #[test]
    fn is_route_error_matches_only_our_error_reply() {
        let ok = reply(
            42,
            8,
            12,
            &[
                (RTA_DST, sin([1, 1, 1, 1])),
                (RTA_GATEWAY, sin([192, 0, 2, 1])),
            ],
        );
        assert!(!is_route_error(&ok, 42, 8));
        let mut err = ok.clone();
        err[RTM_ERRNO_AT..RTM_ERRNO_AT + 4].copy_from_slice(&3i32.to_ne_bytes());
        assert!(is_route_error(&err, 42, 8));
        assert!(!is_route_error(&err, 43, 8));
        assert!(!is_route_error(&err, 42, 9));
        assert!(!is_route_error(&err[..40], 42, 8));
    }

    #[test]
    fn ports_cache_never_refreshes_while_unchanged_and_invalidates_on_change() {
        let mut cache = PortsCache::default();
        let t0 = Instant::now();
        let sig1 = vec![(12u16, 0x06u8)];
        let sig2 = vec![(12u16, 0x06u8), (25u16, 0x06u8)];
        let sig3 = vec![(12u16, 0x06u8), (26u16, 0x06u8)];
        let mut calls = 0usize;

        // Startup: refreshes once.
        let k = cache.lookup("en0", 12, Some(&sig1), t0, || {
            calls += 1;
            Some(vec![("en0".into(), IfaceKind::Wifi)])
        });
        assert_eq!((k, calls), (IfaceKind::Wifi, 1));

        // Hours later with the same interface signature: zero refreshes.
        let later = t0 + Duration::from_secs(3600);
        let k = cache.lookup("en0", 12, Some(&sig1), later, || {
            calls += 1;
            Some(vec![("en0".into(), IfaceKind::Wifi)])
        });
        assert_eq!((k, calls), (IfaceKind::Wifi, 1));

        // New USB adapter attached while still on en0 (before configd adds en7):
        // signature change refreshes once.
        let k = cache.lookup("en0", 12, Some(&sig2), later, || {
            calls += 1;
            Some(vec![("en0".into(), IfaceKind::Wifi)])
        });
        assert_eq!((k, calls), (IfaceKind::Wifi, 2));

        // DHCP switches default route to en7 (absent from previous map):
        // unseen unknown refreshes once and picks up en7 -> Ethernet.
        let k = cache.lookup("en7", 25, Some(&sig2), later, || {
            calls += 1;
            Some(vec![
                ("en0".into(), IfaceKind::Wifi),
                ("en7".into(), IfaceKind::Ethernet),
            ])
        });
        assert_eq!((k, calls), (IfaceKind::Ethernet, 3));

        // Subsequent reads on en7 or switching back to known en0: zero refreshes.
        let k = cache.lookup(
            "en7",
            25,
            Some(&sig2),
            later + Duration::from_secs(600),
            || {
                calls += 1;
                None
            },
        );
        assert_eq!((k, calls), (IfaceKind::Ethernet, 3));
        let k = cache.lookup(
            "en0",
            12,
            Some(&sig2),
            later + Duration::from_secs(600),
            || {
                calls += 1;
                None
            },
        );
        assert_eq!((k, calls), (IfaceKind::Wifi, 3));

        // Virtual interface (ppp0) absent from networksetup: refreshes once,
        // then stays cached as Other without spinning.
        let k = cache.lookup("ppp0", 40, Some(&sig2), later, || {
            calls += 1;
            Some(vec![
                ("en0".into(), IfaceKind::Wifi),
                ("en7".into(), IfaceKind::Ethernet),
            ])
        });
        assert_eq!((k, calls), (IfaceKind::Other, 4));
        let k = cache.lookup(
            "ppp0",
            40,
            Some(&sig2),
            later + Duration::from_secs(600),
            || {
                calls += 1;
                None
            },
        );
        assert_eq!((k, calls), (IfaceKind::Other, 4));

        // Replacing adapter on en7 allocates a new if_index -> sig changes ->
        // refreshes once and sees the new kind.
        let k = cache.lookup("en7", 26, Some(&sig3), later, || {
            calls += 1;
            Some(vec![
                ("en0".into(), IfaceKind::Wifi),
                ("en7".into(), IfaceKind::Wifi),
            ])
        });
        assert_eq!((k, calls), (IfaceKind::Wifi, 5));

        // Failed subprocess is rate-limited to PORTS_RETRY_TTL unless sig changes.
        let mut failing = PortsCache::default();
        let mut tries = 0usize;
        let _ = failing.lookup("en0", 12, Some(&sig1), t0, || {
            tries += 1;
            None
        });
        let _ = failing.lookup("en0", 12, Some(&sig1), t0 + Duration::from_secs(30), || {
            tries += 1;
            None
        });
        assert_eq!(tries, 1, "failure does not tight-loop inside retry TTL");
        let k = failing.lookup("en0", 12, Some(&sig1), t0 + PORTS_RETRY_TTL, || {
            tries += 1;
            Some(vec![("en0".into(), IfaceKind::Wifi)])
        });
        assert_eq!((k, tries), (IfaceKind::Wifi, 2));
    }
}
