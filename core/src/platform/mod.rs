//! The local end of the connection: default route and gateway, interface
//! identity and kind, byte counters, metered state. Port of the platform
//! reads in `nexthopd/net.py` (0.2.26), one backend per OS.
//!
//! Every function degrades to `None` / `Err` rather than panicking: a laptop
//! that just suspended fails all of them at once.

use std::io;
use std::net::{IpAddr, SocketAddr};

use serde::{Deserialize, Serialize};

pub mod bsd_route;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
mod macos_path;
pub mod macos_wifi;
pub mod nl80211;
#[cfg(all(target_os = "linux", feature = "networkmanager"))]
mod nm;
#[cfg(target_os = "linux")]
pub mod procsock;
pub mod resolvers;
pub mod sockdiag;
pub mod subprocess;
pub mod tcpstats;
#[cfg(windows)]
mod win;
#[cfg(windows)]
pub mod win_wlan;

#[cfg(target_os = "linux")]
use linux as backend;
#[cfg(target_os = "macos")]
use macos as backend;
#[cfg(windows)]
use win as backend;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum IfaceKind {
    Wifi,
    Ethernet,
    Other,
}

impl IfaceKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            IfaceKind::Wifi => "wifi",
            IfaceKind::Ethernet => "ethernet",
            IfaceKind::Other => "other",
        }
    }
}

/// The interface, gateway and identity used to reach the internet — the
/// single source of truth for "which connection am I on".
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Route {
    /// Human name (`wlan0`, `Wi-Fi`).
    pub iface: String,
    pub iface_index: u32,
    /// The platform's stable interface identifier (ifindex on Linux, the
    /// interface GUID on Windows, the BSD name on macOS).
    pub iface_id: String,
    pub kind: IfaceKind,
    pub gateway: Option<IpAddr>,
}

impl Route {
    pub fn same_network(&self, other: &Route) -> bool {
        self.gateway == other.gateway && self.iface == other.iface
    }
}

