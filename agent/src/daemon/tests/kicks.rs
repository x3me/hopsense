//! The `kicks` module on the loop (design/wifi-drops.md): listening while
//! the rule says it runs, which on Linux is by default; stopped by the
//! person's off and by a pause; the cause on an event, and past the upload
//! gate only while the sink's section asks.
// The helpers serve the Linux tests; elsewhere one test asks that nothing
// listens.
#![cfg_attr(not(target_os = "linux"), allow(dead_code, unused_imports))]

use super::*;
use hopsense_core::kicks::Shared;
use hopsense_core::platform::nl80211::{Ending, Mlme};
use hopsense_core::wire::{KicksCfg, Modules};
use std::sync::atomic::Ordering;

const AP1: [u8; 6] = [0x02, 0, 0, 0, 0, 0x01];
const ME: [u8; 6] = [0x02, 0, 0, 0, 0, 0x99];

fn listening(h: &Harness) -> usize {
    h.net.mlme_live.load(Ordering::Relaxed)
}

fn frames(h: &Harness) -> Shared {
    h.net.mlme_frames.borrow().clone().expect("listened")
}

/// On Wi-Fi with a kept configuration that serves `kicks` or not.
fn on_wifi(served: bool) -> Harness {
    let cfg = ProbeConfig {
        version: 5,
        modules: Modules {
            kicks: served.then_some(KicksCfg { enabled: true }),
            ..Modules::default()
        },
        ..ProbeConfig::default()
    };
    let json = serde_json::to_string(&cfg).unwrap();
    let mut h = harness_with(true, T0, |s| {
        s.meta_set(META_PROBE_CONFIG, &json).unwrap();
        s.meta_set(META_PROBE_CONFIG_AGENT, &probe_config_agent_key(false))
            .unwrap();
    });
    h.net.set_route("wlan0", "10.0.0.1", "aa:bb:cc:dd:ee:02");
    h.net.set_link(Some(wifi_link("02:00:00:00:00:01", 400.0)));
    h.d.start();
    h
}

fn person_says(h: &Harness, on: bool) {
    let store = Store::open(&h.d.state_dir.join("history.db")).unwrap();
    hopsense_core::modules::set_choice(
        &store,
        hopsense_core::modules::Here::this(false),
        "kicks",
        on,
    )
    .unwrap();
}

/// A kick, then the next access point, as the kernel would say them.
fn kicked_and_moved(h: &mut Harness) {
    let at = h.now();
    frames(h).lock().unwrap().note(
        at,
        Mlme::Ended {
            frame: Ending::Deauth,
            sa: AP1,
            da: ME,
            reason: 4,
        },
    );
    h.net.set_link(Some(wifi_link("02:00:00:00:00:02", 400.0)));
    h.run_for(3.0, replies);
}

fn roam_lines(h: &Harness) -> Vec<serde_json::Value> {
    h.queued_lines()
        .iter()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .filter(|v| v["type"] == "event" && v["kind"] == "roam")
        .collect()
}

#[cfg(target_os = "linux")]
#[test]
fn it_listens_by_default_and_keeps_the_cause_without_sending_it() {
    let mut h = on_wifi(false);
    h.run_for(3.0, replies);
    assert_eq!(listening(&h), 1, "on by its own default");
    kicked_and_moved(&mut h);
    let roam =
        h.d.store
            .events(1e12, 10, 2e9)
            .unwrap()
            .into_iter()
            .find(|e| e.kind == "roam")
            .unwrap();
    assert!(
        roam.detail
            .starts_with("Kicked by the access point (reason 4: inactivity)"),
        "{}",
        roam.detail
    );
    let lines = roam_lines(&h);
    assert_eq!(lines.len(), 1);
    assert!(
        lines[0].get("cause").is_none(),
        "no sink asked: {}",
        lines[0]
    );
    assert!(
        lines[0]["detail"]
            .as_str()
            .unwrap()
            .starts_with("Roamed to another access point")
    );
    // The envelope names it, and says nothing of a module not served.
    h.run_for(70.0, replies);
    let req = h.sink.requests().last().unwrap().clone();
    assert_eq!(
        req.modules,
        Some(vec!["peak@1".to_string(), "kicks@1".to_string()])
    );
    assert_eq!(req.modules_said, None);
}

#[cfg(target_os = "linux")]
#[test]
fn the_sinks_section_lets_the_cause_leave_and_is_told_on() {
    let mut h = on_wifi(true);
    h.run_for(3.0, replies);
    kicked_and_moved(&mut h);
    let lines = roam_lines(&h);
    assert_eq!(lines[0]["cause"]["by"], "ap");
    assert_eq!(lines[0]["cause"]["reason"], 4);
    assert!(
        !lines[0].to_string().contains("02:00"),
        "no address: {}",
        lines[0]
    );
    h.run_for(70.0, replies);
    let said = h.sink.requests().last().unwrap().modules_said.clone();
    assert_eq!(
        said,
        Some(std::collections::BTreeMap::from([(
            "kicks".to_string(),
            "on".to_string()
        )]))
    );
}

#[cfg(target_os = "linux")]
#[test]
fn the_persons_off_stops_listening_and_a_pause_too() {
    let mut h = on_wifi(true);
    h.run_for(3.0, replies);
    assert_eq!(listening(&h), 1);
    person_says(&h, false);
    h.run_for(crate::modules::kicks::LOOK_EVERY_S + 2.0, replies);
    assert_eq!(listening(&h), 0, "off stops the subscription");
    assert!(h.d.link_watch.kicks.is_none());
    h.d.store.queue_push(TS, "x").unwrap();
    h.run_for(70.0, replies);
    let said = h.sink.requests().last().unwrap().modules_said.clone();
    assert_eq!(
        said,
        Some(std::collections::BTreeMap::from([(
            "kicks".to_string(),
            "off".to_string()
        )]))
    );
    // Their own on brings it back; a pause stops it again, at once.
    person_says(&h, true);
    h.run_for(crate::modules::kicks::LOOK_EVERY_S + 2.0, replies);
    assert_eq!(listening(&h), 1);
    h.shared.pause_for(h.now(), PAUSE_S);
    h.run_for(1.0, replies);
    assert!(h.d.paused);
    assert_eq!(listening(&h), 0, "paused: nothing read");
    h.shared.resume();
    h.run_for(1.0, replies);
    assert_eq!(listening(&h), 1);
}

/// A platform with no notices (macOS, Windows) never asks for them.
#[cfg(not(target_os = "linux"))]
#[test]
fn off_linux_nothing_listens() {
    let mut h = on_wifi(true);
    h.run_for(30.0, replies);
    assert_eq!(listening(&h), 0);
    assert!(h.net.mlme_frames.borrow().is_none());
}
