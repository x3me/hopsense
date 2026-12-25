//! Measured through a VPN (`design/vpn.md`, the shared spec strings
//! in `spec/vpn.json`).
//!
//! The question this module answers is not "is a VPN connected" but "do the
//! probes' routes leave through a tunnel". A laptop can have Tailscale up
//! with no exit node (every minute still on the home line), and a system VPN
//! can be `ppp0` rather than any `utun` (a MacBook Air on 2026-09-13), so the
//! answer is read per destination from the kernel's own route lookup
//! (`platform::egress`) and decided here, structurally:
//!
//! - a destination is **through a tunnel** when its route leaves by a
//!   different interface than the physical default route, and that interface
//!   is a tunnel by its link type;
//! - a tunnel interface that carries no probe route is **not a VPN**;
//! - the names (`wg0`, `utun8`, "Wintun Userspace Tunnel") only label the
//!   type, and stand in for a link type only where none could be read.
//!
//! Nothing here reads, stores or sends the VPN server's address.

use std::net::IpAddr;
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

use crate::platform::Route;
use crate::wire::Vpn;

// ------------------------------------------------------------------ types

/// What kind of tunnel, as far as the platform lets us tell. The link type
/// decides whether it is a tunnel; the name only picks the label.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TunnelType {
    Wireguard,
    Tailscale,
    Tun,
    Ppp,
    /// The link type says tunnel and the name is not one we recognise.
    Tunnel,
}

impl TunnelType {
    pub fn as_str(&self) -> &'static str {
        match self {
            TunnelType::Wireguard => "wireguard",
            TunnelType::Tailscale => "tailscale",
            TunnelType::Tun => "tun",
            TunnelType::Ppp => "ppp",
            TunnelType::Tunnel => "tunnel",
        }
    }
}

/// `full`: every scored internet instrument whose route was read goes
/// through the tunnel. `partial`: some do (a split tunnel).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    Full,
    Partial,
}

/// The interface a destination's route leaves by, from the platform's route
/// lookup for that destination.
#[derive(Clone, Debug, PartialEq)]
pub struct Egress {
    pub iface: String,
    /// The interface index; 0 when the platform gave none.
    pub index: u32,
    /// The route's next hop, when it has one. Read, never sent: on a tunnel
    /// it can be the VPN server's side of the link.
    pub gateway: Option<IpAddr>,
    /// `Some` when the interface is a tunnel ([`linux_tunnel`],
    /// [`macos_tunnel`], [`windows_tunnel`]).
    pub tunnel: Option<TunnelType>,
}

// ------------------------------------------------- per-platform link types

/// `ARPHRD_NONE`: WireGuard (`drivers/net/wireguard/device.c`,
/// `dev->type = ARPHRD_NONE`) and a TUN-mode tun device such as
/// `tailscale0` or OpenVPN's `tun0` (`drivers/net/tun.c`). Values from
/// `include/uapi/linux/if_arp.h`.
pub const ARPHRD_NONE: u32 = 0xFFFE;
/// `ARPHRD_PPP` (`drivers/net/ppp/ppp_generic.c`).
pub const ARPHRD_PPP: u32 = 512;
/// `ARPHRD_TUNNEL`, IPIP (`net/ipv4/ipip.c`).
pub const ARPHRD_TUNNEL: u32 = 768;

/// Linux: the link type from `/sys/class/net/<if>/type`. Only the three
/// values above are tunnels; no other value is added without a primary
/// source. `None` for the type means it could not be read, and only then
/// does the name decide.
pub fn linux_tunnel(arphrd: Option<u32>, name: &str) -> Option<TunnelType> {
    match arphrd {
        Some(ARPHRD_NONE) | Some(ARPHRD_TUNNEL) => Some(label(name, TunnelType::Tunnel)),
        Some(ARPHRD_PPP) => Some(label(name, TunnelType::Ppp)),
        Some(_) => None,
        None => name_says_tunnel(name),
    }
}

/// `IFT_OTHER` (`bsd/net/if_types.h`): what `utun` (`bsd/net/if_utun.c`,
/// `utun_init.type = IFT_OTHER`) and `ipsec` (`bsd/net/if_ipsec.c`) register
/// as, both with `IFF_POINTOPOINT` set.
pub const IFT_OTHER: u8 = 0x01;
/// `IFT_PPP`: the PPP family's interface (`ppp` project, `Family/ppp_if.c`,
/// `init.type = IFT_PPP`), which is what a macOS system L2TP/PPTP VPN
/// brings up as `ppp0`.
pub const IFT_PPP: u8 = 0x17;
/// `IFT_GIF` and `IFT_STF`: the generic and 6to4 tunnels.
pub const IFT_GIF: u8 = 0x37;
pub const IFT_STF: u8 = 0x39;

/// macOS: the interface's `ifi_type` and whether it is point-to-point, from
/// the `NET_RT_IFLIST2` dump. `IFT_OTHER` alone is not a tunnel (it is the
/// type of more than tunnels); `IFT_OTHER` with `IFF_POINTOPOINT` is, which
/// is exactly how `utun` and `ipsec` register.
pub fn macos_tunnel(ifi_type: Option<u8>, point_to_point: bool, name: &str) -> Option<TunnelType> {
    match ifi_type {
        Some(IFT_PPP) => Some(label(name, TunnelType::Ppp)),
        Some(IFT_GIF) | Some(IFT_STF) => Some(label(name, TunnelType::Tunnel)),
        Some(IFT_OTHER) if point_to_point => Some(label(name, TunnelType::Tunnel)),
        Some(_) => None,
        None => name_says_tunnel(name),
    }
}