/// Listen for the Wi-Fi's association endings (the `kicks` module,
/// `design/wifi-drops.md`): every `nl80211` `mlme` notification kept goes
/// into `frames`, stamped with the wall clock, until the handle is dropped.
/// Linux only; `None` elsewhere, or when the kernel refused the
/// subscription. A multicast subscription is a kernel socket, never a
/// listening network socket: nothing outside this computer can reach it.
pub fn listen_mlme(frames: crate::kicks::Shared) -> Option<Box<dyn Send>> {
    #[cfg(target_os = "linux")]
    {
        match linux::MlmeListener::start(frames) {
            Ok(l) => Some(Box::new(l)),
            Err(e) => {
                log::info!("kicks: no Wi-Fi notices: {e}");
                None
            }
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = frames;
        None
    }
}

/// The default route, or `Ok(None)` when there is none (which is an outage,
/// not a different network).
pub fn default_route() -> io::Result<Option<Route>> {
    backend::default_route()
}

/// The route follower's reads, kept between passes: one pass is the default
/// route and then the route of every destination, each destination asked
/// once however many probes go to it, with what those reads share held by
/// the backend (an interface list on macOS, a netlink socket on Linux).
/// [`RoutePass::finish`] ends one, before the wait for the next: nothing read
/// in a pass outlives it.
#[derive(Default)]
pub struct RoutePass {
    backend: backend::RoutePass,
    asked: Vec<(IpAddr, Option<crate::vpn::Egress>)>,
}

impl RoutePass {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn finish(&mut self) {
        self.backend.finish();
        self.asked.clear();
    }

    pub fn default_route(&mut self) -> io::Result<Option<Route>> {
        self.backend.default_route()
    }

    pub fn egress(&mut self, dest: IpAddr) -> Option<crate::vpn::Egress> {
        once(&mut self.asked, dest, |ip| self.backend.egress(ip))
    }
}

/// The answer `asked` holds for `key`, or `ask`'s, kept for the next.
fn once<K: PartialEq + Copy, V: Clone>(
    asked: &mut Vec<(K, V)>,
    key: K,
    ask: impl FnOnce(K) -> V,
) -> V {
    if let Some((_, v)) = asked.iter().find(|(k, _)| *k == key) {
        return v.clone();
    }
    let v = ask(key);
    asked.push((key, v.clone()));
    v
}

/// The gateway's hardware address from the neighbour cache, lowercase
/// `aa:bb:cc:dd:ee:ff`, if it is known yet.
pub fn gateway_mac(route: &Route) -> Option<String> {
    let gw = route.gateway?;
    backend::neighbour_mac(gw, route).filter(|mac| usable_mac(mac))
}

/// Whether a neighbour-cache reading names a real router. An entry still
/// being resolved can carry an all-zero address (Windows keeps one while
/// Wi-Fi reconnects), and all-ones is broadcast: hashed into the network
/// fingerprint either one reads as a different network and then the same
/// one again, which a Windows laptop logged as "Joined a different network" twice
/// a second apart on one router (2026-09-14). Unreadable, not a change.
pub fn usable_mac(mac: &str) -> bool {
    // ASCII hex digits in UTF-8 are always single bytes (< 0x80), so scanning
    // bytes matches `chars().filter(is_ascii_hexdigit)` with zero allocation.
    let mut saw_hex = false;
    let mut all_zero = true;
    let mut all_ff = true;
    for b in mac.bytes() {
        if b.is_ascii_hexdigit() {
            saw_hex = true;
            all_zero &= b == b'0';
            all_ff &= b.eq_ignore_ascii_case(&b'f');
        }
    }
    saw_hex && !all_zero && !all_ff
}

/// What an interface has carried since it came up. Cumulative totals:
/// the caller turns two readings into a rate, and a counter that went
/// backwards resets the window rather than producing a spike.
///
/// Packets are every packet the interface counted, unicast and not, on
/// all three platforms: Linux's `rx_packets`/`tx_packets` and macOS's
/// `ifi_ipackets`/`ifi_opackets` include non-unicast, so Windows adds
/// `InNUcastPkts`/`OutNUcastPkts` to its unicast counters to match.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counters {
    pub rx_bytes: u64,
    pub tx_bytes: u64,
    pub rx_packets: u64,
    pub tx_packets: u64,
}

/// The interface's counters, or `None` if it vanished.
pub fn counters(route: &Route) -> Option<Counters> {
    backend::counters(route)
}

/// Has the platform marked this connection metered? `None` = no answer.
pub fn metered(route: &Route) -> Option<bool> {
    backend::metered(route)
}

/// WinRT's `NetworkCostType` values (`Windows.Networking.Connectivity`),
/// kept here as plain integers so the decision is testable on any platform.
pub const COST_UNKNOWN: i32 = 0;
pub const COST_UNRESTRICTED: i32 = 1;
pub const COST_FIXED: i32 = 2;
pub const COST_VARIABLE: i32 = 3;

/// The metered verdict from a connection cost: `Fixed` or `Variable`, or
/// any of the roaming / over-limit / approaching-limit flags, is metered;
/// `Unrestricted` is not; `Unknown` is no answer. A flag counts even on an
/// "unrestricted" profile, because the flag is the platform saying data
/// costs money right now.
pub fn metered_from_cost(
    cost_type: i32,
    roaming: bool,
    over_limit: bool,
    approaching_limit: bool,
) -> Option<bool> {
    if roaming || over_limit || approaching_limit {
        return Some(true);
    }
    match cost_type {
        COST_UNRESTRICTED => Some(false),
        COST_FIXED | COST_VARIABLE => Some(true),
        _ => None,
    }
}

