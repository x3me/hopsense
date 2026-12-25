//! Whom a DNS instrument asked (2026-12-10, `design/dns.md`).
//!
//! A probe's two DNS instruments ask a server this machine is configured
//! with: `dns-common` sends its query to it directly, and `dns` (the
//! fresh-name lookup) asks the system resolver, which asks the first
//! configured server. Which server that was changed a figure fifteenfold on
//! one probe (one lost datagram moved `dns-common` to the second server for
//! twenty hours) and nothing in the minute row said so. So each instrument
//! notes, per sample, the server it asked ([`Trail`]), and the minute row
//! says of the minute's samples whose server it was ([`Whose`]), whether
//! the server changed within the minute, and, where the sink may keep an
//! address, the address.
//!
//! For `dns` the server noted is the system's *first configured* one: the
//! system resolver may ask another, and this machine cannot see which. It
//! is never called the server that answered.

use std::collections::VecDeque;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

use crate::vpn::Egress;

/// Whose DNS server an instrument asked, as this machine can tell.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Whose {
    /// The router's own address.
    Router,
    /// Reached through a tunnel that is not the physical default route.
    Vpn,
    /// One of the public resolvers [`public_operator`] knows, by its
    /// published address.
    Public,
    /// Anything else: an address on the network, the provider's, one set
    /// by hand, which this machine cannot tell apart.
    Server,
}

impl Whose {
    pub const ALL: [Whose; 4] = [Whose::Router, Whose::Vpn, Whose::Public, Whose::Server];

    /// The word on the wire.
    pub fn wire_name(self) -> &'static str {
        match self {
            Whose::Router => "router",
            Whose::Vpn => "vpn",
            Whose::Public => "public",
            Whose::Server => "server",
        }
    }
}

/// The public resolvers by their operators' published addresses, IPv4 and
/// IPv6: `(operator, addresses)`. Built from parts, never from dotted
/// strings: none of these is asked because it is listed here, only named
/// when the system is configured with it (the egress declaration lists
/// what this machine sends to).
fn public_table() -> [(&'static str, [IpAddr; 4]); 3] {
    let v4 = |a, b, c, d| IpAddr::V4(Ipv4Addr::new(a, b, c, d));
    let v6 = |s: [u16; 8]| IpAddr::V6(Ipv6Addr::from(s));
    [
        (
            "cloudflare",
            [
                v4(1, 1, 1, 1),
                v4(1, 0, 0, 1),
                v6([0x2606, 0x4700, 0x4700, 0, 0, 0, 0, 0x1111]),
                v6([0x2606, 0x4700, 0x4700, 0, 0, 0, 0, 0x1001]),
            ],
        ),
        (
            "google",
            [
                v4(8, 8, 8, 8),
                v4(8, 8, 4, 4),
                v6([0x2001, 0x4860, 0x4860, 0, 0, 0, 0, 0x8888]),
                v6([0x2001, 0x4860, 0x4860, 0, 0, 0, 0, 0x8844]),
            ],
        ),
        (
            "quad9",
            [
                v4(9, 9, 9, 9),
                v4(149, 112, 112, 112),
                v6([0x2620, 0xfe, 0, 0, 0, 0, 0, 0xfe]),
                v6([0x2620, 0xfe, 0, 0, 0, 0, 0, 0x9]),
            ],
        ),
    ]
}

/// The public operator whose published resolver `ip` is: `cloudflare`,
/// `google` or `quad9`, or `None`. An IPv4 address written in IPv6
/// (`::ffff:a.b.c.d`) is read as the IPv4 one.
pub fn public_operator(ip: IpAddr) -> Option<&'static str> {
    let ip = match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(ip),
        v4 => v4,
    };
    public_table()
        .into_iter()
        .find(|(_, addrs)| addrs.contains(&ip))
        .map(|(name, _)| name)
}

/// Whose server `resolver` is: `dns_check::whose`'s rule (the tunnel
/// decides first, then the router), and of what that rule calls a server,
/// a public operator's published address is `public`.
pub fn whose(resolver: IpAddr, gateway: Option<IpAddr>, through_tunnel: bool) -> Whose {
    match super::dns_check::whose(resolver, gateway, through_tunnel) {
        super::dns_check::Whose::Vpn => Whose::Vpn,
        super::dns_check::Whose::Router => Whose::Router,
        super::dns_check::Whose::Server if public_operator(resolver).is_some() => Whose::Public,
        super::dns_check::Whose::Server => Whose::Server,
    }
}

