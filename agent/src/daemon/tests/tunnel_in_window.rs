//! A minute row carries `vpn` when a tunnel carried the scored probes at
//! any moment of its window (`design/vpn.md`: a minute through a
//! VPN is never the ISP's). The row used to read the tunnel once, at the
//! flush: a VPN up for 46 to 95 seconds left the rows either side of the
//! one flushed while it was up with no `vpn`, and those minutes were
//! scored under the ISP's name.

use super::*;
use hopsense_core::vpn::{Egress as TunnelEgress, TunnelType};

fn stored_rows(h: &Harness) -> Vec<MinuteRow> {
    h.d.store.minutes_since(0).unwrap()
}

fn vpn_interval_starts(h: &Harness) -> Vec<i64> {
    h.events()
        .into_iter()
        .filter(|e| e.kind == "vpn")
        .map(|e| e.ts)
        .collect()
}

/// Run until the next minute row is flushed.
fn run_past_flush(h: &mut Harness, feed: impl Fn(&str) -> Option<f64> + Copy) {
    let rows = h.rows();
    for _ in 0..(130.0 / TICK_S) as usize {
        h.run_for(TICK_S, feed);
        if h.rows() > rows {
            break;
        }
    }
    assert!(h.rows() > rows, "a row was flushed");
}

/// The fault: a tunnel comes up and goes down inside one minute, before the
/// flush. The row flushed after it says the tunnel carried it, in the shape
/// it had and with its interval's start; the row after, whose window never
/// saw it, says nothing.
#[test]
fn a_tunnel_up_and_gone_inside_one_minute_still_marks_that_minute() {
    let mut h = harness(false);
    run_past_flush(&mut h, replies);
    assert!(stored_rows(&h)[0].vpn.is_none(), "no tunnel, no label");

    h.run_for(5.0, replies);
    h.net.tunnel_everything("ppp0", TunnelType::Ppp);
    h.run_for(2.0, replies);
    assert!(h.d.vpn.is_some(), "measuring through the tunnel");
    h.run_for(30.0, replies);
    h.net.untunnel();
    h.run_for(2.0, replies);
    assert!(h.d.vpn.is_none(), "the tunnel is gone before the flush");
    run_past_flush(&mut h, replies);

    let rows = stored_rows(&h);
    let row = rows.last().unwrap();
    let v = row
        .vpn
        .as_ref()
        .expect("the minute a tunnel carried says so");
    assert_eq!(v.iface, "ppp0");
    assert_eq!(v.scope, vpn::Scope::Full);
    assert_eq!(v.via.len(), 4);
    assert_eq!(vec![v.since], vpn_interval_starts(&h));

    run_past_flush(&mut h, replies);
    assert!(
        stored_rows(&h).last().unwrap().vpn.is_none(),
        "the next minute never saw the tunnel"
    );
}

/// A split tunnel gone before the flush is kept in the shape it had when
/// it was seen: partly, two of four.
#[test]
fn a_split_tunnel_gone_before_the_flush_keeps_its_shape() {
    let mut h = harness(false);
    run_past_flush(&mut h, replies);
    h.run_for(5.0, replies);
    h.net.route_address(
        "1.1.1.1",
        Some(TunnelEgress {
            iface: "wg0".into(),
            index: 40,
            gateway: None,
            tunnel: Some(TunnelType::Wireguard),
        }),
    );
    h.run_for(3.0, replies);
    assert!(h.d.vpn.is_some());
    h.run_for(20.0, replies);
    h.net.untunnel();
    h.run_for(2.0, replies);
    assert!(h.d.vpn.is_none());
    run_past_flush(&mut h, replies);
    let rows = stored_rows(&h);
    let v = rows.last().unwrap().vpn.as_ref().expect("partly carried");
    assert_eq!(v.scope, vpn::Scope::Partial);
    assert_eq!((v.via.len(), v.probed), (2, 4));
}