/// NetworkManager's runtime metered state, from
/// `nmcli -t -f GENERAL.METERED dev show <iface>` (`GENERAL.METERED:<value>`).
///
/// `yes` is the connection profile saying so. `yes (guessed)` is Network
/// Manager's own inference, and every source of it is a connection that
/// costs data: a DHCP lease carrying the `ANDROID_METERED` vendor option
/// (an Android hotspot, whatever subnet it picked), a Wi-Fi access point
/// advertising a network cost above unrestricted, a Bluetooth PANU/DUN link,
/// or a GSM/CDMA modem. NetworkManager's own API documentation says
/// applications "should treat the runtime state NM_METERED_GUESS_YES like
/// NM_METERED_YES" (`nm-dbus-interface.h`). `no` is the profile saying it
/// is not. `no (guessed)` is no evidence either way: it is what a live
/// iPhone hotspot reports (the reference's 0.2.11 finding), so it is no
/// answer rather than a "not metered".
pub fn metered_from_nm(stdout: &str) -> Option<bool> {
    let line = stdout
        .lines()
        .find_map(|l| l.trim().strip_prefix("GENERAL.METERED:"))?;
    match line.trim().to_ascii_lowercase().as_str() {
        "yes" | "yes (guessed)" => Some(true),
        "no" => Some(false),
        _ => None,
    }
}

/// The same from the number itself, the device's `Metered` property
/// (`NMMetered`): 1 yes, 2 no, 3 yes guessed, 4 no guessed, 0 unknown.
pub fn metered_from_nm_state(state: u32) -> Option<bool> {
    match state {
        1 | 3 => Some(true),
        2 => Some(false),
        _ => None,
    }
}

/// The Wi-Fi link's state, where the platform gives it without a location
/// permission (`iw` on Linux, CoreWLAN on macOS, the WLAN API on Windows);
/// `None` on a wired interface, off Wi-Fi, or where nothing is available.
pub fn wifi_link(route: &Route) -> Option<crate::wifi::LinkInfo> {
    if route.kind != IfaceKind::Wifi {
        return None;
    }
    backend::wifi_link(route)
}

/// The air around the Wi-Fi link, once a minute, where the platform gives
/// it without a permission prompt (Linux, 2026-09-24).
/// `own` is the link as last read: its BSSID and frequency pick out our
/// access point and our channel. `None` off Wi-Fi and elsewhere.
pub fn air_report(
    route: &Route,
    own: Option<&crate::wifi::LinkInfo>,
) -> Option<crate::wifi::AirReport> {
    if route.kind != IfaceKind::Wifi {
        return None;
    }
    backend::air_report(route, own)
}

/// The device's UTC offset right now, seconds east of UTC (IST 19800, EST
/// −18000), DST applied; `None` if the platform could not say.
pub fn tz_offset_s() -> Option<i32> {
    backend::tz_offset_s()
}

pub fn os_name() -> &'static str {
    std::env::consts::OS
}

pub fn arch() -> &'static str {
    std::env::consts::ARCH
}

pub fn os_version() -> String {
    backend::os_version()
}

/// This computer's own name, for the sign-in page to suggest as the name
/// it gets in a home (2026-10-24): `COMPUTERNAME` on Windows, the host name
/// without its domain elsewhere (`Home-MacBook-Air.local` is
/// `Home-MacBook-Air`). Empty when there is none; the owner names it.
pub fn computer_name() -> String {
    #[cfg(windows)]
    let name = std::env::var("COMPUTERNAME").unwrap_or_default();
    #[cfg(unix)]
    let name = {
        let mut buf = [0u8; 256];
        // SAFETY: the buffer is ours and its length is passed with it.
        let rc = unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) };
        if rc == 0 {
            let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
            String::from_utf8_lossy(&buf[..end]).into_owned()
        } else {
            String::new()
        }
    };
    #[cfg(not(any(windows, unix)))]
    let name = String::new();
    short_host(&name)
}

fn short_host(name: &str) -> String {
    let name = name.trim();
    let first = name.split('.').next().unwrap_or("");
    if first.is_empty() || first.eq_ignore_ascii_case("localhost") {
        return String::new();
    }
    first.chars().filter(|c| !c.is_control()).take(64).collect()
}