/// What the probe configuration lets the minute row say of the DNS server
/// (`dns_server`, 2026-12-10). Absent from the configuration, it says
/// nothing: a sink from before this would refuse a word in `observed`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Say {
    /// `whose` and `changed`: a hosted home's sink.
    Whose,
    /// Those and the server's address: an ISP's sink, which keeps public
    /// addresses whole.
    Address,
}

impl Say {
    /// The configuration's word, or `None` for a word this build does not
    /// know, which says nothing rather than failing the configuration.
    pub fn from_wire(word: &str) -> Option<Say> {
        match word {
            "whose" => Some(Say::Whose),
            "address" => Some(Say::Address),
            _ => None,
        }
    }
}

// ---------------------------------------------------------------- the trail

/// How long a trail keeps what it noted: the minute is read as it closes,
/// so ten minutes is room for a late flush and nothing more.
pub const TRAIL_KEEP_S: f64 = 600.0;
/// At most this many notes, whatever the clock says.
pub const TRAIL_MAX: usize = 256;

/// One sample's server: when the sample started (its series stamp), the
/// address, and the route to it as read when the list was.
#[derive(Debug, Clone, PartialEq)]
struct Asked {
    t: f64,
    resolver: IpAddr,
    egress: Option<Egress>,
}

/// What an instrument's thread noted of the servers it asked, read by the
/// loop at each minute's flush. Bounded by [`TRAIL_KEEP_S`] and
/// [`TRAIL_MAX`].
#[derive(Debug, Default)]
pub struct Trail {
    asked: VecDeque<Asked>,
    changes: VecDeque<f64>,
}

pub type SharedTrail = Arc<Mutex<Trail>>;

pub fn new_trail() -> SharedTrail {
    Arc::new(Mutex::new(Trail::default()))
}

/// The minute's servers, as far as the row says them.
#[derive(Debug, Clone, PartialEq)]
pub struct Seen {
    /// The server the minute's last sample asked.
    pub resolver: IpAddr,
    /// The route to it, when it was read.
    pub egress: Option<Egress>,
    /// The minute's samples asked more than one server, or the configured
    /// list changed within it.
    pub changed: bool,
}

impl Trail {
    fn trim(&mut self, newest: f64) {
        let floor = newest - TRAIL_KEEP_S;
        while self
            .asked
            .front()
            .is_some_and(|a| a.t < floor || self.asked.len() > TRAIL_MAX)
        {
            self.asked.pop_front();
        }
        while self
            .changes
            .front()
            .is_some_and(|&t| t < floor || self.changes.len() > TRAIL_MAX)
        {
            self.changes.pop_front();
        }
    }

    /// A sample stamped `t` asked `resolver`, reached by `egress`.
    pub fn asked(&mut self, t: f64, resolver: IpAddr, egress: Option<Egress>) {
        self.asked.push_back(Asked {
            t,
            resolver,
            egress,
        });
        self.trim(t);
    }

    /// The configured list changed at `t`.
    pub fn list_changed(&mut self, t: f64) {
        self.changes.push_back(t);
        self.trim(t);
    }

    /// The servers of the samples stamped in `[start, end)`, the window the
    /// minute row's series is read over; `None` when no sample noted one.
    pub fn seen(&self, start: f64, end: f64) -> Option<Seen> {
        let mut inside = self.asked.iter().filter(|a| a.t >= start && a.t < end);
        let first = inside.next()?;
        let mut last = first;
        let mut several = false;
        for a in inside {
            several |= a.resolver != first.resolver;
            last = a;
        }
        let list = self.changes.iter().any(|&t| t >= start && t < end);
        Some(Seen {
            resolver: last.resolver,
            egress: last.egress.clone(),
            changed: several || list,
        })
    }
}

/// An instrument's thread's side of the trail: the routes to the servers it
/// asks, read once per list read rather than per sample, and the notes.
pub struct Note {
    trail: SharedTrail,
    egress: Box<dyn Fn(IpAddr) -> Option<Egress> + Send>,
    routes: Vec<(IpAddr, Option<Egress>)>,
}

impl Note {
    pub fn new(
        trail: SharedTrail,
        egress: impl Fn(IpAddr) -> Option<Egress> + Send + 'static,
    ) -> Note {
        Note {
            trail,
            egress: Box::new(egress),
            routes: Vec::new(),
        }
    }