/// `IF_TYPE_*` from `ipifcons.h`, as `MIB_IF_ROW2.Type` reports them.
pub const IF_TYPE_ETHERNET_CSMACD: u32 = 6;
pub const IF_TYPE_PPP: u32 = 23;
/// Wintun, the adapter WireGuard for Windows and Tailscale use: its INF sets
/// `*IfType = 53 ; IF_TYPE_PROP_VIRTUAL` (`wintun/driver/wintun.inf`).
pub const IF_TYPE_PROP_VIRTUAL: u32 = 53;
pub const IF_TYPE_TUNNEL: u32 = 131;

/// Windows: `MIB_IF_ROW2.Type`, with the alias and description. PPP (a
/// built-in VPN connection), a proprietary virtual adapter (Wintun) and the
/// tunnel type are tunnels by type. OpenVPN's TAP-Windows adapter registers
/// as Ethernet, so no link type can say it is a tunnel: there, and only
/// there, the adapter's own description is the fallback the decision allows.
pub fn windows_tunnel(if_type: Option<u32>, alias: &str, description: &str) -> Option<TunnelType> {
    let named = format!("{alias} {description}");
    match if_type {
        Some(IF_TYPE_PPP) => Some(label(&named, TunnelType::Ppp)),
        Some(IF_TYPE_PROP_VIRTUAL) | Some(IF_TYPE_TUNNEL) => {
            Some(label(&named, TunnelType::Tunnel))
        }
        Some(IF_TYPE_ETHERNET_CSMACD) | None => {
            let d = description.to_ascii_lowercase();
            if d.contains("tap-windows") || d.contains("openvpn") || d.contains("wintun") {
                Some(label(&named, TunnelType::Tun))
            } else if if_type.is_none() {
                name_says_tunnel(&named)
            } else {
                None
            }
        }
        Some(_) => None,
    }
}

/// The label a tunnel's name suggests, or `fallback`. Only ever called once
/// the link type (or, where there is none, [`name_says_tunnel`]) has decided
/// that it is a tunnel.
fn label(name: &str, fallback: TunnelType) -> TunnelType {
    let n = name.to_ascii_lowercase();
    if n.contains("tailscale") {
        TunnelType::Tailscale
    } else if n.starts_with("wg") || n.contains("wireguard") || n.contains("nordlynx") {
        TunnelType::Wireguard
    } else if n.starts_with("ppp") {
        TunnelType::Ppp
    } else if n.starts_with("tun")
        || n.starts_with("utun")
        || n.starts_with("tap")
        || n.contains("wintun")
        || n.contains("openvpn")
        || n.contains("tap-windows")
    {
        TunnelType::Tun
    } else {
        fallback
    }
}

/// The fallback where no link type could be read at all: the names the
/// platforms' tunnel drivers give their interfaces.
fn name_says_tunnel(name: &str) -> Option<TunnelType> {
    let n = name.to_ascii_lowercase();
    let tunnel_name = ["tun", "tap", "wg", "ppp", "utun", "ipsec", "tailscale"]
        .iter()
        .any(|p| n.starts_with(p))
        || n.contains("wireguard")
        || n.contains("wintun");
    tunnel_name.then(|| label(name, TunnelType::Tunnel))
}

// ------------------------------------------------------------ the line

/// One IPv4 route from the main routing table, as a platform lists it. The
/// policy tables a VPN may add (wg-quick's 51820, Tailscale's 52) are never
/// read: a VPN's own table cannot vouch for the line underneath it.
#[derive(Clone, Debug, PartialEq)]
pub struct TableRoute {
    pub iface: String,
    /// 0 for a default route, 32 for a host route; anything else is ignored.
    pub prefix_len: u8,
    /// The next hop, when it is an IP address.
    pub gateway: Option<IpAddr>,
    /// Lower wins, ties to the earlier route; a platform without metrics
    /// passes table order.
    pub metric: u32,
    /// The link is a tunnel type, PPP included ([`linux_tunnel`],
    /// [`macos_tunnel`], [`windows_tunnel`]).
    pub tunnel: bool,
    /// A host route the kernel cloned for a destination it carried (macOS
    /// `W`): traffic, not configuration.
    pub cloned: bool,
}

/// The line: the interface and gateway the router leg probes and every
/// probe route is judged against ([`through_tunnel`]).
///
/// Decided 2026-09-14, and shared with the reference implementation:
///
/// 1. The lowest-metric default route with a gateway on a link that is not a
///    tunnel is the line. (Every VPN seen so far keeps it: wg-quick and
///    Tailscale route through their own tables, OpenVPN's `def1` adds `0/1`
///    and `128/1`, macOS keeps `en0`'s scoped default.)
/// 2. Otherwise let D be the lowest-metric default of any kind. A VPN that
///    replaced the default must still reach its own server outside the
///    tunnel, so it installs a host route to it through the underlying link:
///    if a host route with a gateway, not cloned, leaves by a link other
///    than D's, the lowest-metric such route's link and gateway are the line
///    and D is a VPN.
/// 3. Otherwise D's own link is the line, with its gateway if it has one:
///    a PPPoE line (`default dev ppp0`), an IPv6-only network's 464XLAT CLAT
///    on a tun device, or a tunnel with no underlay we can see.
///
/// Neither a link's type nor its name decides steps 2 and 3. Nothing when
/// the table has no default at all (an outage, not an error).
pub fn line_route(routes: &[TableRoute]) -> Option<(String, Option<IpAddr>)> {
    fn lowest<'a>(it: impl Iterator<Item = &'a TableRoute>) -> Option<&'a TableRoute> {
        it.fold(None, |best: Option<&TableRoute>, r| match best {
            Some(b) if b.metric <= r.metric => Some(b),
            _ => Some(r),
        })
    }
    let defaults = || routes.iter().filter(|r| r.prefix_len == 0);
    if let Some(p) = lowest(defaults().filter(|r| r.gateway.is_some() && !r.tunnel)) {
        return Some((p.iface.clone(), p.gateway));
    }
    let d = lowest(defaults())?;
    let underlay =
        lowest(routes.iter().filter(|r| {
            r.prefix_len == 32 && r.gateway.is_some() && !r.cloned && r.iface != d.iface
        }));
    let line = underlay.unwrap_or(d);
    Some((line.iface.clone(), line.gateway))
}