/// The interface the kernel's route lookup for `dest` leaves by, and whether
/// it is a tunnel (`crate::vpn`). Reads the routing table only: nothing is
/// sent. `None` when the platform gave no answer (no route, a failed read).
///
/// Linux: `RTM_GETROUTE` over rtnetlink, the lookup `ip route get` makes,
/// policy rules included; the link type from `/sys/class/net/<if>/type`.
/// macOS: `RTM_GET` on a routing socket, what `route -n get` sends; the link
/// type and point-to-point flag from `NET_RT_IFLIST2`. Windows:
/// `GetBestRoute2` for the interface, `GetIfEntry2` for its `Type`, alias
/// and description.
pub fn egress(dest: IpAddr) -> Option<crate::vpn::Egress> {
    backend::egress(dest)
}

/// Whether this machine reaches `dest` directly on a local network: the
/// kernel's route for it has no next hop and leaves by an interface that is
/// not a tunnel. Such an address is a neighbour on the subscriber's own
/// network, or the machine itself, and no sink may aim a probe at it
/// (security review S12). A tunnel's peer (a VPN, a PPP link to the ISP) is
/// not a neighbour. `false` when the platform gives no answer.
pub fn on_link(dest: IpAddr) -> bool {
    egress(dest).is_some_and(|e| e.gateway.is_none() && e.tunnel.is_none())
}

/// The resolvers the system is configured with, on port 53, in the order
/// the system lists them, for the `dns-common` instrument
/// (`design/dns.md`). Linux reads `/etc/resolv.conf`
/// and, when that names only the systemd-resolved stub, the upstreams in
/// `/run/systemd/resolve/resolv.conf`; macOS reads `/etc/resolv.conf` and
/// asks `scutil --dns` when it is empty; Windows reads the DNS servers of
/// the interface the default route uses (`GetAdaptersAddresses`).
/// Loopback and link-local addresses are dropped ([`resolvers::usable`]);
/// nothing found is an empty list, never a guess.
pub fn resolvers() -> Vec<SocketAddr> {
    resolvers::usable(backend::resolvers())
        .into_iter()
        .map(|ip| SocketAddr::new(ip, resolvers::DNS_PORT))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_destination_is_asked_once_a_pass_whatever_it_answered() {
        let mut asked = Vec::new();
        let mut calls = Vec::new();
        for ip in [1, 2, 1, 1, 2] {
            let got = once(&mut asked, ip, |ip| {
                calls.push(ip);
                (ip == 1).then_some("en0")
            });
            // No route is an answer too.
            assert_eq!(got, (ip == 1).then_some("en0"));
        }
        assert_eq!(calls, [1, 2]);
    }

    /// The live machine's own routes: a pass kept for several rounds answers
    /// what a fresh one does, every round.
    #[test]
    fn a_kept_pass_answers_what_a_fresh_one_does() {
        let ips = ["1.1.1.1", "8.8.8.8", "127.0.0.1", "192.0.2.1", "1.1.1.1"]
            .map(|s| s.parse::<IpAddr>().unwrap());
        let mut pass = RoutePass::new();
        for _ in 0..3 {
            assert_eq!(pass.default_route().unwrap(), default_route().unwrap());
            for ip in ips {
                assert_eq!(pass.egress(ip), egress(ip), "{ip}");
            }
            pass.finish();
        }
    }

    #[test]
    fn networkmanager_metered_counts_its_yes_guess_and_refuses_its_no_guess() {
        assert_eq!(metered_from_nm("GENERAL.METERED:yes\n"), Some(true));
        // An Android hotspot's ANDROID_METERED lease, a costed Wi-Fi AP, a
        // modem: NetworkManager's own advice is to treat this as yes.
        assert_eq!(
            metered_from_nm("GENERAL.METERED:yes (guessed)\n"),
            Some(true)
        );
        assert_eq!(metered_from_nm("GENERAL.METERED:no\n"), Some(false));
        // What a live iPhone hotspot reports: not evidence of "not metered".
        assert_eq!(metered_from_nm("GENERAL.METERED:no (guessed)\n"), None);
        assert_eq!(metered_from_nm("GENERAL.METERED:unknown\n"), None);
        assert_eq!(metered_from_nm(""), None);
        assert_eq!(metered_from_nm("Error: Device 'wlan9' not found.\n"), None);
        // A field that merely contains the words is not the field.
        assert_eq!(metered_from_nm("GENERAL.DEVICE:yes\n"), None);
        assert_eq!(metered_from_nm("GENERAL.METERED:yesterday\n"), None);
    }

    #[test]
    fn networkmanagers_number_means_what_its_words_do() {
        // `NMMetered`, and the words `nmcli` prints for each.
        for (state, words) in [
            (0, "unknown"),
            (1, "yes"),
            (2, "no"),
            (3, "yes (guessed)"),
            (4, "no (guessed)"),
        ] {
            assert_eq!(
                metered_from_nm_state(state),
                metered_from_nm(&format!("GENERAL.METERED:{words}\n")),
                "{words}"
            );
        }
        assert_eq!(metered_from_nm_state(5), None, "a value we do not know");
        assert_eq!(metered_from_nm_state(1), Some(true));
        assert_eq!(metered_from_nm_state(2), Some(false));
    }

    #[test]
    fn cost_type_and_flags_decide_metered_without_guessing() {
        assert_eq!(
            metered_from_cost(COST_UNRESTRICTED, false, false, false),
            Some(false)
        );
        assert_eq!(
            metered_from_cost(COST_FIXED, false, false, false),
            Some(true)
        );
        assert_eq!(
            metered_from_cost(COST_VARIABLE, false, false, false),
            Some(true)
        );
        assert_eq!(
            metered_from_cost(COST_UNKNOWN, false, false, false),
            None,
            "unknown is no answer"
        );
        assert_eq!(
            metered_from_cost(99, false, false, false),
            None,
            "a value we do not know is no answer"
        );
        assert_eq!(
            metered_from_cost(COST_UNRESTRICTED, true, false, false),
            Some(true),
            "roaming"
        );
        assert_eq!(
            metered_from_cost(COST_UNRESTRICTED, false, true, false),
            Some(true),
            "over the limit"
        );
        assert_eq!(
            metered_from_cost(COST_UNRESTRICTED, false, false, true),
            Some(true),
            "approaching it"
        );
        assert_eq!(
            metered_from_cost(COST_UNKNOWN, false, false, true),
            Some(true),
            "a flag beats an unknown type"
        );
    }
}

