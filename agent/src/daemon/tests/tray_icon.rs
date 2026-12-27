//! The Linux tray icon's switch (2026-12-26, design/bar-icon.md, *Hiding
//! the icon*): out of the bar the moment it is turned off, back when it is
//! turned on, measuring either way; off in Nexthop's name only while a
//! reader streams `live`, back once none has for a while; and the
//! notification switches from a terminal, seen as the panel's are.

use super::*;
use crate::settings::{IconChoice, LocalSettings, TRAY_ICON_HERE};

fn live_json(h: &Harness) -> crate::live::Live {
    serde_json::from_str(&std::fs::read_to_string(h.d.state_dir.join("live.json")).unwrap())
        .unwrap()
}

/// What `hopsense-agent settings set` writes: from a connection of its own.
fn from_a_terminal(h: &Harness, edit: impl FnOnce(&Store)) {
    let other = Store::open(&h.d.state_dir.join("history.db")).unwrap();
    edit(&other);
}

/// The plugin's bar widget streaming `live`: its mark, as `stream` writes
/// it every four seconds.
fn widget_reads(h: &Harness) {
    std::fs::write(
        h.d.live_dir.join(hopsense_core::recent::READER_LIVE_FILE),
        format!("{}", h.now()),
    )
    .unwrap();
}

fn hidden(h: &Harness) -> bool {
    h.shared.snapshot().tray_hidden
}

#[test]
fn the_icon_follows_its_setting_at_once_and_measuring_goes_on() {
    let mut h = harness(false);
    h.run_for(70.0, replies);
    assert!(!hidden(&h), "in the bar unless turned off");
    from_a_terminal(&h, |s| {
        LocalSettings {
            tray_icon: Some(IconChoice::Off),
            ..LocalSettings::load(s)
        }
        .save(s)
        .unwrap()
    });
    h.run_for(SETTINGS_LOOK_EVERY_S + LIVE_EVERY_S + 0.5, replies);
    if !TRAY_ICON_HERE {
        assert!(!hidden(&h), "no switch off Linux: the icon is the way in");
        assert!(!live_json(&h).settings.tray_icon_offered);
        return;
    }
    assert!(hidden(&h), "out of the bar within a look");
    let rows = h.rows();
    h.run_for(65.0, replies);
    assert!(h.rows() > rows, "measuring goes on");
    assert!(h.shared.snapshot().index.is_some());
    // The panel's request turns it back on, naming the icon alone.
    std::fs::write(
        h.d.state_dir.join(crate::settings::REQUEST),
        format!(r#"{{"kind":"settings","t":{},"tray_icon":"on"}}"#, h.now()),
    )
    .unwrap();
    h.run_for(LIVE_EVERY_S + 0.5, replies);
    assert!(!hidden(&h), "back in the bar");
    h.run_for(11.0, replies);
    let live = live_json(&h);
    assert!(live.settings.tray_icon_offered);
    assert_eq!(live.settings.chosen.tray_icon, Some(IconChoice::On));
}

/// Hidden in Nexthop's name while its widget reads `live`, and for a
/// while after the last read, so a bar restart never flashes the icon;
/// back once no widget has read for that long, so a plugin taken off the
/// bar never leaves the computer measuring unseen. A person's `on` wins.
#[test]
fn an_icon_hidden_for_nexthop_comes_back_once_no_widget_reads() {
    if !TRAY_ICON_HERE {
        return;
    }
    let mut h = harness(false);
    from_a_terminal(&h, |s| {
        assert_eq!(crate::settings::nexthop_default(s), Ok(true));
    });
    h.run_for(SETTINGS_LOOK_EVERY_S + LIVE_EVERY_S + 0.5, replies);
    assert!(hidden(&h), "hidden from the start, waiting for the widget");
    // The widget streams for ten minutes.
    for _ in 0..150 {
        widget_reads(&h);
        h.run_calm_for(4.0, 2.0, replies);
        assert!(hidden(&h));
    }
    // It goes: hidden through the wait, then back.
    h.run_calm_for(NEXTHOP_READER_GONE_S - 20.0, 2.0, replies);
    assert!(hidden(&h), "a bar's restart is not a plugin gone");
    h.run_calm_for(40.0, 2.0, replies);
    assert!(!hidden(&h), "no widget for five minutes: the icon is back");
    // It returns: hidden again at once.
    widget_reads(&h);
    h.run_for(LIVE_EVERY_S + 0.5, replies);
    assert!(hidden(&h));
    // The person turns the icon on, and it stays, widget or not.
    from_a_terminal(&h, |s| {
        LocalSettings {
            tray_icon: Some(IconChoice::On),
            ..LocalSettings::load(s)
        }
        .save(s)
        .unwrap()
    });
    widget_reads(&h);
    h.run_for(SETTINGS_LOOK_EVERY_S + LIVE_EVERY_S + 0.5, replies);
    assert!(!hidden(&h));
    assert_eq!(crate::settings::nexthop_default(&h.d.store), Ok(false));
}

/// `settings set notify_wifi off` from a terminal reaches the loop as the
/// panel's switch does, and is said back in `live.json`.
#[test]
fn a_notification_switch_set_from_a_terminal_is_seen() {
    let mut h = harness(false);
    h.run_for(5.0, replies);
    from_a_terminal(&h, |s| {
        let all = crate::settings::All::load(s)
            .with(crate::settings::Key::NotifyWifi, "off")
            .unwrap();
        all.save(s, crate::settings::Key::NotifyWifi).unwrap();
    });
    h.run_for(SETTINGS_LOOK_EVERY_S + 11.0, replies);
    let notices = live_json(&h).notices;
    assert!(!notices.wifi, "{notices:?}");
    assert!(notices.outages && notices.quality);
    assert!(!h.d.notice_settings.wifi, "the alerts follow it");
}
