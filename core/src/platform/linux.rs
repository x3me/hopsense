//! Linux backend: `/proc/net/route`, `/proc/net/arp`, `/sys/class/net`,
//! `rtnetlink` for per-destination egress, `nl80211` generic netlink for the
//! active Wi-Fi link and what its access point and station counters say (with
//! `iw(8)` as fallback), and NetworkManager over D-Bus (`nm`) for the
//! networks around and the metered state, or `nmcli` without that feature.

use std::fs;
use std::io;
use std::net::{IpAddr, Ipv4Addr};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};

use super::{IfaceKind, Route};

fn read_bounded(path: &str, max: usize) -> io::Result<String> {
    use std::io::Read;
    let mut f = fs::File::open(path)?;
    let mut s = String::new();
    f.by_ref().take(max as u64).read_to_string(&mut s)?;
    Ok(s)
}

fn hex_le_ipv4(hex: &str) -> Option<Ipv4Addr> {
    let v = u32::from_str_radix(hex, 16).ok()?;
    Some(Ipv4Addr::from(v.to_be()))
}

/// Parse `/proc/net/route` text, the main table and only it (policy tables
/// never appear there), into the line [`crate::vpn::line_route`] decides:
/// the physical router beside any VPN, the router under a VPN that replaced
/// the default and kept a host route to its server (`RTF_HOST` with
/// `RTF_GATEWAY`, mask `FFFFFFFF`, as `ip route add <server>/32 via` writes
/// it), or else the default's own link, a PPPoE line or a CLAT, with its
/// gateway if it has one. A link is a tunnel by `link`, the link type.
pub fn parse_route_table(
    text: &str,
    link: &dyn Fn(&str) -> Option<crate::vpn::TunnelType>,
) -> Option<(String, Option<Ipv4Addr>)> {
    const RTF_GATEWAY: u32 = 0x2;
    const RTF_HOST: u32 = 0x4;
    let mut routes = Vec::new();
    for line in text.lines().skip(1) {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 8 {
            continue;
        }
        let (iface, dest, gw, flags, metric, mask) =
            (cols[0], cols[1], cols[2], cols[3], cols[6], cols[7]);
        let flags = u32::from_str_radix(flags, 16).unwrap_or(0);
        let prefix_len = match (dest, mask) {
            ("00000000", "00000000") => 0,
            (_, "FFFFFFFF") if flags & RTF_HOST != 0 => 32,
            _ => continue,
        };
        let gateway = if flags & RTF_GATEWAY != 0 {
            hex_le_ipv4(gw).filter(|g| !g.is_unspecified())
        } else {
            None
        };
        routes.push(crate::vpn::TableRoute {
            iface: iface.to_string(),
            prefix_len,
            gateway: gateway.map(IpAddr::V4),
            metric: metric.parse().unwrap_or(0),
            tunnel: link(iface).is_some(),
            cloned: false,
        });
    }
    let (iface, gw) = crate::vpn::line_route(&routes)?;
    let gw = match gw {
        Some(IpAddr::V4(v4)) => Some(v4),
        _ => None,
    };
    Some((iface, gw))
}

fn link_type(iface: &str) -> Option<u32> {
    read_bounded(&format!("/sys/class/net/{iface}/type"), 16)
        .ok()?
        .trim()
        .parse()
        .ok()
}

fn iface_kind(iface: &str, link_type: Option<u32>) -> IfaceKind {
    if fs::metadata(format!("/sys/class/net/{iface}/wireless")).is_ok() {
        return IfaceKind::Wifi;
    }
    match link_type {
        Some(1) => IfaceKind::Ethernet,
        _ => IfaceKind::Other,
    }
}

pub fn default_route() -> io::Result<Option<Route>> {
    RoutePass::new().default_route()
}

// -------------------------------------------------------- per destination

/// `<linux/netlink.h>` and `<linux/rtnetlink.h>`.
const NLMSG_HDRLEN: usize = 16;
const RTMSG_LEN: usize = 12;
const NLMSG_ERROR: u16 = 2;
const NLM_F_REQUEST: u16 = 1;
const RTM_NEWROUTE: u16 = 24;
const RTM_GETROUTE: u16 = 26;
const RTA_DST: u16 = 1;
const RTA_OIF: u16 = 4;
const RTA_GATEWAY: u16 = 5;
const RTN_UNICAST: u8 = 1;

fn align4(n: usize) -> usize {
    (n + 3) & !3
}

/// One `RTM_GETROUTE` request for `dest`: `nlmsghdr`, `rtmsg` with the
/// family and a full-length destination prefix, and one `RTA_DST`. The same
/// request `ip route get <dest>` makes.
pub fn route_get_request(dest: IpAddr, seq: u32) -> Vec<u8> {
    let (family, addr): (u8, Vec<u8>) = match dest {
        IpAddr::V4(v4) => (libc::AF_INET as u8, v4.octets().to_vec()),
        IpAddr::V6(v6) => (libc::AF_INET6 as u8, v6.octets().to_vec()),
    };
    let rta_len = 4 + addr.len();
    let len = NLMSG_HDRLEN + RTMSG_LEN + align4(rta_len);
    let mut m = vec![0u8; len];
    m[0..4].copy_from_slice(&(len as u32).to_ne_bytes());
    m[4..6].copy_from_slice(&RTM_GETROUTE.to_ne_bytes());
    m[6..8].copy_from_slice(&NLM_F_REQUEST.to_ne_bytes());
    m[8..12].copy_from_slice(&seq.to_ne_bytes());
    let r = NLMSG_HDRLEN;
    m[r] = family; // rtm_family
    m[r + 1] = (addr.len() * 8) as u8; // rtm_dst_len
    let a = NLMSG_HDRLEN + RTMSG_LEN;
    m[a..a + 2].copy_from_slice(&(rta_len as u16).to_ne_bytes());
    m[a + 2..a + 4].copy_from_slice(&RTA_DST.to_ne_bytes());
    m[a + 4..a + 4 + addr.len()].copy_from_slice(&addr);
    m
}

/// What the kernel answered: the output interface and the next hop.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RouteAnswer {
    pub oif: u32,
    pub gateway: Option<IpAddr>,
}