    /// A note nobody reads and no route read: for a caller that has no
    /// minute row to fill.
    pub fn unread() -> Note {
        Note::new(new_trail(), |_| None)
    }

    /// The resolvers were read again at `t`: routes are read afresh from
    /// now, and a different list is noted as a change.
    pub fn list_read(&mut self, t: f64, changed: bool) {
        self.routes.clear();
        if changed {
            if let Ok(mut trail) = self.trail.lock() {
                trail.list_changed(t);
            }
        }
    }

    /// The sample stamped `t` asked `resolver`.
    pub fn asked(&mut self, t: f64, resolver: IpAddr) {
        let egress = match self.routes.iter().find(|(ip, _)| *ip == resolver) {
            Some((_, e)) => e.clone(),
            None => {
                let e = (self.egress)(resolver);
                self.routes.push((resolver, e.clone()));
                e
            }
        };
        if let Ok(mut trail) = self.trail.lock() {
            trail.asked(t, resolver, egress);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn ip(last: u8) -> IpAddr {
        IpAddr::V4(Ipv4Addr::new(203, 0, 113, last))
    }

    fn tunnel_egress() -> Egress {
        Egress {
            iface: "wg0".into(),
            index: 9,
            gateway: None,
            tunnel: Some(crate::vpn::TunnelType::Wireguard),
        }
    }

    #[test]
    fn the_public_operators_are_named_by_their_published_addresses_and_nothing_else() {
        let v4 = |a, b, c, d| IpAddr::V4(Ipv4Addr::new(a, b, c, d));
        assert_eq!(public_operator(v4(1, 1, 1, 1)), Some("cloudflare"));
        assert_eq!(public_operator(v4(1, 0, 0, 1)), Some("cloudflare"));
        assert_eq!(public_operator(v4(8, 8, 8, 8)), Some("google"));
        assert_eq!(public_operator(v4(8, 8, 4, 4)), Some("google"));
        assert_eq!(public_operator(v4(9, 9, 9, 9)), Some("quad9"));
        assert_eq!(public_operator(v4(149, 112, 112, 112)), Some("quad9"));
        let v6 = |s: [u16; 8]| IpAddr::V6(Ipv6Addr::from(s));
        assert_eq!(
            public_operator(v6([0x2606, 0x4700, 0x4700, 0, 0, 0, 0, 0x1111])),
            Some("cloudflare")
        );
        assert_eq!(
            public_operator(v6([0x2001, 0x4860, 0x4860, 0, 0, 0, 0, 0x8844])),
            Some("google")
        );
        assert_eq!(
            public_operator(v6([0x2620, 0xfe, 0, 0, 0, 0, 0, 0xfe])),
            Some("quad9")
        );
        // A mapped IPv4 address is the IPv4 one.
        assert_eq!(
            public_operator(IpAddr::V6(Ipv4Addr::new(8, 8, 8, 8).to_ipv6_mapped())),
            Some("google")
        );
        // Neighbours of a published address are not it.
        assert_eq!(public_operator(v4(8, 8, 8, 9)), None);
        assert_eq!(public_operator(v4(1, 1, 1, 2)), None);
        assert_eq!(public_operator(v4(205, 254, 161, 244)), None);
        assert_eq!(public_operator(ip(1)), None);
    }

    #[test]
    fn the_tunnel_decides_first_then_the_router_then_the_public_addresses() {
        let google = IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8));
        let router = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 1));
        assert_eq!(whose(google, Some(router), true), Whose::Vpn);
        assert_eq!(whose(router, Some(router), true), Whose::Vpn);
        assert_eq!(whose(router, Some(router), false), Whose::Router);
        assert_eq!(whose(google, Some(router), false), Whose::Public);
        // A router that is itself a public address (it is not, but the
        // order must not depend on it) is the router.
        assert_eq!(whose(google, Some(google), false), Whose::Router);
        assert_eq!(whose(ip(1), Some(router), false), Whose::Server);
        assert_eq!(whose(ip(1), None, false), Whose::Server);
        // Every word the wire carries, once.
        let words: Vec<&str> = Whose::ALL.iter().map(|w| w.wire_name()).collect();
        assert_eq!(words, ["router", "vpn", "public", "server"]);
        for w in Whose::ALL {
            assert_eq!(
                serde_json::to_value(w).unwrap(),
                serde_json::json!(w.wire_name())
            );
        }
    }

    #[test]
    fn a_minute_says_its_last_server_and_changed_only_when_its_samples_went_to_two() {
        let mut t = Trail::default();
        assert_eq!(t.seen(0.0, 60.0), None, "nothing noted is nothing said");
        t.asked(1.0, ip(1), None);
        t.asked(11.0, ip(1), None);
        let s = t.seen(0.0, 60.0).unwrap();
        assert_eq!((s.resolver, s.changed), (ip(1), false));
        // The second minute: one sample lost on the first, the rest on the
        // second (the probe of 2026-12-09).
        t.asked(61.0, ip(1), None);
        t.asked(71.0, ip(2), Some(tunnel_egress()));
        t.asked(81.0, ip(2), Some(tunnel_egress()));
        let s = t.seen(60.0, 120.0).unwrap();
        assert_eq!(s.resolver, ip(2), "the last sample's server");
        assert_eq!(s.egress, Some(tunnel_egress()));
        assert!(s.changed);
        // The minute after: on the second throughout, so not changed;
        // the page breaks the line where the server differs from the
        // minute before.
        t.asked(121.0, ip(2), None);
        assert!(!t.seen(120.0, 180.0).unwrap().changed);
        // The window is the series' own: [start, end).
        assert_eq!(t.seen(1.5, 11.0), None);
        assert_eq!(t.seen(11.0, 11.5).unwrap().resolver, ip(1));
    }

    #[test]
    fn a_list_changed_within_the_minute_is_changed_even_on_one_server() {
        let mut t = Trail::default();
        t.asked(1.0, ip(1), None);
        t.list_changed(30.0);
        t.asked(31.0, ip(1), None);
        assert!(t.seen(0.0, 60.0).unwrap().changed);
        assert!(!t.seen(30.5, 60.0).unwrap().changed);
        // A change in a minute with no sample says nothing at all.
        t.list_changed(70.0);
        assert_eq!(t.seen(60.0, 120.0), None);
    }

    #[test]
    fn a_trail_keeps_ten_minutes_and_never_more_than_its_cap() {
        let mut t = Trail::default();
        for i in 0..2000 {
            t.asked(i as f64, ip(1), None);
            t.list_changed(i as f64);
        }
        assert!(t.asked.len() <= TRAIL_MAX + 1, "{}", t.asked.len());
        assert!(t.changes.len() <= TRAIL_MAX + 1);
        assert!(t.asked.iter().all(|a| a.t >= 1999.0 - TRAIL_KEEP_S));
        // A long silence and one sample: the old notes are gone.
        t.asked(10_000.0, ip(2), None);
        assert_eq!(t.asked.len(), 1);
        assert!(t.changes.is_empty());
    }

    #[test]
    fn a_note_reads_each_route_once_per_list_read() {
        let reads = Arc::new(AtomicUsize::new(0));
        let r = reads.clone();
        let trail = new_trail();
        let mut note = Note::new(trail.clone(), move |_| {
            r.fetch_add(1, Ordering::SeqCst);
            Some(tunnel_egress())
        });
        note.asked(1.0, ip(1));
        note.asked(11.0, ip(1));
        note.asked(21.0, ip(2));
        assert_eq!(reads.load(Ordering::SeqCst), 2, "one read a server");
        note.list_read(30.0, false);
        note.asked(31.0, ip(1));
        assert_eq!(
            reads.load(Ordering::SeqCst),
            3,
            "read again after a list read"
        );
        let seen = trail.lock().unwrap().seen(0.0, 60.0).unwrap();
        assert_eq!(seen.egress, Some(tunnel_egress()));
        assert!(seen.changed, "two servers");
        // The same list read again is no change; a different one is.
        note.list_read(61.0, false);
        note.asked(62.0, ip(1));
        assert!(!trail.lock().unwrap().seen(60.0, 120.0).unwrap().changed);
        note.list_read(63.0, true);
        assert!(trail.lock().unwrap().seen(60.0, 120.0).unwrap().changed);
    }

    #[test]
    fn the_configurations_words_are_whose_and_address_and_any_other_says_nothing() {
        assert_eq!(Say::from_wire("whose"), Some(Say::Whose));
        assert_eq!(Say::from_wire("address"), Some(Say::Address));
        assert_eq!(Say::from_wire("Address"), None);
        assert_eq!(Say::from_wire(""), None);
        assert_eq!(
            serde_json::to_value(Say::Address).unwrap(),
            serde_json::json!("address")
        );
    }
}
