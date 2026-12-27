//! `hopsense-agent settings` as a person runs it: `get` reads and makes no
//! state folder, `set` keeps a value within its bounds and refuses one
//! outside them with exit 2, writing nothing.

use std::path::Path;
use std::process::Command;

fn agent(state: &Path) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_hopsense-agent"));
    c.arg("--state-dir").arg(state);
    c
}

fn text(out: &std::process::Output) -> String {
    String::from_utf8(out.stdout.clone()).unwrap()
}

#[test]
fn settings_are_read_without_a_folder_and_kept_within_their_bounds() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("state");

    let out = agent(&state).arg("settings").output().unwrap();
    assert!(out.status.success(), "{out:?}");
    // The tray icon's switch is Linux's alone (2026-12-26).
    let icon = if cfg!(target_os = "linux") {
        "tray_icon on\n"
    } else {
        ""
    };
    assert_eq!(
        text(&out),
        format!(
            "plan_down_mbps none\nplan_up_mbps none\ncheck_interval_min default\nmetered_checks off\n\
             {icon}notify_outages on\nnotify_wifi on\nnotify_quality on\n"
        )
    );
    assert!(!state.exists(), "reading made a state folder");

    let out = agent(&state)
        .args(["settings", "set", "plan_down_mbps", "300"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(text(&out), "plan_down_mbps 300\n");

    let out = agent(&state)
        .args(["settings", "set", "check_interval_min", "5"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    let err = String::from_utf8(out.stderr).unwrap();
    assert!(err.contains("check_interval_min"), "{err}");

    let out = agent(&state)
        .args(["settings", "set", "speed", "fast"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2), "{out:?}");

    let out = agent(&state)
        .args(["settings", "get", "plan_down_mbps"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(text(&out), "plan_down_mbps 300\n");
    let out = agent(&state)
        .args(["settings", "get", "check_interval_min"])
        .output()
        .unwrap();
    assert_eq!(
        text(&out),
        "check_interval_min default\n",
        "the refused value was not kept"
    );
}

/// The notification switches and, on Linux, the tray icon through the same
/// command (2026-12-26): set and read back; the icon refused in words
/// where it is the only way in, and never handed back to a default.
#[test]
fn the_switches_and_the_tray_icon_are_settings() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("state");
    let out = agent(&state)
        .args(["settings", "set", "notify_wifi", "off"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(text(&out), "notify_wifi off\n");
    let out = agent(&state)
        .args(["settings", "get", "notify_wifi"])
        .output()
        .unwrap();
    assert_eq!(text(&out), "notify_wifi off\n");
    let out = agent(&state)
        .args(["settings", "set", "tray_icon", "off"])
        .output()
        .unwrap();
    if !cfg!(target_os = "linux") {
        assert_eq!(out.status.code(), Some(2), "{out:?}");
        let err = String::from_utf8(out.stderr).unwrap();
        assert!(err.contains("only on Linux"), "{err}");
        return;
    }
    assert!(out.status.success(), "{out:?}");
    let said = text(&out);
    assert!(said.starts_with("tray_icon off\n"), "{said}");
    assert!(
        said.contains("hopsense-agent open"),
        "how to get in: {said}"
    );
    let out = agent(&state)
        .args(["settings", "set", "tray_icon", "default"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2), "no reset: {out:?}");
    let out = agent(&state)
        .args(["settings", "get", "tray_icon"])
        .output()
        .unwrap();
    assert_eq!(text(&out), "tray_icon off\n");
}