/// Parse the answer to request `seq`. An error answer (no route), a route
/// that is not unicast (unreachable, blackhole, prohibit, local) or one with
/// no output interface is `None`.
pub fn parse_route_answer(buf: &[u8], seq: u32) -> Option<RouteAnswer> {
    let mut off = 0;
    while off + NLMSG_HDRLEN <= buf.len() {
        let len = u32::from_ne_bytes(buf[off..off + 4].try_into().ok()?) as usize;
        if len < NLMSG_HDRLEN || off + len > buf.len() {
            return None;
        }
        let ty = u16::from_ne_bytes(buf[off + 4..off + 6].try_into().ok()?);
        let msg_seq = u32::from_ne_bytes(buf[off + 8..off + 12].try_into().ok()?);
        let msg = &buf[off..off + len];
        off += align4(len);
        if msg_seq != seq {
            continue;
        }
        if ty == NLMSG_ERROR || ty != RTM_NEWROUTE || msg.len() < NLMSG_HDRLEN + RTMSG_LEN {
            return None;
        }
        let rtm = &msg[NLMSG_HDRLEN..NLMSG_HDRLEN + RTMSG_LEN];
        if rtm[7] != RTN_UNICAST {
            return None;
        }
        let family = rtm[0];
        let mut oif = None;
        let mut gateway = None;
        let mut a = NLMSG_HDRLEN + RTMSG_LEN;
        while a + 4 <= msg.len() {
            let rta_len = u16::from_ne_bytes(msg[a..a + 2].try_into().ok()?) as usize;
            let rta_type = u16::from_ne_bytes(msg[a + 2..a + 4].try_into().ok()?);
            if rta_len < 4 || a + rta_len > msg.len() {
                break;
            }
            let data = &msg[a + 4..a + rta_len];
            match rta_type {
                RTA_OIF if data.len() == 4 => {
                    oif = Some(u32::from_ne_bytes(data.try_into().ok()?));
                }
                RTA_GATEWAY => {
                    gateway = match (family as i32, data.len()) {
                        (libc::AF_INET, 4) => {
                            Some(IpAddr::V4(Ipv4Addr::from(<[u8; 4]>::try_from(data).ok()?)))
                        }
                        (libc::AF_INET6, 16) => Some(IpAddr::V6(std::net::Ipv6Addr::from(
                            <[u8; 16]>::try_from(data).ok()?,
                        ))),
                        _ => None,
                    };
                }
                _ => {}
            }
            a += align4(rta_len);
        }
        return oif
            .filter(|&i| i != 0)
            .map(|oif| RouteAnswer { oif, gateway });
    }
    None
}

/// A netlink socket for route questions: in no group, so nothing arrives on
/// it but the answers to them.
fn open_route_socket() -> Option<OwnedFd> {
    // SAFETY: a plain socket call; the descriptor is owned from here on.
    let raw = unsafe {
        libc::socket(
            libc::AF_NETLINK,
            libc::SOCK_RAW | libc::SOCK_CLOEXEC,
            libc::NETLINK_ROUTE,
        )
    };
    if raw < 0 {
        return None;
    }
    // SAFETY: a newly opened descriptor nothing else owns.
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };
    let timeout = libc::timeval {
        tv_sec: 1,
        tv_usec: 0,
    };
    // SAFETY: a valid descriptor and a live timeval of the size given.
    unsafe {
        libc::setsockopt(
            fd.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_RCVTIMEO,
            &timeout as *const _ as *const libc::c_void,
            std::mem::size_of::<libc::timeval>() as libc::socklen_t,
        );
    }
    Some(fd)
}

/// The kernel's answer for `dest`, "no route" among them; `Err` when the
/// socket gave none, and is not to be asked again.
fn route_get_on(fd: RawFd, dest: IpAddr) -> Result<Option<RouteAnswer>, ()> {
    static SEQ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    if !netlink_send(fd, &route_get_request(dest, seq)) {
        return Err(());
    }
    let mut buf = [0u8; 8192];
    for _ in 0..8 {
        let n = netlink_recv(fd, &mut buf).ok_or(())?;
        let got = &buf[..n];
        let ours = got
            .get(8..12)
            .is_some_and(|s| s == seq.to_ne_bytes().as_slice());
        if ours {
            return Ok(parse_route_answer(got, seq));
        }
    }
    Err(())
}

fn if_name(index: u32) -> Option<String> {
    let mut buf = [0 as libc::c_char; libc::IF_NAMESIZE];
    // SAFETY: the buffer is IF_NAMESIZE long, as if_indextoname requires.
    let p = unsafe { libc::if_indextoname(index, buf.as_mut_ptr()) };
    if p.is_null() {
        return None;
    }
    // SAFETY: on success the buffer holds a NUL-terminated name.
    let c = unsafe { std::ffi::CStr::from_ptr(buf.as_ptr()) };
    Some(c.to_string_lossy().into_owned())
}

pub fn egress(dest: IpAddr) -> Option<crate::vpn::Egress> {
    RoutePass::new().egress(dest)
}

/// The Linux route follower's reads. The netlink socket is kept between
/// passes and dropped when it fails; an interface's name and link type are
/// read once a pass and never kept for the next, since an index or a name
/// can be another link's by then.
#[derive(Default)]
pub struct RoutePass {
    sock: Option<OwnedFd>,
    names: Vec<(u32, Option<String>)>,
    types: std::cell::RefCell<Vec<(String, Option<u32>)>>,
    #[cfg(test)]
    sock_opens: usize,
}

impl RoutePass {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn finish(&mut self) {
        self.names.clear();
        self.types.borrow_mut().clear();
    }

    fn link_type(&self, iface: &str) -> Option<u32> {
        let mut types = self.types.borrow_mut();
        if let Some((_, ty)) = types.iter().find(|(i, _)| i == iface) {
            return *ty;
        }
        let ty = link_type(iface);
        types.push((iface.to_string(), ty));
        ty
    }

    fn tunnel_of(&self, iface: &str) -> Option<crate::vpn::TunnelType> {
        crate::vpn::linux_tunnel(self.link_type(iface), iface)
    }

    fn route_get(&mut self, dest: IpAddr) -> Option<RouteAnswer> {
        let kept = self.sock.is_some();
        for again in [kept, false] {
            if self.sock.is_none() {
                self.sock = open_route_socket();
                #[cfg(test)]
                {
                    self.sock_opens += 1;
                }
            }
            match route_get_on(self.sock.as_ref()?.as_raw_fd(), dest) {
                Ok(answer) => return answer,
                // An answer that comes late would be the next question's.
                Err(()) => self.sock = None,
            }
            if !again {
                break;
            }
        }
        None
    }

    pub fn default_route(&mut self) -> io::Result<Option<Route>> {
        let text = read_bounded("/proc/net/route", 64 * 1024)?;
        let Some((iface, gw)) = parse_route_table(&text, &|i| self.tunnel_of(i)) else {
            return Ok(None);
        };
        let index: u32 = read_bounded(&format!("/sys/class/net/{iface}/ifindex"), 16)
            .ok()
            .and_then(|s| s.trim().parse().ok())
            .unwrap_or(0);
        if index != 0 {
            self.names.push((index, Some(iface.clone())));
        }
        Ok(Some(Route {
            iface_index: index,
            iface_id: index.to_string(),
            kind: iface_kind(&iface, self.link_type(&iface)),
            gateway: gw.map(IpAddr::V4),
            iface,
        }))
    }

    pub fn egress(&mut self, dest: IpAddr) -> Option<crate::vpn::Egress> {
        let answer = self.route_get(dest)?;
        let iface = super::once(&mut self.names, answer.oif, if_name)?;
        Some(crate::vpn::Egress {
            tunnel: self.tunnel_of(&iface),
            index: answer.oif,
            gateway: answer.gateway,
            iface,
        })
    }
}