#[cfg(test)]
mod usable_mac_tests {
    use super::usable_mac;

    #[test]
    fn a_neighbour_entry_being_resolved_is_not_a_router() {
        assert!(usable_mac("aa:bb:cc:dd:ee:01"));
        assert!(usable_mac("00:11:22:33:44:55"));
        assert!(!usable_mac(""));
        assert!(!usable_mac("00:00:00:00:00:00"));
        assert!(!usable_mac("00-00-00-00-00-00"));
        assert!(!usable_mac("ff:ff:ff:ff:ff:ff"));
        assert!(!usable_mac("FF:FF:FF:FF:FF:FF"));
        assert!(!usable_mac(":::"));
        assert!(!usable_mac("fF:Ff"));
        assert!(usable_mac("00:00:ff"));
        assert!(usable_mac("02:00:00:00:00:01"));
    }
}

#[cfg(test)]
mod computer_name_tests {
    use super::{computer_name, short_host};

    #[test]
    fn a_host_name_is_shortened_to_the_computers_own_name() {
        // Built from its parts: a dotted literal reads as a host to the
        // egress test.
        let mac = ["Home-MacBook-Air", "local"].join(".");
        assert_eq!(short_host(&mac), "Home-MacBook-Air");
        assert_eq!(short_host("desk.office.example"), "desk");
        assert_eq!(short_host(" DESKTOP-4KQ2 "), "DESKTOP-4KQ2");
        assert_eq!(short_host("localhost"), "");
        assert_eq!(short_host(""), "");
        assert_eq!(short_host(&"x".repeat(300)).len(), 64);
        // Whatever this machine is called, the answer is short and plain.
        let own = computer_name();
        assert!(own.len() <= 64 * 4 && !own.contains('.'), "{own}");
    }
}
