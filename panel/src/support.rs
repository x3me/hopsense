//! The report editor is an explicit exception to the panel's local-only
//! measurement view. Preparing/saving never sends; sending uses the core's
//! assigned-sink client after a separate confirmation. No webview fetch.
use crate::{Dismiss, Paths, decide, dismiss};
use hopsense_core::reportfile;
use hopsense_core::support::{self, Receipt, Report};
use serde::Serialize;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

#[derive(Default)]
pub struct State {
    pub active: AtomicBool,
    generation: AtomicU64,
    prepared: Mutex<Option<Report>>,
    /// Opened by the tray's "Download a report…" (`--download`,
    /// 2026-10-16): the window starts at that view ([`download_intent`]).
    download: AtomicBool,
}

impl State {
    pub fn with_download(download: bool) -> State {
        State {
            download: AtomicBool::new(download),
            ..State::default()
        }
    }
}

/// Whether the window was opened at "Download a report". Once: a page that
/// reloads does not ask again.
#[tauri::command]
pub fn download_intent(state: tauri::State<'_, Arc<State>>) -> bool {
    state.download.swap(false, Ordering::SeqCst)
}

/// A report file just saved, as the window is told it: where it went, and
/// what the message sent with it says (2026-10-16). The window and the
/// headline are the file's own, so the message and hopsense.net/report,
/// which reads the file in its own offset, give the same hour and the same
/// sentence. The page's address comes with them (`read_at`), so the window
/// names no address of its own.
#[derive(Debug, Serialize)]
pub struct Saved {
    path: String,
    name: String,
    from: i64,
    to: i64,
    tz_offset_s: i32,
    headline: String,
    read_at: &'static str,
}

impl Saved {
    fn of(path: &std::path::Path, file: &reportfile::Report) -> Saved {
        Saved {
            path: path.to_string_lossy().into_owned(),
            name: path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
            from: file.window.from,
            to: file.window.to,
            tz_offset_s: file.tz_offset_s,
            headline: file.summary.headline.clone(),
            read_at: crate::REPORT_READER,
        }
    }
}
#[derive(Serialize)]
pub struct Preview {
    report: Report,
    destination: Option<String>,
    bytes: usize,
}

#[tauri::command]
pub fn support_mode(
    enabled: bool,
    state: tauri::State<'_, Arc<State>>,
    gate: tauri::State<'_, Dismiss>,
    cache: tauri::State<'_, Arc<Mutex<crate::PanelCache>>>,
) {
    state.active.store(enabled, Ordering::SeqCst);
    state.generation.fetch_add(1, Ordering::SeqCst);
    if enabled {
        crate::release_panel_store(&cache);
    }
    if let Ok(mut p) = state.prepared.lock() {
        *p = None;
    }
    let _ = decide(&gate, dismiss::Event::Used);
}
#[tauri::command]
pub async fn support_prepare(
    description: String,
    category: String,
    hours: u32,
    paths: tauri::State<'_, Arc<Paths>>,
    state: tauri::State<'_, Arc<State>>,
) -> Result<Preview, String> {
    let paths = paths.inner().clone();
    let state = state.inner().clone();
    let generation = state.generation.fetch_add(1, Ordering::SeqCst) + 1;
    tauri::async_runtime::spawn_blocking(move || {
        let now = hopsense_core::wire::unix_now();
        #[cfg(target_os = "macos")]
        let logs = dirs::home_dir()
            .map(|h| h.join("Library/Logs").join(&paths.brand))
            .unwrap_or_else(|| paths.state_dir.clone());
        #[cfg(not(target_os = "macos"))]
        let logs = paths.state_dir.clone();
        let report = support::collect(
            &paths.state_dir,
            &logs,
            env!("CARGO_PKG_VERSION"),
            &category,
            &description,
            hours,
            now,
        )?;
        let preview = Preview {
            bytes: report.bytes(now)?.len(),
            destination: support::destination(&paths.state_dir),
            report: report.clone(),
        };
        let mut prepared = state
            .prepared
            .lock()
            .map_err(|_| "Cannot prepare report.")?;
        if generation != state.generation.load(Ordering::SeqCst)
            || !state.active.load(Ordering::SeqCst)
        {
            return Err("Report preparation canceled.".into());
        }
        *prepared = Some(report);
        Ok(preview)
    })
    .await
    .map_err(|_| "Cannot prepare report.".to_owned())?
}
fn prepared(state: &State, id: &str) -> Result<Report, String> {
    state
        .prepared
        .lock()
        .map_err(|_| "Cannot read the prepared report.")?
        .as_ref()
        .filter(|r| r.id == id)
        .cloned()
        .ok_or_else(|| "Prepare and review a report first.".into())
}
/// Download report writes a report file (`report/1`, spec/report-v1.md,
/// 2026-09-28): the reviewed report inside it as its `support`, and the
/// connection's measurements over the same window, the networks used with
/// their public addresses, and HopSense's reading of them, which an ISP can
/// open at hopsense.net/report. Send is unchanged: it sends the reviewed
/// report alone, which carries no address.
#[tauri::command]
pub async fn support_save(
    id: String,
    state: tauri::State<'_, Arc<State>>,
    paths: tauri::State<'_, Arc<Paths>>,
) -> Result<Saved, String> {
    let report = prepared(&state, &id)?;
    let hours = u32::try_from((report.to - report.from) / 3600)
        .map_err(|_| "Choose 1, 6 or 24 hours.".to_owned())?;
    let paths = paths.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        save_report_file(
            &paths.state_dir,
            &downloads()?,
            &paths.brand,
            hours,
            Some(report),
            hopsense_core::wire::unix_now(),
            hopsense_core::platform::tz_offset_s().unwrap_or(0),
        )
    })
    .await
    .map_err(|_| "Cannot save the report.".to_owned())?
}