/// Parse `/proc/net/arp` for one address.
pub fn parse_arp(text: &str, ip: IpAddr) -> Option<String> {
    let want = ip.to_string();
    for line in text.lines().skip(1) {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() >= 4 && cols[0] == want {
            let mac = cols[3].to_ascii_lowercase();
            if mac != "00:00:00:00:00:00" {
                return Some(mac);
            }
        }
    }
    None
}

pub fn neighbour_mac(gw: IpAddr, _route: &Route) -> Option<String> {
    let text = read_bounded("/proc/net/arp", 256 * 1024).ok()?;
    parse_arp(&text, gw)
}

pub fn counters(route: &Route) -> Option<super::Counters> {
    let base = format!("/sys/class/net/{}/statistics/", route.iface);
    let read = |name: &str| -> Option<u64> {
        read_bounded(&format!("{base}{name}"), 32)
            .ok()?
            .trim()
            .parse()
            .ok()
    };
    Some(super::Counters {
        rx_bytes: read("rx_bytes")?,
        tx_bytes: read("tx_bytes")?,
        // Every packet the interface counted, non-unicast included.
        rx_packets: read("rx_packets")?,
        tx_packets: read("tx_packets")?,
    })
}

fn if_index(iface: &str) -> Option<u32> {
    let c = std::ffi::CString::new(iface).ok()?;
    // SAFETY: `c` is a valid NUL-terminated string.
    let idx = unsafe { libc::if_nametoindex(c.as_ptr()) };
    (idx != 0).then_some(idx)
}

fn netlink_recv(fd: RawFd, buf: &mut [u8]) -> Option<usize> {
    loop {
        // SAFETY: `fd` is an open owned netlink socket; `buf` is writable.
        let n = unsafe { libc::recv(fd, buf.as_mut_ptr() as *mut libc::c_void, buf.len(), 0) };
        if n < 0 {
            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return None;
        }
        return Some(n as usize);
    }
}

fn netlink_send(fd: RawFd, msg: &[u8]) -> bool {
    loop {
        // SAFETY: `fd` is an open netlink socket; unbound send targets the kernel.
        let n = unsafe { libc::send(fd, msg.as_ptr() as *const libc::c_void, msg.len(), 0) };
        if n < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
            continue;
        }
        return n == msg.len() as isize;
    }
}

fn resolve_nl80211_family(
    fd: RawFd,
    seq: &std::sync::atomic::AtomicU32,
    buf: &mut [u8],
) -> Option<u16> {
    let s = seq.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let req = super::nl80211::get_family_request(s);
    if !netlink_send(fd, &req) {
        return None;
    }
    for _ in 0..8 {
        let n = netlink_recv(fd, buf)?;
        match super::nl80211::parse_family_id(&buf[..n], s) {
            super::nl80211::MsgReply::Value(id) => return Some(id),
            super::nl80211::MsgReply::Continue => continue,
            super::nl80211::MsgReply::Error(_) => return None,
        }
    }
    None
}

/// Read the active Wi-Fi link directly through `nl80211` generic netlink:
/// cached associated BSS via `NL80211_CMD_GET_SCAN` dump, then signal,
/// bitrates and counters via `NL80211_CMD_GET_STATION` (2026-12-05).
fn nl80211_read(iface: &str, route_index: u32) -> super::nl80211::Outcome {
    use super::nl80211::{self, DumpStep, MsgReply, Outcome};
    use std::sync::atomic::{AtomicU16, AtomicU32, Ordering};

    static FAMILY_ID: AtomicU16 = AtomicU16::new(0);
    static SEQ: AtomicU32 = AtomicU32::new(1);

    const MAX_DUMP_PACKETS: usize = 128;
    const MAX_DUMP_BYTES: usize = 2 * 1024 * 1024;

    let Some(ifindex) = (if route_index != 0 {
        Some(route_index)
    } else {
        if_index(iface)
    }) else {
        return Outcome::Unavailable;
    };

    // SAFETY: plain socket call; descriptor is owned via OwnedFd immediately.
    let raw = unsafe {
        libc::socket(
            libc::AF_NETLINK,
            libc::SOCK_RAW | libc::SOCK_CLOEXEC,
            libc::NETLINK_GENERIC,
        )
    };
    if raw < 0 {
        return Outcome::Unavailable;
    }
    // SAFETY: `raw` is a newly opened valid netlink socket.
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };
    let timeout = libc::timeval {
        tv_sec: 1,
        tv_usec: 0,
    };
    // SAFETY: valid descriptor and live timeval.
    unsafe {
        libc::setsockopt(
            fd.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_RCVTIMEO,
            &timeout as *const _ as *const libc::c_void,
            std::mem::size_of::<libc::timeval>() as libc::socklen_t,
        );
    }

    let mut buf = vec![0u8; 32 * 1024];
    let mut family_id = FAMILY_ID.load(Ordering::Relaxed);
    if family_id == 0 {
        let Some(id) = resolve_nl80211_family(fd.as_raw_fd(), &SEQ, &mut buf) else {
            return Outcome::Unavailable;
        };
        FAMILY_ID.store(id, Ordering::Relaxed);
        family_id = id;
    }

    // Read the kernel's cached BSS table; retry once if a concurrent scan
    // set NLM_F_DUMP_INTR before we saw the associated BSS.
    let mut bss = None;
    for attempt in 0..2 {
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let req = nl80211::get_scan_request(family_id, seq, ifindex);
        if !netlink_send(fd.as_raw_fd(), &req) {
            return Outcome::Unavailable;
        }
        let mut found = None;
        let mut interrupted = false;
        let mut total_bytes = 0usize;
        let mut done = false;
        for _ in 0..MAX_DUMP_PACKETS {
            let Some(n) = netlink_recv(fd.as_raw_fd(), &mut buf) else {
                return Outcome::Unavailable;
            };
            total_bytes = total_bytes.saturating_add(n);
            if total_bytes > MAX_DUMP_BYTES {
                return Outcome::Unavailable;
            }
            match nl80211::parse_scan_packet(
                &buf[..n],
                family_id,
                seq,
                &mut found,
                &mut interrupted,
            ) {
                DumpStep::More => continue,
                DumpStep::Done => {
                    done = true;
                    break;
                }
                DumpStep::Error(code) => {
                    if code == Some(-libc::ENOENT) {
                        FAMILY_ID.store(0, Ordering::Relaxed);
                    }
                    return Outcome::Unavailable;
                }
            }
        }
        if !done {
            return Outcome::Unavailable;
        }
        if found.is_some() || !interrupted || attempt == 1 {
            bss = found;
            break;
        }
    }

    let Some(bss) = bss else {
        return Outcome::Disconnected;
    };

    let sta_seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let sta_req = nl80211::get_station_request(family_id, sta_seq, ifindex, bss.station());
    let mut sta = None;
    if netlink_send(fd.as_raw_fd(), &sta_req) {
        for _ in 0..8 {
            let Some(n) = netlink_recv(fd.as_raw_fd(), &mut buf) else {
                break;
            };
            match nl80211::parse_station_packet(&buf[..n], family_id, sta_seq) {
                MsgReply::Value(s) => {
                    sta = Some(s);
                    break;
                }
                MsgReply::Continue => continue,
                MsgReply::Error(_) => break,
            }
        }
    }
    Outcome::Connected(bss, sta)
}

