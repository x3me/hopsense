//! macOS backend.
//!
//! The default route comes from the kernel's `NET_RT_DUMP` sysctl (no
//! `route(8)` or `netstat(8)` subprocesses), the gateway's
//! MAC from the kernel's ARP table (`arp -n <gateway>` only when the table
//! cannot be read), the interface kind from `networksetup
//! -listallhardwareports` (cached), and byte counters from the
//! `NET_RT_IFLIST2` sysctl walked by hand — its `if_data64` carries 64-bit
//! counters where `getifaddrs` wraps at 4 GB (surface doc, row 7) — with
//! `netstat -ibn` as the fallback if the walk fails. Every subprocess has a
//! fixed argv, no shell, a two-second deadline and a bounded read, and every
//! function degrades to `None`/`Err` rather than raising into the loop.
//!
//! Linted, built and tested on a Mac by CI's macOS job; the parsers are
//! also unit-tested against recorded output.

use std::io;
use std::net::IpAddr;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use super::{IfaceKind, Route};

const SUBPROCESS_TIMEOUT: Duration = Duration::from_secs(2);
const SUBPROCESS_MAX_BYTES: usize = 256 * 1024;

/// The shared bounded runner (`platform::subprocess`), with this module's
/// deadline and cap.
fn run(argv: &[&str]) -> Option<String> {
    super::subprocess::run_bounded(argv, SUBPROCESS_TIMEOUT, SUBPROCESS_MAX_BYTES)
        .ok()
        .filter(|o| o.success)
        .map(|o| o.stdout)
}

// -------------------------------------------------------------- resolvers

/// A resolver file is a few lines; anything past this is not one.
const RESOLV_CONF_MAX: usize = 64 * 1024;

/// The configured resolvers: `/etc/resolv.conf`, which the system writes
/// from its DNS configuration, and `scutil --dns` (the first resolver
/// block, `super::resolvers::parse_scutil_dns`) when the file names none.
/// Unfiltered; `platform::resolvers` drops what is not worth asking.
pub fn resolvers() -> Vec<IpAddr> {
    let from_file = super::resolvers::read_file_bounded("/etc/resolv.conf", RESOLV_CONF_MAX)
        .map(|text| super::resolvers::parse_resolv_conf(&text))
        .unwrap_or_default();
    if !super::resolvers::usable(from_file.clone()).is_empty() {
        return from_file;
    }
    run(&["scutil", "--dns"])
        .map(|text| super::resolvers::parse_scutil_dns(&text))
        .unwrap_or_default()
}

// ------------------------------------------------------------------ route

/// Parse `route -n get default`: the `gateway:` and `interface:` lines.
#[cfg(test)]
pub fn parse_route_get(text: &str) -> Option<(String, IpAddr)> {
    let mut gateway = None;
    let mut iface = None;
    for line in text.lines() {
        let line = line.trim();
        if let Some(v) = line.strip_prefix("gateway:") {
            gateway = v.trim().parse::<IpAddr>().ok();
        } else if let Some(v) = line.strip_prefix("interface:") {
            let v = v.trim();
            if !v.is_empty() {
                iface = Some(v.to_string());
            }
        }
    }
    Some((iface?, gateway?))
}

