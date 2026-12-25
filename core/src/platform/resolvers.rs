//! The resolvers the system is configured with, for the `dns-common`
//! instrument (`design/dns.md`): the parsers, pure
//! over text so they are tested on every platform, and the rule for which
//! addresses are worth asking. The reads around them are each backend's
//! (`linux.rs`, `macos.rs`, `win.rs`).
//!
//! The instrument asks a resolver directly so that the device's own cache
//! is bypassed and the resolver's cache counts. A loopback resolver is a
//! cache on this machine (systemd-resolved's stub, a local dnsmasq), so it
//! is skipped, with one exception handled on Linux: when `/etc/resolv.conf`
//! names only the systemd stub, the upstreams it forwards to are read from
//! `/run/systemd/resolve/resolv.conf` instead. A link-local resolver is
//! skipped too: a scoped `fe80::` address cannot be sent to without its
//! interface, and it is the router's own forwarder either way.

use std::net::IpAddr;

/// `nameserver` lines of a `resolv.conf`, in order, comments and options
/// ignored, addresses that do not parse dropped. A scoped IPv6 address
/// (`fe80::1%eth0`) is read without its scope, which the usable rule then
/// drops as link-local.
pub fn parse_resolv_conf(text: &str) -> Vec<IpAddr> {
    text.lines()
        .map(|l| l.split(['#', ';']).next().unwrap_or("").trim())
        .filter_map(|l| l.strip_prefix("nameserver"))
        .filter(|rest| rest.starts_with([' ', '\t']))
        .filter_map(|rest| rest.split_whitespace().next())
        .filter_map(parse_ip)
        .collect()
}

/// `scutil --dns`: the `nameserver[N] : address` lines of the first
/// resolver block, which is the one unscoped lookups use. Later blocks are
/// mDNS, scoped and per-domain resolvers; the second section ("for scoped
/// queries") repeats the first per interface.
pub fn parse_scutil_dns(text: &str) -> Vec<IpAddr> {
    let mut out = Vec::new();
    let mut in_first = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with("resolver #") {
            if in_first {
                break;
            }
            in_first = true;
            continue;
        }
        if !in_first {
            continue;
        }
        let Some(rest) = line.strip_prefix("nameserver[") else {
            continue;
        };
        let Some((_, value)) = rest.split_once(':') else {
            continue;
        };
        if let Some(ip) = parse_ip(value.trim()) {
            out.push(ip);
        }
    }
    out
}

/// The systemd-resolved stub addresses (`resolved.conf(5)`,
/// `DNSStubListenerExtra` aside): the only loopback resolvers with a
/// known upstream list behind them.
pub fn is_systemd_stub(ip: &IpAddr) -> bool {
    matches!(
        ip,
        IpAddr::V4(v4) if v4.octets() == [127, 0, 0, 53] || v4.octets() == [127, 0, 0, 54]
    )
}

/// Whether a `resolv.conf` list is the systemd-resolved stub and nothing
/// else, in which case the upstream file is the list to read.
pub fn only_systemd_stub(found: &[IpAddr]) -> bool {
    !found.is_empty() && found.iter().all(is_systemd_stub)
}

/// The Linux decision over both files, pure so the stub case is tested
/// without them: `etc` is `/etc/resolv.conf`, `systemd` reads
/// `/run/systemd/resolve/resolv.conf` only when it is needed.
pub fn linux_resolvers(etc: &str, systemd: impl FnOnce() -> Option<String>) -> Vec<IpAddr> {
    let found = parse_resolv_conf(etc);
    if only_systemd_stub(&found) {
        return systemd()
            .map(|text| parse_resolv_conf(&text))
            .unwrap_or_default();
    }
    found
}

/// A resolver worth asking directly: not this machine, not a link-local
/// address. Duplicates are dropped, first occurrence kept.
pub fn usable(found: Vec<IpAddr>) -> Vec<IpAddr> {
    let mut out: Vec<IpAddr> = Vec::new();
    for ip in found {
        let keep = match ip {
            IpAddr::V4(v4) => {
                !v4.is_loopback()
                    && !v4.is_link_local()
                    && !v4.is_unspecified()
                    && !v4.is_multicast()
                    && !v4.is_broadcast()
            }
            IpAddr::V6(v6) => {
                !v6.is_loopback()
                    && !v6.is_unspecified()
                    && !v6.is_multicast()
                    && (v6.segments()[0] & 0xffc0) != 0xfe80
            }
        };
        if keep && !out.contains(&ip) {
            out.push(ip);
        }
    }
    out
}

/// The port a resolver listens on.
pub const DNS_PORT: u16 = 53;

/// An address as a resolver file writes it, the IPv6 scope (`%eth0`)
/// dropped.
fn parse_ip(s: &str) -> Option<IpAddr> {
    let s = s.split('%').next().unwrap_or(s);
    s.parse::<IpAddr>().ok()
}