/// The `kicks` module's own `nl80211` socket, joined to the `mlme`
/// multicast group (2026-12-25, `design/wifi-drops.md`), what `iw event`
/// reads without privilege. A thread waits in `poll` on it and on an
/// `eventfd`, so it wakes only when the kernel has a notification or the
/// listener is dropped: no timer, and no wakeup while the Wi-Fi is quiet.
/// Each datagram is read into a fixed buffer, parsed by
/// [`super::nl80211::parse_mlme_packet`] and kept in the shared ring.
pub struct MlmeListener {
    stop: OwnedFd,
    thread: Option<std::thread::JoinHandle<()>>,
}

/// The most one notification is read for: a connection's notice carries
/// both sides' elements, a few kilobytes; one longer is cut and passed
/// over by the parser.
const MLME_BUF: usize = 16 * 1024;

impl MlmeListener {
    pub fn start(frames: crate::kicks::Shared) -> io::Result<MlmeListener> {
        use super::nl80211::{self, MLME_GROUP, MsgReply};
        // SAFETY: plain socket call; descriptor is owned via OwnedFd at once.
        let raw = unsafe {
            libc::socket(
                libc::AF_NETLINK,
                libc::SOCK_RAW | libc::SOCK_CLOEXEC,
                libc::NETLINK_GENERIC,
            )
        };
        if raw < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `raw` is a newly opened valid netlink socket.
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };
        let set = |level: libc::c_int,
                   name: libc::c_int,
                   value: *const libc::c_void,
                   len: usize| {
            // SAFETY: valid descriptor; `value` points at `len` live bytes.
            unsafe { libc::setsockopt(fd.as_raw_fd(), level, name, value, len as libc::socklen_t) }
        };
        let timeout = libc::timeval {
            tv_sec: 1,
            tv_usec: 0,
        };
        set(
            libc::SOL_SOCKET,
            libc::SO_RCVTIMEO,
            &timeout as *const _ as *const libc::c_void,
            std::mem::size_of::<libc::timeval>(),
        );
        // The family and its group's id, asked once.
        let mut buf = vec![0u8; MLME_BUF];
        let seq = 1;
        if !netlink_send(fd.as_raw_fd(), &nl80211::get_family_request(seq)) {
            return Err(io::Error::other("nl80211: the family request was not sent"));
        }
        let mut answer = None;
        for _ in 0..8 {
            let n = netlink_recv(fd.as_raw_fd(), &mut buf)
                .ok_or_else(|| io::Error::other("nl80211: no family answer"))?;
            match nl80211::parse_family(&buf[..n], seq, MLME_GROUP) {
                MsgReply::Value(v) => {
                    answer = Some(v);
                    break;
                }
                MsgReply::Continue => continue,
                MsgReply::Error(code) => {
                    return Err(io::Error::other(format!(
                        "nl80211: family refused ({code:?})"
                    )));
                }
            }
        }
        let Some((family_id, Some(group))) = answer else {
            return Err(io::Error::other("nl80211: no mlme group"));
        };
        if set(
            libc::SOL_NETLINK,
            libc::NETLINK_ADD_MEMBERSHIP,
            &group as *const u32 as *const libc::c_void,
            std::mem::size_of::<u32>(),
        ) != 0
        {
            return Err(io::Error::last_os_error());
        }
        // An overrun drops notifications, never wakes us in a loop: the
        // kernel says so once (ENOBUFS), and that is taken as nothing lost
        // worth a retry.
        let on: libc::c_int = 1;
        set(
            libc::SOL_NETLINK,
            libc::NETLINK_NO_ENOBUFS,
            &on as *const libc::c_int as *const libc::c_void,
            std::mem::size_of::<libc::c_int>(),
        );
        // SAFETY: plain eventfd call; owned at once.
        let efd = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
        if efd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `efd` is a newly opened eventfd.
        let stop = unsafe { OwnedFd::from_raw_fd(efd) };
        let stop_raw = stop.as_raw_fd();
        let thread = std::thread::Builder::new()
            .name("kicks".into())
            .spawn(move || mlme_loop(fd, stop_raw, family_id, buf, frames))?;
        Ok(MlmeListener {
            stop,
            thread: Some(thread),
        })
    }
}

