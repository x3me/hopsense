//! Windows backend: `GetBestRoute2` for the route, `GetIpNetEntry2` for the
//! gateway's hardware address, `GetIfEntry2` for 64-bit counters (and
//! `GetIfTable2` when mapping an interface index to its GUID and type). All
//! documented as callable by a standard user.
//!
//! Written against the `windows` 0.61 bindings of the documented APIs:
//! <https://learn.microsoft.com/windows/win32/api/netioapi/>. Linted
//! through the windows-gnu cross build, and built and tested on a real
//! Windows by CI's windows-msvc job.

use std::fmt::Write as _;
use std::io;
use std::net::{IpAddr, Ipv4Addr};

use windows::Win32::Foundation::{ERROR_BUFFER_OVERFLOW, NO_ERROR};
use windows::Win32::NetworkManagement::IpHelper::{
    FreeMibTable, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_FRIENDLY_NAME, GAA_FLAG_SKIP_MULTICAST,
    GAA_FLAG_SKIP_UNICAST, GetAdaptersAddresses, GetBestRoute2, GetIfEntry2, GetIfTable2,
    GetIpForwardTable2, GetIpInterfaceEntry, GetIpNetEntry2, IF_TYPE_ETHERNET_CSMACD,
    IF_TYPE_IEEE80211, IP_ADAPTER_ADDRESSES_LH, MIB_IF_ROW2, MIB_IF_TABLE2, MIB_IPFORWARD_ROW2,
    MIB_IPFORWARD_TABLE2, MIB_IPINTERFACE_ROW, MIB_IPNET_ROW2,
};
use windows::Win32::Networking::WinSock::{
    AF_INET, AF_INET6, AF_UNSPEC, IN6_ADDR, IN6_ADDR_0, SOCKADDR, SOCKADDR_IN, SOCKADDR_IN6,
    SOCKADDR_INET,
};

use super::{IfaceKind, Route};

fn sockaddr_v4(ip: Ipv4Addr) -> SOCKADDR_INET {
    let mut sa = SOCKADDR_INET::default();
    sa.Ipv4 = SOCKADDR_IN {
        sin_family: AF_INET,
        sin_port: 0,
        sin_addr: windows::Win32::Networking::WinSock::IN_ADDR {
            S_un: windows::Win32::Networking::WinSock::IN_ADDR_0 {
                S_addr: u32::from_ne_bytes(ip.octets()),
            },
        },
        sin_zero: [0; 8],
    };
    sa
}

fn sockaddr_v6(ip: std::net::Ipv6Addr) -> SOCKADDR_INET {
    let mut sa = SOCKADDR_INET::default();
    sa.Ipv6 = SOCKADDR_IN6 {
        sin6_family: AF_INET6,
        sin6_addr: IN6_ADDR {
            u: IN6_ADDR_0 { Byte: ip.octets() },
        },
        ..Default::default()
    };
    sa
}

fn inet_to_ip(sa: &SOCKADDR_INET) -> Option<IpAddr> {
    // SAFETY: reading the discriminant of the union.
    unsafe {
        if sa.si_family == AF_INET {
            let raw = sa.Ipv4.sin_addr.S_un.S_addr;
            Some(IpAddr::V4(Ipv4Addr::from(raw.to_ne_bytes())))
        } else if sa.si_family == AF_INET6 {
            Some(IpAddr::V6(std::net::Ipv6Addr::from(
                sa.Ipv6.sin6_addr.u.Byte,
            )))
        } else {
            None
        }
    }
}

/// The best route to `dest` (`GetBestRoute2`): its interface and next hop.
fn best_route(dest: IpAddr) -> Option<(u32, Option<IpAddr>)> {
    let dest = match dest {
        IpAddr::V4(v4) => sockaddr_v4(v4),
        IpAddr::V6(v6) => sockaddr_v6(v6),
    };
    let mut row = MIB_IPFORWARD_ROW2::default();
    let mut src = SOCKADDR_INET::default();
    // SAFETY: out-pointers are to live locals.
    let rc = unsafe { GetBestRoute2(None, 0, None, &dest, 0, &mut row, &mut src) };
    if rc.0 != 0 {
        return None;
    }
    let gateway = inet_to_ip(&row.NextHop).filter(|ip| !ip.is_unspecified());
    Some((row.InterfaceIndex, gateway))
}