// --------------------------------------------------------------- deciding

/// Whether a destination's route goes through a tunnel: it leaves by a
/// tunnel interface that is not the physical default route's. With no
/// physical default route at all, a tunnel egress is enough.
///
/// The second half matters on a direct PPPoE line, where `ppp0` *is* the
/// physical default route: the probes leaving by it are the ISP's line, not
/// a VPN.
pub fn through_tunnel(physical: Option<&Route>, e: &Egress) -> bool {
    if e.tunnel.is_none() {
        return false;
    }
    match physical {
        None => true,
        Some(r) if r.iface_index != 0 && e.index != 0 => r.iface_index != e.index,
        Some(r) => r.iface != e.iface,
    }
}

/// Whether the router can be probed on the physical link although its own
/// address routes into a tunnel: every scored internet instrument whose
/// route was read leaves by the physical default route's interface, through
/// its router when the platform names the next hop, and at least one was
/// read. The internet's own packets then cross that link to that router,
/// so nothing on this machine is keeping it closed, and an echo pinned to
/// the interface measures the hop they take.
///
/// The shape is a tunnel routing the LAN itself: a tailnet peer advertising
/// the subnet the machine stands on, or a work VPN pushing a range that
/// overlaps it (2026-10-11). Whenever any internet instrument goes through
/// the tunnel (an exit node, a full VPN, a kill switch) this is false and
/// the router stays unprobed: going around a tunnel the person asked for is
/// not ours to do, and a firewall dropping the pinned echo would read as
/// loss on the Wi-Fi.
pub fn router_reached_directly(
    physical: Option<&Route>,
    internet: &[(&str, Option<&Egress>)],
) -> bool {
    let Some(r) = physical else {
        return false;
    };
    let Some(gw) = r.gateway else {
        return false;
    };
    let read: Vec<&Egress> = internet.iter().filter_map(|(_, e)| *e).collect();
    !read.is_empty()
        && read.iter().all(|e| {
            let same_link = if r.iface_index != 0 && e.index != 0 {
                r.iface_index == e.index
            } else {
                r.iface == e.iface
            };
            e.tunnel.is_none() && same_link && e.gateway.is_none_or(|g| g == gw)
        })
}

/// What the routes showed: which tunnel, and which scored internet
/// instruments go through it out of how many whose route was read.
#[derive(Clone, Debug, PartialEq)]
pub struct Sighting {
    pub iface: String,
    pub tunnel: TunnelType,
    /// Instrument keys whose route uses the tunnel, in instrument order.
    pub via: Vec<String>,
    /// Scored internet instruments whose route was read (`m`).
    pub probed: usize,
}

impl Sighting {
    pub fn scope(&self) -> Scope {
        if self.via.len() >= self.probed {
            Scope::Full
        } else {
            Scope::Partial
        }
    }

    /// The stored event detail (`event_vpn` / `event_vpn_partial`).
    pub fn detail(&self) -> String {
        let s = &strings().strings;
        let template = match self.scope() {
            Scope::Full => &s.event_vpn,
            Scope::Partial => &s.event_vpn_partial,
        };
        template.replace("{iface}", &self.iface)
    }

    /// The wire object, with the start of the interval it belongs to,
    /// inside the protocol's bounds (a long Windows alias is cut on a
    /// character boundary rather than rejected).
    pub fn wire(&self, since: i64) -> Vpn {
        Vpn {
            iface: bounded(&self.iface, crate::wire::MAX_VPN_IFACE_BYTES),
            kind: self.tunnel,
            scope: self.scope(),
            via: self
                .via
                .iter()
                .take(crate::wire::MAX_VPN_VIA)
                .cloned()
                .collect(),
            probed: self.probed.min(crate::wire::MAX_VPN_VIA),
            since,
        }
    }
}

/// Decide from each scored internet instrument's route. `None` when none of
/// them goes through a tunnel — including when a tunnel interface is up and
/// carries other routes, which is not a VPN for any of this.
///
/// When instruments go through different tunnels (rare: two VPNs splitting
/// the pool) the one carrying the most is named and `via` lists every
/// instrument through any tunnel, so the minute is still never the ISP's.
pub fn sight(physical: Option<&Route>, internet: &[(&str, Option<&Egress>)]) -> Option<Sighting> {
    let mut probed = 0;
    let mut via = Vec::new();
    let mut counts: Vec<(&Egress, usize)> = Vec::new();
    for (key, egress) in internet {
        let Some(e) = egress else { continue };
        probed += 1;
        if !through_tunnel(physical, e) {
            continue;
        }
        via.push(key.to_string());
        match counts.iter_mut().find(|(c, _)| c.iface == e.iface) {
            Some((_, n)) => *n += 1,
            None => counts.push((e, 1)),
        }
    }
    let (named, _) = counts
        .iter()
        .fold(None::<(&Egress, usize)>, |best, &(e, n)| match best {
            Some((_, b)) if b >= n => best,
            _ => Some((e, n)),
        })?;
    Some(Sighting {
        iface: named.iface.clone(),
        tunnel: named.tunnel.unwrap_or(TunnelType::Tunnel),
        via,
        probed,
    })
}

/// The longest prefix of `s` within `max` bytes, cut on a character
/// boundary.
fn bounded(s: &str, max: usize) -> String {
    let mut end = s.len().min(max);
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_string()
}