/// The rows either side of a short tunnel: the one flushed while it was up
/// says so, as it always did, and so does the one whose window saw it go.
/// A tunnel up for the whole minute is that minute's; one that comes up
/// after a flush belongs to the next row only.
#[test]
fn the_rows_either_side_of_a_short_tunnel_both_say_it_carried_them() {
    let mut h = harness(false);
    run_past_flush(&mut h, replies);
    // Up right after this flush: the row just written knows nothing of it.
    h.net.tunnel_everything("wg0", TunnelType::Wireguard);
    h.run_for(2.0, replies);
    assert!(h.d.vpn.is_some());
    assert!(
        stored_rows(&h)[0].vpn.is_none(),
        "it came up after the flush"
    );
    // Up across the whole next minute.
    run_past_flush(&mut h, replies);
    assert!(
        stored_rows(&h).last().unwrap().vpn.is_some(),
        "the whole minute"
    );
    // Up across a flush and gone twenty seconds into the next window.
    run_past_flush(&mut h, replies);
    h.run_for(18.0, replies);
    h.net.untunnel();
    h.run_for(2.0, replies);
    assert!(h.d.vpn.is_none());
    let before = stored_rows(&h).len();
    run_past_flush(&mut h, replies);
    let rows = stored_rows(&h);
    assert!(rows[before - 1].vpn.is_some(), "flushed while it was up");
    assert_eq!(
        rows[before].vpn.as_ref().map(|v| v.iface.as_str()),
        Some("wg0"),
        "the minute that saw it go"
    );
    run_past_flush(&mut h, replies);
    assert!(stored_rows(&h).last().unwrap().vpn.is_none());
}

/// A seam inside the window invents nothing: the samples from before it
/// are dropped, so a tunnel seen only before it carried none of the row's.
/// A gap of ten seconds (a seam, not an absence) and a step of the clock
/// back both end the interval where watching did; the tunnel is gone when
/// watching resumes, and the row flushed after says no tunnel.
#[test]
fn a_tunnel_seen_only_before_a_seam_marks_no_row_after_it() {
    for step_back in [false, true] {
        let mut h = harness(false);
        run_past_flush(&mut h, replies);
        h.net.tunnel_everything("wg0", TunnelType::Wireguard);
        h.run_for(2.0, replies);
        assert!(h.d.vpn.is_some());
        h.run_for(10.0, replies);
        h.net.untunnel();
        if step_back {
            h.clock.step_wall(-30.0);
            h.run_for(TICK_S, replies);
        } else {
            h.clock.advance(10.0);
            let t = h.now();
            h.d.tick(t);
        }
        h.run_for(3.0, replies);
        assert!(h.d.vpn.is_none(), "step back {step_back}");
        let before = stored_rows(&h).len();
        run_past_flush(&mut h, replies);
        let rows = stored_rows(&h);
        assert!(
            rows[before..].iter().all(|r| r.vpn.is_none()),
            "step back {step_back}: {:?}",
            rows[before..].iter().map(|r| &r.vpn).collect::<Vec<_>>()
        );
    }
}

/// A pause that ends the interval and outlasts the minute leaves nothing
/// for the first row after it; a run that never saw a tunnel never says one.
#[test]
fn a_pause_and_a_run_without_a_tunnel_invent_none() {
    let mut h = harness(false);
    run_past_flush(&mut h, replies);
    h.net.tunnel_everything("wg0", TunnelType::Wireguard);
    h.run_for(3.0, replies);
    assert!(h.d.vpn.is_some());
    let paused_at = h.now();
    h.shared.pause_for(paused_at, 600.0);
    h.run_blank(130.0);
    h.net.untunnel();
    h.shared.resume();
    h.run_for(3.0, replies);
    let before = stored_rows(&h).len();
    run_past_flush(&mut h, replies);
    run_past_flush(&mut h, replies);
    assert!(stored_rows(&h)[before..].iter().all(|r| r.vpn.is_none()));

    let mut plain = harness(false);
    for _ in 0..3 {
        run_past_flush(&mut plain, replies);
    }
    assert!(stored_rows(&plain).iter().all(|r| r.vpn.is_none()));
}