/// A small system file, read whole up to `max` bytes; `None` when it is
/// missing or unreadable, which for a resolver file means no resolver.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn read_file_bounded(path: &str, max: usize) -> Option<String> {
    use std::io::Read;
    let mut f = std::fs::File::open(path).ok()?;
    let mut s = String::new();
    f.by_ref().take(max as u64).read_to_string(&mut s).ok()?;
    Some(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    #[test]
    fn resolv_conf_nameservers_are_read_in_order_past_comments_and_options() {
        let text = "# Generated by NetworkManager\n\
                    search lan home.example\n\
                    nameserver 192.168.1.1\n\
                    nameserver\t203.0.113.53  # the ISP's\n\
                    options edns0 trust-ad\n\
                    nameserver 2001:db8::53\n\
                    ; nameserver 203.0.113.9\n\
                    nameservers 203.0.113.10\n\
                    nameserver not-an-address\n";
        assert_eq!(
            parse_resolv_conf(text),
            vec![ip("192.168.1.1"), ip("203.0.113.53"), ip("2001:db8::53")]
        );
        assert!(parse_resolv_conf("").is_empty());
        assert!(parse_resolv_conf("search lan\noptions ndots:1\n").is_empty());
    }

    #[test]
    fn a_scoped_ipv6_nameserver_is_read_without_its_scope_and_then_dropped_as_link_local() {
        let found = parse_resolv_conf("nameserver fe80::1%wlan0\nnameserver 2001:db8::1\n");
        assert_eq!(found, vec![ip("fe80::1"), ip("2001:db8::1")]);
        assert_eq!(usable(found), vec![ip("2001:db8::1")]);
    }

    #[test]
    fn the_systemd_stub_alone_means_the_upstream_file_and_a_mixed_list_does_not() {
        let stub = "# This file is managed by man:systemd-resolved(8). Do not edit.\n\
                    nameserver 127.0.0.53\n\
                    options edns0 trust-ad\n\
                    search lan\n";
        let upstream = "nameserver 203.0.113.53\nnameserver 198.51.100.53\n";
        assert_eq!(
            linux_resolvers(stub, || Some(upstream.to_string())),
            vec![ip("203.0.113.53"), ip("198.51.100.53")]
        );
        assert_eq!(
            linux_resolvers("nameserver 127.0.0.54\n", || Some(upstream.to_string())),
            vec![ip("203.0.113.53"), ip("198.51.100.53")]
        );
        // The stub with no upstream file behind it: nothing, never the
        // stub itself, which would time the device's own cache.
        assert!(linux_resolvers(stub, || None).is_empty());
        assert!(usable(linux_resolvers(stub, || Some(String::new()))).is_empty());
        // A file that names the stub beside a real resolver is not the
        // stub case: the upstream file is not read, the loopback is
        // dropped, the real one stays.
        let mixed = "nameserver 127.0.0.53\nnameserver 192.168.1.1\n";
        let read = std::cell::Cell::new(false);
        let found = linux_resolvers(mixed, || {
            read.set(true);
            Some(upstream.to_string())
        });
        assert!(!read.get(), "the upstream file was read for a mixed list");
        assert_eq!(usable(found), vec![ip("192.168.1.1")]);
        // No file at all, or a plain one, is itself.
        assert!(linux_resolvers("", || Some(upstream.to_string())).is_empty());
        assert_eq!(
            linux_resolvers("nameserver 192.168.1.1\n", || panic!("not needed")),
            vec![ip("192.168.1.1")]
        );
    }

    #[test]
    fn loopback_link_local_and_repeated_resolvers_are_not_asked() {
        let found = vec![
            ip("127.0.0.1"),
            ip("127.0.0.53"),
            ip("::1"),
            ip("169.254.1.1"),
            ip("fe80::1"),
            ip("0.0.0.0"),
            ip("224.0.0.251"),
            ip("192.168.1.1"),
            ip("192.168.1.1"),
            ip("2001:db8::53"),
            ip("203.0.113.53"),
        ];
        assert_eq!(
            usable(found),
            vec![ip("192.168.1.1"), ip("2001:db8::53"), ip("203.0.113.53")]
        );
    }

    const SCUTIL: &str = "DNS configuration\n\
\n\
resolver #1\n\
  search domain[0] : lan\n\
  nameserver[0] : 192.168.1.1\n\
  nameserver[1] : 2001:db8::1\n\
  nameserver[2] : fe80::1%en0\n\
  if_index : 12 (en0)\n\
  flags    : Request A records, Request AAAA records\n\
  reach    : 0x00020002 (Reachable,Directly Reachable Address)\n\
\n\
resolver #2\n\
  domain   : local\n\
  options  : mdns\n\
  timeout  : 5\n\
  flags    : Request A records, Request AAAA records\n\
  reach    : 0x00000000 (Not Reachable)\n\
  order    : 300000\n\
\n\
resolver #3\n\
  nameserver[0] : 203.0.113.9\n\
  domain   : corp.example\n\
\n\
DNS configuration (for scoped queries)\n\
\n\
resolver #1\n\
  search domain[0] : lan\n\
  nameserver[0] : 203.0.113.10\n\
  if_index : 12 (en0)\n\
  flags    : Scoped, Request A records, Request AAAA records\n\
  reach    : 0x00020002 (Reachable,Directly Reachable Address)\n";

    #[test]
    fn scutil_dns_gives_the_first_resolver_block_only() {
        let found = parse_scutil_dns(SCUTIL);
        assert_eq!(
            found,
            vec![ip("192.168.1.1"), ip("2001:db8::1"), ip("fe80::1")],
            "the per-domain and scoped blocks are not the system's resolvers"
        );
        assert_eq!(usable(found), vec![ip("192.168.1.1"), ip("2001:db8::1")]);
        assert!(parse_scutil_dns("DNS configuration\n\n").is_empty());
        assert!(parse_scutil_dns("").is_empty());
        // A first block with no nameserver (no network) is nothing, not
        // the next block's servers.
        let offline = "DNS configuration\n\nresolver #1\n  domain : local\n  options : mdns\n\nresolver #2\n  nameserver[0] : 203.0.113.9\n";
        assert!(parse_scutil_dns(offline).is_empty());
    }
}