/// `MIB_IF_ROW2` for one interface (`GetIfEntry2`): its `Type`, alias and
/// description, which decide whether it is a tunnel.
fn if_entry(index: u32) -> Option<(u32, String, String)> {
    let mut row = MIB_IF_ROW2 {
        InterfaceIndex: index,
        ..Default::default()
    };
    // SAFETY: the row is a live local with its index set, as documented.
    if unsafe { GetIfEntry2(&mut row) }.0 != 0 {
        return None;
    }
    let text = |w: &[u16]| {
        String::from_utf16_lossy(w)
            .trim_end_matches('\0')
            .to_string()
    };
    Some((row.Type, text(&row.Alias), text(&row.Description)))
}

fn tunnel_of(index: u32) -> Option<crate::vpn::TunnelType> {
    match if_entry(index) {
        Some((ty, alias, description)) => {
            crate::vpn::windows_tunnel(Some(ty), &alias, &description)
        }
        None => None,
    }
}

fn route_on(index: u32, gateway: Option<IpAddr>) -> Route {
    let (iface, iface_id, kind) =
        if_row(index).unwrap_or_else(|| (index.to_string(), index.to_string(), IfaceKind::Other));
    Route {
        iface,
        iface_index: index,
        iface_id,
        kind,
        gateway,
    }
}

/// The physical default route. `GetBestRoute2` towards an internet address
/// answers with the tunnel under a full-tunnel VPN (WireGuard's and
/// Tailscale's `0/0` or OpenVPN's `0/1` and `128/1` on the adapter), so when
/// that answer is a tunnel the IPv4 forwarding table (`GetIpForwardTable2`)
/// is read, its defaults and host routes ranked by route plus interface
/// metric (the order Windows itself ranks them in), and the line is the one
/// [`crate::vpn::line_route`] decides: the physical default, else the router
/// under a VPN's route to its server, else the default's own adapter (a PC
/// dialling PPPoE, 2026-09-14).
pub fn default_route() -> io::Result<Option<Route>> {
    let Some((index, gateway)) = best_route(IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1))) else {
        return Ok(None); // no route: an outage, not an error
    };
    if tunnel_of(index).is_none() {
        return Ok(Some(route_on(index, gateway)));
    }
    // A table that cannot be read decides nothing: the answer Windows gave
    // stands as the line, as step 3 of the rule would take it.
    let Some((line, gw)) = forward_table().and_then(|routes| crate::vpn::line_route(&routes))
    else {
        return Ok(Some(route_on(index, gateway)));
    };
    let line: u32 = line.parse().unwrap_or(index);
    Ok(Some(route_on(line, gw)))
}

/// The DNS servers of the interface the default route uses: the adapter
/// `GetBestRoute2` towards an internet address names (under a full-tunnel
/// VPN that is the tunnel, whose servers are the ones the system asks),
/// then its `FirstDnsServerAddress` list from `GetAdaptersAddresses`, in
/// the order Windows lists them. Unfiltered; `platform::resolvers` drops
/// what is not worth asking. Documented as callable by a standard user.
pub fn resolvers() -> Vec<IpAddr> {
    let Some((index, _)) = best_route(IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1))) else {
        return Vec::new();
    };
    adapter_dns_servers(index)
}

/// One `SOCKET_ADDRESS` as an address, by its family; `None` for a null or
/// short one.
fn socket_address_ip(sa: *const SOCKADDR, len: i32) -> Option<IpAddr> {
    if sa.is_null() || len < 0 {
        return None;
    }
    let len = len as usize;
    if len < std::mem::size_of::<SOCKADDR>() {
        return None;
    }
    // SAFETY: the list the API filled points at least at a SOCKADDR header
    // of `len` bytes; the family says which larger structure it is, and the
    // length is checked against that structure before it is read.
    unsafe {
        let family = (*sa).sa_family;
        if family == AF_INET && len >= std::mem::size_of::<SOCKADDR_IN>() {
            let v4 = &*(sa as *const SOCKADDR_IN);
            let raw = v4.sin_addr.S_un.S_addr;
            Some(IpAddr::V4(Ipv4Addr::from(raw.to_ne_bytes())))
        } else if family == AF_INET6 && len >= std::mem::size_of::<SOCKADDR_IN6>() {
            let v6 = &*(sa as *const SOCKADDR_IN6);
            Some(IpAddr::V6(std::net::Ipv6Addr::from(v6.sin6_addr.u.Byte)))
        } else {
            None
        }
    }
}

