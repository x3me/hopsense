//! The version notice: what the sink says is the latest agent, kept beside
//! the enrolment so the tray and `status` can show "update available".
//! Where the agent can install an update (macOS through its signed helper,
//! `autoupdate`; Linux in-process, `linuxupdate`) it does; elsewhere a
//! click opens the download page in the browser.

use hopsense_core::store::Store;
use hopsense_core::weburl::Target;
use hopsense_core::wire::AgentVersion;
use serde::{Deserialize, Serialize};

pub const META_UPDATE: &str = "update_notice";
/// How often `GET /v1/version` is asked, beside the answer that rides on
/// every ingest response.
pub const VERSION_CHECK_EVERY_S: f64 = 6.0 * 3600.0;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct UpdateNotice {
    pub latest: String,
    #[serde(default)]
    pub download_url: Option<String>,
    #[serde(default)]
    pub sha256: Option<String>,
    #[serde(default)]
    pub notes_url: Option<String>,
    #[serde(default)]
    pub min_supported: Option<String>,
    /// When the sink last told us, unix seconds.
    #[serde(default)]
    pub checked_ts: i64,
}

impl UpdateNotice {
    pub fn from_wire(a: &AgentVersion, now: i64) -> UpdateNotice {
        UpdateNotice {
            latest: a.latest.clone(),
            download_url: a.download_url.clone(),
            sha256: a.sha256.clone(),
            notes_url: a.notes_url.clone(),
            min_supported: a.min_supported.clone(),
            checked_ts: now,
        }
    }

    /// The notice with every address the launch policy refuses taken out,
    /// for a device enrolled with `sink` (`hopsense_core::weburl`), and a
    /// sentence for each refusal, naming the reason and never the address.
    ///
    /// Applied before a notice is kept, whether it came from the sink or
    /// from the store. A refused address falls back to `previous`'s for the
    /// same version, so a bad answer does not erase a good one; with no
    /// such address it is dropped, and the tray's Update item stays greyed.
    /// An address the sink did not send stays absent. The caller logs the
    /// refusals: the same notice arrives with every upload, and the same
    /// sentence once a minute is noise, not news.
    pub fn vetted(
        mut self,
        sink: Option<&str>,
        previous: Option<&UpdateNotice>,
    ) -> (UpdateNotice, Vec<String>) {
        let same = previous.filter(|p| p.latest == self.latest);
        let mut refused = Vec::new();
        let mut vet = |field: &str, value: Option<String>, kept: Option<&String>| {
            let value = value?;
            match Target::Download.check(&value, sink) {
                Ok(_) => Some(value),
                Err(why) => {
                    refused.push(format!(
                        "the sink's {field} address was refused and not kept: {why}"
                    ));
                    kept.filter(|k| Target::Download.check(k, sink).is_ok())
                        .cloned()
                }
            }
        };
        self.download_url = vet(
            "download",
            self.download_url.take(),
            same.and_then(|p| p.download_url.as_ref()),
        );
        self.notes_url = vet(
            "release notes",
            self.notes_url.take(),
            same.and_then(|p| p.notes_url.as_ref()),
        );
        (self, refused)
    }

    /// The same notice, whenever each was heard.
    pub fn same_offer(&self, other: &UpdateNotice) -> bool {
        let timeless = |n: &UpdateNotice| UpdateNotice {
            checked_ts: 0,
            ..n.clone()
        };
        timeless(self) == timeless(other)
    }

    /// Is `latest` newer than the running agent?
    pub fn available(&self, running: &str) -> bool {
        compare_versions(&self.latest, running) == std::cmp::Ordering::Greater
    }

    /// Is the running agent below the sink's floor?
    pub fn required(&self, running: &str) -> bool {
        self.min_supported
            .as_deref()
            .is_some_and(|m| compare_versions(running, m) == std::cmp::Ordering::Less)
    }

    pub fn load(store: &Store) -> Option<UpdateNotice> {
        store
            .meta_get(META_UPDATE)
            .ok()
            .flatten()
            .and_then(|j| serde_json::from_str(&j).ok())
    }

    pub fn save(&self, store: &Store) {
        if let Ok(j) = serde_json::to_string(self) {
            let _ = store.meta_set(META_UPDATE, &j);
        }
    }
}

/// Parse `x.y.z[-pre][+build]` into numeric parts; anything unparsable is
/// zero, so a garbage "latest" never reads as newer than a real version.
pub fn parse_version(v: &str) -> [u64; 3] {
    let core = v.trim().trim_start_matches('v');
    let core = core.split(['-', '+']).next().unwrap_or("");
    let mut out = [0u64; 3];
    for (i, part) in core.split('.').take(3).enumerate() {
        out[i] = part.parse().unwrap_or(0);
    }
    out
}