/// The tunnel's identity on a stored row: the interface, and the exit when
/// it is known (`wg0`, `wg0@AMS`). The exit is the Cloudflare colo the trace
/// through the tunnel answered from. Bounded as the wire bounds the minute's
/// `iface`, so it always fits the test record's 128 bytes.
pub fn identity(iface: &str, exit: Option<&str>) -> String {
    let iface = bounded(iface, crate::wire::MAX_VPN_IFACE_BYTES);
    match exit.filter(|e| !e.is_empty()) {
        Some(e) => format!("{iface}@{}", bounded(e, 16)),
        None => iface,
    }
}

/// Whether a stored row's identity is the same tunnel as `current`: the same
/// interface, and the same exit when both rows know one. A row stored before
/// the exit was known (`wg0`) belongs to whichever exit followed it.
pub fn same_tunnel(row: &str, current: &str) -> bool {
    let (ri, re) = split_identity(row);
    let (ci, ce) = split_identity(current);
    ri == ci && (re.is_none() || ce.is_none() || re == ce)
}

fn split_identity(id: &str) -> (&str, Option<&str>) {
    match id.split_once('@') {
        Some((i, e)) => (i, Some(e)),
        None => (id, None),
    }
}

// ----------------------------------------------------------------- colour

/// The tunnel leg's own recent level: the median of the per-minute p50s and
/// the spread p90 − p50 of the same minutes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Baseline {
    pub median: f64,
    pub spread: f64,
    pub minutes: usize,
}

/// The baseline from the watched minutes' tunnel-leg p50s, or `None` below
/// `baseline_min_minutes` (no judgement yet). Non-finite values are dropped.
/// Both percentiles are the reference's nearest rank (`probes.nearest_rank`,
/// [`crate::series::nearest_rank`]), its one percentile for everything:
/// this took linear interpolation until 2026-09-14, and on a thin, tailed
/// window the two products drew the same minute in different colours.
pub fn baseline(p50s: &[f64]) -> Option<Baseline> {
    let mut v: Vec<f64> = p50s.iter().copied().filter(|x| x.is_finite()).collect();
    if v.len() < strings().colour.baseline_min_minutes {
        return None;
    }
    v.sort_by(f64::total_cmp);
    let median = crate::series::nearest_rank(&v, 0.5);
    let p90 = crate::series::nearest_rank(&v, 0.9);
    Some(Baseline {
        median,
        spread: (p90 - median).max(0.0),
        minutes: v.len(),
    })
}

/// The tunnel connector's colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TunnelBand {
    /// The VPN mode colour: within its usual level, or no baseline yet.
    Mode,
    Amber,
    Red,
    Down,
}

impl TunnelBand {
    pub fn as_str(&self) -> &'static str {
        match self {
            TunnelBand::Mode => "vpn",
            TunnelBand::Amber => "busy",
            TunnelBand::Red => "congested",
            TunnelBand::Down => "down",
        }
    }
}

/// The settled rule: excess over the baseline against the reference's
/// "packets held up" bands plus twice the spread.
pub fn tunnel_band(current_ms: Option<f64>, down: bool, base: Option<Baseline>) -> TunnelBand {
    if down {
        return TunnelBand::Down;
    }
    let (Some(ms), Some(b)) = (current_ms, base) else {
        return TunnelBand::Mode;
    };
    let c = &strings().colour;
    let excess = ms - b.median;
    let margin = c.spread_factor * b.spread;
    if excess >= c.red_excess_ms + margin {
        TunnelBand::Red
    } else if excess >= c.amber_excess_ms + margin {
        TunnelBand::Amber
    } else {
        TunnelBand::Mode
    }
}

// ---------------------------------------------------------------- strings

const SPEC: &str = include_str!("../../spec/vpn.json");

#[derive(Debug, Deserialize)]
pub struct VpnSpec {
    pub version: String,
    pub strings: Strings,
    pub colour: Colour,
}

#[derive(Debug, Deserialize)]
pub struct Strings {
    pub band_suffix: String,
    pub state_tunnel_down: String,
    pub down_notice: String,
    pub node_vpn_title: String,
    pub node_vpn_detail: String,
    pub node_vpn_detail_no_country: String,
    pub node_vpn_partial: String,
    pub leg_local: String,
    pub leg_tunnel: String,
    pub leg_exit: String,
    pub notify_tunnel_down_title: String,
    pub notify_tunnel_down_body: String,
    pub notify_tunnel_recovered_title: String,
    pub notify_tunnel_recovered_body: String,
    pub event_tunnel_outage_sentence: String,
    pub report_vpn_span: String,
    pub speed_caption: String,
    pub event_vpn: String,
    pub event_vpn_partial: String,
    pub event_tether: String,
    pub event_tunnel_outage_detail: String,
    pub event_tunnel_disruption_detail: String,
    pub through_a_vpn: String,
}

#[derive(Debug, Deserialize)]
pub struct Colour {
    pub baseline_window_s: i64,
    pub baseline_min_minutes: usize,
    pub spread_factor: f64,
    pub amber_excess_ms: f64,
    pub red_excess_ms: f64,
}

/// `spec/vpn.json`, parsed once.
pub fn strings() -> &'static VpnSpec {
    static ONCE: OnceLock<VpnSpec> = OnceLock::new();
    ONCE.get_or_init(|| serde_json::from_str(SPEC).expect("spec/vpn.json is valid"))
}

/// `TUNNEL_BASELINE_MIN_MINUTES`, the name both products use.
pub const TUNNEL_BASELINE_MIN_MINUTES: usize = 30;
/// `TUNNEL_SPREAD_FACTOR`.
pub const TUNNEL_SPREAD_FACTOR: f64 = 2.0;
/// The amber and red excess bands alias the pressure bands.
pub const TUNNEL_AMBER_EXCESS_MS: f64 = crate::score::PRESSURE_BUSY_MS;
pub const TUNNEL_RED_EXCESS_MS: f64 = crate::score::PRESSURE_CONGESTED_MS;

