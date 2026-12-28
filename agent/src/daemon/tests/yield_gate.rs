//! An engine's yield asked just before heavy work (design/engine.md): no
//! speed check starts beside the agent it gives way to, whatever the
//! minute's watch has not seen yet.

use super::*;

#[test]
fn an_engine_starts_no_speed_check_beside_the_agent_it_gives_way_to() {
    let mut h = harness(false);
    let mut y = Yield::new();
    h.d.set_yield_gate(Some(y.gate.clone()));
    y.hold();
    h.run_for(CONTENT_AFTER_NETWORK_CHANGE_S + 2.0, replies);
    assert_eq!(h.content.count(), 0, "no check beside HopSense");
    assert!(y.gave_way(), "the loop stops and says why");
}

#[test]
fn with_nobody_to_give_way_to_the_check_starts_as_before() {
    let mut h = harness(false);
    let y = Yield::new();
    h.d.set_yield_gate(Some(y.gate.clone()));
    h.content.hold_next.set(true);
    h.run_for(CONTENT_AFTER_NETWORK_CHANGE_S + 2.0, replies);
    assert_eq!(h.content.count(), 1, "the check started");
    assert!(!y.gave_way());
}