/// `GetAdaptersAddresses` for every family, unicast, anycast, multicast
/// and friendly names skipped, and the DNS server list of the adapter
/// whose IPv4 or IPv6 interface index is `index`. The buffer is sized by
/// the call itself and grown once if the table changed in between.
fn adapter_dns_servers(index: u32) -> Vec<IpAddr> {
    let flags = GAA_FLAG_SKIP_UNICAST
        | GAA_FLAG_SKIP_ANYCAST
        | GAA_FLAG_SKIP_MULTICAST
        | GAA_FLAG_SKIP_FRIENDLY_NAME;
    let mut size: u32 = 16 * 1024;
    for _ in 0..3 {
        // `u64` cells so the list's nodes are 8-byte aligned.
        let mut buf: Vec<u64> = vec![0; (size as usize).div_ceil(8)];
        let head = buf.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH;
        // SAFETY: `buf` is `size` bytes, aligned, and outlives the walk
        // below; the API writes the list into it and the count into `size`.
        let rc =
            unsafe { GetAdaptersAddresses(AF_UNSPEC.0 as u32, flags, None, Some(head), &mut size) };
        if rc == ERROR_BUFFER_OVERFLOW.0 {
            continue;
        }
        if rc != NO_ERROR.0 {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut adapter = head;
        while !adapter.is_null() {
            // SAFETY: a node of the list the call just wrote inside `buf`.
            let a = unsafe { &*adapter };
            // SAFETY: the union's `Anonymous` view is the documented one.
            let if_index = unsafe { a.Anonymous1.Anonymous.IfIndex };
            if if_index == index || a.Ipv6IfIndex == index {
                let mut dns = a.FirstDnsServerAddress;
                while !dns.is_null() {
                    // SAFETY: a node of the adapter's own list, inside `buf`.
                    let d = unsafe { &*dns };
                    if let Some(ip) =
                        socket_address_ip(d.Address.lpSockaddr, d.Address.iSockaddrLength)
                    {
                        out.push(ip);
                    }
                    dns = d.Next;
                }
                break;
            }
            adapter = a.Next;
        }
        return out;
    }
    Vec::new()
}

fn interface_metric(index: u32) -> u32 {
    let mut row = MIB_IPINTERFACE_ROW {
        Family: AF_INET,
        InterfaceIndex: index,
        ..Default::default()
    };
    // SAFETY: the row is a live local with its family and index set.
    if unsafe { GetIpInterfaceEntry(&mut row) }.0 != 0 {
        return u32::MAX / 2;
    }
    row.Metric
}

/// The IPv4 forwarding table's defaults and host routes for
/// [`crate::vpn::line_route`], each interface named by its index. A host
/// route with no next hop (an adapter's own address, the broadcast route)
/// has no gateway and is never an underlay.
fn forward_table() -> Option<Vec<crate::vpn::TableRoute>> {
    let mut table: *mut MIB_IPFORWARD_TABLE2 = std::ptr::null_mut();
    // SAFETY: the table is allocated by the API and freed with FreeMibTable.
    let rows: Vec<(u32, u8, u32, Option<IpAddr>)> = unsafe {
        if GetIpForwardTable2(AF_INET, &mut table).0 != 0 || table.is_null() {
            return None;
        }
        let t = &*table;
        let rows = std::slice::from_raw_parts(t.Table.as_ptr(), t.NumEntries as usize);
        let out = rows
            .iter()
            .filter(|r| matches!(r.DestinationPrefix.PrefixLength, 0 | 32))
            .map(|r| {
                let gw = inet_to_ip(&r.NextHop).filter(|ip| !ip.is_unspecified());
                (
                    r.InterfaceIndex,
                    r.DestinationPrefix.PrefixLength,
                    r.Metric,
                    gw,
                )
            })
            .collect();
        FreeMibTable(table as *const _);
        out
    };
    let mut links: Vec<(u32, bool, u32)> = Vec::new();
    Some(
        rows.into_iter()
            .map(|(index, prefix_len, metric, gateway)| {
                let (tunnel, if_metric) = match links.iter().find(|(i, _, _)| *i == index) {
                    Some((_, t, m)) => (*t, *m),
                    None => {
                        let found = (tunnel_of(index).is_some(), interface_metric(index));
                        links.push((index, found.0, found.1));
                        found
                    }
                };
                crate::vpn::TableRoute {
                    iface: index.to_string(),
                    prefix_len,
                    gateway,
                    metric: metric.saturating_add(if_metric),
                    tunnel,
                    cloned: false,
                }
            })
            .collect(),
    )
}

pub fn egress(dest: IpAddr) -> Option<crate::vpn::Egress> {
    let (index, gateway) = best_route(dest)?;
    let (ty, alias, description) = match if_entry(index) {
        Some((ty, a, d)) => (Some(ty), a, d),
        None => (None, index.to_string(), String::new()),
    };
    Some(crate::vpn::Egress {
        tunnel: crate::vpn::windows_tunnel(ty, &alias, &description),
        iface: alias,
        index,
        gateway,
    })
}

/// The route follower's reads (Windows delegates directly for now).
#[derive(Default)]
pub struct RoutePass;

impl RoutePass {
    pub fn finish(&mut self) {}

    pub fn default_route(&mut self) -> io::Result<Option<Route>> {
        default_route()
    }

    pub fn egress(&mut self, dest: IpAddr) -> Option<crate::vpn::Egress> {
        egress(dest)
    }
}

/// `(alias, guid, kind)` for an interface index, from `GetIfTable2`.
fn if_row(index: u32) -> Option<(String, String, IfaceKind)> {
    let mut table: *mut MIB_IF_TABLE2 = std::ptr::null_mut();
    // SAFETY: the table is allocated by the API and freed with FreeMibTable.
    unsafe {
        if GetIfTable2(&mut table).0 != 0 || table.is_null() {
            return None;
        }
        let t = &*table;
        let rows = std::slice::from_raw_parts(t.Table.as_ptr(), t.NumEntries as usize);
        let found = rows.iter().find(|r| r.InterfaceIndex == index).map(|r| {
            let alias = String::from_utf16_lossy(&r.Alias)
                .trim_end_matches('\0')
                .to_string();
            let guid = format!("{:?}", r.InterfaceGuid);
            let kind = if r.Type == IF_TYPE_IEEE80211 {
                IfaceKind::Wifi
            } else if r.Type == IF_TYPE_ETHERNET_CSMACD {
                IfaceKind::Ethernet
            } else {
                IfaceKind::Other
            };
            (alias, guid, kind)
        });
        FreeMibTable(table as *const _);
        found
    }
}

pub fn neighbour_mac(gw: IpAddr, route: &Route) -> Option<String> {
    if route.iface_index == 0 {
        return None;
    }
    let address = match gw {
        IpAddr::V4(v4) => sockaddr_v4(v4),
        IpAddr::V6(v6) => sockaddr_v6(v6),
    };
    let mut row = MIB_IPNET_ROW2 {
        Address: address,
        InterfaceIndex: route.iface_index,
        ..Default::default()
    };
    // SAFETY: `row` is a live local with `Address` and `InterfaceIndex` set,
    // as `GetIpNetEntry2` requires (2026-12-05: single-entry lookup rather than
    // dumping the whole neighbour table every tick).
    if unsafe { GetIpNetEntry2(&mut row) }.0 != 0 {
        return None;
    }
    // An entry still being resolved (or found unreachable) carries no router's
    // address yet: while Wi-Fi reconnects it reads as zeros, and that is not a
    // different network (2026-09-14).
    if row.State == windows::Win32::Networking::WinSock::NlnsIncomplete
        || row.State == windows::Win32::Networking::WinSock::NlnsUnreachable
    {
        return None;
    }
    let n = row.PhysicalAddressLength as usize;
    if n == 0 || n > row.PhysicalAddress.len() {
        return None;
    }
    let mut out = String::with_capacity(n * 3 - 1);
    for (i, b) in row.PhysicalAddress[..n].iter().enumerate() {
        if i > 0 {
            out.push(':');
        }
        let _ = write!(out, "{b:02x}");
    }
    Some(out)
}

pub fn counters(route: &Route) -> Option<super::Counters> {
    if route.iface_index == 0 {
        return None;
    }
    let mut row = MIB_IF_ROW2 {
        InterfaceIndex: route.iface_index,
        ..Default::default()
    };
    // SAFETY: `row` is a live local with `InterfaceIndex` set, as `GetIfEntry2`
    // requires (2026-12-05: single-interface read rather than dumping the whole
    // interface table every tick).
    if unsafe { GetIfEntry2(&mut row) }.0 != 0 {
        return None;
    }
    Some(super::Counters {
        rx_bytes: row.InOctets,
        tx_bytes: row.OutOctets,
        // Linux and macOS count non-unicast packets in their totals, so the
        // unicast and non-unicast counters are added here to mean the same
        // thing on all three.
        rx_packets: row.InUcastPkts.saturating_add(row.InNUcastPkts),
        tx_packets: row.OutUcastPkts.saturating_add(row.OutNUcastPkts),
    })
}

/// The BSS list, and with it the access point's load report and the
/// neighbours, sit behind the Location prompt on Windows; the agent does
/// not ask for it. Retries are already on the link from the statistics
/// opcode.
pub fn air_report(
    _route: &Route,
    _own: Option<&crate::wifi::LinkInfo>,
) -> Option<crate::wifi::AirReport> {
    None
}

pub fn wifi_link(route: &Route) -> Option<crate::wifi::LinkInfo> {
    super::win_wlan::wifi_link(route)
}

/// WinRT `NetworkInformation.GetInternetConnectionProfile().GetConnectionCost()`:
/// a local read of the OS's own view of the connection (a metered Wi-Fi
/// profile, a cellular link, a data limit); nothing is contacted. `None`
/// when there is no internet profile or the API fails.
pub fn metered(_route: &Route) -> Option<bool> {
    use windows::Networking::Connectivity::NetworkInformation;
    let profile = NetworkInformation::GetInternetConnectionProfile().ok()?;
    let cost = profile.GetConnectionCost().ok()?;
    let cost_type = cost.NetworkCostType().ok()?.0;
    let roaming = cost.Roaming().unwrap_or(false);
    let over = cost.OverDataLimit().unwrap_or(false);
    let approaching = cost.ApproachingDataLimit().unwrap_or(false);
    super::metered_from_cost(cost_type, roaming, over, approaching)
}

/// `GetTimeZoneInformation`: `Bias` is minutes such that UTC = local +
/// Bias, with `DaylightBias` added while daylight time is in effect
/// (return value `TIME_ZONE_ID_DAYLIGHT`). Seconds east of UTC is the
/// negative of that.
pub fn tz_offset_s() -> Option<i32> {
    use windows::Win32::System::Time::{
        GetTimeZoneInformation, TIME_ZONE_ID_INVALID, TIME_ZONE_INFORMATION,
    };
    const TIME_ZONE_ID_DAYLIGHT: u32 = 2;
    let mut tzi = TIME_ZONE_INFORMATION::default();
    // SAFETY: out-pointer to a live local.
    let id = unsafe { GetTimeZoneInformation(&mut tzi) };
    if id == TIME_ZONE_ID_INVALID {
        return None;
    }
    let mut bias_min = tzi.Bias;
    if id == TIME_ZONE_ID_DAYLIGHT {
        bias_min += tzi.DaylightBias;
    } else {
        bias_min += tzi.StandardBias;
    }
    Some(-bias_min * 60)
}

pub fn os_version() -> String {
    // RtlGetVersion would be exact; the environment is enough for a label.
    std::env::var("OS").unwrap_or_else(|_| "windows".into())
}
