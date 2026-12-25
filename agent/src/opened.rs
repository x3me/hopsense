//! A second copy, opened by a person, asks the running one to show its
//! window (macOS, since 2026-10-16).
//!
//! macOS tells a running app that it was opened again (tao's
//! `Event::Reopen`), but only the copy it knows by that bundle: one opened
//! from somewhere else, such as the disk image beside the installed app,
//! starts as a second process, finds `agent.lock` held and ends. Before it
//! ends it leaves `open-request.json`, written whole, and the running tray
//! takes it on its next tick: read, removed, and honoured only while fresh,
//! so a request left as the running copy quit never opens a window at the
//! next login.

use std::path::Path;

pub const REQUEST_FILE: &str = "open-request.json";

/// The running copy takes a request within a second; one older than this
/// is nobody waiting. Also how far ahead a request may be dated, for a
/// clock set between the two copies' reads.
const MAX_AGE_S: f64 = 60.0;

/// Ask the copy that holds the lock to show its window.
pub fn ask(state_dir: &Path, now: f64) -> std::io::Result<()> {
    hopsense_core::atomic::write(
        &state_dir.join(REQUEST_FILE),
        serde_json::json!({ "t": now }).to_string().as_bytes(),
        hopsense_core::atomic::Claim::Replace,
    )
}

/// Take the request, if there is one: `true` when it asks now. Whatever is
/// there is removed, fresh or not, so a request is answered once.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn take(state_dir: &Path, now: f64) -> bool {
    let path = state_dir.join(REQUEST_FILE);
    let Ok(mut file) = std::fs::File::open(&path) else {
        return false;
    };
    let read = hopsense_core::wire::read_capped(&mut file, 256);
    drop(file);
    let _ = std::fs::remove_file(&path);
    #[derive(serde::Deserialize)]
    struct Request {
        t: f64,
    }
    let Ok((bytes, false)) = read else {
        return false;
    };
    let Ok(req) = serde_json::from_slice::<Request>(&bytes) else {
        return false;
    };
    req.t.is_finite() && now - req.t <= MAX_AGE_S && req.t - now <= MAX_AGE_S
}

/// Drop a request a dialog already answered: a copy opened while the
/// enrolment dialog was up asked for what was on screen.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn discard(state_dir: &Path) {
    let _ = std::fs::remove_file(state_dir.join(REQUEST_FILE));
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: f64 = 1_792_147_740.0;

    #[test]
    fn a_request_is_taken_once() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!take(dir.path(), NOW), "no file, no request");
        ask(dir.path(), NOW - 1.0).unwrap();
        assert!(take(dir.path(), NOW));
        assert!(!dir.path().join(REQUEST_FILE).exists(), "taken is removed");
        assert!(!take(dir.path(), NOW), "and answered once");
    }

    #[test]
    fn a_stale_request_opens_nothing_and_is_removed() {
        let dir = tempfile::tempdir().unwrap();
        // Left as the running copy quit, read at the next login.
        ask(dir.path(), NOW - 3600.0).unwrap();
        assert!(!take(dir.path(), NOW));
        assert!(!dir.path().join(REQUEST_FILE).exists());
        // At the edge, and a clock a little behind the asking copy's.
        ask(dir.path(), NOW - MAX_AGE_S).unwrap();
        assert!(take(dir.path(), NOW));
        ask(dir.path(), NOW + 5.0).unwrap();
        assert!(take(dir.path(), NOW));
        ask(dir.path(), NOW + 2.0 * MAX_AGE_S).unwrap();
        assert!(!take(dir.path(), NOW), "dated far ahead is not now");
    }

    #[test]
    fn anything_else_in_the_file_opens_nothing_and_is_removed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(REQUEST_FILE);
        for body in [
            &b"not json"[..],
            b"{}",
            b"{\"t\":\"soon\"}",
            b"{\"t\":null}",
            &[b'x'; 1024][..],
        ] {
            std::fs::write(&path, body).unwrap();
            assert!(
                !take(dir.path(), NOW),
                "{:?}",
                String::from_utf8_lossy(body)
            );
            assert!(!path.exists());
        }
    }

    /// Every start HopSense makes of its own bundle says `run`, so that only
    /// a person's opening shows a window: the relaunch for the local-network
    /// question, the launch agent's fallback after a failed bootstrap, the
    /// updater's relaunch, and the one-line installer's start when it did
    /// not connect. The one bare `open` is the moved copy's first start,
    /// which is the person's own opening of the disk image's copy.
    #[test]
    fn every_start_of_the_bundle_by_hopsense_itself_says_run() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        for (file, opens, form) in [
            (
                "src/tray/platform/mod.rs",
                1,
                r#"exec /usr/bin/open "$0" --args run"#,
            ),
            ("src/autostart.rs", 1, r#"/usr/bin/open \"$4\" --args run""#),
            (
                "../updater/src/macos.rs",
                1,
                r#"&[self.bundle.as_os_str(), "--args".as_ref(), "run".as_ref()],"#,
            ),
            // The moved copy's first start, bare on purpose.
            ("src/macinstall.rs", 1, r#"/usr/bin/open \"$2\";"#),
        ] {
            let text = std::fs::read_to_string(root.join(file)).unwrap();
            assert_eq!(text.matches("/usr/bin/open").count(), opens, "{file}");
            assert!(text.contains(form), "{file} opens the bundle as {form}");
        }
        let install = std::fs::read_to_string(root.join("packaging/web-install.sh")).unwrap();
        assert!(install.contains(
            "if [ -n \"$CONNECTED\" ]; then\n      open \"$APP\" || fail \"could not open $APP.\"\n    \
             else\n      open \"$APP\" --args run || fail"
        ));
        assert_eq!(install.matches("open \"$APP\"").count(), 2);
    }

    #[test]
    fn a_discarded_request_is_gone() {
        let dir = tempfile::tempdir().unwrap();
        ask(dir.path(), NOW).unwrap();
        discard(dir.path());
        assert!(!take(dir.path(), NOW));
        discard(dir.path());
    }
}
