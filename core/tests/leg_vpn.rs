//! The tunnel wording is the shared spec's, read through `hopsense_core::vpn`
//! — a core module, not part of the pure model that `leg::TUNNEL` now lives
//! in, so this one assertion moved here with the crate split.

use hopsense_core::leg::{TUNNEL, WAN};
use hopsense_core::vpn;

/// The tunnel wording is the shared spec's (`spec/vpn.json`), word for
/// word, and no tunnel string names the ISP.
#[test]
fn the_tunnel_wording_is_the_shared_spec_and_never_names_the_isp() {
    let s = &vpn::strings().strings;
    assert_eq!(TUNNEL.leg, "tunnel");
    assert_eq!(TUNNEL.outage_detail, s.event_tunnel_outage_detail);
    assert_eq!(TUNNEL.disruption_detail, s.event_tunnel_disruption_detail);
    assert_eq!(
        TUNNEL.alarm,
        (
            s.notify_tunnel_down_title.as_str(),
            s.notify_tunnel_down_body.as_str()
        )
    );
    assert_eq!(
        TUNNEL.recovered,
        (
            s.notify_tunnel_recovered_title.as_str(),
            s.notify_tunnel_recovered_body.as_str()
        )
    );
    assert_eq!(TUNNEL.quiet_kind, WAN.quiet_kind);
    for text in [
        TUNNEL.outage_detail,
        TUNNEL.alarm.0,
        TUNNEL.alarm.1,
        TUNNEL.recovered.0,
        TUNNEL.recovered.1,
        TUNNEL.disruption_detail,
    ] {
        assert!(!text.contains("ISP"), "{text}");
    }
    assert!(
        WAN.alarm.1.contains("ISP"),
        "the WAN wording is the one that may"
    );
}