/// "Download a report" (decided 2026-10-16, in place of
/// Copy report): the file alone, for the last 1, 6 or 24 hours,
/// with no support report inside it, as `hopsense-agent report` writes it.
/// Nothing is sent.
#[tauri::command]
pub async fn report_download(
    hours: u32,
    paths: tauri::State<'_, Arc<Paths>>,
    gate: tauri::State<'_, Dismiss>,
) -> Result<Saved, String> {
    let _ = decide(&gate, dismiss::Event::Used);
    if !reportfile::HOURS.contains(&hours) {
        return Err("Choose 1, 6 or 24 hours.".into());
    }
    let paths = paths.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        save_report_file(
            &paths.state_dir,
            &downloads()?,
            &paths.brand,
            hours,
            None,
            hopsense_core::wire::unix_now(),
            hopsense_core::platform::tz_offset_s().unwrap_or(0),
        )
    })
    .await
    .map_err(|_| "Cannot save the report.".to_owned())?
}

fn downloads() -> Result<std::path::PathBuf, String> {
    dirs::download_dir().ok_or_else(|| {
        "Your Downloads folder could not be found. Use the report command to choose a file.".into()
    })
}

/// A report file over the last `hours`, written into `dir` under its dated
/// name, never over another file: with a reviewed report inside it as its
/// `support` (the form's own window), or with none.
pub fn save_report_file(
    state_dir: &std::path::Path,
    dir: &std::path::Path,
    brand: &str,
    hours: u32,
    support: Option<Report>,
    now: i64,
    tz_offset_s: i32,
) -> Result<Saved, String> {
    let inputs = reportfile::gather(
        state_dir,
        hours,
        now,
        tz_offset_s,
        env!("CARGO_PKG_VERSION"),
        brand,
        support,
    )?;
    let file = reportfile::build(&inputs);
    let path = reportfile::save_in(&file, dir)?;
    Ok(Saved::of(&path, &file))
}
#[tauri::command]
pub async fn support_send(
    id: String,
    consent: bool,
    state: tauri::State<'_, Arc<State>>,
    paths: tauri::State<'_, Arc<Paths>>,
) -> Result<Receipt, String> {
    if !consent {
        return Err("Review the report and confirm that you want to send it.".into());
    }
    let report = prepared(&state, &id)?;
    let paths = paths.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        support::send(&report, &paths.state_dir, hopsense_core::wire::unix_now())
    })
    .await
    .map_err(|_| "Could not confirm delivery. Keep this report and retry.".to_owned())?
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view::{Coverage, LiveFile, Local, build};
    use hopsense_core::score;
    use serde_json::{Value, json};

    const NOW: i64 = 1_790_599_997;

    /// Save writes the report file, not the bare support report: the
    /// reviewed report inside it, over the form's window, next to the
    /// connection's minutes, and never the LAN gateway's address.
    ///
    /// On an enrolled device the reviewed report keeps its `device_id`, as
    /// support/v1 defines it: it is how the dashboard's form matches an
    /// attached file to the device, and it is the pseudonymous ID the
    /// provider's own sink minted. Nothing outside it names the device.
    #[test]
    fn save_writes_a_report_file_with_the_reviewed_report_inside() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("state");
        let downloads = dir.path().join("Downloads");
        std::fs::create_dir_all(&downloads).unwrap();
        let inputs: reportfile::Inputs =
            serde_json::from_str(include_str!("../../spec/conformance/report-inputs.json"))
                .unwrap();
        let store = hopsense_core::store::Store::open(&state.join("history.db")).unwrap();
        for m in &inputs.minutes {
            store.put_minute(m).unwrap();
        }
        drop(store);
        std::fs::write(
            state.join("identity.json"),
            br#"{"device_id":"d_REPORTED","sink_url":"https://sink.example"}"#,
        )
        .unwrap();
        let report = support::collect(
            &state,
            &state,
            "0.1.46",
            "connection",
            "It drops every evening",
            6,
            NOW,
        )
        .unwrap();
        let saved = save_report_file(
            &state,
            &downloads,
            "HopSense",
            6,
            Some(report.clone()),
            NOW,
            19_800,
        )
        .unwrap();
        let path = std::path::PathBuf::from(&saved.path);
        assert_eq!(path.parent().unwrap(), downloads);
        assert_eq!(
            path.file_name().unwrap(),
            "hopsense-report-2026-09-28-1823.json.gz"
        );
        let file = reportfile::parse(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(file.window.hours, 6, "the form's window");
        assert_eq!(
            file.support.as_ref().map(|s| s.id.as_str()),
            Some(report.id.as_str())
        );
        assert_eq!(file.minutes.len(), 59);
        let text = serde_json::to_string(&file).unwrap();
        assert!(!text.contains("192.168.1.1"));
        assert!(!text.contains("sink.example"), "no link to the sink");
        assert_eq!(
            file.support.as_ref().map(|s| s.device_id.as_str()),
            Some("d_REPORTED")
        );
        assert_eq!(
            text.matches("d_REPORTED").count(),
            1,
            "the device is named inside the support report and nowhere else"
        );
        // A second save in the same minute is a second file.
        let again =
            save_report_file(&state, &downloads, "HopSense", 6, Some(report), NOW, 19_800).unwrap();
        assert_ne!(again.path, saved.path);
    }

    /// "Download a report" (2026-10-16) writes the file alone, over the
    /// chosen window, and tells the window what the message sent with it
    /// says: the file's name, its hour in the file's own offset and its
    /// headline, the same sentence hopsense.net/report leads with.
    #[test]
    fn a_download_is_the_file_alone_and_gives_the_message_its_hour_and_headline() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("state");
        let downloads = dir.path().join("Downloads");
        std::fs::create_dir_all(&downloads).unwrap();
        let inputs: reportfile::Inputs =
            serde_json::from_str(include_str!("../../spec/conformance/report-inputs.json"))
                .unwrap();
        let store = hopsense_core::store::Store::open(&state.join("history.db")).unwrap();
        for m in &inputs.minutes {
            store.put_minute(m).unwrap();
        }
        drop(store);
        let saved = save_report_file(&state, &downloads, "HopSense", 1, None, NOW, 19_800).unwrap();
        let file = reportfile::parse(&std::fs::read(&saved.path).unwrap()).unwrap();
        assert!(file.support.is_none(), "no support report inside");
        assert_eq!(file.window.hours, 1);
        assert_eq!((saved.from, saved.to), (file.window.from, file.window.to));
        assert_eq!(saved.to - saved.from, 3600, "the hour asked for");
        assert!(
            saved.to <= NOW && NOW - saved.to < 60,
            "ending at the save's minute"
        );
        assert_eq!(saved.tz_offset_s, 19_800);
        assert_eq!(saved.headline, file.summary.headline);
        assert!(!saved.headline.is_empty());
        assert_eq!(
            saved.read_at,
            crate::REPORT_READER,
            "the page that reads it"
        );
        assert_eq!(saved.name, "hopsense-report-2026-09-28-1823.json.gz");
        assert!(saved.path.ends_with(&saved.name));
    }

    fn live(t: f64) -> Value {
        json!({
            "t": t,
            "agent_version": "0.1.46",
            "state": "ok",
            "paused": false,
            "lag": 24.0,
            "scored_lag": 21.5,
            "content": { "score": 71.6, "samples": 3, "scored": true },
            "link": { "kind": "wifi", "rssi_dbm": -63, "band_mhz": 5745, "tx_rate_mbps": 576 },
            "tray": {
                "enrolled": true,
                "tenant": "Example ISP",
                "index": 74,
                "band": "okay",
                "verdict": "Your Wi-Fi is the problem",
                "verdict_long": "Your Wi-Fi is the problem: 48 ms to the router"
            },
            "upload": { "enrolled": true }
        })
    }

    /// The report file's `now` is the core's copy of what this panel draws
    /// from the same snapshot (`now_from_live`): the state, the headline,
    /// the index and the three pillars' values, and the link. Two copies
    /// of one rule drift unless something holds them together; this does.
    #[test]
    fn the_files_now_is_what_the_panel_draws() {
        let coverage = Coverage {
            outage_fraction: 0.004,
            disruptions: 2,
            disruption_fraction: 0.01,
            watched_s: 20.0 * 3600.0,
            window_s: 24.0 * 3600.0,
            dropouts: 3,
        };
        let reliability = score::reliability(
            coverage.outage_fraction,
            coverage.disruptions,
            coverage.disruption_fraction,
            Some(coverage.watched_s),
        );
        assert!(reliability.is_some());
        let now = NOW as f64;
        let mut cases = vec![("fresh", Some(live(now - 2.0))), ("none", None)];
        cases.push(("stale", Some(live(now - 90.0))));
        let mut captive = live(now - 1.0);
        captive["state"] = "captive".into();
        captive["tray"]["verdict_long"] = "".into();
        captive["tray"]["verdict"] = "".into();
        cases.push(("captive", Some(captive)));
        let mut refused = live(now - 1.0);
        refused["tray"]["router_blocked"] = "No route to host".into();
        cases.push(("refused", Some(refused)));
        let mut internet_refused = live(now - 1.0);
        internet_refused["tray"]["internet_blocked"] =
            "Operation not permitted (os error 1)".into();
        internet_refused["tray"]["index"] = Value::Null;
        internet_refused["tray"]["verdict_long"] =
            "The internet is not measured: this computer blocks the probes to it".into();
        cases.push(("internet refused", Some(internet_refused)));
        let mut paused = live(now - 1.0);
        paused["paused"] = true.into();
        cases.push(("paused", Some(paused)));
        let mut vpn = live(now - 1.0);
        vpn["tray"]["verdict_long"] = "".into();
        vpn["vpn"] = json!({
            "iface": "wg0", "type": "wireguard", "scope": "full",
            "via": ["icmp-anchor"], "probed": 1, "since": NOW - 600,
            "country": null, "exit": null
        });
        cases.push(("vpn", Some(vpn)));
        let mut down = live(now - 1.0);
        down["state"] = "wan-down".into();
        down["tray"]["verdict_long"] = "".into();
        down["tray"]["verdict"] = "".into();
        cases.push(("down", Some(down)));
        for (name, value) in cases {
            let file = reportfile::now_from_live(value.as_ref(), now, reliability);
            let panel = build(
                &Local {
                    live: value
                        .clone()
                        .map(|v| serde_json::from_value::<LiveFile>(v).unwrap()),
                    outage: Some(coverage),
                    ..Local::default()
                },
                now,
            );
            assert_eq!(file.state, panel.state, "{name}: state");
            assert_eq!(file.headline, panel.headline, "{name}: headline");
            assert_eq!(file.index, panel.index, "{name}: index");
            let values = |v: Vec<Option<i64>>| v;
            assert_eq!(
                values(file.pillars.iter().map(|p| p.value).collect()),
                values(panel.pillars.iter().map(|p| p.value).collect()),
                "{name}: pillars"
            );
            assert_eq!(
                file.link
                    .as_ref()
                    .filter(|l| l.kind == "wifi")
                    .map(|l| (l.rssi_dbm, l.tx_rate_mbps)),
                panel.link.as_ref().map(|l| (l.rssi_dbm, l.tx_rate_mbps)),
                "{name}: link"
            );
        }
    }
}
