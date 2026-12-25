//! The network fingerprint: which network a sample was taken on, without
//! describing it. Port of the fingerprint rule decided for the multi-platform
//! agent (gateway IP + gateway MAC + interface id + interface type, never the
//! SSID or BSSID, which are location-gated on every desktop platform) and of
//! `nexthopd/net.py::tether_from_gateway` / `TETHER_RANGES`.

use std::net::{IpAddr, Ipv4Addr};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::wire::NetworkKind;

/// Gateway ranges that phone and desktop tethering hand out. Port of
/// `net.TETHER_RANGES` (0.2.11): each is fixed by its vendor.
pub const TETHER_RANGES: [(&str, &str, &str); 4] = [
    ("172.20.10.0/28", "ios", "iPhone"),
    ("192.168.43.0/24", "android", "Phone"),
    ("192.168.42.0/24", "android", "Phone"),
    ("192.168.137.0/24", "windows", "Hotspot"),
];

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tether {
    pub kind: String,
    pub label: String,
}

fn in_cidr(addr: Ipv4Addr, cidr: &str) -> bool {
    let (net, bits) = match cidr.split_once('/') {
        Some((n, b)) => (n, b),
        None => return false,
    };
    let (Ok(net), Ok(bits)) = (net.parse::<Ipv4Addr>(), bits.parse::<u32>()) else {
        return false;
    };
    if bits > 32 {
        return false;
    }
    let mask: u32 = if bits == 0 {
        0
    } else {
        u32::MAX << (32 - bits)
    };
    (u32::from(addr) & mask) == (u32::from(net) & mask)
}

/// Port of `net.tether_from_gateway`: is this gateway a phone sharing its
/// connection? Pure.
pub fn tether_from_gateway(gateway: &str) -> Option<Tether> {
    let addr: IpAddr = gateway.parse().ok()?;
    let IpAddr::V4(v4) = addr else { return None };
    for (cidr, kind, label) in TETHER_RANGES {
        if in_cidr(v4, cidr) {
            return Some(Tether {
                kind: kind.into(),
                label: label.into(),
            });
        }
    }
    None
}

/// What a minute row's `metered` says: the platform marked the connection
/// metered, OR the network is a phone sharing its connection. A tether is
/// metered by construction — someone's mobile plan pays for it — whether or
/// not the operating system noticed; before 2026-09-13 the wire carried the
/// platform's answer alone, so a macOS or Linux iPhone hotspot sent
/// `metered: false` beside `kind: "tether"`. Pure.
pub fn metered_on(platform: Option<bool>, kind: Option<NetworkKind>) -> bool {
    platform == Some(true) || kind == Some(NetworkKind::Tether)
}

/// `Private`, `Tether` or `Public`, from the gateway address alone. There is
/// no "unknown": without a gateway there is no network to classify, and the
/// minute row carries `network: null`.
pub fn network_kind(gateway: &str) -> NetworkKind {
    if tether_from_gateway(gateway).is_some() {
        return NetworkKind::Tether;
    }
    match gateway.parse::<IpAddr>() {
        Ok(IpAddr::V4(v4)) => {
            if v4.is_private() || v4.is_link_local() || v4.is_loopback() {
                NetworkKind::Private
            } else if in_cidr(v4, "100.64.0.0/10") {
                // Carrier-grade NAT space: not the user's own router either
                // way, but not public.
                NetworkKind::Private
            } else {
                NetworkKind::Public
            }
        }
        Ok(IpAddr::V6(v6)) => {
            let seg = v6.segments()[0];
            if v6.is_loopback() || (seg & 0xfe00) == 0xfc00 || (seg & 0xffc0) == 0xfe80 {
                NetworkKind::Private
            } else {
                NetworkKind::Public
            }
        }
        // Not an address at all: a router of some kind is still the nearest
        // thing, and never a public one.
        Err(_) => NetworkKind::Private,
    }
}

/// The first 16 hex characters of
/// SHA-256(salt ‖ gateway_ip ‖ gateway_mac ‖ iface_id ‖ iface_type), each
/// field NUL-terminated so a shift between fields cannot collide. Stable
/// per device and per network; meaningless across devices because of the
/// per-device salt.
pub fn fingerprint(
    salt: &[u8],
    gateway_ip: &str,
    gateway_mac: &str,
    iface_id: &str,
    iface_type: &str,
) -> String {
    let mut h = Sha256::new();
    h.update(salt);
    h.update([0u8]);
    for field in [
        gateway_ip,
        gateway_mac.to_ascii_lowercase().as_str(),
        iface_id,
        iface_type,
    ] {
        h.update(field.as_bytes());
        h.update([0u8]);
    }
    let digest = h.finalize();
    hex::encode(&digest[..8])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tether_ranges() {
        assert_eq!(tether_from_gateway("172.20.10.1").unwrap().kind, "ios");
        assert_eq!(tether_from_gateway("172.20.0.1"), None); // the hotel gateway
        assert_eq!(tether_from_gateway("192.168.43.1").unwrap().kind, "android");
        assert_eq!(
            tether_from_gateway("192.168.137.1").unwrap().label,
            "Hotspot"
        );
        assert_eq!(tether_from_gateway("not-an-ip"), None);
        assert_eq!(network_kind("192.168.1.1"), NetworkKind::Private);
        assert_eq!(network_kind("172.20.10.1"), NetworkKind::Tether);
        assert_eq!(network_kind("203.0.113.1"), NetworkKind::Public);
        assert_eq!(network_kind("100.72.1.1"), NetworkKind::Private);
        assert_eq!(
            serde_json::to_string(&NetworkKind::Tether).unwrap(),
            "\"tether\""
        );
    }

    #[test]
    fn a_tether_is_metered_whatever_the_platform_says_and_nothing_else_is_invented() {
        assert!(metered_on(None, Some(NetworkKind::Tether)));
        assert!(metered_on(Some(false), Some(NetworkKind::Tether)));
        assert!(metered_on(Some(true), Some(NetworkKind::Private)));
        assert!(!metered_on(Some(false), Some(NetworkKind::Private)));
        assert!(!metered_on(None, Some(NetworkKind::Public)));
        assert!(!metered_on(None, None));
        // The hotel gateway beside the iOS range is not a phone, so it is
        // not metered on that account.
        assert!(!metered_on(None, Some(network_kind("172.20.0.1"))));
        assert!(metered_on(None, Some(network_kind("172.20.10.1"))));
    }

    #[test]
    fn fingerprint_is_stable_and_salted() {
        let a = fingerprint(b"salt-a", "192.168.1.1", "AA:BB:CC:DD:EE:FF", "3", "wifi");
        let b = fingerprint(b"salt-a", "192.168.1.1", "aa:bb:cc:dd:ee:ff", "3", "wifi");
        let c = fingerprint(b"salt-b", "192.168.1.1", "aa:bb:cc:dd:ee:ff", "3", "wifi");
        let d = fingerprint(
            b"salt-a",
            "192.168.1.1",
            "aa:bb:cc:dd:ee:ff",
            "3",
            "ethernet",
        );
        assert_eq!(a.len(), 16);
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert_ne!(a, d);
    }
}
