//! Who may install an update from the menu.
//!
//! On macOS the updater is a sibling executable, like the local panel, and
//! only a signed build with a pinned update key offers in-app installation.
//! **On Linux the agent installs itself** (`crate::linuxupdate`,
//! `design/updates.md` decision 6) and has done since that
//! decision — but until 2026-09-21 this module still answered "no" for
//! Linux, so the menu offered *Update available* and opened a download
//! page on a machine that was already updating itself on the sink's
//! schedule. It now answers for both, and the two platforms read the same
//! from a person's side: **Update and restart**. Windows remains
//! notify-only.
use std::path::Path;
#[cfg(target_os = "macos")]
use std::{path::PathBuf, sync::OnceLock};

#[cfg(target_os = "macos")]
pub fn installed() -> Option<&'static Path> {
    static FOUND: OnceLock<Option<PathBuf>> = OnceLock::new();
    FOUND
        .get_or_init(|| {
            let exe = std::env::current_exe().ok()?;
            let root = crate::macbundle::bundle_of(&exe)?;
            let helper = root.root.join("Contents/MacOS/hopsense-updater");
            // A build without a verification key is deliberately notify-only.
            // Fixed executable and argv; never searched for on PATH.
            let status = hopsense_core::platform::subprocess::run_bounded(
                &[helper.to_str()?, "--ready"],
                std::time::Duration::from_secs(2),
                1024,
            )
            .ok()?;
            status.success.then_some(helper)
        })
        .as_deref()
}

/// Linux installs in-process rather than through a sibling helper, so
/// `available()` never asks this there; Windows has neither.
#[cfg(not(target_os = "macos"))]
#[cfg_attr(target_os = "linux", allow(dead_code))]
pub fn installed() -> Option<&'static Path> {
    None
}

/// Whether this build can install an update itself, before the enrolment
/// is considered. macOS asks whether the signed helper is beside it; Linux
/// asks `linuxupdate`, which installs in-process; Windows has neither.
pub fn available() -> bool {
    #[cfg(target_os = "linux")]
    {
        crate::linuxupdate::installable()
    }
    #[cfg(not(target_os = "linux"))]
    {
        installed().is_some()
    }
}

/// Whether the menu installs: a build that can (`helper`), and an https
/// origin to install from (`origin`, `Daemon::update_origin`): the
/// enrolled sink, or with no account the brand's update origin.
pub fn can_install(helper: bool, origin: Option<&str>) -> bool {
    helper && origin.is_some_and(|s| s.starts_with("https://"))
}

/// Install now, because a person asked from the menu. The outcome is
/// recorded as `attended` — *"installed 0.1.28 by hand"* — so the sink can
/// tell it from the schedule's own run (`autoupdate::mode_words`). On
/// macOS the menu asks the loop instead (`Shared::request_update`), which
/// starts the helper with no window (`launch_asked`).
#[cfg(target_os = "linux")]
pub fn launch(state: &Path, origin: Option<&str>) -> Result<(), String> {
    let origin = origin.ok_or("no service to update from")?;
    crate::linuxupdate::launch(state, origin, crate::daemon::AGENT_VERSION, "attended")
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub fn launch(_state: &Path, _origin: Option<&str>) -> Result<(), String> {
    Err("this platform installs nothing from the menu".into())
}

/// The same updater with no window and no click: an owner, an operator or
/// the automatic schedule asked (`design/updates.md`). It
/// runs every check the interactive one does, and leaves its outcome in
/// `update-result.json` for the agent that follows it.
#[cfg(target_os = "macos")]
pub fn launch_unattended(state: &Path, origin: &str) -> Result<(), String> {
    start(state, origin, "--unattended")
}

/// The same run for a person who chose Update in the menu: no window, a
/// line in the menu while it runs, and the outcome recorded as by hand
/// (design/updates.md). The window it replaced waited 90 s
/// with nothing to do, told its user a working install had failed, and its
/// Close button did nothing (2026-09-24).
#[cfg(target_os = "macos")]
pub fn launch_asked(state: &Path, origin: &str) -> Result<(), String> {
    start(state, origin, "--asked")
}

/// Start the helper. It is told the origin to read its feed from, the
/// enrolled sink's or with no account the brand's (2026-12-24), and
/// holds it to the enrolment it finds in the state folder.
#[cfg(target_os = "macos")]
fn start(state: &Path, origin: &str, flag: &str) -> Result<(), String> {
    use std::os::unix::process::CommandExt;
    let binary = installed().ok_or("No signed updater is installed.")?;
    let mut cmd = std::process::Command::new(binary);
    cmd.arg("--state-dir")
        .arg(state)
        .arg("--agent-pid")
        .arg(std::process::id().to_string())
        .arg("--origin")
        .arg(origin);
    cmd.arg(flag);
    cmd.arg("--").args(std::env::args_os().skip(1));
    // The updater must survive bootout of the agent's launchd job. A new
    // process group keeps it out of launchd's cleanup of the old group.
    cmd.process_group(0).stdin(std::process::Stdio::null());
    for (key, _) in std::env::vars_os() {
        if key.to_str().is_some_and(|k| k.starts_with("HOPSENSE_")) {
            cmd.env_remove(key);
        }
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Could not start the updater: {e}"))?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn installation_requires_a_helper_and_an_https_origin() {
        assert!(can_install(true, Some("https://sink.example")));
        for args in [
            (false, Some("https://sink.example")),
            (true, Some("http://192.168.1.2")),
            (true, None),
        ] {
            assert!(!can_install(args.0, args.1));
        }
        // With no account the origin is the brand's: the same rule.
        let brand = crate::autoupdate::origin_for(false, None, Some("https://updates.example"));
        assert!(can_install(true, brand));
        assert!(!can_install(
            true,
            crate::autoupdate::origin_for(false, None, None)
        ));
        // Windows has no in-app installer at all. macOS and Linux both do,
        // but a test binary is not an official build: macOS has no signed
        // helper beside it and Linux has no release key compiled in, so
        // `available()` is false here on every platform and the menu keeps
        // its download link in the tests below.
        assert!(
            !available(),
            "a test build offers no in-app install on any platform"
        );
    }

    /// The Linux arm asks `linuxupdate`, which is the same check the
    /// unattended path makes, minus the enrolment `can_install` adds
    /// (2026-09-21).
    #[test]
    #[cfg(target_os = "linux")]
    fn linux_asks_the_installer_it_actually_uses() {
        assert_eq!(available(), crate::linuxupdate::installable());
        // Without an origin there is nothing to install from, and the caller
        // is told rather than left with a menu item that does nothing.
        assert!(launch(Path::new("/nonexistent"), None).is_err());
    }
}
