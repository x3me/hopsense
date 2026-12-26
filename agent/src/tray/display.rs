//! What the tray icon shows on Linux (2026-12-25): the index as digits, or
//! the arc gauge alone, Nexthop's `displayMode` (digits, icon only). The
//! person's choice, from the details window's Settings: the panel leaves a
//! request (`panel-tray.json`), the agent keeps the choice in the history's
//! `meta` and says it back in `live.json`'s `tray_display`, the way the
//! notification switches go (`crate::notices`). Digits unless turned off
//! (`design/bar-icon.md`).
//!
//! Only Linux draws digits: the macOS menu bar and the Windows tray keep
//! the gauge, and their `live.json` carries no `tray_display`, so their
//! Settings has no switch.

use std::path::Path;

use hopsense_core::store::Store;
use serde::{Deserialize, Serialize};

/// Where the choice lives between restarts.
pub const META_TRAY_DISPLAY: &str = "tray_display";
/// The panel's request to change it, in the state directory.
pub const REQUEST: &str = "panel-tray.json";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TrayDisplay {
    /// The index as digits in the band's colour; the mark while there is
    /// no index.
    #[default]
    Digits,
    /// The arc gauge, as on every platform before.
    Icon,
}

impl TrayDisplay {
    /// What was saved, or digits. An unreadable value is not a choice.
    pub fn load(store: &Store) -> Self {
        store
            .meta_get(META_TRAY_DISPLAY)
            .ok()
            .flatten()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, store: &Store) -> Result<(), String> {
        let json = serde_json::to_string(self).map_err(|e| e.to_string())?;
        store
            .meta_set(META_TRAY_DISPLAY, &json)
            .map_err(|e| e.to_string())
    }

    /// What `live.json` says on this platform: the choice where it is one,
    /// nothing where the tray has no digits to show.
    pub fn published(self) -> Option<Self> {
        cfg!(target_os = "linux").then_some(self)
    }
}

/// The panel's request, taken once: the file is removed whatever it holds,
/// and only a whole, recent request is acted on, as the notices' is. The
/// file is opened without following a link and read only while it is a
/// regular file of at most 4 KB.
pub fn take_request(state_dir: &Path, now: f64) -> Option<TrayDisplay> {
    let path = state_dir.join(REQUEST);
    let read = hopsense_core::support::read_state_file(&path, 4096);
    if !matches!(read, Ok(None)) {
        let _ = std::fs::remove_file(&path);
    }
    let bytes = read.ok()??;
    #[derive(Deserialize)]
    struct Request {
        kind: String,
        t: f64,
        display: TrayDisplay,
    }
    let req = serde_json::from_slice::<Request>(&bytes).ok()?;
    if req.kind != "tray" || !req.t.is_finite() || now - req.t > 600.0 || req.t - now > 60.0 {
        return None;
    }
    Some(req.display)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn digits_unless_turned_off_and_kept_between_restarts() {
        let s = Store::open_in_memory().unwrap();
        assert_eq!(TrayDisplay::load(&s), TrayDisplay::Digits);
        TrayDisplay::Icon.save(&s).unwrap();
        assert_eq!(TrayDisplay::load(&s), TrayDisplay::Icon);
        s.meta_set(META_TRAY_DISPLAY, "\"sparkles\"").unwrap();
        assert_eq!(TrayDisplay::load(&s), TrayDisplay::Digits);
        assert_eq!(
            serde_json::to_string(&TrayDisplay::Icon).unwrap(),
            "\"icon\""
        );
        assert_eq!(
            TrayDisplay::Icon.published().is_some(),
            cfg!(target_os = "linux")
        );
    }

    #[test]
    fn a_request_is_taken_once_and_only_whole_and_recent() {
        let dir = tempfile::tempdir().unwrap();
        let put = |body: &str| std::fs::write(dir.path().join(REQUEST), body).unwrap();
        put(r#"{"kind":"tray","t":1000.0,"display":"icon"}"#);
        assert_eq!(take_request(dir.path(), 1001.0), Some(TrayDisplay::Icon));
        assert!(!dir.path().join(REQUEST).exists());
        assert_eq!(take_request(dir.path(), 1001.0), None);
        put(r#"{"kind":"tray","t":1000.0,"display":"icon"}"#);
        assert_eq!(take_request(dir.path(), 2000.0), None, "stale");
        put(r#"{"kind":"notices","t":1000.0,"display":"icon"}"#);
        assert_eq!(take_request(dir.path(), 1001.0), None, "not ours");
        put(r#"{"kind":"tray","t":1000.0,"display":"big"}"#);
        assert_eq!(take_request(dir.path(), 1001.0), None, "not a choice");
        put(&format!(
            r#"{{"kind":"tray","t":1000.0,"display":"icon","pad":"{}"}}"#,
            "x".repeat(5000)
        ));
        assert_eq!(take_request(dir.path(), 1001.0), None, "too long");
        assert!(!dir.path().join(REQUEST).exists());
        #[cfg(unix)]
        {
            let target = dir.path().join("elsewhere.json");
            std::fs::write(&target, r#"{"kind":"tray","t":1000.0,"display":"icon"}"#).unwrap();
            std::os::unix::fs::symlink(&target, dir.path().join(REQUEST)).unwrap();
            assert_eq!(
                take_request(dir.path(), 1001.0),
                None,
                "never through a link"
            );
            assert!(target.exists(), "the link's target is left alone");
        }
    }
}