impl Drop for MlmeListener {
    fn drop(&mut self) {
        let one: u64 = 1;
        // SAFETY: the eventfd is open until this struct is gone; 8 bytes.
        unsafe {
            libc::write(
                self.stop.as_raw_fd(),
                &one as *const u64 as *const libc::c_void,
                8,
            );
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// The listener's thread: until the eventfd is written, every datagram the
/// group sends, parsed into the ring. A read error other than an
/// interruption or an overrun ends it, and the module says nothing more
/// until it is switched on again.
fn mlme_loop(
    fd: OwnedFd,
    stop: RawFd,
    family_id: u16,
    mut buf: Vec<u8>,
    frames: crate::kicks::Shared,
) {
    let mut events = Vec::with_capacity(super::nl80211::MLME_PER_PACKET);
    loop {
        let mut fds = [
            libc::pollfd {
                fd: fd.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: stop,
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        // SAFETY: two live pollfd entries; no timeout.
        let n = unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) };
        if n < 0 {
            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            log::warn!("kicks: poll: {}", io::Error::last_os_error());
            return;
        }
        if fds[1].revents != 0 {
            return;
        }
        if fds[0].revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0
            && fds[0].revents & libc::POLLIN == 0
        {
            log::warn!("kicks: the notices' socket closed");
            return;
        }
        // Everything waiting, without blocking.
        loop {
            // SAFETY: open socket, writable buffer of its own length.
            let got = unsafe {
                libc::recv(
                    fd.as_raw_fd(),
                    buf.as_mut_ptr() as *mut libc::c_void,
                    buf.len(),
                    libc::MSG_DONTWAIT,
                )
            };
            if got < 0 {
                match io::Error::last_os_error().raw_os_error() {
                    Some(libc::EAGAIN) | Some(libc::EINTR) | Some(libc::ENOBUFS) => break,
                    _ => {
                        log::warn!("kicks: recv: {}", io::Error::last_os_error());
                        return;
                    }
                }
            }
            let got = (got as usize).min(buf.len());
            events.clear();
            super::nl80211::parse_mlme_packet(&buf[..got], family_id, &mut events);
            if events.is_empty() {
                continue;
            }
            let at = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs_f64())
                .unwrap_or(0.0);
            if let Ok(mut f) = frames.lock() {
                for e in events.drain(..) {
                    f.note(at, e);
                }
            }
        }
    }
}

/// Fallback when `nl80211` is unavailable: `iw dev <iface> link`, parsed as
/// the reference does. `iw` missing or not connected is `None`.
fn wifi_link_iw(iface: &str) -> Option<crate::wifi::LinkInfo> {
    let out = super::subprocess::run_bounded(
        &["iw", "dev", iface, "link"],
        super::subprocess::DEFAULT_TIMEOUT,
        64 * 1024,
    )
    .ok()?;
    crate::wifi::parse_iw_link(&out.stdout)
}

/// Read the active Wi-Fi link via `nl80211` generic netlink, falling back to
/// `iw dev <iface> link` only when netlink fails (2026-12-05). A cleanly
/// reported unassociated radio returns `None` without spawning `iw`.
pub fn wifi_link(route: &Route) -> Option<crate::wifi::LinkInfo> {
    match nl80211_read(&route.iface, route.iface_index) {
        super::nl80211::Outcome::Connected(bss, sta) => {
            Some(super::nl80211::build_link_info(bss, sta))
        }
        super::nl80211::Outcome::Disconnected => None,
        super::nl80211::Outcome::Unavailable => wifi_link_iw(&route.iface),
    }
}

/// The air around the link, once a minute (2026-09-24):
/// the associated access point's BSS Load from the kernel's cached scan
/// results, the station counters, and NetworkManager's cached list of the
/// networks around. Each read is bounded and unprivileged, and none of them
/// triggers a scan: a scan takes the radio off-channel and would disturb
/// the latency this agent measures. Any of the three may be missing.
pub fn air_report(
    route: &Route,
    own: Option<&crate::wifi::LinkInfo>,
) -> Option<crate::wifi::AirReport> {
    use super::nl80211::Outcome;
    let mut air = crate::wifi::AirReport::default();
    match nl80211_read(&route.iface, route.iface_index) {
        Outcome::Connected(bss, sta) => {
            air.ap_load_pct = bss.load.map(|l| l.pct());
            air.ap_stations = bss.load.map(|l| l.stations.into());
            air.station = sta.map(|s| s.counters);
        }
        Outcome::Disconnected => {}
        Outcome::Unavailable => iw_air(&route.iface, &mut air),
    }
    if let Some(l) = own {
        if let Some((n, best)) = l
            .freq_mhz
            .and_then(|freq| neighbours(&route.iface, l.bssid.as_deref(), freq))
        {
            air.co_channel_aps = Some(n);
            air.co_channel_best_pct = best;
        }
    }
    Some(air)
}

fn run(args: &[&str]) -> Option<String> {
    super::subprocess::run_bounded(args, super::subprocess::DEFAULT_TIMEOUT, 256 * 1024)
        .ok()
        .filter(|o| o.success)
        .map(|o| o.stdout)
}

/// The access point's load and the station counters from `iw`, when
/// `nl80211` is unavailable.
fn iw_air(iface: &str, air: &mut crate::wifi::AirReport) {
    if let Some(dump) = run(&["iw", "dev", iface, "scan", "dump"]) {
        (air.ap_load_pct, air.ap_stations) = crate::wifi::parse_bss_load(&dump);
    }
    if let Some(dump) = run(&["iw", "dev", iface, "station", "dump"]) {
        air.station = Some(crate::wifi::parse_iw_station(&dump));
    }
}

/// The other access points on our frequency, from NetworkManager's list.
#[cfg(feature = "networkmanager")]
fn neighbours(iface: &str, own: Option<&str>, freq: u32) -> Option<(u32, Option<u32>)> {
    // Associated, so a list with nothing in it is no list: a NetworkManager
    // that does not manage this link.
    let seen = super::nm::access_points(iface).filter(|s| !s.is_empty())?;
    Some(crate::wifi::neighbours(
        seen.iter()
            .map(|a| (a.freq_mhz, a.strength, a.bssid.as_str())),
        own,
        freq,
    ))
}

#[cfg(not(feature = "networkmanager"))]
fn neighbours(iface: &str, own: Option<&str>, freq: u32) -> Option<(u32, Option<u32>)> {
    let list = run(&[
        "nmcli",
        "-t",
        "-f",
        "FREQ,SIGNAL,BSSID",
        "dev",
        "wifi",
        "list",
        "ifname",
        iface,
        "--rescan",
        "no",
    ])?;
    Some(crate::wifi::parse_nmcli_neighbours(&list, own, freq))
}

/// NetworkManager's metered state for the route's interface, when there is
/// a NetworkManager to ask (`super::metered_from_nm_state` decides what
/// counts). Asked once a minute for the minute row and on every tick while
/// a due speed check waits.
#[cfg(feature = "networkmanager")]
pub fn metered(route: &Route) -> Option<bool> {
    super::metered_from_nm_state(super::nm::metered(&route.iface)?)
}

/// The same from `nmcli`, so the deadline is short and the read a few
/// bytes; a missing `nmcli` is `None`.
#[cfg(not(feature = "networkmanager"))]
pub fn metered(route: &Route) -> Option<bool> {
    const NMCLI_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(1);
    let out = super::subprocess::run_bounded(
        &[
            "nmcli",
            "-t",
            "-f",
            "GENERAL.METERED",
            "dev",
            "show",
            &route.iface,
        ],
        NMCLI_TIMEOUT,
        4 * 1024,
    )
    .ok()?;
    if !out.success {
        return None;
    }
    super::metered_from_nm(&out.stdout)
}

/// A resolver file is a few lines; anything past this is not one.
const RESOLV_CONF_MAX: usize = 64 * 1024;

/// The configured resolvers: `/etc/resolv.conf`, or the upstreams behind
/// the systemd-resolved stub when that is all it names
/// (`super::resolvers::linux_resolvers`). Unfiltered; `platform::resolvers`
/// drops what is not worth asking.
pub fn resolvers() -> Vec<IpAddr> {
    let etc = super::resolvers::read_file_bounded("/etc/resolv.conf", RESOLV_CONF_MAX)
        .unwrap_or_default();
    super::resolvers::linux_resolvers(&etc, || {
        super::resolvers::read_file_bounded("/run/systemd/resolve/resolv.conf", RESOLV_CONF_MAX)
    })
}

/// `localtime_r`'s `tm_gmtoff` for the current instant: the zone's offset
/// with DST applied, as the C library computes it from the system zone.
pub fn tz_offset_s() -> Option<i32> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs() as libc::time_t;
    // SAFETY: tm is an out-parameter fully written by localtime_r on success.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let ok = unsafe { !libc::localtime_r(&now, &mut tm).is_null() };
    if !ok {
        return None;
    }
    i32::try_from(tm.tm_gmtoff).ok()
}

pub fn os_version() -> String {
    read_bounded("/proc/sys/kernel/osrelease", 128)
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_route_socket_is_kept_between_passes_and_replaced_when_it_fails() {
        let dest: IpAddr = "127.0.0.2".parse().unwrap();
        let mut pass = RoutePass::new();
        for _ in 0..3 {
            // A local address is an answer ("not by any route of ours").
            assert_eq!(pass.route_get(dest), None);
            pass.finish();
        }
        assert_eq!(pass.sock_opens, 1);
        // A socket that cannot answer: another is asked at once.
        // SAFETY: a plain socket call; the descriptor is owned at once.
        pass.sock =
            Some(unsafe { OwnedFd::from_raw_fd(libc::socket(libc::AF_INET, libc::SOCK_DGRAM, 0)) });
        let Ok(Some(route)) = pass.default_route() else {
            return;
        };
        let Some(gw) = route.gateway else {
            return;
        };
        assert_eq!(pass.egress(gw).map(|e| e.iface), Some(route.iface));
        assert_eq!(pass.sock_opens, 2);
    }

    /// Run by hand on a Linux machine on Wi-Fi (`cargo test -p hopsense-core
    /// --features networkmanager --lib -- --ignored
    /// air_report_on_this_machine --nocapture`, `WIFI=<interface>` when the
    /// default route is a cable): what the agent puts on the minute's link
    /// from the real radio is what `iw` and `nmcli` print, at what cost.
    #[test]
    #[ignore]
    fn air_report_on_this_machine() {
        let mut route = crate::platform::default_route()
            .unwrap()
            .expect("a default route");
        if let Ok(iface) = std::env::var("WIFI") {
            route.iface_index = if_index(&iface).expect("that interface");
            route.kind = IfaceKind::Wifi;
            route.iface = iface;
        }
        let own = crate::platform::wifi_link(&route).expect("a Wi-Fi link");
        let (air, new_us) = cpu_us(|| air_report(&route, Some(&own)).unwrap());
        let (old, old_us) = cpu_us(|| {
            let mut old = crate::wifi::AirReport::default();
            iw_air(&route.iface, &mut old);
            let list = run(&[
                "nmcli",
                "-t",
                "-f",
                "FREQ,SIGNAL,BSSID",
                "dev",
                "wifi",
                "list",
                "ifname",
                &route.iface,
                "--rescan",
                "no",
            ])
            .unwrap();
            let (n, best) = crate::wifi::parse_nmcli_neighbours(
                &list,
                own.bssid.as_deref(),
                own.freq_mhz.unwrap(),
            );
            old.co_channel_aps = Some(n);
            old.co_channel_best_pct = best;
            old
        });
        eprintln!("link {own:?}\nnow  {air:?} {new_us} us\niw   {old:?} {old_us} us");
        assert_eq!(air.ap_stations, old.ap_stations);
        assert_eq!(air.ap_load_pct, old.ap_load_pct);
        assert_eq!(air.co_channel_aps, old.co_channel_aps);
        assert_eq!(air.co_channel_best_pct, old.co_channel_best_pct);
        // The counters run on between the two reads.
        let (a, b) = (air.station.unwrap(), old.station.unwrap());
        for (what, a, b) in [
            ("tx packets", a.tx_packets, b.tx_packets),
            ("rx packets", a.rx_packets, b.rx_packets),
            ("tx retries", a.tx_retries, b.tx_retries),
            ("tx failed", a.tx_failed, b.tx_failed),
            ("beacon loss", a.beacon_loss, b.beacon_loss),
            ("rx drop misc", a.rx_drop_misc, b.rx_drop_misc),
        ] {
            assert_eq!(a.is_some(), b.is_some(), "{what}");
            let (a, b) = (a.unwrap_or(0), b.unwrap_or(0));
            assert!(a <= b && b - a < 100_000, "{what}: {a} then {b}");
        }
        assert_eq!(a.signal_avg_dbm.is_some(), b.signal_avg_dbm.is_some());
    }

    /// The processor time this process and the programs it ran spent on `f`.
    fn cpu_us<T>(f: impl FnOnce() -> T) -> (T, i64) {
        let spent = || {
            [libc::RUSAGE_SELF, libc::RUSAGE_CHILDREN].map(|who| {
                // SAFETY: a zeroed rusage is a valid one to write over.
                let mut u: libc::rusage = unsafe { std::mem::zeroed() };
                // SAFETY: a live pointer to it.
                unsafe { libc::getrusage(who, &mut u) };
                (u.ru_utime.tv_sec + u.ru_stime.tv_sec) * 1_000_000
                    + u.ru_utime.tv_usec
                    + u.ru_stime.tv_usec
            })
        };
        let before: i64 = spent().iter().sum();
        let out = f();
        (out, spent().iter().sum::<i64>() - before)
    }

    #[test]
    #[ignore = "a measurement, run by hand"]
    fn the_listeners_own_cost_over_a_few_minutes() {
        // Measured by hand (design/wifi-drops.md, *What it costs*):
        // `HOPSENSE_MEASURE_S=180 cargo test --release -p hopsense-core
        // --lib the_listeners_own_cost -- --ignored --nocapture`. The
        // listener thread's wakeups (voluntary context switches) and CPU
        // over the span, and the notices it kept.
        let Some(secs) = std::env::var("HOPSENSE_MEASURE_S")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
        else {
            return;
        };
        let frames = crate::kicks::shared();
        let l = MlmeListener::start(frames.clone()).expect("the mlme group");
        std::thread::sleep(std::time::Duration::from_millis(200));
        let task = std::fs::read_dir("/proc/self/task")
            .unwrap()
            .flatten()
            .find(|t| {
                std::fs::read_to_string(t.path().join("comm")).is_ok_and(|c| c.trim() == "kicks")
            })
            .expect("the kicks thread")
            .path();
        let read = || {
            let status = std::fs::read_to_string(task.join("status")).unwrap();
            let field = |k: &str| -> u64 {
                status
                    .lines()
                    .find_map(|l| l.strip_prefix(k))
                    .map(|v| v.trim().parse().unwrap())
                    .unwrap()
            };
            let stat = std::fs::read_to_string(task.join("stat")).unwrap();
            let after = &stat[stat.rfind(')').unwrap() + 2..];
            let f: Vec<&str> = after.split(' ').collect();
            let ticks: u64 = f[11].parse::<u64>().unwrap() + f[12].parse::<u64>().unwrap();
            (
                field("voluntary_ctxt_switches:"),
                field("nonvoluntary_ctxt_switches:"),
                ticks,
            )
        };
        let (v0, n0, t0) = read();
        std::thread::sleep(std::time::Duration::from_secs(secs));
        let (v1, n1, t1) = read();
        let taken = frames.lock().unwrap().taken;
        drop(l);
        println!(
            "kicks listener over {secs} s: {} wakeups ({} voluntary, {} involuntary), {} clock ticks of CPU, {taken} notices kept",
            (v1 - v0) + (n1 - n0),
            v1 - v0,
            n1 - n0,
            t1 - t0
        );
    }

    #[test]
    fn the_wifi_notices_are_joined_without_privilege_and_left_at_once() {
        // Where nl80211 is (a machine with a Wi-Fi card): the group is
        // joined as this user, and dropping the listener ends its thread
        // straight away, through the eventfd rather than a timer.
        if wifi_link_iw("wlan0").is_none() && !std::path::Path::new("/sys/class/ieee80211").exists()
        {
            return;
        }
        let frames = crate::kicks::shared();
        let l = MlmeListener::start(frames.clone()).expect("the mlme group, unprivileged");
        std::thread::sleep(std::time::Duration::from_millis(50));
        // The kernel's own table says one of this process's generic
        // netlink sockets (protocol 16) is in a multicast group.
        let ours: std::collections::HashSet<String> = std::fs::read_dir("/proc/self/fd")
            .unwrap()
            .flatten()
            .filter_map(|f| std::fs::read_link(f.path()).ok())
            .filter_map(|l| {
                let l = l.to_string_lossy().to_string();
                Some(l.strip_prefix("socket:[")?.strip_suffix(']')?.to_string())
            })
            .collect();
        let joined = std::fs::read_to_string("/proc/net/netlink")
            .unwrap()
            .lines()
            .skip(1)
            .any(|line| {
                let f: Vec<&str> = line.split_whitespace().collect();
                f.len() >= 10 && f[1] == "16" && f[3] != "00000000" && ours.contains(f[9])
            });
        assert!(joined, "no generic netlink socket of ours is in a group");
        let t = std::time::Instant::now();
        drop(l);
        assert!(
            t.elapsed() < std::time::Duration::from_millis(500),
            "{:?}",
            t.elapsed()
        );
        // Nothing was invented while it listened.
        assert!(frames.lock().unwrap().len() <= crate::kicks::MAX_FRAMES);
    }

    /// Run on a live Linux machine on Wi-Fi: verifies `wifi_link` uses
    /// `nl80211` directly rather than spawning `iw`, and agrees with `iw`.
    #[test]
    fn live_wifi_link_uses_nl80211_when_associated() {
        let Ok(Some(route)) = default_route() else {
            return;
        };
        if route.kind != IfaceKind::Wifi {
            return;
        }
        let Some(info) = wifi_link(&route) else {
            return;
        };
        assert_eq!(
            info.source, "nl80211",
            "expected in-process nl80211 read, got {}",
            info.source
        );
        if let Some(iw) = wifi_link_iw(&route.iface) {
            assert_eq!(info.bssid, iw.bssid, "bssid mismatch against iw");
            assert_eq!(info.freq_mhz, iw.freq_mhz, "freq_mhz mismatch against iw");
            assert_eq!(
                info.width_mhz, iw.width_mhz,
                "width_mhz mismatch against iw"
            );
            assert_eq!(info.phy, iw.phy, "phy mismatch against iw");
            assert!(info.rssi_dbm.is_some(), "missing rssi_dbm");
            if let (Some(a), Some(b)) = (info.rssi_dbm, iw.rssi_dbm) {
                assert!(
                    (a - b).abs() <= 15,
                    "rssi_dbm drifted unexpectedly: nl80211={a}, iw={b}"
                );
            }
            assert_eq!(info.tx_mbps.is_some(), iw.tx_mbps.is_some());
            assert_eq!(info.rx_mbps.is_some(), iw.rx_mbps.is_some());
        }
    }

    #[test]
    fn parses_default_route_and_arp() {
        let table = "Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\t\tMTU\tWindow\tIRTT\n\
                     wlan0\t00000000\t0100A8C0\t0003\t0\t0\t600\t00000000\t0\t0\t0\n\
                     wlan0\t0000A8C0\t00000000\t0001\t0\t0\t600\t00FFFFFF\t0\t0\t0\n\
                     eth0\t00000000\t0101A8C0\t0003\t0\t0\t100\t00000000\t0\t0\t0\n";
        let (iface, gw) = parse_route_table(table, &|_| None).unwrap();
        assert_eq!(iface, "eth0");
        assert_eq!(gw, Some(Ipv4Addr::new(192, 168, 1, 1)));
        let arp = "IP address       HW type     Flags       HW address            Mask     Device\n\
                   192.168.1.1      0x1         0x2         AA:BB:CC:DD:EE:FF     *        eth0\n";
        assert_eq!(
            parse_arp(arp, "192.168.1.1".parse().unwrap()).as_deref(),
            Some("aa:bb:cc:dd:ee:ff")
        );
        assert_eq!(parse_arp(arp, "192.168.1.2".parse().unwrap()), None);
    }

    use crate::vpn::{self, TunnelType};

    const HEADER: &str =
        "Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\t\tMTU\tWindow\tIRTT\n";

    /// The link types of a fake machine: `/sys/class/net/<if>/type`.
    fn links(iface: &str) -> Option<TunnelType> {
        let arphrd = match iface {
            "wlan0" | "eth0" => 1,
            "wg0" | "tun0" | "tailscale0" => vpn::ARPHRD_NONE,
            "ppp0" => vpn::ARPHRD_PPP,
            _ => return None,
        };
        vpn::linux_tunnel(Some(arphrd), iface)
    }

    #[test]
    fn wg_quick_and_a_tailscale_exit_node_leave_the_main_default_alone() {
        // wg-quick (AllowedIPs 0/0) and `tailscale up --exit-node` route the
        // internet through their own policy tables (51820, 52); the main
        // table keeps the router, which is what the local leg probes.
        let main = format!(
            "{HEADER}wlan0\t00000000\t0101A8C0\t0003\t0\t0\t600\t00000000\t0\t0\t0\n\
             wlan0\t0001A8C0\t00000000\t0001\t0\t0\t600\t00FFFFFF\t0\t0\t0\n"
        );
        assert_eq!(
            parse_route_table(&main, &links),
            Some(("wlan0".into(), Some(Ipv4Addr::new(192, 168, 1, 1))))
        );
    }

    #[test]
    fn a_wg0_default_without_a_gateway_is_never_the_router() {
        // wg-quick with `Table = main`, or a hand-made `default dev wg0`: no
        // gateway, a tunnel link. The physical default beside it stays.
        let main = format!(
            "{HEADER}wg0\t00000000\t00000000\t0001\t0\t0\t0\t00000000\t0\t0\t0\n\
             wlan0\t00000000\t0101A8C0\t0003\t0\t0\t600\t00000000\t0\t0\t0\n"
        );
        assert_eq!(
            parse_route_table(&main, &links),
            Some(("wlan0".into(), Some(Ipv4Addr::new(192, 168, 1, 1))))
        );
    }

    #[test]
    fn openvpn_def1_halves_are_not_defaults_and_a_tun_default_is_not_the_router() {
        // redirect-gateway def1: 0/1 and 128/1 via the VPN peer beside the
        // untouched default. The halves are not defaults.
        let def1 = format!(
            "{HEADER}tun0\t00000000\t0100080A\t0003\t0\t0\t0\t00000080\t0\t0\t0\n\
             tun0\t00000080\t0100080A\t0003\t0\t0\t0\t00000080\t0\t0\t0\n\
             wlan0\t00000000\t0101A8C0\t0003\t0\t0\t600\t00000000\t0\t0\t0\n"
        );
        assert_eq!(
            parse_route_table(&def1, &links),
            Some(("wlan0".into(), Some(Ipv4Addr::new(192, 168, 1, 1))))
        );
        // Plain redirect-gateway replaces the default with one via the peer
        // and keeps a host route to its server via the router, exactly as a
        // network namespace printed it on 2026-09-14 (flags 0007, mask
        // FFFFFFFF). The router is the line; the peer is never "the router".
        let replaced = format!(
            "{HEADER}tun0\t00000000\t0100080A\t0003\t0\t0\t0\t00000000\t0\t0\t0\n\
             tun0\t0000080A\t00000000\t0001\t0\t0\t0\t00FFFFFF\t0\t0\t0\n\
             eth0\t0001A8C0\t00000000\t0001\t0\t0\t0\t00FFFFFF\t0\t0\t0\n\
             eth0\t057100CB\t0101A8C0\t0007\t0\t0\t0\tFFFFFFFF\t0\t0\t0\n"
        );
        assert_eq!(
            parse_route_table(&replaced, &links),
            Some(("eth0".into(), Some(Ipv4Addr::new(192, 168, 1, 1))))
        );
        // Without that route, and with the default on a tun device with no
        // gateway (a CLAT, as the namespace printed it), the tun is the line.
        let clat = format!(
            "{HEADER}tun0\t00000000\t00000000\t0001\t0\t0\t0\t00000000\t0\t0\t0\n\
             eth0\t0001A8C0\t00000000\t0001\t0\t0\t0\t00FFFFFF\t0\t0\t0\n"
        );
        assert_eq!(
            parse_route_table(&clat, &links),
            Some(("tun0".into(), None))
        );
    }

    #[test]
    fn a_direct_pppoe_line_is_still_the_router() {
        let pppoe = format!("{HEADER}ppp0\t00000000\t0100000A\t0003\t0\t0\t0\t00000000\t0\t0\t0\n");
        assert_eq!(
            parse_route_table(&pppoe, &links),
            Some(("ppp0".into(), Some(Ipv4Addr::new(10, 0, 0, 1))))
        );
        // pppd and NetworkManager install the line with no gateway at all
        // (`default dev ppp0`): still the line, never a VPN (0.1.15 took no
        // route here, so every minute read as through a VPN, 2026-09-14).
        let bare = format!("{HEADER}ppp0\t00000000\t00000000\t0001\t0\t0\t0\t00000000\t0\t0\t0\n");
        assert_eq!(
            parse_route_table(&bare, &links),
            Some(("ppp0".into(), None))
        );
        // …but a physical default beside it wins (a PPTP/L2TP VPN on ppp0).
        let vpn = format!("{pppoe}wlan0\t00000000\t0101A8C0\t0003\t0\t0\t600\t00000000\t0\t0\t0\n");
        assert_eq!(
            parse_route_table(&vpn, &links).map(|r| r.0),
            Some("wlan0".into())
        );
    }

    /// A kernel answer the way rtnetlink writes one.
    fn answer(seq: u32, rtm_type: u8, attrs: &[(u16, Vec<u8>)]) -> Vec<u8> {
        let mut body = vec![0u8; RTMSG_LEN];
        body[0] = libc::AF_INET as u8;
        body[7] = rtm_type;
        for (ty, data) in attrs {
            let len = 4 + data.len();
            let mut a = vec![0u8; align4(len)];
            a[0..2].copy_from_slice(&(len as u16).to_ne_bytes());
            a[2..4].copy_from_slice(&ty.to_ne_bytes());
            a[4..len].copy_from_slice(data);
            body.extend(a);
        }
        let len = NLMSG_HDRLEN + body.len();
        let mut m = vec![0u8; NLMSG_HDRLEN];
        m[0..4].copy_from_slice(&(len as u32).to_ne_bytes());
        m[4..6].copy_from_slice(&RTM_NEWROUTE.to_ne_bytes());
        m[8..12].copy_from_slice(&seq.to_ne_bytes());
        m.extend(body);
        m
    }

    #[test]
    fn netlink_request_and_answer_round_trip() {
        let req = route_get_request("1.1.1.1".parse().unwrap(), 9);
        assert_eq!(req.len(), 16 + 12 + 8);
        assert_eq!(u16::from_ne_bytes([req[4], req[5]]), RTM_GETROUTE);
        assert_eq!((req[16], req[17]), (libc::AF_INET as u8, 32));
        assert_eq!(&req[28..36], &[8, 0, 1, 0, 1, 1, 1, 1]);

        // `ip route get 1.1.1.1` under wg-quick: dev wg0, no gateway.
        let wg = answer(
            9,
            RTN_UNICAST,
            &[
                (RTA_DST, vec![1, 1, 1, 1]),
                (RTA_OIF, 9u32.to_ne_bytes().to_vec()),
            ],
        );
        assert_eq!(
            parse_route_answer(&wg, 9),
            Some(RouteAnswer {
                oif: 9,
                gateway: None
            })
        );
        // OpenVPN def1: via the peer on tun0.
        let def1 = answer(
            9,
            RTN_UNICAST,
            &[
                (RTA_GATEWAY, vec![10, 8, 0, 1]),
                (RTA_OIF, 5u32.to_ne_bytes().to_vec()),
            ],
        );
        assert_eq!(
            parse_route_answer(&def1, 9),
            Some(RouteAnswer {
                oif: 5,
                gateway: Some("10.8.0.1".parse().unwrap())
            })
        );
        // Negative: another request's answer, an unreachable route, an error.
        assert_eq!(parse_route_answer(&def1, 10), None);
        let unreachable = answer(9, 7, &[(RTA_OIF, 1u32.to_ne_bytes().to_vec())]);
        assert_eq!(parse_route_answer(&unreachable, 9), None);
        let mut err = def1.clone();
        err[4..6].copy_from_slice(&NLMSG_ERROR.to_ne_bytes());
        assert_eq!(parse_route_answer(&err, 9), None);
        assert_eq!(parse_route_answer(&def1[..20], 9), None);
    }

    /// On the machine running the tests, the kernel's answer for an internet
    /// address leaves by the physical default route, and a Tailscale
    /// interface that carries no internet route (the development laptop's
    /// everyday state) is not a VPN. Skipped where there is no default route.
    #[test]
    fn this_machines_internet_route_is_its_default_route() {
        let Ok(Some(route)) = default_route() else {
            return;
        };
        let Some(e) = egress("192.0.2.1".parse().unwrap()) else {
            return;
        };
        if e.tunnel.is_none() {
            assert_eq!(e.iface, route.iface, "{e:?} vs {route:?}");
            assert!(vpn::sight(Some(&route), &[("icmp-anchor", Some(&e))]).is_none());
        }
        if let Some(ts) = egress("100.100.100.100".parse().unwrap()) {
            if ts.iface.starts_with("tailscale") {
                assert_eq!(ts.tunnel, Some(TunnelType::Tailscale), "{ts:?}");
            }
        }
    }
}
