//! The minute row says whom each DNS instrument asked (2026-12-10,
//! `design/dns.md`). A probe's `dns-common` moved to its
//! second server after one lost sample and read it for twenty hours, 0.3 ms
//! where the first read 5, and nothing in the row said the server had
//! changed. The row says it only where the sink's configuration lets it:
//! `whose` and `changed` for a hosted home, the address too for an ISP, and
//! nothing for a sink from before, which refuses a word in `observed`.

use super::*;
use hopsense_core::probe::dns_server::Say;
use hopsense_core::vpn::Egress;
use std::net::{IpAddr, Ipv4Addr};

fn isp_resolver() -> IpAddr {
    IpAddr::V4(Ipv4Addr::new(198, 51, 100, 53))
}

fn google() -> IpAddr {
    IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8))
}

fn router() -> IpAddr {
    IpAddr::V4(Ipv4Addr::new(192, 168, 1, 1))
}

/// A configuration with both DNS instruments, saying `say`.
fn dns_config(version: u64, say: Option<Say>) -> ProbeConfig {
    let mut cfg = config_v(version, "198.51.100.9", false);
    for (key, kind, target) in [
        ("dns-resolver", Kind::Dns, "dns.example"),
        ("dns-common", Kind::DnsCommon, ""),
    ] {
        cfg.internet.push(InstrumentCfg {
            key: key.into(),
            kind,
            target: target.into(),
            port: None,
            sni: None,
            path: None,
            observed: true,
        });
    }
    cfg.dns_server = say;
    cfg
}

/// Feed every instrument for `seconds`, noting on the DNS instruments'
/// trails the server `common` names for that time and the router as the
/// system's first configured server, as their threads do.
fn run_noting(h: &mut Harness, seconds: f64, common: impl Fn(f64) -> (IpAddr, Option<Egress>)) {
    let steps = (seconds / TICK_S).round() as usize;
    for _ in 0..steps {
        h.clock.advance(TICK_S);
        let t = h.now();
        for key in h.prober.keys() {
            h.prober.feed(&key, t, Some(5.0));
            let Some(trail) = h.prober.trail(&key) else {
                continue;
            };
            let (ip, egress) = if key == "dns-common" {
                common(t)
            } else {
                (router(), None)
            };
            trail.lock().unwrap().asked(t, ip, egress);
        }
        h.d.tick(t);
    }
}

fn started(say: Option<Say>) -> Harness {
    let mut h = harness(true);
    h.d.apply_probe_config(dns_config(2, say));
    h.run_for(1.0, replies);
    h
}

fn last_line(h: &Harness) -> serde_json::Value {
    let row = h.d.store.last_minute().unwrap().unwrap();
    serde_json::to_value(&row).unwrap()
}

#[test]
fn an_isp_sink_gets_whose_server_and_its_address_and_a_move_within_the_minute_is_changed() {
    let mut h = started(Some(Say::Address));
    // A whole minute on the ISP's resolver.
    run_noting(&mut h, 120.0, |_| (isp_resolver(), None));
    let j = last_line(&h);
    let common = &j["observed"]["dns-common"];
    assert_eq!(common["whose"], "server", "{common}");
    assert_eq!(common["resolver"], isp_resolver().to_string());
    assert!(common.get("changed").is_none(), "one server: {common}");
    let fresh = &j["observed"]["dns-resolver"];
    assert_eq!(
        fresh["whose"], "router",
        "the first configured is the router: {fresh}"
    );
    assert_eq!(fresh["resolver"], router().to_string());
    assert!(common["p50"].is_number(), "the figures stay flat");
    // The next minute moves to a public resolver half way through: the row
    // names the last server and says it changed.
    let row_ts = h.d.store.last_minute().unwrap().unwrap().ts as f64;
    let half = row_ts + 60.0 + 30.0;
    run_noting(&mut h, 60.0, |t| {
        if t < half {
            (isp_resolver(), None)
        } else {
            (google(), None)
        }
    });
    let j = last_line(&h);
    let common = &j["observed"]["dns-common"];
    assert_eq!(common["whose"], "public", "{common}");
    assert_eq!(common["resolver"], google().to_string());
    assert_eq!(common["changed"], true);
}

#[test]
fn a_hosted_home_gets_whose_server_and_never_its_address() {
    let mut h = started(Some(Say::Whose));
    run_noting(&mut h, 120.0, |_| (google(), None));
    let j = last_line(&h);
    let common = &j["observed"]["dns-common"];
    assert_eq!(common["whose"], "public");
    assert!(common.get("resolver").is_none(), "no address: {common}");
    assert!(j["observed"]["dns-resolver"].get("resolver").is_none());
    // Nor on the wire.
    let line = h.minute_lines().last().cloned().unwrap_or_default();
    assert!(!line.contains("\"resolver\""), "{line}");
    assert!(!line.contains(&google().to_string()), "{line}");
}

#[test]
fn a_sink_that_does_not_say_it_reads_them_gets_nothing_new() {
    let mut h = started(None);
    run_noting(&mut h, 120.0, |_| (google(), None));
    let j = last_line(&h);
    for key in ["dns-common", "dns-resolver"] {
        let o = &j["observed"][key];
        assert!(o["p50"].is_number(), "{o}");
        for field in ["whose", "changed", "resolver"] {
            assert!(o.get(field).is_none(), "{key}.{field}: {o}");
        }
    }
}

#[test]
fn a_server_reached_through_a_tunnel_is_the_vpns() {
    let mut h = started(Some(Say::Whose));
    let wg = Egress {
        iface: "wg0".into(),
        index: 40,
        gateway: None,
        tunnel: Some(hopsense_core::vpn::TunnelType::Wireguard),
    };
    run_noting(&mut h, 120.0, move |_| (google(), Some(wg.clone())));
    let j = last_line(&h);
    assert_eq!(j["observed"]["dns-common"]["whose"], "vpn");
}

/// A server change that comes only with the configuration (the sink now
/// says `address`) is taken without a rebuild: nothing measured changed,
/// and a rebuild is a seam.
#[test]
fn a_configuration_that_changes_only_what_is_said_rebuilds_no_probe() {
    let mut h = started(Some(Say::Whose));
    let spawned = h.prober.spawned.borrow().len();
    h.d.apply_probe_config(dns_config(3, Some(Say::Address)));
    assert_eq!(h.d.probe_config.version, 3);
    assert_eq!(h.d.probe_config.dns_server, Some(Say::Address));
    assert_eq!(
        h.prober.spawned.borrow().len(),
        spawned,
        "no probe spawned again"
    );
    run_noting(&mut h, 120.0, |_| (isp_resolver(), None));
    let j = last_line(&h);
    assert_eq!(
        j["observed"]["dns-common"]["resolver"],
        isp_resolver().to_string()
    );
}