pub fn compare_versions(a: &str, b: &str) -> std::cmp::Ordering {
    parse_version(a).cmp(&parse_version(b))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cmp::Ordering::*;

    #[test]
    fn newer_means_greater_and_garbage_is_never_newer() {
        assert_eq!(compare_versions("0.1.1", "0.1.0"), Greater);
        assert_eq!(compare_versions("0.2.0", "0.1.9"), Greater);
        assert_eq!(compare_versions("1.0.0", "0.9.9"), Greater);
        assert_eq!(compare_versions("0.1.0", "0.1.0"), Equal);
        assert_eq!(compare_versions("v0.1.0", "0.1.0"), Equal);
        assert_eq!(
            compare_versions("0.1.0-rc1", "0.1.0"),
            Equal,
            "pre-release tags are ignored"
        );
        assert_eq!(
            compare_versions("latest", "0.1.0"),
            Less,
            "garbage is 0.0.0"
        );
        assert_eq!(compare_versions("", "0.1.0"), Less);
        let n = UpdateNotice {
            latest: "0.1.2".into(),
            min_supported: Some("0.1.1".into()),
            ..UpdateNotice::default()
        };
        assert!(n.available("0.1.0"));
        assert!(!n.available("0.1.2"));
        assert!(!n.available("0.2.0"));
        assert!(n.required("0.1.0"));
        assert!(!n.required("0.1.1"));
        let none = UpdateNotice::default();
        assert!(!none.available("0.1.0"), "an empty notice is no update");
        assert!(!none.required("0.1.0"));
    }

    #[test]
    fn notice_round_trips_through_the_store() {
        let s = Store::open_in_memory().unwrap();
        assert_eq!(UpdateNotice::load(&s), None);
        let n = UpdateNotice {
            latest: "0.1.3".into(),
            download_url: Some("https://sink.example/dl".into()),
            checked_ts: 42,
            ..UpdateNotice::default()
        };
        n.save(&s);
        assert_eq!(UpdateNotice::load(&s), Some(n));
    }

    const SINK: Option<&str> = Some("https://sink.example");

    fn notice(latest: &str, download: Option<&str>, notes: Option<&str>) -> UpdateNotice {
        UpdateNotice {
            latest: latest.into(),
            download_url: download.map(str::to_string),
            notes_url: notes.map(str::to_string),
            checked_ts: 42,
            ..UpdateNotice::default()
        }
    }

    #[test]
    fn a_hostile_download_address_is_not_kept_and_a_good_one_is() {
        for hostile in [
            "file:///C:/Windows/System32/calc.exe",
            "ms-appinstaller:?source=https://evil.example/setup",
            "https://evil.example/setup.exe",
            "http://sink.example/download/windows/x86_64",
            "https://u:p@sink.example/download/windows/x86_64",
        ] {
            let (v, refused) = notice("0.2.0", Some(hostile), Some(hostile)).vetted(SINK, None);
            assert_eq!(refused.len(), 2, "{hostile}: both refusals are reported");
            assert!(
                refused.iter().all(|r| !r.contains(hostile)),
                "a refusal names the reason, not the address: {refused:?}"
            );
            assert_eq!(v.download_url, None, "{hostile}");
            assert_eq!(v.notes_url, None, "{hostile}");
            assert_eq!(v.latest, "0.2.0", "the version news itself stays");
        }
        let good = notice(
            "0.2.0",
            Some("https://sink.example/download/windows/x86_64"),
            Some("https://sink.example/releases/0.2.0"),
        );
        assert_eq!(good.clone().vetted(SINK, None), (good.clone(), vec![]));
        assert_eq!(
            good.clone().vetted(None, None).0.download_url,
            None,
            "nothing to hold it to before enrolment"
        );
    }

    #[test]
    fn a_refused_address_falls_back_to_the_last_good_one_for_the_same_version() {
        let kept = notice(
            "0.2.0",
            Some("https://sink.example/download/windows/x86_64"),
            None,
        );
        let hostile = notice("0.2.0", Some("file:///etc/passwd"), None);
        assert_eq!(
            hostile.clone().vetted(SINK, Some(&kept)).0.download_url,
            kept.download_url,
            "a bad answer does not erase a good address"
        );
        let newer = notice("0.3.0", Some("file:///etc/passwd"), None);
        assert_eq!(
            newer.vetted(SINK, Some(&kept)).0.download_url,
            None,
            "but an older version's installer is never offered for a newer one"
        );
        let silent = notice("0.2.0", None, None);
        assert_eq!(
            silent.vetted(SINK, Some(&kept)).0.download_url,
            None,
            "an address the sink stopped sending is not resurrected"
        );
    }
}