/// One of the kernel's tables by `sysctl`, handed to `read` from a buffer the
/// thread keeps, so that reading it is one call: asking the size first walks
/// the table twice. A table that has outgrown the buffer is `ENOMEM`, and the
/// buffer grows until it fits or passes `TABLE_MAX`. `read` must not ask for
/// another table: the buffer is its own until it returns.
fn sysctl_table<T>(mut mib: [libc::c_int; 6], read: impl FnOnce(&[u8]) -> T) -> Option<T> {
    // A test starts where every table has to grow it.
    const TABLE_START: usize = if cfg!(test) { 64 } else { 16 * 1024 };
    const TABLE_MAX: usize = 16 * 1024 * 1024;
    thread_local! {
        static TABLE: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    TABLE.with_borrow_mut(|buf| {
        if buf.is_empty() {
            buf.resize(TABLE_START, 0);
        }
        loop {
            let mut len: libc::size_t = buf.len();
            // SAFETY: `buf` is live and writable for `len` bytes.
            let rc = unsafe {
                libc::sysctl(
                    mib.as_mut_ptr(),
                    6,
                    buf.as_mut_ptr() as *mut libc::c_void,
                    &mut len,
                    std::ptr::null_mut(),
                    0,
                )
            };
            if rc == 0 {
                return Some(read(buf.get(..len)?));
            }
            if io::Error::last_os_error().raw_os_error() != Some(libc::ENOMEM)
                || buf.len() >= TABLE_MAX
            {
                return None;
            }
            buf.resize(buf.len() * 2, 0);
        }
    })
}

/// The IPv4 routing table, `NET_RT_DUMP` (2026-12-05).
fn route_dump<T>(read: impl FnOnce(&[u8]) -> T) -> Option<T> {
    sysctl_table(
        [
            libc::CTL_NET,
            libc::PF_ROUTE,
            0,
            libc::AF_INET,
            libc::NET_RT_DUMP,
            0,
        ],
        read,
    )
}

/// The physical default route: the one the router leg probes.
///
/// Reads the kernel's IPv4 routing table directly through `NET_RT_DUMP`
/// (instead of spawning `route -n get default` and `netstat -rn -f inet`
/// every second on the route follower's thread, 2026-12-05). The primary
/// default is the first unscoped (`!RTF_IFSCOPE`) default route with an IP
/// gateway whose interface is not a tunnel. Under a system VPN or direct
/// PPPoE line where that is absent, [`crate::vpn::line_route`] selects from
/// the same parsed table: the first physical default (scoped or unscoped),
/// else the router under an uncloned host route to the VPN server, else the
/// default's own link.
pub fn default_route() -> io::Result<Option<Route>> {
    RoutePass::new().default_route()
}

/// Previous subprocess implementation (`route(8)` + `netstat(8)`), retained
/// in tests only so live macOS runs assert parity against [`default_route`].
#[cfg(test)]
fn default_route_subprocess() -> io::Result<Option<Route>> {
    let primary = run(&["route", "-n", "get", "default"])
        .as_deref()
        .and_then(parse_route_get)
        .filter(|(iface, _)| !is_tunnel(iface));
    let chosen = match primary {
        Some((iface, gw)) => Some((iface, Some(gw))),
        None => run(&["netstat", "-rn", "-f", "inet"]).and_then(|text| {
            let mut tunnels: Vec<(String, bool)> = Vec::new();
            let routes: Vec<crate::vpn::TableRoute> = bsd_route::parse_netstat_routes(&text)
                .into_iter()
                .enumerate()
                .map(|(order, r)| {
                    let tunnel = match tunnels.iter().find(|(i, _)| *i == r.iface) {
                        Some((_, t)) => *t,
                        None => {
                            let t = is_tunnel(&r.iface);
                            tunnels.push((r.iface.clone(), t));
                            t
                        }
                    };
                    crate::vpn::TableRoute {
                        iface: r.iface,
                        prefix_len: r.prefix_len,
                        gateway: r.gateway,
                        metric: order as u32,
                        tunnel,
                        cloned: r.cloned,
                    }
                })
                .collect();
            crate::vpn::line_route(&routes)
        }),
    };
    let Some((iface, gw)) = chosen else {
        return Ok(None);
    };
    let index = if_index(&iface).unwrap_or(0);
    Ok(Some(Route {
        iface: iface.clone(),
        iface_index: index,
        iface_id: iface.clone(),
        kind: iface_kind(&iface),
        gateway: gw,
    }))
}

fn if_index(name: &str) -> Option<u32> {
    let c = std::ffi::CString::new(name).ok()?;
    // SAFETY: a valid NUL-terminated string.
    let idx = unsafe { libc::if_nametoindex(c.as_ptr()) };
    if idx == 0 { None } else { Some(idx) }
}

// -------------------------------------------------------- per destination

use super::bsd_route;

const _: () = assert!(std::mem::size_of::<libc::rt_msghdr>() == bsd_route::RT_MSGHDR_LEN);
const _: () = assert!(std::mem::offset_of!(libc::rt_msghdr, rtm_index) == bsd_route::RTM_INDEX_AT);
const _: () = assert!(std::mem::offset_of!(libc::rt_msghdr, rtm_flags) == bsd_route::RTM_FLAGS_AT);
const _: () = assert!(std::mem::offset_of!(libc::rt_msghdr, rtm_addrs) == bsd_route::RTM_ADDRS_AT);
const _: () = assert!(std::mem::offset_of!(libc::rt_msghdr, rtm_pid) == bsd_route::RTM_PID_AT);
const _: () = assert!(std::mem::offset_of!(libc::rt_msghdr, rtm_seq) == bsd_route::RTM_SEQ_AT);
const _: () = assert!(std::mem::offset_of!(libc::rt_msghdr, rtm_errno) == bsd_route::RTM_ERRNO_AT);
const _: () = assert!(std::mem::size_of::<libc::sockaddr_dl>() == bsd_route::SOCKADDR_DL_LEN);
const _: () = assert!(std::mem::offset_of!(libc::if_msghdr2, ifm_flags) == bsd_route::IFM_FLAGS_AT);
const _: () = assert!(std::mem::offset_of!(libc::if_data64, ifi_type) == 0);
const _: () = assert!(std::mem::size_of::<libc::if_msghdr2>() == bsd_route::IF_MSGHDR2_LEN);
const _: () = assert!(libc::RTM_GET as u8 == bsd_route::RTM_GET);
const _: () = assert!(libc::RTM_VERSION as u8 == bsd_route::RTM_VERSION);
const _: () = assert!(libc::RTA_IFP == bsd_route::RTA_IFP);
const _: () = assert!(libc::RTA_NETMASK == bsd_route::RTA_NETMASK);
const _: () = assert!(libc::RTF_GATEWAY == bsd_route::RTF_GATEWAY);
const _: () = assert!(libc::RTF_WASCLONED == bsd_route::RTF_WASCLONED);
const _: () = assert!(libc::RTF_IFSCOPE == bsd_route::RTF_IFSCOPE);
const _: () = assert!(libc::AF_LINK as u8 == bsd_route::AF_LINK);
const _: () = assert!(libc::AF_INET6 as u8 == bsd_route::AF_INET6);
const _: () = assert!(libc::IFF_POINTOPOINT == bsd_route::IFF_POINTOPOINT);

enum RouteGetOutcome {
    Answer(bsd_route::RouteAnswer),
    /// The kernel explicitly reported no route for this destination; the
    /// `PF_ROUTE` socket has no unread reply left behind and can be reused.
    NoRoute,
    /// Socket error, timeout, or unexpected state; drop the socket so the
    /// next query opens a clean one.
    SocketError,
}

fn open_route_socket() -> Option<std::os::fd::OwnedFd> {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    // SAFETY: a plain socket call; the descriptor is owned from here on.
    let raw = unsafe { libc::socket(libc::PF_ROUTE, libc::SOCK_RAW, 0) };
    if raw < 0 {
        return None;
    }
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

/// The route to one destination, from the kernel, over an existing `PF_ROUTE`
/// socket: an `RTM_GET`, which an unprivileged process may send. Nothing
/// leaves the machine.
fn route_get_on(fd: std::os::fd::RawFd, dest: IpAddr) -> RouteGetOutcome {
    static SEQ: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(1);
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    // SAFETY: getpid cannot fail.
    let pid = unsafe { libc::getpid() };
    let req = bsd_route::route_get_request(dest, pid, seq);
    // SAFETY: the buffer is live for the call and its length is exact.
    let sent = unsafe { libc::write(fd, req.as_ptr() as *const libc::c_void, req.len()) };
    if sent != req.len() as isize {
        return match io::Error::last_os_error().raw_os_error() {
            Some(libc::ESRCH | libc::ENETUNREACH | libc::EHOSTUNREACH) => RouteGetOutcome::NoRoute,
            _ => RouteGetOutcome::SocketError,
        };
    }
    // Every routing message on the system reaches this socket; ours is the
    // one with our pid and sequence. A bounded number of reads.
    let mut buf = [0u8; 2048];
    for _ in 0..32 {
        // SAFETY: reads at most the buffer's length into it.
        let n = unsafe { libc::read(fd, buf.as_mut_ptr() as *mut libc::c_void, buf.len()) };
        if n <= 0 {
            return RouteGetOutcome::SocketError;
        }
        let got = &buf[..n as usize];
        if let Some(answer) = bsd_route::parse_route_answer(got, pid, seq) {
            return RouteGetOutcome::Answer(answer);
        }
        if bsd_route::is_route_error(got, pid, seq) {
            return RouteGetOutcome::NoRoute;
        }
    }
    RouteGetOutcome::SocketError
}

/// The macOS route follower's reads: a pass shares a single `NET_RT_IFLIST2`
/// dump and a single `PF_ROUTE` socket across `default_route` and every
/// `egress` query in it. Neither is kept for the next: the list would be
/// stale, and every routing message on the system waits on an open socket.
#[derive(Default)]
pub struct RoutePass {
    iflist: Option<Option<Vec<bsd_route::Link>>>,
    rt_sock: Option<std::os::fd::OwnedFd>,
    #[cfg(test)]
    iflist_dumps: usize,
    #[cfg(test)]
    sock_opens: usize,
}

impl RoutePass {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn finish(&mut self) {
        self.iflist = None;
        self.rt_sock = None;
    }

    fn ensure_iflist(&mut self) -> Option<&[bsd_route::Link]> {
        if self.iflist.is_none() {
            self.iflist = Some(iflist2(0, bsd_route::parse_iflist2_links));
            #[cfg(test)]
            {
                self.iflist_dumps += 1;
            }
        }
        self.iflist.as_ref()?.as_deref()
    }

    fn link_of(&mut self, index: u32) -> Option<&bsd_route::Link> {
        let idx = u16::try_from(index).ok()?;
        self.ensure_iflist()?.iter().find(|l| l.index == idx)
    }

    fn route_get(&mut self, dest: IpAddr) -> Option<bsd_route::RouteAnswer> {
        use std::os::fd::AsRawFd;
        if self.rt_sock.is_none() {
            self.rt_sock = open_route_socket();
            #[cfg(test)]
            if self.rt_sock.is_some() {
                self.sock_opens += 1;
            }
        }
        let fd = self.rt_sock.as_ref()?.as_raw_fd();
        match route_get_on(fd, dest) {
            RouteGetOutcome::Answer(a) => Some(a),
            RouteGetOutcome::NoRoute => None,
            RouteGetOutcome::SocketError => {
                self.rt_sock = None;
                None
            }
        }
    }

    pub fn default_route(&mut self) -> io::Result<Option<Route>> {
        let Some(dump) = route_dump(bsd_route::parse_route_dump) else {
            return Ok(None);
        };
        let chosen = bsd_route::choose_default_route(&dump, |idx| {
            let link = self.link_of(idx);
            let name = link.and_then(|l| l.name.clone()).or_else(|| if_name(idx))?;
            let tunnel =
                crate::vpn::macos_tunnel(link.map(|l| l.ty), link.is_some_and(|l| l.p2p), &name)
                    .is_some();
            Some((name, tunnel))
        });
        let Some((iface, gw)) = chosen else {
            return Ok(None);
        };
        let links = self.ensure_iflist();
        let index = links
            .and_then(|l| l.iter().find(|l| l.name.as_ref() == Some(&iface)))
            .map(|l| l.index.into())
            .or_else(|| if_index(&iface))
            .unwrap_or(0);
        let sig = links.map(bsd_route::hardware_signature);
        Ok(Some(Route {
            iface: iface.clone(),
            iface_index: index,
            // The BSD name is the stable identifier the platform gives a
            // developer build; the SystemConfiguration service id comes later.
            iface_id: iface.clone(),
            kind: iface_kind_with_sig(&iface, index, sig.as_deref()),
            gateway: gw,
        }))
    }

    pub fn egress(&mut self, dest: IpAddr) -> Option<crate::vpn::Egress> {
        let answer = self.route_get(dest)?;
        let link = self.link_of(answer.index);
        let name = answer
            .name
            .or_else(|| link.and_then(|l| l.name.clone()))
            .or_else(|| if_name(answer.index))?;
        // The dump's type, or the route answer's own `sdl_type` when the dump
        // could not be read; point-to-point only comes from the dump.
        let ifi_type = link.map(|l| l.ty).or(answer.sdl_type);
        Some(crate::vpn::Egress {
            tunnel: crate::vpn::macos_tunnel(ifi_type, link.is_some_and(|l| l.p2p), &name),
            iface: name,
            index: answer.index,
            gateway: answer.gateway,
        })
    }
}

/// `NET_RT_IFLIST2`: every interface with its counters, or one by its index.
fn iflist2<T>(index: u16, read: impl FnOnce(&[u8]) -> T) -> Option<T> {
    sysctl_table(
        [
            libc::CTL_NET,
            libc::PF_ROUTE,
            0,
            0,
            libc::NET_RT_IFLIST2,
            index.into(),
        ],
        read,
    )
}

/// `NET_RT_IFLIST2`, read for interface `index`: its `ifi_type` and whether
/// it is point-to-point.
#[cfg(test)]
fn link_of(index: u32) -> Option<(u8, bool)> {
    iflist2(0, |b| bsd_route::parse_iflist2_link(b, index as u16))?
}

/// Whether a named interface is a tunnel by its link type.
#[cfg(test)]
fn is_tunnel(name: &str) -> bool {
    let link = if_index(name).and_then(link_of);
    crate::vpn::macos_tunnel(link.map(|l| l.0), link.is_some_and(|l| l.1), name).is_some()
}

pub fn egress(dest: IpAddr) -> Option<crate::vpn::Egress> {
    RoutePass::new().egress(dest)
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

// ------------------------------------------------------------- neighbour

/// Parse `arp -n <ip>`: `? (192.168.1.1) at a4:b1:c1:d2:e3:f4 on en0 …`.
/// `(incomplete)` is `None`, never a made-up address.
pub fn parse_arp(text: &str, ip: IpAddr) -> Option<String> {
    let want = format!("({ip})");
    for line in text.lines() {
        if !line.contains(&want) {
            continue;
        }
        let mut words = line.split_whitespace();
        while let Some(w) = words.next() {
            if w == "at" {
                let mac = words.next()?.to_ascii_lowercase();
                if mac.starts_with('(') || mac.split(':').count() != 6 {
                    return None;
                }
                // macOS prints octets without zero padding (`a:b:c:d:e:f`).
                let padded: Vec<String> = mac.split(':').map(|o| format!("{:0>2}", o)).collect();
                return Some(padded.join(":"));
            }
        }
    }
    None
}

/// The gateway's hardware address from the kernel's ARP table, read the way
/// `arp -a` reads it (`NET_RT_FLAGS` with `RTF_LLINFO`) rather than by
/// running `arp -n`: the loop asks every tick, and a process a tick cost
/// about a millisecond of CPU each on a Mac Studio (2026-10-14). `arp` is
/// still the answer when the table cannot be read at all.
pub fn neighbour_mac(gw: IpAddr, route: &Route) -> Option<String> {
    let IpAddr::V4(v4) = gw else {
        return None; // `arp` knows only IPv4 neighbours
    };
    match arp_dump(|b| bsd_route::parse_arp_dump(b, v4, route.iface_index)) {
        Some(mac) => mac,
        None => {
            let text = run(&["arp", "-n", &gw.to_string()])?;
            parse_arp(&text, gw)
        }
    }
}

const _: () = assert!(libc::RTF_LLINFO == bsd_route::RTF_LLINFO);

/// The IPv4 routes carrying a link-layer address: the ARP table.
fn arp_dump<T>(read: impl FnOnce(&[u8]) -> T) -> Option<T> {
    sysctl_table(
        [
            libc::CTL_NET,
            libc::PF_ROUTE,
            0,
            libc::AF_INET,
            libc::NET_RT_FLAGS,
            libc::RTF_LLINFO,
        ],
        read,
    )
}

// ------------------------------------------------------------- interface

/// Parse `networksetup -listallhardwareports` into device → kind.
pub fn parse_hardware_ports(text: &str) -> Vec<(String, IfaceKind)> {
    let mut out = Vec::new();
    let mut port: Option<String> = None;
    for line in text.lines() {
        let line = line.trim();
        if let Some(p) = line.strip_prefix("Hardware Port:") {
            port = Some(p.trim().to_string());
        } else if let Some(d) = line.strip_prefix("Device:") {
            if let Some(p) = port.take() {
                let lower = p.to_ascii_lowercase();
                let kind = if lower.contains("wi-fi")
                    || lower.contains("airport")
                    || lower.contains("wifi")
                {
                    IfaceKind::Wifi
                } else if lower.contains("ethernet") || lower.contains("lan") {
                    IfaceKind::Ethernet
                } else {
                    IfaceKind::Other
                };
                out.push((d.trim().to_string(), kind));
            }
        }
    }
    out
}

static PORTS: Mutex<Option<bsd_route::PortsCache>> = Mutex::new(None);

#[cfg(test)]
fn iface_kind(name: &str) -> IfaceKind {
    iface_kind_with_sig(name, 0, None)
}

fn iface_kind_with_sig(name: &str, index: u32, sig: Option<&[(u16, u8)]>) -> IfaceKind {
    let mut guard = match PORTS.lock() {
        Ok(g) => g,
        Err(poisoned) => poisoned.into_inner(),
    };
    let cache = guard.get_or_insert_with(bsd_route::PortsCache::default);
    cache.lookup(name, index, sig, Instant::now(), || {
        run(&["networksetup", "-listallhardwareports"]).map(|text| parse_hardware_ports(&text))
    })
}

// -------------------------------------------------------------- counters

/// `NET_RT_IFLIST2`: walk the routing socket dump for the `RTM_IFINFO2`
/// message of interface `index` and read `if_data64.ifi_ibytes/obytes`.
/// The offsets come from libc's own `if_msghdr2` / `if_data64` layouts, so
/// the darwin type-check verifies them; the expected values (32, 64, 72
/// per `<net/if_var.h>`) are asserted at compile time as a second opinion.
const IFM_MSGLEN: usize = std::mem::offset_of!(libc::if_msghdr2, ifm_msglen);
const IFM_TYPE: usize = std::mem::offset_of!(libc::if_msghdr2, ifm_type);
const IFM_INDEX: usize = std::mem::offset_of!(libc::if_msghdr2, ifm_index);
const IFM_DATA: usize = std::mem::offset_of!(libc::if_msghdr2, ifm_data);
const IBYTES: usize = IFM_DATA + std::mem::offset_of!(libc::if_data64, ifi_ibytes);
const OBYTES: usize = IFM_DATA + std::mem::offset_of!(libc::if_data64, ifi_obytes);
const IPACKETS: usize = IFM_DATA + std::mem::offset_of!(libc::if_data64, ifi_ipackets);
const OPACKETS: usize = IFM_DATA + std::mem::offset_of!(libc::if_data64, ifi_opackets);
const _: () = assert!(IFM_MSGLEN == 0 && IFM_TYPE == 3 && IFM_INDEX == 12 && IFM_DATA == 32);
const _: () = assert!(IBYTES == 32 + 64 && OBYTES == 32 + 72);
const _: () = assert!(IPACKETS == 32 + 24 && OPACKETS == 32 + 40);

pub fn parse_iflist2(buf: &[u8], index: u16) -> Option<super::Counters> {
    let rtm_ifinfo2 = libc::RTM_IFINFO2 as u8;
    let mut off = 0usize;
    while off + 16 <= buf.len() {
        let len = u16::from_ne_bytes([buf[off + IFM_MSGLEN], buf[off + IFM_MSGLEN + 1]]) as usize;
        if len < 16 || off + len > buf.len() {
            return None;
        }
        let ty = buf[off + IFM_TYPE];
        let idx = u16::from_ne_bytes([buf[off + IFM_INDEX], buf[off + IFM_INDEX + 1]]);
        if ty == rtm_ifinfo2 && idx == index && len >= OBYTES + 8 {
            let rd =
                |at: usize| u64::from_ne_bytes(buf[off + at..off + at + 8].try_into().unwrap());
            return Some(super::Counters {
                rx_bytes: rd(IBYTES),
                tx_bytes: rd(OBYTES),
                rx_packets: rd(IPACKETS),
                tx_packets: rd(OPACKETS),
            });
        }
        off += len;
    }
    None
}

fn counters_sysctl(index: u32) -> Option<super::Counters> {
    // One interface asked for, not every one on the host (2026-12-05).
    let idx = u16::try_from(index).ok().filter(|&i| i != 0)?;
    iflist2(idx, |b| parse_iflist2(b, idx))?
}

/// Parse `netstat -ibn`: the `<Link#N>` row of the interface. Columns are
/// `Name Mtu Network Address Ipkts Ierrs Ibytes Opkts Oerrs Obytes Coll`,
/// so packets are the 5th and 8th and bytes the 7th and 10th.
pub fn parse_netstat_ibn(text: &str, iface: &str) -> Option<super::Counters> {
    for line in text.lines().skip(1) {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() >= 10 && cols[0] == iface && cols[2].starts_with("<Link#") {
            return Some(super::Counters {
                rx_packets: cols[4].parse().ok()?,
                rx_bytes: cols[6].parse().ok()?,
                tx_packets: cols[7].parse().ok()?,
                tx_bytes: cols[9].parse().ok()?,
            });
        }
    }
    None
}

pub fn counters(route: &Route) -> Option<super::Counters> {
    if route.iface_index != 0 {
        if let Some(c) = counters_sysctl(route.iface_index) {
            return Some(c);
        }
    }
    let text = run(&["netstat", "-ibn"])?;
    parse_netstat_ibn(&text, &route.iface)
}

/// Scans and the access point's load report sit behind the Location
/// permission on macOS; the agent does not ask for it.
pub fn air_report(
    _route: &Route,
    _own: Option<&crate::wifi::LinkInfo>,
) -> Option<crate::wifi::AirReport> {
    None
}

/// CoreWLAN, through `platform::macos_wifi`: RSSI, the noise floor, the
/// transmit rate, the PHY mode and the channel's band and width, none of
/// which needs Location authorization (empirical check 1). The network's
/// name and the access point's address are never read.
pub fn wifi_link(_route: &Route) -> Option<crate::wifi::LinkInfo> {
    super::macos_wifi::wifi_link()
}

pub fn metered(_route: &Route) -> Option<bool> {
    // Network.framework's public path monitor: expensive (cellular, a
    // Personal Hotspot) or constrained (Low Data Mode). An earlier comment
    // here said this needed private API; it does not (2026-09-13). It
    // describes the system's current
    // path, which is the default route this agent measures.
    super::macos_path::metered()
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
    run(&["sw_vers", "-productVersion"])
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_route_get() {
        let text = "   route to: default\ndestination: default\n       mask: default\n    gateway: 192.168.1.1\n  interface: en0\n      flags: <UP,GATEWAY,DONE,STATIC,PRCLONING,GLOBAL>\n recvpipe  sendpipe  ssthresh  rtt,msec    rttvar  hopcount      mtu     expire\n       0         0         0         0         0         0      1500         0\n";
        let (iface, gw) = parse_route_get(text).unwrap();
        assert_eq!(iface, "en0");
        assert_eq!(gw, "192.168.1.1".parse::<IpAddr>().unwrap());
        assert_eq!(
            parse_route_get("route: writing to routing socket: not in table\n"),
            None
        );
        // A link-local default (no gateway line) is not a gateway.
        assert_eq!(parse_route_get("  interface: en0\n"), None);
    }

    /// On a Mac with a network, the kernel's table gives the gateway the
    /// address `arp -n` prints. Nothing to compare without a default route
    /// or a resolved entry.
    #[test]
    fn the_kernels_arp_table_agrees_with_arp() {
        let Some(route) = default_route().ok().flatten() else {
            return;
        };
        let Some(gw) = route.gateway else {
            return;
        };
        let Some(printed) = run(&["arp", "-n", &gw.to_string()]).and_then(|t| parse_arp(&t, gw))
        else {
            return;
        };
        let IpAddr::V4(v4) = gw else {
            return;
        };
        let mac = arp_dump(|b| bsd_route::parse_arp_dump(b, v4, route.iface_index));
        assert_eq!(mac.expect("the ARP table reads"), Some(printed));
    }

    #[test]
    fn parses_arp_complete_and_incomplete() {
        let ip: IpAddr = "192.168.1.1".parse().unwrap();
        let ok = "? (192.168.1.1) at a4:b1:c1:d2:e3:f4 on en0 ifscope [ethernet]\n";
        assert_eq!(parse_arp(ok, ip).as_deref(), Some("a4:b1:c1:d2:e3:f4"));
        let short = "? (192.168.1.1) at a:b:c:d:e:f on en0 ifscope [ethernet]\n";
        assert_eq!(parse_arp(short, ip).as_deref(), Some("0a:0b:0c:0d:0e:0f"));
        let incomplete = "? (192.168.1.1) at (incomplete) on en0 ifscope [ethernet]\n";
        assert_eq!(parse_arp(incomplete, ip), None);
        let other = "? (192.168.1.2) at a4:b1:c1:d2:e3:f4 on en0 ifscope [ethernet]\n";
        assert_eq!(parse_arp(other, ip), None);
    }

    #[test]
    fn parses_hardware_ports() {
        let text = "\nHardware Port: Wi-Fi\nDevice: en0\nEthernet Address: a4:b1:c1:d2:e3:f4\n\nHardware Port: Thunderbolt Ethernet Slot 0\nDevice: en5\nEthernet Address: 00:11:22:33:44:55\n\nHardware Port: Thunderbolt Bridge\nDevice: bridge0\nEthernet Address: 66:77:88:99:aa:bb\n\nVLAN Configurations\n===================\n";
        let ports = parse_hardware_ports(text);
        assert_eq!(ports.len(), 3);
        assert_eq!(ports[0], ("en0".to_string(), IfaceKind::Wifi));
        assert_eq!(ports[1], ("en5".to_string(), IfaceKind::Ethernet));
        assert_eq!(ports[2], ("bridge0".to_string(), IfaceKind::Other));
    }

    #[test]
    fn parses_netstat_ibn() {
        let text = "Name       Mtu   Network       Address            Ipkts Ierrs     Ibytes    Opkts Oerrs     Obytes  Coll\n\
                    lo0        16384 <Link#1>                          1000     0     123456     1000     0     123456     0\n\
                    en0        1500  <Link#12>    a4:b1:c1:d2:e3:f4   12345     0   98765432     4321     0   12345678     0\n\
                    en0        1500  192.168.1     192.168.1.20        12345     -   98765432     4321     -   12345678     -\n";
        assert_eq!(
            parse_netstat_ibn(text, "en0"),
            Some(super::super::Counters {
                rx_bytes: 98765432,
                tx_bytes: 12345678,
                rx_packets: 12345,
                tx_packets: 4321,
            })
        );
        assert_eq!(parse_netstat_ibn(text, "en9"), None);
    }

    #[test]
    fn parses_iflist2_messages() {
        // Two messages: an RTM_IFINFO2 for index 3 then one for index 12.
        // The offsets are the ones the parser derives from if_data64 and
        // asserts at compile time: ipackets 32+24, opackets 32+40,
        // ibytes 32+64, obytes 32+72.
        fn msg(index: u16, c: super::super::Counters) -> Vec<u8> {
            let len = 32 + 80 + 20; // header + if_data64 (through obytes) + a sockaddr_dl
            let mut m = vec![0u8; len];
            m[0..2].copy_from_slice(&(len as u16).to_ne_bytes());
            m[2] = 5; // RTM_VERSION
            m[3] = 0x12;
            m[12..14].copy_from_slice(&index.to_ne_bytes());
            m[56..64].copy_from_slice(&c.rx_packets.to_ne_bytes());
            m[72..80].copy_from_slice(&c.tx_packets.to_ne_bytes());
            m[96..104].copy_from_slice(&c.rx_bytes.to_ne_bytes());
            m[104..112].copy_from_slice(&c.tx_bytes.to_ne_bytes());
            m
        }
        let small = super::super::Counters {
            rx_bytes: 1,
            tx_bytes: 2,
            rx_packets: 3,
            tx_packets: 4,
        };
        let big = super::super::Counters {
            rx_bytes: 5_000_000_000,
            tx_bytes: 7_000_000_000,
            rx_packets: 9_000_000_000,
            tx_packets: 11_000_000_000,
        };
        let mut buf = msg(3, small);
        buf.extend(msg(12, big));
        assert_eq!(parse_iflist2(&buf, 12), Some(big));
        assert_eq!(parse_iflist2(&buf, 3), Some(small));
        assert_eq!(parse_iflist2(&buf, 9), None);
        assert_eq!(
            parse_iflist2(&buf[..40], 3),
            None,
            "a truncated dump answers nothing"
        );
    }

    #[test]
    fn the_kernels_route_table_agrees_with_route_and_netstat() {
        let old = default_route_subprocess().expect("subprocess route read");
        let new = default_route().expect("sysctl route read");
        assert_eq!(
            new, old,
            "sysctl default_route disagrees with route/netstat"
        );
    }

    #[test]
    fn default_route_stays_in_process_without_forking() {
        // Warm the hardware-ports cache once.
        let _ = default_route().unwrap();
        let started = Instant::now();
        for _ in 0..50 {
            let _ = default_route().unwrap();
        }
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_millis(50),
            "50 default_route() calls took {elapsed:?} (expected in-process sysctl, not subprocesses)"
        );
    }

    #[test]
    fn single_interface_counters_match_full_iflist2_dump() {
        assert_eq!(counters_sysctl(0), None);
        let Some(route) = default_route().expect("default_route") else {
            return;
        };
        let idx = u16::try_from(route.iface_index).expect("route iface_index fits u16");
        assert_eq!(counters_sysctl(route.iface_index + 65_536), None);
        let before = iflist2(0, |b| parse_iflist2(b, idx))
            .flatten()
            .expect("before");
        let single = counters_sysctl(route.iface_index).expect("single interface counters");
        let after = iflist2(0, |b| parse_iflist2(b, idx))
            .flatten()
            .expect("after");
        assert!(before.rx_bytes <= single.rx_bytes && single.rx_bytes <= after.rx_bytes);
        assert!(before.tx_bytes <= single.tx_bytes && single.tx_bytes <= after.tx_bytes);
        assert!(before.rx_packets <= single.rx_packets && single.rx_packets <= after.rx_packets);
        assert!(before.tx_packets <= single.tx_packets && single.tx_packets <= after.tx_packets);
    }

    #[test]
    fn the_interface_list_names_every_interface_as_if_indextoname_does() {
        let links = iflist2(0, bsd_route::parse_iflist2_links).expect("interface list");
        assert!(!links.is_empty());
        for l in &links {
            assert_eq!(l.name, if_name(l.index.into()), "interface {}", l.index);
        }
    }

    #[test]
    fn a_table_larger_than_the_kept_buffer_is_read_whole() {
        let messages = |b: &[u8]| {
            let (mut off, mut n) = (0, 0);
            while off + 2 <= b.len() {
                let len = usize::from(u16::from_ne_bytes([b[off], b[off + 1]]));
                assert!(len > 0 && off + len <= b.len(), "a message cut short");
                (off, n) = (off + len, n + 1);
            }
            n
        };
        assert!(route_dump(messages).expect("route table") > 0);
        assert!(iflist2(0, messages).expect("interface list") > 0);
        // Not a table: none, rather than a loop.
        assert_eq!(
            sysctl_table([libc::CTL_NET, -1, 0, 0, 0, 0], <[u8]>::len),
            None
        );
    }

    #[test]
    fn route_pass_shares_iflist2_and_route_socket_and_matches_standalone() {
        let targets: Vec<IpAddr> = [
            "1.1.1.1",
            "1.0.0.1",
            "8.8.8.8",
            "192.0.2.1",
            "198.51.100.1",
            "203.0.113.1",
        ]
        .iter()
        .map(|s| s.parse().unwrap())
        .collect();
        let mut pass = RoutePass::new();
        let route = pass.default_route().expect("default_route");
        let standalone_route = default_route().expect("standalone default_route");
        assert_eq!(route, standalone_route);

        let mut all_egress_some = true;
        if let Some(gw) = route.as_ref().and_then(|r| r.gateway) {
            let got = pass.egress(gw);
            all_egress_some &= got.is_some();
            assert_eq!(got, egress(gw));
        }
        for &ip in &targets {
            let got = pass.egress(ip);
            all_egress_some &= got.is_some();
            assert_eq!(got, egress(ip), "egress mismatch for {ip}");
        }
        if route.is_some() {
            assert_eq!(
                pass.iflist_dumps, 1,
                "route pass must dump NET_RT_IFLIST2 at most once"
            );
            assert!(
                pass.sock_opens <= 2,
                "route pass must reuse its PF_ROUTE socket (opened {} times)",
                pass.sock_opens
            );
            if all_egress_some {
                assert_eq!(
                    pass.sock_opens, 1,
                    "route pass must open one PF_ROUTE socket when every lookup answers"
                );
                // Held to the end of the pass and no longer: between two it
                // would collect every routing message nobody reads.
                assert!(pass.rt_sock.is_some());
            }
        }
        pass.finish();
        assert!(pass.rt_sock.is_none() && pass.iflist.is_none());
    }
}