/// The node detail: `{iface} · {country}`, `{iface}` without a country, or
/// the split-tunnel form.
pub fn node_detail(vpn: &Vpn, country: Option<&str>) -> String {
    let s = &strings().strings;
    if vpn.scope == Scope::Partial {
        return s
            .node_vpn_partial
            .replace("{n}", &vpn.via.len().to_string())
            .replace("{m}", &vpn.probed.to_string());
    }
    match country.filter(|c| !c.is_empty()) {
        Some(c) => s
            .node_vpn_detail
            .replace("{iface}", &vpn.iface)
            .replace("{country}", c),
        None => s.node_vpn_detail_no_country.replace("{iface}", &vpn.iface),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::IfaceKind;

    fn route(iface: &str, index: u32, gw: &str) -> Route {
        Route {
            iface: iface.into(),
            iface_index: index,
            iface_id: index.to_string(),
            kind: IfaceKind::Wifi,
            gateway: Some(gw.parse().unwrap()),
        }
    }

    fn egress(iface: &str, index: u32, gw: Option<&str>, tunnel: Option<TunnelType>) -> Egress {
        Egress {
            iface: iface.into(),
            index,
            gateway: gw.map(|g| g.parse().unwrap()),
            tunnel,
        }
    }

    /// The Zenbook on 2026-10-11: a tailnet peer advertises the LAN the
    /// machine is standing on, so the router's own address routes into
    /// `tailscale0` while every internet probe leaves by `wlo1` through
    /// that router. The internet's own packets prove the link is open.
    #[test]
    fn the_router_is_reached_directly_when_the_internet_leaves_through_it() {
        let wlo1 = route("wlo1", 3, "192.168.10.1");
        let direct = egress("wlo1", 3, Some("192.168.10.1"), None);
        assert!(router_reached_directly(
            Some(&wlo1),
            &[
                ("icmp-anchor", Some(&direct)),
                ("tcp-anchor", Some(&direct))
            ]
        ));
        // One instrument whose route was read is enough; one not read
        // proves nothing either way.
        assert!(router_reached_directly(
            Some(&wlo1),
            &[("icmp-anchor", None), ("tcp-anchor", Some(&direct))]
        ));
        // A platform that names no next hop: the interface carries it.
        let no_gw = egress("wlo1", 3, None, None);
        assert!(router_reached_directly(
            Some(&wlo1),
            &[("icmp-anchor", Some(&no_gw))]
        ));
    }

    /// Every other shape keeps the router unprobed: the proof is the
    /// internet's own packets crossing that link to that router, and
    /// without it nothing goes around the tunnel.
    #[test]
    fn the_router_is_not_reached_directly_without_the_internets_proof() {
        let wlo1 = route("wlo1", 3, "192.168.10.1");
        let ts = egress("tailscale0", 9, None, Some(TunnelType::Tailscale));
        let direct = egress("wlo1", 3, Some("192.168.10.1"), None);
        // An exit node, a full VPN, a kill switch: the internet is in the
        // tunnel too.
        assert!(!router_reached_directly(
            Some(&wlo1),
            &[("icmp-anchor", Some(&ts)), ("tcp-anchor", Some(&ts))]
        ));
        // A split tunnel: one probe in the tunnel is enough to stay out.
        assert!(!router_reached_directly(
            Some(&wlo1),
            &[("icmp-anchor", Some(&direct)), ("tcp-anchor", Some(&ts))]
        ));
        // No route read at all.
        assert!(!router_reached_directly(
            Some(&wlo1),
            &[("icmp-anchor", None)]
        ));
        assert!(!router_reached_directly(Some(&wlo1), &[]));
        // The internet leaves by another physical interface (the cable),
        // or through another next hop on this one.
        let eth = egress("eth0", 2, Some("192.168.10.1"), None);
        assert!(!router_reached_directly(
            Some(&wlo1),
            &[("icmp-anchor", Some(&eth))]
        ));
        let other_hop = egress("wlo1", 3, Some("192.168.10.254"), None);
        assert!(!router_reached_directly(
            Some(&wlo1),
            &[("icmp-anchor", Some(&other_hop))]
        ));
        // No physical route, or one with no router.
        assert!(!router_reached_directly(
            None,
            &[("icmp-anchor", Some(&direct))]
        ));
        let mut no_router = wlo1.clone();
        no_router.gateway = None;
        assert!(!router_reached_directly(
            Some(&no_router),
            &[("icmp-anchor", Some(&direct))]
        ));
    }

    #[test]
    fn the_spec_file_parses_and_its_bands_alias_the_pressure_bands() {
        let spec = strings();
        assert_eq!(spec.colour.amber_excess_ms, TUNNEL_AMBER_EXCESS_MS);
        assert_eq!(spec.colour.red_excess_ms, TUNNEL_RED_EXCESS_MS);
        assert_eq!(
            spec.colour.baseline_min_minutes,
            TUNNEL_BASELINE_MIN_MINUTES
        );
        assert_eq!(spec.colour.spread_factor, TUNNEL_SPREAD_FACTOR);
        assert_eq!(spec.colour.baseline_window_s, 24 * 3600);
        assert_eq!(spec.strings.band_suffix, " · via VPN");
    }

    #[test]
    fn linux_link_types_decide_and_names_only_label() {
        assert_eq!(
            linux_tunnel(Some(65534), "wg0"),
            Some(TunnelType::Wireguard)
        );
        assert_eq!(
            linux_tunnel(Some(65534), "tailscale0"),
            Some(TunnelType::Tailscale)
        );
        assert_eq!(linux_tunnel(Some(65534), "tun0"), Some(TunnelType::Tun));
        assert_eq!(
            linux_tunnel(Some(65534), "proton0"),
            Some(TunnelType::Tunnel)
        );
        assert_eq!(linux_tunnel(Some(512), "ppp0"), Some(TunnelType::Ppp));
        assert_eq!(linux_tunnel(Some(768), "ipip0"), Some(TunnelType::Tunnel));
        // Negative: a name that looks like a tunnel on an Ethernet link type
        // is not one (a bridge someone called `tun-lan`, a TAP device).
        assert_eq!(linux_tunnel(Some(1), "tun-lan"), None);
        assert_eq!(linux_tunnel(Some(1), "tap0"), None);
        assert_eq!(linux_tunnel(Some(1), "wlan0"), None);
        // sit is 776: not one of the three sourced values.
        assert_eq!(linux_tunnel(Some(776), "sit0"), None);
        // Only when the type is unreadable does the name decide.
        assert_eq!(linux_tunnel(None, "wg0"), Some(TunnelType::Wireguard));
        assert_eq!(linux_tunnel(None, "wlan0"), None);
    }

    #[test]
    fn macos_link_types_decide_and_names_only_label() {
        assert_eq!(
            macos_tunnel(Some(IFT_PPP), true, "ppp0"),
            Some(TunnelType::Ppp)
        );
        assert_eq!(
            macos_tunnel(Some(IFT_OTHER), true, "utun8"),
            Some(TunnelType::Tun)
        );
        assert_eq!(
            macos_tunnel(Some(IFT_OTHER), true, "ipsec0"),
            Some(TunnelType::Tunnel)
        );
        assert_eq!(
            macos_tunnel(Some(IFT_GIF), true, "gif0"),
            Some(TunnelType::Tunnel)
        );
        // Negative: IFT_OTHER without point-to-point, and Ethernet.
        assert_eq!(macos_tunnel(Some(IFT_OTHER), false, "utun8"), None);
        assert_eq!(macos_tunnel(Some(0x06), false, "en0"), None);
        assert_eq!(macos_tunnel(None, false, "utun3"), Some(TunnelType::Tun));
        assert_eq!(macos_tunnel(None, false, "en0"), None);
    }

    #[test]
    fn windows_if_types_decide_and_descriptions_only_fall_back() {
        assert_eq!(
            windows_tunnel(Some(53), "WireGuard", "WireGuard Tunnel"),
            Some(TunnelType::Wireguard)
        );
        assert_eq!(
            windows_tunnel(Some(53), "Tailscale", "Tailscale Tunnel"),
            Some(TunnelType::Tailscale)
        );
        assert_eq!(
            windows_tunnel(Some(53), "Local Area Connection", "Wintun Userspace Tunnel"),
            Some(TunnelType::Tun)
        );
        assert_eq!(
            windows_tunnel(Some(23), "Office VPN", "WAN Miniport (L2TP)"),
            Some(TunnelType::Ppp)
        );
        assert_eq!(
            windows_tunnel(Some(131), "Teredo", "Microsoft Teredo Tunneling Adapter"),
            Some(TunnelType::Tunnel)
        );
        // TAP-Windows registers as Ethernet: only its description says so.
        assert_eq!(
            windows_tunnel(Some(6), "OpenVPN TAP", "TAP-Windows Adapter V9"),
            Some(TunnelType::Tun)
        );
        // Negative: a real Ethernet or Wi-Fi adapter.
        assert_eq!(
            windows_tunnel(Some(6), "Ethernet", "Intel(R) Ethernet"),
            None
        );
        assert_eq!(windows_tunnel(Some(71), "Wi-Fi", "Intel(R) Wi-Fi 6E"), None);
    }

    #[test]
    fn a_tunnel_that_is_the_physical_default_route_is_the_line_not_a_vpn() {
        // A direct PPPoE line: ppp0 carries the default route with a gateway.
        let pppoe = route("ppp0", 5, "10.0.0.1");
        let e = egress("ppp0", 5, Some("10.0.0.1"), Some(TunnelType::Ppp));
        assert!(!through_tunnel(Some(&pppoe), &e));
        // No physical route at all: the tunnel is enough.
        assert!(through_tunnel(None, &e));
        // A physical interface other than the default is not a tunnel.
        let wifi = route("wlan0", 3, "192.168.1.1");
        assert!(!through_tunnel(
            Some(&wifi),
            &egress("eth0", 2, Some("192.168.2.1"), None)
        ));
    }

    #[test]
    fn a_tunnel_carrying_no_probe_route_is_not_a_vpn() {
        // Tailscale connected without an exit node: every probe leaves by
        // the Wi-Fi; tailscale0 is up and routes only the tailnet.
        let wifi = route("wlo1", 3, "192.168.1.1");
        let out = egress("wlo1", 3, Some("192.168.1.1"), None);
        let internet = [("icmp-anchor", Some(&out)), ("tcp-anchor", Some(&out))];
        assert_eq!(sight(Some(&wifi), &internet), None);
    }

    #[test]
    fn full_and_partial_scope_count_what_was_read() {
        let wifi = route("wlan0", 3, "192.168.1.1");
        let wg = egress("wg0", 9, None, Some(TunnelType::Wireguard));
        let out = egress("wlan0", 3, Some("192.168.1.1"), None);
        let full = sight(
            Some(&wifi),
            &[
                ("icmp-anchor", Some(&wg)),
                ("tcp-anchor", Some(&wg)),
                ("tcp-google", None),
            ],
        )
        .unwrap();
        assert_eq!(full.scope(), Scope::Full, "an unread route is not counted");
        assert_eq!(full.via, ["icmp-anchor", "tcp-anchor"]);
        assert_eq!(full.detail(), "Measured through a VPN (wg0)");
        let partial = sight(
            Some(&wifi),
            &[
                ("icmp-anchor", Some(&wg)),
                ("tcp-anchor", Some(&out)),
                ("tcp-google", Some(&out)),
            ],
        )
        .unwrap();
        assert_eq!(partial.scope(), Scope::Partial);
        assert_eq!((partial.via.len(), partial.probed), (1, 3));
        assert_eq!(partial.detail(), "Partly measured through a VPN (wg0)");
        let w = partial.wire(1_789_300_000);
        assert_eq!(node_detail(&w, Some("NL")), "partly · 1 of 3 probes");
        let fw = full.wire(1);
        assert_eq!(node_detail(&fw, Some("NL")), "wg0 · NL");
        assert_eq!(node_detail(&fw, None), "wg0");
    }

    #[test]
    fn the_wire_object_stays_inside_the_protocol_bounds() {
        let long = "Ä".repeat(40); // 80 bytes of two-byte characters
        let s = Sighting {
            iface: long.clone(),
            tunnel: TunnelType::Tunnel,
            via: (0..40).map(|i| format!("k{i}")).collect(),
            probed: 40,
        };
        let w = s.wire(1);
        assert!(w.iface.len() <= crate::wire::MAX_VPN_IFACE_BYTES);
        assert_eq!(w.iface, "Ä".repeat(32));
        assert_eq!(w.via.len(), crate::wire::MAX_VPN_VIA);
        assert!(identity(&long, Some("AMS")).len() <= 128);
    }

    #[test]
    fn identities_match_on_interface_and_on_exit_when_both_know_it() {
        assert_eq!(identity("wg0", Some("AMS")), "wg0@AMS");
        assert_eq!(identity("wg0", None), "wg0");
        assert!(same_tunnel("wg0@AMS", "wg0@AMS"));
        assert!(same_tunnel("wg0", "wg0@AMS"));
        assert!(same_tunnel("wg0@AMS", "wg0"));
        assert!(!same_tunnel("wg0@FRA", "wg0@AMS"), "another exit");
        assert!(!same_tunnel("utun8", "wg0"), "another tunnel");
    }

    fn minutes(level: f64, jitter: f64, n: usize) -> Vec<f64> {
        // A deterministic wobble of ±jitter around the level.
        (0..n)
            .map(|i| level + jitter * (((i * 7919) % 101) as f64 / 50.0 - 1.0))
            .collect()
    }

    #[test]
    fn below_thirty_minutes_there_is_no_judgement() {
        let base = baseline(&minutes(150.0, 0.0, 29));
        assert_eq!(base, None);
        assert_eq!(tunnel_band(Some(900.0), false, base), TunnelBand::Mode);
        assert_eq!(tunnel_band(Some(900.0), true, base), TunnelBand::Down);
    }

    #[test]
    fn a_thirty_ms_step_is_caught_at_any_distance() {
        // The replay's point: +30 ms on a 6 ms leg and on the same leg with
        // 150 ms of distance added are the same excess.
        for level in [6.0, 156.0] {
            let base = baseline(&minutes(level, 1.0, 600)).unwrap();
            // A plain +30 ms minute is caught (not the mode colour) at both
            // distances…
            assert_ne!(
                tunnel_band(Some(level + 30.0), false, Some(base)),
                TunnelBand::Mode,
                "level {level}: {base:?}"
            );
            // …and past the spread margin it is red.
            let step = level + 30.0 + 2.0 * base.spread;
            assert_eq!(
                tunnel_band(Some(step), false, Some(base)),
                TunnelBand::Red,
                "level {level}: {base:?}"
            );
            assert_eq!(
                tunnel_band(Some(level + 10.0 + 2.0 * base.spread), false, Some(base)),
                TunnelBand::Amber
            );
        }
    }

    #[test]
    fn jitter_within_twice_the_spread_never_ambers() {
        // A wobbly tunnel: ±12 ms of minute-to-minute jitter around 180 ms.
        let series = minutes(180.0, 12.0, 1440);
        let base = baseline(&series).unwrap();
        for &m in &series {
            assert_eq!(
                tunnel_band(Some(m), false, Some(base)),
                TunnelBand::Mode,
                "{m} against {base:?}"
            );
        }
        // Just inside the margin is still the mode colour; at it, amber.
        let edge = base.median + 10.0 + 2.0 * base.spread;
        assert_eq!(
            tunnel_band(Some(edge - 0.01), false, Some(base)),
            TunnelBand::Mode
        );
        assert_eq!(
            tunnel_band(Some(edge), false, Some(base)),
            TunnelBand::Amber
        );
        // And the multiple rule's blind spot is not this rule's: 180 ms is
        // 1.2× 150, and still red when it is 30 ms over a steady 150.
        let steady = baseline(&minutes(150.0, 0.0, 60)).unwrap();
        assert_eq!(
            tunnel_band(Some(180.0), false, Some(steady)),
            TunnelBand::Red
        );
    }

    fn row(iface: &str, prefix_len: u8, gw: Option<&str>, metric: u32, tunnel: bool) -> TableRoute {
        TableRoute {
            iface: iface.into(),
            prefix_len,
            gateway: gw.map(|g| g.parse().unwrap()),
            metric,
            tunnel,
            cloned: false,
        }
    }

    fn line(routes: &[TableRoute]) -> Option<(String, Option<String>)> {
        line_route(routes).map(|(i, g)| (i, g.map(|g| g.to_string())))
    }

    fn some(iface: &str, gw: Option<&str>) -> Option<(String, Option<String>)> {
        Some((iface.into(), gw.map(String::from)))
    }

    /// Step 1: a physical default with a gateway wins over any tunnel
    /// default beside it, whatever their metrics (OpenVPN `def1`, a
    /// `Table = main` wg-quick, a PPTP VPN beside the Wi-Fi).
    #[test]
    fn a_physical_default_is_the_line_beside_any_tunnel() {
        let routes = [
            row("wg0", 0, None, 0, true),
            row("ppp0", 0, Some("10.20.30.129"), 1, true),
            row("wlan0", 0, Some("192.168.1.1"), 600, false),
            row("wlan0", 32, Some("192.168.1.1"), 0, false),
        ];
        assert_eq!(line(&routes), some("wlan0", Some("192.168.1.1")));
    }

    /// Step 2, emulated in a network namespace on 2026-09-14: OpenVPN
    /// without `def1` replaces the default with one via the peer and keeps a
    /// host route to its server via the router. The router is the line; the
    /// peer is never probed as "the router". A route to the LAN's own subnet
    /// does not qualify.
    #[test]
    fn a_replaced_default_with_a_route_to_its_server_is_a_vpn() {
        let routes = [
            row("tun0", 0, Some("10.8.0.1"), 0, true),
            row("tun0", 24, None, 0, true),
            row("eth0", 24, None, 0, false),
            row("eth0", 32, Some("192.168.1.1"), 0, false),
        ];
        assert_eq!(line(&routes), some("eth0", Some("192.168.1.1")));
    }

    /// Step 3: a PPPoE line, and an IPv6-only network's CLAT on a tun device,
    /// carry the default with nothing routed around them. The default's own
    /// link is the line, gateway or not, and neither is ever a VPN.
    #[test]
    fn a_default_with_no_route_around_it_is_the_line_whatever_its_type() {
        let pppoe = [
            row("ppp0", 0, None, 0, true),
            row("eth0", 24, None, 0, false),
        ];
        assert_eq!(line(&pppoe), some("ppp0", None));
        let clat = [
            row("tun0", 0, None, 0, true),
            row("wlan0", 24, None, 0, false),
        ];
        assert_eq!(line(&clat), some("tun0", None));
        // A /32 without a gateway (a WireGuard peer's allowed IP, a PPP
        // peer) is not a route to a server through another link, and a host
        // route on the default's own link is not an underlay.
        let peers = [
            row("ppp0", 0, None, 0, true),
            row("wg1", 32, None, 0, true),
            row("ppp0", 32, Some("10.0.0.1"), 0, true),
        ];
        assert_eq!(line(&peers), some("ppp0", None));
        assert_eq!(
            line(&[row("eth0", 24, None, 0, false)]),
            None,
            "no default: no line"
        );
    }

    /// Two mutations the reference session's suite caught and this one did
    /// not (2026-09-14): step 1 needs the gateway, not only the lowest metric
    /// on a physical link; and a gatewayed route to a subnet through another
    /// link (a static route to an office network) is not a server route.
    #[test]
    fn step_one_needs_a_gateway_and_step_two_needs_a_host_route() {
        let routes = [
            row("eth1", 0, None, 0, false),
            row("wlan0", 0, Some("192.168.1.1"), 600, false),
        ];
        assert_eq!(line(&routes), some("wlan0", Some("192.168.1.1")));
        let office = [
            row("tun0", 0, Some("10.8.0.1"), 0, true),
            row("eth0", 16, Some("192.168.1.1"), 0, false),
        ];
        assert_eq!(line(&office), some("tun0", Some("10.8.0.1")));
    }

    /// A PPTP or L2TP VPN over a PPPoE line: PPP on both links, told apart
    /// only by the route the VPN keeps to its server through the line.
    #[test]
    fn a_vpn_over_pppoe_is_told_apart_by_its_server_route() {
        let routes = [
            row("ppp1", 0, None, 0, true),
            row("ppp0", 0, None, 10, true),
            row("ppp0", 32, Some("10.0.0.1"), 0, true),
        ];
        assert_eq!(line(&routes), some("ppp0", Some("10.0.0.1")));
    }

    /// A MacBook Air's real table on 2026-09-14, system PPP VPN up, read as if
    /// macOS had dropped `en0`'s scoped default: the static host route to the
    /// VPN server (`UGHS en0`) names the line, and the dozens of routes the
    /// kernel cloned for destinations (`W`) are traffic, not an underlay.
    #[test]
    fn cloned_host_routes_are_not_an_underlay() {
        let mut cloned = row("en0", 32, Some("192.168.10.1"), 1, false);
        cloned.cloned = true;
        let routes = [
            row("ppp0", 0, None, 0, true),
            row("utun8", 0, None, 1, true),
            cloned.clone(),
            row("en0", 32, Some("192.168.10.1"), 30, false),
        ];
        assert_eq!(line(&routes), some("en0", Some("192.168.10.1")));
        assert_eq!(
            line(&[routes[0].clone(), routes[1].clone(), cloned]),
            some("ppp0", None)
        );
    }

    /// The reference session's thin, tailed window (2026-09-14): 26 minutes
    /// at 150 ms and a tail of 151, 160, 175, 190. Nearest rank puts p90 on
    /// 151 (linear interpolation said 151.9), so amber starts at 162 ms and a
    /// minute at 163 ms is amber in both products.
    #[test]
    fn the_baseline_takes_the_references_nearest_rank() {
        let mut p50s = vec![150.0; 26];
        p50s.extend([151.0, 160.0, 175.0, 190.0]);
        let b = baseline(&p50s).expect("thirty minutes judge");
        assert_eq!((b.median, b.spread, b.minutes), (150.0, 1.0, 30));
        assert_eq!(tunnel_band(Some(163.0), false, Some(b)), TunnelBand::Amber);
        assert_eq!(tunnel_band(Some(161.9), false, Some(b)), TunnelBand::Mode);
        assert_eq!(tunnel_band(Some(182.0), false, Some(b)), TunnelBand::Red);
    }
}
