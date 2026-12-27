//! The panel: a window of our own, anchored under the tray icon, showing
//! the whole model at a glance.
//!
//! Three rules, and the first is the reason the other two are easy
//! (decided 2026-09-09):
//!
//! 1. **Measurements always come from this machine's own state.**
//!    Explicit support sending (support.rs) and Connect (connect.rs, done
//!    by the agent) are the two network exceptions. A panel that has to reach the network
//!    to tell you your network is broken is the wrong instrument, and
//!    local-only — no sink at all — is the shipped default.
//! 2. **It shows and it does not decide.** Two buttons: open the
//!    dashboard in the browser, and ask the agent for a content check.
//!    Pausing and quitting stay in the tray menu. Connecting to a service
//!    and leaving it are asked for here and done by the agent (connect.rs,
//!    leave.rs).
//! 3. **A figure the local state does not carry is a dash.** All of that
//!    lives in `view.rs`, which is pure and tested; this file only opens a
//!    window and puts the JSON in it.
//!
//! The process is short-lived by design: the tray spawns it, it shows the
//! window, and it exits when the window is dismissed. That costs a webview
//! launch each time and buys no long-lived second process, no single
//! instance protocol and no way for a hidden window to hold stale state.
//!
//! **This binary is brand-neutral, and that is deliberate.** The agent has
//! a brand pack compiled into it and is built once per brand; the panel
//! takes its name and its state directory from the environment and the
//! command line the tray starts it with (`HOPSENSE_BRAND_NAME`,
//! `HOPSENSE_BRAND_SLUG`, `--state-dir`), so one build is shipped inside
//! every branded installer and no string here names a brand. It
//! is packaged beside the agent — `<Brand>.app/Contents/MacOS/` on macOS,
//! the per-user install directory on Windows — which is where
//! `agent/src/tray/panel.rs` looks for it, and it is what makes the tray's
//! "Show details" item appear at all.
//!
//! When focus decides the window is gone, and why that is not simply
//! "the window lost focus", is in `dismiss.rs`.

#![cfg_attr(all(not(debug_assertions), windows), windows_subsystem = "windows")]

mod anchor;
mod connect;
mod dismiss;
mod history;
#[cfg(target_os = "linux")]
mod hyprland;
mod leave;
mod modules;
mod support;
mod view;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tauri::{Manager, PhysicalPosition, WebviewUrl, WebviewWindowBuilder, WindowEvent};

use anchor::{Anchor, Corner, Placement, Rect, Saved};
use dismiss::{Act, Gate};
use view::{Local, PanelView, TimeRange};

/// The window, in logical pixels. The width was decided on 2026-09-19:
/// the path drawn side by
/// side, each leg's last three minutes between its stops, needs it. The
/// height follows its content and the available work area on its display.
const WINDOW_W: f64 = 520.0;
/// What the window opens at, before the page has measured itself, and the
/// minimum it may then ask for. The display's work area supplies the maximum.
const WINDOW_H: f64 = 520.0;
const WINDOW_MIN_H: f64 = 180.0;

/// The page that reads a report file (`spec/report-v1.md`), named in the
/// message a person sends with one (`support::Saved`). Written here, where
/// the panel's addresses are, and never opened by the panel.
const REPORT_READER: &str = "https://hopsense.net/report";

/// Where the panel looks for the agent's state, and how it is told.
struct Paths {
    state_dir: PathBuf,
    /// Where `live.json`, `recent.json` and the window's mark are: the
    /// agent's own rule (`hopsense_core::statedir::live_dir`), in memory on
    /// Linux, else `state_dir`.
    live_dir: PathBuf,
    brand: String,
    /// The brand pack's tagline and website, as the tray passes them
    /// (2026-10-08); none for a hand-started panel or a pack without them.
    tagline: Option<String>,
    website: Option<String>,
    /// Where Connect may sign in (2026-10-24), as the tray passes them;
    /// empty for a hand-started panel or a pack without them.
    home_services: Vec<view::HomeServiceView>,
}

/// The tray corner this platform keeps its icons in.
const CORNER: Corner = if cfg!(target_os = "windows") {
    Corner::BottomRight
} else {
    Corner::TopRight
};

fn wall_now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// Monotonic seconds since this process started: the only clock the
/// dismiss gate ever sees.
///
/// Wall time is what everything the window *shows* is stamped with, and it
/// is the wrong clock for deciding whether a window has been on screen
/// long enough to have been read: a correction landing mid-glance would
/// either shut the window or strand it. Called once in `main` so the
/// origin is the process's own start rather than whenever the first
/// question was asked.
fn uptime() -> f64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_secs_f64()
}

/// How often the gate is asked again with nothing new to tell it.
///
/// The gate's own thresholds are seconds; this only has to be fine enough
/// that the window does not visibly hang around after the grace ends.
const TICK: Duration = Duration::from_millis(200);

/// The gate, as the window and the commands share it.
type Dismiss = Arc<Mutex<Gate>>;

/// Whether the person has moved the window, as the resize command and the
/// window's own events share it (`anchor::Placement`).
type Placed = Arc<Mutex<Placement>>;

/// Feed the gate one event and hear what it says.
///
/// A poisoned lock keeps the window open: this decides when to shut a
/// window a person is looking at, and the safe answer to "the state is
/// unreadable" is to leave it on screen.
fn decide(gate: &Dismiss, event: dismiss::Event) -> Act {
    gate.lock()
        .map(|mut g| g.step(event, uptime()))
        .unwrap_or(Act::Stay)
}

/// The state directory: what `--state-dir` said, else what the agent's own
/// default is for this brand. The panel never creates it — if it is not
/// there, there is no agent, and the window says so.
///
/// The default is the agent's rule itself (`hopsense_core::statedir`), not
/// a copy: the copy said `~/.local/share` on Linux where the agent writes
/// `~/.local/state`, and every panel opened from the desktop entry found
/// no agent beside a running one (2026-10-12).
fn state_dir(brand_name: &str, brand_slug: &str) -> PathBuf {
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        if a == "--state-dir" {
            if let Some(p) = args.next() {
                return PathBuf::from(p);
            }
        } else if let Some(p) = a.strip_prefix("--state-dir=") {
            return PathBuf::from(p);
        }
    }
    hopsense_core::statedir::default_state_dir(brand_name, brand_slug)
}

/// A brand variable the tray set, trimmed; none when absent or empty.
fn brand_var(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

fn brand_slug() -> (String, String) {
    // The brand pack is compiled into the agent; the panel takes it from
    // the environment the tray spawns it with, and falls back to the
    // project's own name so a hand-started panel still works.
    let name = std::env::var("HOPSENSE_BRAND_NAME").unwrap_or_else(|_| "HopSense".into());
    let slug = std::env::var("HOPSENSE_BRAND_SLUG").unwrap_or_else(|_| "hopsense".into());
    (name, slug)
}

/// How long the panel reuses the tunnel's 24-hour baseline and `scutil --nwi`
/// server lookup when their cache key has not changed (2026-12-05).
const TUNNEL_CACHE_TTL_S: f64 = 60.0;

/// Maximum age of cached SQLite history reads when `PRAGMA data_version` has
/// not moved: sliding time windows (`range`, `SPARK_EVENTS_S`, `CAUSE_WINDOW_S`,
/// 7-day `reliability`) still advance with wall time if no write happens, while
/// staying above one minute so a 60 s minute flush with small jitter does not
/// trigger a TTL miss right before the commit bumps `data_version`.
const HISTORY_CACHE_MAX_AGE_S: f64 = 90.0;

/// Classic racily-clean mtime window: if a file's mtime is within this window
/// of `SystemTime::now()`, compare its bytes before trusting an unchanged
/// `(len, mtime, ino)` stamp so sub-millisecond in-place overwrites are never
/// missed.
const FILE_RACY_WINDOW: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FileStamp {
    len: u64,
    modified: Option<std::time::SystemTime>,
    #[cfg(unix)]
    ino: u64,
}

fn file_stamp(meta: &std::fs::Metadata) -> FileStamp {
    #[cfg(unix)]
    use std::os::unix::fs::MetadataExt;
    FileStamp {
        len: meta.len(),
        modified: meta.modified().ok(),
        #[cfg(unix)]
        ino: meta.ino(),
    }
}

struct CachedFile<T> {
    stamp: FileStamp,
    raw: Vec<u8>,
    value: Option<T>,
}

struct CachedStore {
    store: hopsense_core::store::Store,
    wal_mode: bool,
    db_stamp: FileStamp,
}

struct CachedHistory {
    data_version: Option<i64>,
    range: TimeRange,
    /// The clock the week's hours and days were cut on.
    tz: i64,
    at: f64,
    rows: Vec<hopsense_core::recent::RecentPoint>,
    events: Vec<view::PanelEvent>,
    outage: Option<view::Coverage>,
    spark_events: Vec<view::PanelEvent>,
    band_move: Option<view::BandMove>,
}

struct CachedBaseline {
    tunnel_id: String,
    newest_minute_ts: Option<i64>,
    at: f64,
    value: Option<hopsense_core::vpn::Baseline>,
}

struct CachedVpnServer {
    tunnel_id: String,
    at: f64,
    value: Option<String>,
}

/// Per-window cache for the two tunnel reads that used to run on every refresh:
/// `read_tunnel_baseline` (24-hour SQLite scan, keyed by `(tunnel_id,
/// newest_minute_ts)`) and `vpn_server` (`scutil --nwi` on macOS, keyed by
/// `tunnel_id`). Both also expire after [`TUNNEL_CACHE_TTL_S`] or a backward
/// clock step, and clear when no tunnel is active.
#[derive(Default)]
struct TunnelCache {
    baseline: Option<CachedBaseline>,
    vpn_server: Option<CachedVpnServer>,
}

/// Persistent per-window state kept in Tauri state so the 2 s `panel_view`
/// refresh reuses one read-only SQLite connection and skips re-scanning
/// `history.db` or re-parsing `live.json` / `recent.json` until `PRAGMA
/// data_version` or the files' stamps move (2026-12-13).
#[derive(Default)]
pub(crate) struct PanelCache {
    store: Option<CachedStore>,
    history: Option<CachedHistory>,
    live: Option<CachedFile<view::LiveFile>>,
    recent: Option<CachedFile<hopsense_core::recent::RecentFile>>,
    tunnel: TunnelCache,
    #[cfg(test)]
    store_opens: usize,
    #[cfg(test)]
    history_reads: usize,
    #[cfg(test)]
    live_parses: usize,
    #[cfg(test)]
    recent_parses: usize,
}

fn cache_fresh(at: f64, now: f64) -> bool {
    now >= at && now - at < TUNNEL_CACHE_TTL_S
}

fn lock_panel_cache(cache: &Mutex<PanelCache>) -> std::sync::MutexGuard<'_, PanelCache> {
    cache.lock().unwrap_or_else(|e| e.into_inner())
}

/// Release the cached read-only `Store` and its history snapshot immediately.
///
/// SQLite's Windows VFS opens without `FILE_SHARE_DELETE`, so a panel held open
/// (Support, Download, Connect, Leave, or while no agent is running) must not
/// keep an open handle on `history.db` that would block an uninstaller's
/// `DelTree` (2026-12-13). The next `gather_cached` call reopens as needed.
pub(crate) fn release_panel_store(cache: &Mutex<PanelCache>) {
    let mut guard = lock_panel_cache(cache);
    guard.store = None;
    guard.history = None;
}

/// Whether `live.json` shows a running agent: present, carrying a positive
/// timestamp, and no older than [`view::STALE_AFTER_S`].
fn live_is_fresh(live: Option<&view::LiveFile>, now: f64) -> bool {
    live.is_some_and(|l| l.t > 0.0 && (now - l.t).max(0.0) <= view::STALE_AFTER_S)
}

fn cached_tunnel_baseline(
    tunnel: &mut TunnelCache,
    store: &hopsense_core::store::Store,
    now: f64,
    tunnel_id: &str,
) -> Option<hopsense_core::vpn::Baseline> {
    let newest_ts = store.last_minute_ts().ok().flatten();
    if let Some(hit) = tunnel
        .baseline
        .as_ref()
        .filter(|e| {
            e.tunnel_id == tunnel_id && e.newest_minute_ts == newest_ts && cache_fresh(e.at, now)
        })
        .map(|e| e.value)
    {
        return hit;
    }
    let value = history::read_tunnel_baseline(store, now, tunnel_id);
    tunnel.baseline = Some(CachedBaseline {
        tunnel_id: tunnel_id.to_string(),
        newest_minute_ts: newest_ts,
        at: now,
        value,
    });
    value
}

fn cached_vpn_server(tunnel: &mut TunnelCache, now: f64, tunnel_id: &str) -> Option<String> {
    if let Some(hit) = tunnel
        .vpn_server
        .as_ref()
        .filter(|e| e.tunnel_id == tunnel_id && cache_fresh(e.at, now))
        .map(|e| e.value.clone())
    {
        return hit;
    }
    let value = history::vpn_server();
    tunnel.vpn_server = Some(CachedVpnServer {
        tunnel_id: tunnel_id.to_string(),
        at: now,
        value: value.clone(),
    });
    value
}

fn read_cached_file<T: Clone + serde::de::DeserializeOwned>(
    slot: &mut Option<CachedFile<T>>,
    path: &Path,
    #[cfg(test)] parses: &mut usize,
) -> Option<T> {
    let Ok(meta) = std::fs::metadata(path) else {
        *slot = None;
        return None;
    };
    let stamp = file_stamp(&meta);
    let racy = stamp.modified.is_none_or(|m| {
        std::time::SystemTime::now()
            .duration_since(m)
            .map_or(true, |d| d < FILE_RACY_WINDOW)
    });
    if let Some(cached) = slot.as_ref() {
        if cached.stamp == stamp {
            if !racy {
                return cached.value.clone();
            }
            if let Ok(raw) = std::fs::read(path) {
                if raw == cached.raw {
                    return cached.value.clone();
                }
                #[cfg(test)]
                {
                    *parses += 1;
                }
                let value = serde_json::from_slice::<T>(&raw).ok();
                *slot = Some(CachedFile {
                    stamp,
                    raw,
                    value: value.clone(),
                });
                return value;
            }
            *slot = None;
            return None;
        }
    }
    let Ok(raw) = std::fs::read(path) else {
        *slot = None;
        return None;
    };
    #[cfg(test)]
    {
        *parses += 1;
    }
    let value = serde_json::from_slice::<T>(&raw).ok();
    *slot = Some(CachedFile {
        stamp,
        raw,
        value: value.clone(),
    });
    value
}

/// Keep one read-only `Store` open across refreshes. Reopens when `history.db`
/// appears, disappears, changes inode (replaced), or transitions between
/// non-WAL (`immutable=1`, which never sees later writes) and WAL mode.
fn ensure_store<'a>(
    slot: &'a mut Option<CachedStore>,
    history_slot: &mut Option<CachedHistory>,
    state_dir: &Path,
    #[cfg(test)] opens: &mut usize,
) -> Option<(&'a hopsense_core::store::Store, bool)> {
    let db_path = state_dir.join("history.db");
    let Ok(meta) = std::fs::symlink_metadata(&db_path) else {
        *slot = None;
        *history_slot = None;
        return None;
    };
    let db_stamp = file_stamp(&meta);
    let wal_present = std::fs::symlink_metadata(state_dir.join("history.db-wal")).is_ok()
        && std::fs::symlink_metadata(state_dir.join("history.db-shm")).is_ok();
    let keep = slot.as_ref().is_some_and(|c| {
        if c.wal_mode != wal_present {
            return false;
        }
        if wal_present {
            #[cfg(unix)]
            {
                c.db_stamp.ino == db_stamp.ino
            }
            #[cfg(not(unix))]
            {
                true
            }
        } else {
            // Opened with `immutable=1`: SQLite will not check disk, so
            // reopen whenever the file's length, mtime, or inode moves.
            c.db_stamp == db_stamp
        }
    });
    if !keep {
        *slot = None;
        *history_slot = None;
        let store = history::open(state_dir)?;
        #[cfg(test)]
        {
            *opens += 1;
        }
        *slot = Some(CachedStore {
            store,
            wal_mode: wal_present,
            db_stamp,
        });
        return slot.as_ref().map(|c| (&c.store, true));
    }
    slot.as_ref().map(|c| (&c.store, false))
}

/// Read everything the window shows. One place, so a refresh and the
/// first paint cannot disagree.
fn gather(paths: &Paths, now: f64, range: TimeRange) -> PanelView {
    gather_cached(paths, now, range, &Mutex::new(PanelCache::default()))
}

fn gather_cached(
    paths: &Paths,
    now: f64,
    range: TimeRange,
    cache: &Mutex<PanelCache>,
) -> PanelView {
    let mut guard = lock_panel_cache(cache);
    let PanelCache {
        store: store_slot,
        history: history_slot,
        live: live_slot,
        recent: recent_slot,
        tunnel: tunnel_cache,
        #[cfg(test)]
        store_opens,
        #[cfg(test)]
        history_reads,
        #[cfg(test)]
        live_parses,
        #[cfg(test)]
        recent_parses,
    } = &mut *guard;

    let live = read_cached_file(
        live_slot,
        &paths.live_dir.join(hopsense_core::statedir::LIVE_FILE),
        #[cfg(test)]
        live_parses,
    );
    let live_fresh = live_is_fresh(live.as_ref(), now);
    let recent = read_cached_file(
        recent_slot,
        &paths.live_dir.join(hopsense_core::statedir::RECENT_FILE),
        #[cfg(test)]
        recent_parses,
    );
    let store_entry = ensure_store(
        store_slot,
        history_slot,
        &paths.state_dir,
        #[cfg(test)]
        store_opens,
    );
    let (rows, events, outage, spark_events, band_move) = match store_entry {
        Some((store, reopened)) => {
            let dv = store.data_version().ok();
            let tz = i64::from(hopsense_core::platform::tz_offset_s().unwrap_or(0));
            let hit = !reopened
                && history_slot.as_ref().is_some_and(|h| {
                    h.data_version == dv
                        && h.range == range
                        && h.tz == tz
                        && now >= h.at
                        && now - h.at < HISTORY_CACHE_MAX_AGE_S
                });
            if !hit {
                let (rows, events, outage) = history::read(store, now, range, tz);
                let (spark_events, band_move) = history::read_link_events(store, now);
                *history_slot = Some(CachedHistory {
                    data_version: dv,
                    range,
                    tz,
                    at: now,
                    rows,
                    events,
                    outage,
                    spark_events,
                    band_move,
                });
                #[cfg(test)]
                {
                    *history_reads += 1;
                }
            }
            let h = history_slot.as_ref().expect("just populated");
            (
                if range.live() {
                    Vec::new()
                } else {
                    h.rows.clone()
                },
                h.events.clone(),
                h.outage,
                h.spark_events.clone(),
                h.band_move.clone(),
            )
        }
        None => Default::default(),
    };
    // The live ranges move: `recent.json`'s five-second points.
    let chart = if range.live() {
        history::recent_points(recent.as_ref(), now, range)
    } else {
        rows
    };
    // The path's sparklines: the last minutes whatever the range.
    let spark = history::recent_points(recent.as_ref(), now, TimeRange::FiveMinutes);
    // Only while measuring through a VPN: its colour baseline and, on
    // macOS, the server the system names for it.
    let tunnel = live
        .as_ref()
        .and_then(|l| l.vpn.as_ref())
        .map(|v| v.identity());
    let (tunnel_baseline, vpn_server) = match tunnel.as_deref() {
        Some(id) => {
            let baseline = match store_entry.map(|(s, _)| s) {
                Some(s) => cached_tunnel_baseline(tunnel_cache, s, now, id),
                None => {
                    tunnel_cache.baseline = None;
                    None
                }
            };
            let server = cached_vpn_server(tunnel_cache, now, id);
            (baseline, server)
        }
        None => {
            *tunnel_cache = TunnelCache::default();
            (None, None)
        }
    };
    // When no agent is running (`live.json` absent or older than
    // `STALE_AFTER_S`), drop the read-only SQLite handle after reading so a
    // panel kept open during a Windows uninstall cannot hold `history.db`
    // against `DelTree` (SQLite's Windows VFS omits `FILE_SHARE_DELETE`).
    if !live_fresh {
        *store_slot = None;
        *history_slot = None;
    }
    view::build(
        &Local {
            history_range: range,
            live,
            chart,
            spark,
            events,
            spark_events,
            band_move,
            outage,
            tz_offset_s: hopsense_core::platform::tz_offset_s().unwrap_or(0),
            brand: paths.brand.clone(),
            tunnel_baseline,
            vpn_server,
            ap_file: Some(
                paths
                    .state_dir
                    .join(hopsense_core::wifinames::ACCESS_POINTS_FILE)
                    .display()
                    .to_string(),
            ),
        },
        now,
    )
}

/// The agent's `live.json`, or `None` when there is none to read.
fn read_live(live_dir: &Path) -> Option<view::LiveFile> {
    std::fs::read_to_string(live_dir.join(hopsense_core::statedir::LIVE_FILE))
        .ok()
        .and_then(|s| serde_json::from_str::<view::LiveFile>(&s).ok())
}

fn read_anchor(state_dir: &Path) -> Option<Anchor> {
    let raw = std::fs::read_to_string(state_dir.join("tray-anchor.json")).ok()?;
    serde_json::from_str(&raw).ok()
}

/// The panel's own file: where the person last left the window.
const SAVED_POSITION: &str = "panel-position.json";

/// The panel's own local sizing record, overwritten atomically on every
/// `size_and_place` and updated once the page settles (2026-12-06). The agent
/// never reads it and nothing uploads it; carries only geometry, scale, OS
/// token, and overflow counts — no machine names, addresses, or user text.
const FIT_RECORD: &str = "panel-fit.json";
const FIT_MAX_MONITORS: usize = 32;
const FIT_MAX_BYTES: usize = 4096;

type FitState = Arc<Mutex<Option<PanelFitRecord>>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum AnchorSource {
    Published,
    Stale,
    FallbackCorner,
    RestoredSavedSpot,
    Dragged,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
struct KeepResult {
    x: f64,
    y: f64,
    height_px: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct SizeSet {
    width: f64,
    height: f64,
    unit: String,
    logical_height_px: f64,
    x: f64,
    y: f64,
    position_unchanged: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
struct SettledFit {
    at: f64,
    inner_height_px: f64,
    overflow_px: f64,
    corrections: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct PanelFitRecord {
    at: f64,
    platform: String,
    scale_factor: f64,
    monitors: Vec<Rect>,
    anchor_source: AnchorSource,
    anchor: Rect,
    requested_css_px: f64,
    fit_height_px: Option<f64>,
    keep_result: Option<KeepResult>,
    size_set: SizeSet,
    settled: Option<SettledFit>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RestoreAction {
    None,
    Restored,
    ForgetSaved,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct PlacementDecision {
    x: f64,
    y: f64,
    height_px: f64,
    anchor_source: AnchorSource,
    anchor: Rect,
    fit_height_px: Option<f64>,
    keep_result: Option<KeepResult>,
    restore_action: RestoreAction,
    off_display_anchor: Option<(f64, f64)>,
}

#[allow(clippy::too_many_arguments)]
fn resolve_placement(
    dragged_to: Option<Rect>,
    published: Option<Anchor>,
    saved: Option<Saved>,
    advisory: bool,
    now: f64,
    scale: f64,
    height_css: f64,
    bounds: &[Rect],
    screens: &[Rect],
    corner: Corner,
) -> PlacementDecision {
    if let Some(current) = dragged_to {
        // Moved by the person: the height changes, the top-left stays,
        // and the window stays inside the work area of the display it was
        // dragged to. Never back under the tray icon.
        let (x, y, height_px) =
            anchor::keep(current, WINDOW_W * scale, height_css * scale, screens);
        return PlacementDecision {
            x,
            y,
            height_px,
            anchor_source: AnchorSource::Dragged,
            anchor: current,
            fit_height_px: None,
            keep_result: Some(KeepResult { x, y, height_px }),
            restore_action: RestoreAction::None,
            off_display_anchor: None,
        };
    }
    let (item, base_source, off_display_anchor) = match published {
        Some(a) if anchor::fresh(&a, now) && anchor::on_a_display(a.item, bounds) => {
            (a.item, AnchorSource::Published, None)
        }
        Some(a) if anchor::fresh(&a, now) => (
            anchor::fallback_item(screens, corner),
            AnchorSource::FallbackCorner,
            Some((a.item.x, a.item.y)),
        ),
        Some(_) => (
            anchor::fallback_item(screens, corner),
            AnchorSource::Stale,
            None,
        ),
        None => (
            anchor::fallback_item(screens, corner),
            AnchorSource::FallbackCorner,
            None,
        ),
    };
    // A tray icon is normally outside the work area. First identify its
    // monitor using full bounds, then size and place within that monitor's
    // work area, including when displays are stacked vertically.
    let on_icon_display = match anchor::monitor_index(item, bounds) {
        Some(index) => &screens[index..=index],
        None => screens,
    };
    let fit_px = anchor::fit_height(item, height_css * scale, on_icon_display);
    let under_icon = anchor::place(item, (WINDOW_W * scale, fit_px), on_icon_display);
    let saved = (!advisory).then_some(saved).flatten();
    match saved.map(|s| (s, anchor::restore(s, screens, under_icon, scale))) {
        Some((s, Some(_))) => {
            let left = Rect {
                x: s.x,
                y: s.y,
                w: WINDOW_W * scale,
                h: fit_px,
            };
            let (x, y, height_px) =
                anchor::keep(left, WINDOW_W * scale, height_css * scale, screens);
            PlacementDecision {
                x,
                y,
                height_px,
                anchor_source: AnchorSource::RestoredSavedSpot,
                anchor: left,
                fit_height_px: Some(fit_px),
                keep_result: Some(KeepResult { x, y, height_px }),
                restore_action: RestoreAction::Restored,
                off_display_anchor,
            }
        }
        Some((_, None)) => PlacementDecision {
            x: under_icon.0,
            y: under_icon.1,
            height_px: fit_px,
            anchor_source: base_source,
            anchor: item,
            fit_height_px: Some(fit_px),
            keep_result: None,
            restore_action: RestoreAction::ForgetSaved,
            off_display_anchor,
        },
        None => PlacementDecision {
            x: under_icon.0,
            y: under_icon.1,
            height_px: fit_px,
            anchor_source: base_source,
            anchor: item,
            fit_height_px: Some(fit_px),
            keep_result: None,
            restore_action: RestoreAction::None,
            off_display_anchor,
        },
    }
}

fn serialize_fit_record(record: &PanelFitRecord) -> Option<Vec<u8>> {
    let mut bounded = record.clone();
    if bounded.monitors.len() > FIT_MAX_MONITORS {
        bounded.monitors.truncate(FIT_MAX_MONITORS);
    }
    loop {
        let bytes = serde_json::to_vec(&bounded).ok()?;
        if bytes.len() <= FIT_MAX_BYTES {
            return Some(bytes);
        }
        if bounded.monitors.is_empty() {
            return None;
        }
        bounded.monitors.pop();
    }
}

fn write_fit_record(state_dir: &Path, record: &PanelFitRecord) {
    let Some(bytes) = serialize_fit_record(record) else {
        log::debug!("panel: could not serialize {FIT_RECORD} within {FIT_MAX_BYTES} bytes");
        return;
    };
    if let Err(e) = hopsense_core::atomic::write_snapshot(&state_dir.join(FIT_RECORD), &bytes) {
        log::debug!("panel: could not write {FIT_RECORD}: {e}");
    }
}

fn store_fit_record(state_dir: &Path, fit: &FitState, mut record: PanelFitRecord) {
    if record.monitors.len() > FIT_MAX_MONITORS {
        record.monitors.truncate(FIT_MAX_MONITORS);
    }
    if let Ok(mut guard) = fit.lock() {
        *guard = Some(record.clone());
    }
    write_fit_record(state_dir, &record);
}

fn record_fit_settled(
    state_dir: &Path,
    fit: &FitState,
    at: f64,
    inner_height: f64,
    overflow: f64,
    corrections: u32,
) -> Result<bool, String> {
    if !inner_height.is_finite()
        || inner_height < 0.0
        || !overflow.is_finite()
        || overflow < 0.0
        || !at.is_finite()
    {
        return Err("Invalid settled panel metrics".into());
    }
    let updated = fit.lock().ok().and_then(|mut guard| {
        let rec = guard.as_mut()?;
        rec.settled = Some(SettledFit {
            at,
            inner_height_px: inner_height,
            overflow_px: overflow,
            corrections,
        });
        Some(rec.clone())
    });
    if let Some(record) = updated {
        write_fit_record(state_dir, &record);
        Ok(true)
    } else {
        Ok(false)
    }
}

fn read_saved(state_dir: &Path) -> Option<Saved> {
    let raw = std::fs::read_to_string(state_dir.join(SAVED_POSITION)).ok()?;
    let saved: Saved = serde_json::from_str(&raw).ok()?;
    (saved.x.is_finite() && saved.y.is_finite()).then_some(saved)
}

fn forget_saved(state_dir: &Path) {
    match std::fs::remove_file(state_dir.join(SAVED_POSITION)) {
        Ok(()) => {
            log::info!("panel: back under the tray icon; the remembered position is forgotten")
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => log::warn!("panel: could not forget the remembered position: {e}"),
    }
}

/// Where the person drags the window to, written down off the event
/// thread. A drag reports dozens of moves a second; the writer keeps only
/// the newest and writes it once the moves have paused for [`SAVE_AFTER`],
/// so the file holds where the window came to rest, not a move per frame.
type Saver = std::sync::mpsc::Sender<Saved>;

const SAVE_AFTER: Duration = Duration::from_millis(250);

fn saver(state_dir: PathBuf) -> Saver {
    let (tx, rx) = std::sync::mpsc::channel::<Saved>();
    let spawned = std::thread::Builder::new()
        .name("position".into())
        .spawn(move || {
            while let Ok(mut latest) = rx.recv() {
                loop {
                    match rx.recv_timeout(SAVE_AFTER) {
                        Ok(next) => latest = next,
                        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => break,
                        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                }
                let body = serde_json::json!({ "x": latest.x, "y": latest.y }).to_string();
                if let Err(e) = hopsense_core::atomic::write_snapshot(
                    &state_dir.join(SAVED_POSITION),
                    body.as_bytes(),
                ) {
                    log::warn!("panel: could not remember where the window was left: {e}");
                }
            }
        });
    if let Err(e) = spawned {
        log::warn!(
            "panel: no position thread ({e}); a moved window will open under the icon next time"
        );
    }
    tx
}

/// Asynchronous so SQLite and file reads run on Tokio's blocking pool off
/// the window's UI thread (2026-12-13).
#[tauri::command]
async fn panel_view(
    app: tauri::AppHandle,
    paths: tauri::State<'_, Arc<Paths>>,
    cache: tauri::State<'_, Arc<Mutex<PanelCache>>>,
    range: Option<TimeRange>,
    apps: Option<bool>,
) -> Result<PanelView, String> {
    let paths = paths.inner().clone();
    let cache = cache.inner().clone();
    let range = range.unwrap_or_default();
    tauri::async_runtime::spawn_blocking(move || {
        let now = wall_now();
        mark_open(&paths.live_dir, now);
        if apps == Some(true) {
            mark_apps(&paths.live_dir, now);
        }
        refresh(&paths, now, range, &cache, || held_open(&app))
    })
    .await
    .map_err(|e| e.to_string())
}

/// One refresh. While the window is held open past a focus-out (the
/// Connect form, a leave, the support editor), it reads and lets the store
/// go, as every refresh did before the cache: that is the one way a panel
/// outlives a click elsewhere, such as on an uninstaller, and the agent an
/// uninstaller ends with `schtasks /End` leaves a `live.json` that looks
/// fresh for up to `STALE_AFTER_S`, so freshness alone would hold
/// `history.db` against `DelTree` that long (2026-12-13).
///
/// `held` is asked after the read, not before: Support and Download stop
/// the refreshes, so a read already running when one of them opens (and
/// sets its flag, then releases) must not leave the store open behind it.
fn refresh(
    paths: &Paths,
    now: f64,
    range: TimeRange,
    cache: &Mutex<PanelCache>,
    held: impl FnOnce() -> bool,
) -> PanelView {
    let view = gather_cached(paths, now, range, cache);
    if held() {
        release_panel_store(cache);
    }
    view
}

/// Tell the agent the window is open, at each refresh: it then rewrites
/// `recent.json` every five seconds rather than every minute
/// (`recent::PANEL_OPEN_FILE`). A mark that cannot be written costs only
/// a chart a minute behind; nothing else is lost.
fn mark_open(live_dir: &Path, now: f64) {
    let _ = std::fs::write(
        live_dir.join(hopsense_core::recent::PANEL_OPEN_FILE),
        format!("{now}"),
    );
}

/// Tell the agent the Apps view is open (design/apps.md): it then reads
/// the system's table every 3 s rather than every 30
/// (`recent::READER_APPS_FILE`). Written at each refresh while the view
/// shows, left to go stale once it closes.
fn mark_apps(live_dir: &Path, now: f64) {
    let _ = std::fs::write(
        live_dir.join(hopsense_core::recent::READER_APPS_FILE),
        format!("{now}"),
    );
}

/// Hand the device's dashboard to the viewer's own browser.
///
/// The only address the panel ever touches, and it does not fetch it. The
/// page passes back the address it was shown, but this is the function the
/// page can call with anything, so the page's word is not taken: the
/// address is read again from the agent's state, held to the launch policy
/// for the enrolled sink (`view::dashboard_target`, the rule the tray
/// uses), and opened only if it is that one.
///
/// Asynchronous, so it runs off the window's thread: on Linux the address
/// goes to the desktop portal first, which may take seconds to start.
#[tauri::command]
async fn open_dashboard(
    url: String,
    paths: tauri::State<'_, Arc<Paths>>,
    gate: tauri::State<'_, Dismiss>,
) -> Result<(), String> {
    // A click is proof that somebody is looking at this window, which is
    // the one thing the gate cannot learn from a compositor that never
    // focused it (`dismiss::Event::Used`).
    let _ = decide(&gate, dismiss::Event::Used);
    open_dashboard_url(&url, read_live(&paths.live_dir).as_ref(), &mut |u| {
        system_opener(u)
    })
}

/// The browser, started and not waited for. Waiting for the launcher froze
/// the whole panel for as long as the launcher took, when this ran on the
/// window's own thread: Omarchy's browser picker waits up to five minutes
/// for a choice (2026-09-27). A launcher that fails after it started says
/// so itself; only one that cannot start is an error here.
#[cfg(not(target_os = "linux"))]
fn system_opener(url: &str) -> std::io::Result<()> {
    open::that_detached(url)
}

/// On Linux the panel is the agent's child, inside the agent's systemd
/// unit, and a browser started as the panel's child joined it: in its
/// control group, so it died with the agent's next restart, and under its
/// restrictions (2026-10-08, a Chromium that could not open its profile).
/// So the address goes to the desktop portal, then to a user service, and
/// only then to `xdg-open` (`hopsense_core::browser`).
#[cfg(target_os = "linux")]
fn system_opener(url: &str) -> std::io::Result<()> {
    hopsense_core::browser::open_with(
        url,
        &mut portal_open,
        &mut hopsense_core::browser::run_service,
        &mut |u| open::that_detached(u),
    )
    .map(|_| ())
}

/// `OpenURI(parent_window, uri, options)`: no parent window, the address,
/// no options, as `xdg-open` asks from inside a sandbox.
#[cfg(target_os = "linux")]
fn portal_args(url: &str) -> gio::glib::Variant {
    use gio::glib::ToVariant;
    let options = std::collections::HashMap::<String, gio::glib::Variant>::new();
    ("", url, options).to_variant()
}

/// The portal on this session's bus. `Ok` once it has answered with its
/// request handle; the launch itself is the portal's.
#[cfg(target_os = "linux")]
fn portal_open(url: &str) -> Result<(), String> {
    use hopsense_core::browser;
    let bus = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE)
        .map_err(|e| e.to_string())?;
    let timeout_ms = i32::try_from(browser::PORTAL_TIMEOUT.as_millis()).unwrap_or(i32::MAX);
    bus.call_sync(
        Some(browser::portal_destination().as_str()),
        browser::PORTAL_PATH,
        &browser::portal_interface(),
        browser::PORTAL_METHOD,
        Some(&portal_args(url)),
        Some(gio::glib::VariantTy::new("(o)").map_err(|e| e.to_string())?),
        gio::DBusCallFlags::NONE,
        timeout_ms,
        gio::Cancellable::NONE,
    )
    .map(|_| ())
    .map_err(|e| e.to_string())
}

/// The check, apart from the window and with the launcher passed in, so a
/// test can show that a refused address never reaches one. What it logs
/// and returns names the reason, never the address: a dashboard address
/// carries its page's capability token.
fn open_dashboard_url(
    url: &str,
    live: Option<&view::LiveFile>,
    opener: &mut dyn FnMut(&str) -> std::io::Result<()>,
) -> Result<(), String> {
    let refuse = |why: String| {
        log::warn!("open dashboard: refused, nothing was opened: {why}");
        Err(why)
    };
    let Some(live) = live else {
        return refuse("the agent's state could not be read".into());
    };
    if let Some(stored) = live.tray.dashboard_url.as_deref()
        && let Err(why) =
            hopsense_core::weburl::Target::Dashboard.check(stored, live.upload.sink.as_deref())
    {
        return refuse(why.to_string());
    }
    let Some(target) = view::dashboard_target(live) else {
        return refuse("this device has no dashboard address".into());
    };
    if target != url {
        return refuse("the address is not this device's dashboard".into());
    }
    opener(target).map_err(|e| {
        // The kind only: `open`'s message for a launcher that exited
        // non-zero is the command line, and the address is on it.
        let why = format!("the launcher failed ({:?})", e.kind());
        log::warn!("open dashboard: {why}");
        why
    })
}

/// What Settings shows beyond its switches (2026-10-08): the brand's
/// tagline and website, and what HopSense keeps on this computer. Read when
/// Settings opens, never on the window's refresh.
#[tauri::command]
fn about(paths: tauri::State<'_, Arc<Paths>>) -> view::AboutView {
    about_of(&paths, wall_now())
}

fn about_of(paths: &Paths, now: f64) -> view::AboutView {
    view::AboutView {
        tagline: paths.tagline.clone(),
        site: paths
            .website
            .as_deref()
            .and_then(|w| hopsense_core::weburl::brand_page(w, "/").ok())
            .map(|u| u.origin().host()),
        footprint: history::read_footprint(&paths.state_dir, now),
        home_services: paths.home_services.clone(),
    }
}

/// One of the brand's own pages in the browser, on a click in Settings:
/// only the pages `weburl::BRAND_PAGES` lists, on the website the tray
/// passed. Nothing is fetched. Asynchronous for the same reason as
/// [`open_dashboard`]: the opener may wait seconds for the desktop portal.
#[tauri::command]
async fn open_site(
    page: String,
    paths: tauri::State<'_, Arc<Paths>>,
    gate: tauri::State<'_, Dismiss>,
) -> Result<(), String> {
    let _ = decide(&gate, dismiss::Event::Used);
    open_site_page(paths.website.as_deref(), &page, &mut |u| system_opener(u))
}

/// [`open_site`] apart from the window, with the launcher passed in.
fn open_site_page(
    website: Option<&str>,
    page: &str,
    opener: &mut dyn FnMut(&str) -> std::io::Result<()>,
) -> Result<(), String> {
    let Some(website) = website else {
        return Err("this build has no website".into());
    };
    let url = hopsense_core::weburl::brand_page(website, page).map_err(|why| {
        log::warn!("open site: refused, nothing was opened: {why}");
        why.to_string()
    })?;
    opener(url.as_str()).map_err(|e| {
        let why = format!("the launcher failed ({:?})", e.kind());
        log::warn!("open site: {why}");
        why
    })
}

/// Ask the agent to run a content check.
///
/// The panel cannot run one itself — it has no probes and no sockets — so
/// it leaves a request in the state directory. Consuming it is the
/// daemon's, and until the daemon does the window says "asked" and never
/// that a check happened.
#[tauri::command]
fn request_check(
    paths: tauri::State<'_, Arc<Paths>>,
    gate: tauri::State<'_, Dismiss>,
) -> Result<f64, String> {
    let _ = decide(&gate, dismiss::Event::Used);
    let now = wall_now();
    write_check_request(&paths.state_dir, now)?;
    Ok(now)
}

/// "Run a peak test" (design/modules.md): a press left for the agent in
/// `peak-request.json`, which the agent takes and answers in `live.json`'s
/// `modules.peak.outcome` under the id returned here. The panel measures
/// nothing and talks to nobody.
#[tauri::command]
fn request_peak(
    paths: tauri::State<'_, Arc<Paths>>,
    gate: tauri::State<'_, Dismiss>,
) -> Result<String, String> {
    let _ = decide(&gate, dismiss::Event::Used);
    hopsense_core::peak::write_request(&paths.state_dir, "panel", wall_now() as i64)
        .map(|r| r.id)
        .map_err(|e| e.to_string())
}

/// [`request_check`]'s file, apart from the window: `panel-request.json`
/// in the state directory, asked at `now`.
fn write_check_request(state_dir: &Path, now: f64) -> Result<(), String> {
    let body = serde_json::json!({ "kind": "content-check", "t": now });
    let path = state_dir.join("panel-request.json");
    // The daemon reads this file to learn a check was asked for, so it must
    // never see half of one; and the panel and the agent share a state
    // directory, so a temporary name derived from the destination is a name
    // two processes can pick at once.
    let body = serde_json::to_vec(&body).map_err(|e| e.to_string())?;
    hopsense_core::atomic::write(&path, &body, hopsense_core::atomic::Claim::Replace)
        .map_err(|e| e.to_string())
}

/// Settings changed a notification switch. The agent owns them, so
/// the panel leaves all three as one request, the way it asks for a check;
/// the agent saves them and says them back in `live.json`.
#[tauri::command]
fn set_notices(
    paths: tauri::State<'_, Arc<Paths>>,
    gate: tauri::State<'_, Dismiss>,
    outages: bool,
    wifi: bool,
    quality: bool,
) -> Result<(), String> {
    let _ = decide(&gate, dismiss::Event::Used);
    let body = serde_json::json!({
        "kind": "notices",
        "t": wall_now(),
        "outages": outages,
        "wifi": wifi,
        "quality": quality,
    });
    let path = paths.state_dir.join("panel-notices.json");
    let body = serde_json::to_vec(&body).map_err(|e| e.to_string())?;
    hopsense_core::atomic::write(&path, &body, hopsense_core::atomic::Claim::Replace)
        .map_err(|e| e.to_string())
}

/// Settings chose what the Linux tray icon shows: the index as digits or
/// the gauge. The agent owns it; the panel leaves the request, the way it
/// asks for the notification switches, and the agent says it back in
/// `live.json`'s `tray_display`.
#[tauri::command]
fn set_tray_display(
    paths: tauri::State<'_, Arc<Paths>>,
    gate: tauri::State<'_, Dismiss>,
    digits: bool,
) -> Result<(), String> {
    let _ = decide(&gate, dismiss::Event::Used);
    write_tray_request(&paths.state_dir, wall_now(), digits)
}

/// [`set_tray_display`]'s file: `panel-tray.json` in the state directory.
fn write_tray_request(state_dir: &Path, now: f64, digits: bool) -> Result<(), String> {
    let body = serde_json::json!({
        "kind": "tray",
        "t": now,
        "display": if digits { "digits" } else { "icon" },
    });
    let body = serde_json::to_vec(&body).map_err(|e| e.to_string())?;
    hopsense_core::atomic::write(
        &state_dir.join("panel-tray.json"),
        &body,
        hopsense_core::atomic::Claim::Replace,
    )
    .map_err(|e| e.to_string())
}

/// Settings turned the Linux tray icon off or on (2026-12-26). The agent
/// owns it, as every setting; the panel leaves a request naming the icon
/// alone, so the speed check's settings are left as they are, and the
/// agent takes the item out of the bar or puts it back, and says the
/// choice back in `live.json`'s `settings`.
#[tauri::command]
fn set_tray_icon(
    paths: tauri::State<'_, Arc<Paths>>,
    gate: tauri::State<'_, Dismiss>,
    shown: bool,
) -> Result<(), String> {
    let _ = decide(&gate, dismiss::Event::Used);
    write_tray_icon_request(&paths.state_dir, wall_now(), shown)
}

/// [`set_tray_icon`]'s file: `panel-settings.json`, with the icon alone.
fn write_tray_icon_request(state_dir: &Path, now: f64, shown: bool) -> Result<(), String> {
    let body = serde_json::json!({
        "kind": "settings",
        "t": now,
        "tray_icon": if shown { "on" } else { "off" },
    });
    let body = serde_json::to_vec(&body).map_err(|e| e.to_string())?;
    hopsense_core::atomic::write(
        &state_dir.join("panel-settings.json"),
        &body,
        hopsense_core::atomic::Claim::Replace,
    )
    .map_err(|e| e.to_string())
}

/// Settings changed the person's own settings: the plan, the check's
/// interval, metered checks. The agent owns them; the panel leaves the
/// whole set as one request, the way it leaves the notification switches,
/// and the agent checks each value, saves them and says them back in
/// `live.json`'s `settings`.
#[tauri::command]
fn set_settings(
    paths: tauri::State<'_, Arc<Paths>>,
    gate: tauri::State<'_, Dismiss>,
    settings: view::SettingsView,
) -> Result<(), String> {
    let _ = decide(&gate, dismiss::Event::Used);
    write_settings_request(&paths.state_dir, wall_now(), settings)
}

/// [`set_settings`]'s file: `panel-settings.json` in the state directory.
fn write_settings_request(state_dir: &Path, now: f64, s: view::SettingsView) -> Result<(), String> {
    let body = serde_json::json!({
        "kind": "settings",
        "t": now,
        "plan_down_mbps": s.plan_down_mbps,
        "plan_up_mbps": s.plan_up_mbps,
        "check_interval_min": s.check_interval_min,
        "metered_checks": s.metered_checks,
    });
    let body = serde_json::to_vec(&body).map_err(|e| e.to_string())?;
    hopsense_core::atomic::write(
        &state_dir.join("panel-settings.json"),
        &body,
        hopsense_core::atomic::Claim::Replace,
    )
    .map_err(|e| e.to_string())
}

/// The window is exactly as tall as what is in it.
///
/// A popover with a strip of empty ground at the bottom reads as broken,
/// and the contents genuinely vary: three stops or four, notes or none.
/// The page measures itself and says; this clamps and applies, because a
/// page that could ask for a window the height of the screen is a page
/// that could hide the desktop.
#[tauri::command]
fn fit_height(
    window: tauri::WebviewWindow,
    paths: tauri::State<'_, Arc<Paths>>,
    placed: tauri::State<'_, Placed>,
    fit: tauri::State<'_, FitState>,
    gate: tauri::State<'_, Dismiss>,
    height: f64,
) -> Result<f64, String> {
    if !height.is_finite() {
        return Err("Invalid panel height".into());
    }
    let fitted = size_and_place(
        &window,
        &paths.state_dir,
        &placed,
        &fit,
        height.max(WINDOW_MIN_H),
    )?;
    // A window held for Hyprland's rule appears at the page's first fit,
    // at that size (`show_on_bar`). Not at a later quiet moment: while the
    // window is hidden the page's later measures run to most of the
    // screen (952 px for a 560 px page, 2026-10-08), and its first is the
    // one nearest the truth.
    #[cfg(target_os = "linux")]
    if HYPR_HELD.load(std::sync::atomic::Ordering::SeqCst) {
        show_on_bar(&window, &gate, Some(fitted));
    }
    #[cfg(not(target_os = "linux"))]
    let _ = &gate;
    Ok(fitted)
}

/// Record the page's settled innerHeight, remaining overflow, and number of
/// correction passes in `panel-fit.json` (2026-12-06).
#[tauri::command]
fn panel_fit_settled(
    paths: tauri::State<'_, Arc<Paths>>,
    fit: tauri::State<'_, FitState>,
    inner_height: f64,
    overflow: f64,
    corrections: u32,
) -> Result<(), String> {
    record_fit_settled(
        &paths.state_dir,
        &fit,
        wall_now(),
        inner_height,
        overflow,
        corrections,
    )
    .map(|_| ())
}

/// Move the window with the pointer: the page calls this when the header
/// is pressed (anywhere but a control in it).
///
/// A command of our own rather than Tauri's `data-tauri-drag-region`,
/// for three reasons. The gate has to hear about the drag before any
/// focus-out a window manager sends while it moves the window, and the
/// sizing has to know that the next move report is the person's; both are
/// told here, on the same press. It needs no window permission in a
/// capability file, because it is the app's own command calling the
/// window's own method. And Tauri's region maximises the window on a
/// double click, which for a popover is a full-screen panel.
///
/// `start_dragging` hands the move to the platform: a Windows move loop,
/// AppKit's window drag, GTK's `begin_move_drag`, which is an interactive
/// move request a Wayland compositor honours even though it ignores
/// `set_position`. Asynchronous, as Tauri's own `start_dragging` command
/// is, so the request reaches the window the same way the drag region's
/// does.
#[tauri::command]
async fn start_drag(
    window: tauri::WebviewWindow,
    gate: tauri::State<'_, Dismiss>,
    placed: tauri::State<'_, Placed>,
) -> Result<(), String> {
    let _ = decide(&gate, dismiss::Event::Moved);
    if let Ok(mut p) = placed.lock() {
        p.drag_started();
    }
    window.start_dragging().map_err(|e| e.to_string())
}

#[tauri::command]
fn dismiss(window: tauri::Window) {
    let _ = window.close();
}

/// Whether something in the window must stay on screen whatever focus does:
/// the support editor, the Connect form, or a leave whose answer has not
/// been shown yet.
fn held_open(app: &tauri::AppHandle) -> bool {
    let support = app
        .try_state::<Arc<support::State>>()
        .is_some_and(|s| s.active.load(std::sync::atomic::Ordering::SeqCst));
    let leaving = app
        .try_state::<Arc<leave::State>>()
        .is_some_and(|s| s.active.load(std::sync::atomic::Ordering::SeqCst));
    let connecting = app
        .try_state::<Arc<connect::State>>()
        .is_some_and(|s| s.active.load(std::sync::atomic::Ordering::SeqCst));
    support || leaving || connecting
}

fn main() {
    // WebKitGTK's DMA-BUF renderer crashed twice at exit on a test
    // Linux laptop (2026-09-19 `free(): corrupted unsorted chunks`,
    // 2026-09-20 SIGSEGV in `gbm_device_destroy` racing an EGL thread, both
    // inside the web process's own `exit(0)`; Intel Arc, Omarchy). Without
    // that renderer the web process never creates a GBM device, so the
    // racing teardown is not run at all; the window draws through shared
    // memory instead, which a panel this size does not notice. A person's
    // own setting wins. Read before WebKit is initialised, hence first.
    #[cfg(target_os = "linux")]
    if std::env::var_os("WEBKIT_DISABLE_DMABUF_RENDERER").is_none() {
        // SAFETY: nothing else runs yet — no other thread exists to read
        // the environment while it changes.
        unsafe { std::env::set_var("WEBKIT_DISABLE_DMABUF_RENDERER", "1") };
    }
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    let (brand, slug) = brand_slug();
    let state = state_dir(&brand, &slug);
    let paths = Arc::new(Paths {
        live_dir: hopsense_core::statedir::live_dir(&state),
        state_dir: state,
        brand,
        tagline: brand_var("HOPSENSE_BRAND_TAGLINE"),
        website: brand_var("HOPSENSE_BRAND_WEBSITE"),
        home_services: connect::home_services(brand_var("HOPSENSE_BRAND_HOME_SERVICES").as_deref()),
    });
    hopsense_core::support::install_panic_record(paths.state_dir.clone(), "panel");
    // `--print-view` is the window's contents without the window: the same
    // JSON the page is handed, on stdout. It is what a support call asks
    // for when there is no screen to look at, and it is what the preview
    // page renders, so the picture that gets looked at is this half's own
    // output rather than a fixture somebody typed.
    if std::env::args().any(|a| a == "--print-view") {
        let view = gather(&paths, wall_now(), TimeRange::default());
        println!(
            "{}",
            serde_json::to_string_pretty(&view).unwrap_or_default()
        );
        return;
    }
    log::info!(
        "panel: reading {} (live files in {})",
        paths.state_dir.display(),
        paths.live_dir.display()
    );
    // Start the gate's clock at the process's own start.
    let _ = uptime();
    // Where the pointer is as the panel starts, before a person has had
    // time to move it: on Hyprland that is the tray icon they clicked, on
    // its bar (`hyprland.rs`).
    #[cfg(target_os = "linux")]
    let _ = HYPR_POINTER.set(hyprland::pointer());

    let gate: Dismiss = Arc::new(Mutex::new(Gate::default()));
    let placed: Placed = Arc::new(Mutex::new(Placement::default()));
    let for_setup = paths.clone();
    let for_ticker = gate.clone();
    let for_placing = placed.clone();
    let fit_state: FitState = Arc::new(Mutex::new(None));
    let for_fit = fit_state.clone();
    let for_saving = paths.state_dir.clone();
    tauri::Builder::default()
        .manage(paths)
        .manage(Arc::new(Mutex::new(PanelCache::default())))
        // Opened at "Download a report" (`--download`): the tray's item
        // (2026-10-16).
        .manage(Arc::new(support::State::with_download(
            std::env::args().any(|a| a == "--download"),
        )))
        // Opened at the leave confirmation (`--leave`). The Linux tray did
        // this until 2026-10-12, when Leave moved to Settings only there;
        // no tray passes it now, and it still works by hand.
        .manage(Arc::new(leave::State::with_intent(
            std::env::args().any(|a| a == "--leave"),
        )))
        // Opened at Connect (`--connect`): the tray's "Enter link or code"
        // where the build has no dialog of its own (2026-10-24).
        .manage(Arc::new(connect::State::with_intent(
            std::env::args().any(|a| a == "--connect"),
        )))
        .manage(gate.clone())
        .manage(placed)
        .manage(fit_state)
        .manage(saver(for_saving))
        .invoke_handler(tauri::generate_handler![
            panel_view,
            open_dashboard,
            about,
            open_site,
            request_check,
            request_peak,
            set_notices,
            set_tray_display,
            set_tray_icon,
            set_settings,
            fit_height,
            panel_fit_settled,
            start_drag,
            support::support_mode,
            support::support_prepare,
            support::support_save,
            support::support_send,
            support::report_download,
            support::download_intent,
            leave::leave_intent,
            leave::leave_request,
            leave::leave_status,
            leave::leave_cancel,
            connect::connect_intent,
            connect::connect_mode,
            connect::connect_request,
            connect::connect_status,
            connect::connect_cancel,
            connect::connect_sign_in,
            connect::connect_open,
            connect::connect_stop,
            modules::modules,
            modules::set_module,
            modules::module_status,
            modules::module_withdraw,
            modules::modules_told,
            dismiss
        ])
        .setup(move |app| {
            let builder = WebviewWindowBuilder::new(app, "panel", WebviewUrl::default())
                // The brand the tray started us with, not a literal: this
                // one binary serves every brand (see the header), and a
                // white-label install must not put a window called HopSense in
                // the compositor's window list.
                .title(&for_setup.brand)
                .inner_size(WINDOW_W, WINDOW_H)
                // GTK/Wayland ignores later resize requests when this is
                // false. Equal min/max constraints below keep the popover
                // fixed for the user while letting its content resize it.
                .resizable(cfg!(target_os = "linux"))
                .decorations(false)
                .always_on_top(true)
                .skip_taskbar(true)
                .shadow(true)
                .visible(false);
            #[cfg(target_os = "linux")]
            let builder = builder
                .min_inner_size(WINDOW_W, WINDOW_H)
                .max_inner_size(WINDOW_W, WINDOW_H);
            // A popover, as macOS draws one (2026-09-15): the system's own
            // popover material behind a transparent webview, its rounded
            // corners and its shadow, the look of a menu-bar menu. The page
            // paints no ground of its own there (`data-platform`). Other
            // platforms keep a solid window: their compositors vary.
            #[cfg(target_os = "macos")]
            let builder = builder.transparent(true).effects(
                tauri::window::EffectsBuilder::new()
                    .effect(tauri::window::Effect::Popover)
                    .state(tauri::window::EffectState::Active)
                    .radius(12.0)
                    .build(),
            );
            let window = builder.build()?;
            place_window(&window, &for_setup.state_dir, &for_placing, &for_fit);
            // On Hyprland, held back until the page has measured itself, so
            // it appears once, in its place under the bar and at its size
            // (`show_on_bar`); shown by the page's first fit, or after
            // `HOLD_AT_MOST` if that never comes. Anywhere else, now.
            #[cfg(target_os = "linux")]
            let held = hold_for_the_bar();
            #[cfg(not(target_os = "linux"))]
            let held = false;
            if held {
                #[cfg(target_os = "linux")]
                {
                    let (w, g) = (window.clone(), for_ticker.clone());
                    let _ = std::thread::Builder::new()
                        .name("show".into())
                        .spawn(move || {
                            std::thread::sleep(HOLD_AT_MOST);
                            show_on_bar(&w, &g, None);
                        });
                }
            } else {
                show_window(&window, &for_ticker);
            }
            #[cfg(target_os = "linux")]
            hang_from_bar(for_placing.clone());
            watch(for_ticker.clone(), window);
            Ok(())
        })
        .on_window_event(|window, event| {
            // The window reports every move, ours included; `Placement`
            // tells the person's drag from our own `set_position`, and
            // only the drag reaches the gate.
            if let WindowEvent::Moved(at) = *event {
                let by_person = window
                    .app_handle()
                    .try_state::<Placed>()
                    .and_then(|p| {
                        p.lock()
                            .ok()
                            .map(|mut p| p.reported((f64::from(at.x), f64::from(at.y))))
                    })
                    .unwrap_or(false);
                if by_person && let Some(gate) = window.app_handle().try_state::<Dismiss>() {
                    let _ = decide(&gate, dismiss::Event::Moved);
                }
                // Remembered for the next launch, except where the display
                // server places windows itself and the position reported
                // is not the one on screen.
                if by_person
                    && !anchor::positioning_is_advisory()
                    && let Some(save) = window.app_handle().try_state::<Saver>()
                {
                    let _ = save.send(Saved {
                        x: f64::from(at.x),
                        y: f64::from(at.y),
                    });
                }
                return;
            }
            // A popover that will not dismiss is worse than no popover, so
            // losing focus still closes this one; `dismiss::Gate` decides
            // which focus-out is a person leaving. Because the process owns
            // exactly one window, closing it ends the process.
            if let WindowEvent::Focused(on) = *event {
                if held_open(window.app_handle()) {
                    return;
                }
                let Some(gate) = window.app_handle().try_state::<Dismiss>() else {
                    return;
                };
                let act = decide(&gate, dismiss::Event::Focus(on));
                // The one line that says which of the two worlds this
                // desktop turned out to be, and it is the line the Wayland
                // faults would have been found by: a focus-out at +1.3 s
                // that the old code obeyed (2026-09-09), and a first
                // focus-out with no focus-in before it (2026-10-08). One
                // line per focus change, so it is kept at info.
                log::info!("panel: focus {on} at {:.3}s; {act:?}", uptime());
                if act == Act::Close {
                    let _ = window.close();
                }
            }
        })
        .run(tauri::generate_context!())
        .expect("the panel could not start");
}

/// Whether the window is on screen yet: `show_window` puts it there once.
static SHOWN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Put the window on screen, once.
fn show_window(window: &tauri::WebviewWindow, gate: &Dismiss) {
    if SHOWN.swap(true, std::sync::atomic::Ordering::SeqCst) {
        return;
    }
    if let Err(e) = window.show() {
        log::warn!("panel: could not show the window ({e})");
    }
    // The clock starts when the window is on screen, not when the
    // process started: a webview that takes a second to come up must not
    // spend the grace before anything is visible.
    let _ = decide(gate, dismiss::Event::Shown);
    // Asked for once. A compositor that grants it sends `Focused(true)`
    // in milliseconds; one that refuses sends nothing at all, and
    // `dismiss`'s third rule covers that. On Linux this one never arrives
    // (tao drops it: GTK does not show the window until the `show` above
    // is taken off its queue), so `watch` asks again on its first tick.
    let _ = window.set_focus();
}

/// How long a window held for Hyprland's rule waits for the page's first
/// fit before it is shown anyway, at whatever size it has.
#[cfg(target_os = "linux")]
const HOLD_AT_MOST: Duration = Duration::from_millis(1500);

/// Whether the window is held for Hyprland's placement rule.
#[cfg(target_os = "linux")]
static HYPR_HELD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The window class the rule matches, once it is known to be honoured.
#[cfg(target_os = "linux")]
static HYPR_PATTERN: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// Whether to hold the window until it can appear in its place
/// (2026-10-08). Hyprland maps a window where it likes and animates a
/// later move, so a panel moved under the bar after mapping slid there
/// from the middle of the screen. A named window rule placed before the
/// window maps puts it there directly, and turns off its animation, so the
/// small correction after the page's second measure is not a visible bob.
/// Held only when the pointer is on a bar and the compositor has named
/// rules (a Lua configuration, 0.56), which switching the place rule off
/// asks.
///
/// Switched off on every start, held or not (2026-10-17): a position the
/// rule was given stays with it until it is (`hyprland::PLACE_RULE`), and
/// a panel opened from a terminal, the pointer mid-screen, mapped under the
/// bar at (956, 32) where an earlier one from the tray had been, and grew
/// about its middle into the bar.
#[cfg(target_os = "linux")]
fn hold_for_the_bar() -> bool {
    let Some(pattern) = std::env::args_os()
        .next()
        .and_then(|a| {
            Path::new(&a)
                .file_name()
                .map(|f| f.to_string_lossy().into_owned())
        })
        .and_then(|program| hyprland::class_pattern(&program))
    else {
        return false;
    };
    if !hyprland::unplace()
        || hang_target((WINDOW_W, WINDOW_H)).is_none()
        || !hyprland::keep_still(&pattern)
    {
        return false;
    }
    let _ = HYPR_PATTERN.set(pattern);
    HYPR_HELD.store(true, std::sync::atomic::Ordering::SeqCst);
    true
}

/// Show a held window where it hangs from the bar for `height` (its
/// current height when `None`): the rule first, then the window, which
/// Hyprland maps in place at its size.
#[cfg(target_os = "linux")]
fn show_on_bar(window: &tauri::WebviewWindow, gate: &Dismiss, height: Option<f64>) {
    if SHOWN.load(std::sync::atomic::Ordering::SeqCst) {
        return;
    }
    let height = height.unwrap_or_else(|| {
        let scale = window.scale_factor().unwrap_or(1.0);
        window
            .outer_size()
            .map(|s| f64::from(s.height) / scale)
            .unwrap_or(WINDOW_H)
    });
    if let (Some(pattern), Some(at)) = (HYPR_PATTERN.get(), hang_target((WINDOW_W, height))) {
        if hyprland::place(pattern, at) {
            log::info!(
                "panel: Hyprland maps the window under the bar at ({}, {})",
                at.0,
                at.1
            );
        }
    }
    show_window(window, gate);
}

/// Where the pointer was as the panel started, when this session is
/// Hyprland's; `None` in any other session.
#[cfg(target_os = "linux")]
static HYPR_POINTER: std::sync::OnceLock<Option<hyprland::Point>> = std::sync::OnceLock::new();

/// Whether Hyprland has taken a placement from us, so a resize re-places.
#[cfg(target_os = "linux")]
static HYPR_PLACED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(target_os = "linux")]
fn hyprland_placed() -> bool {
    HYPR_PLACED.load(std::sync::atomic::Ordering::Relaxed)
}

/// Where the window hangs from the bar the pointer was on, for a window
/// of `size` logical pixels; `None` when there is nothing to hang from
/// (no pointer read, or not on a bar).
#[cfg(target_os = "linux")]
fn hang_target(size: (f64, f64)) -> Option<(i64, i64)> {
    let pointer = (*HYPR_POINTER.get()?)?;
    hyprland::target(pointer, &hyprland::monitors(), size)
}

/// Keep the window hung from the bar until its size settles.
///
/// Hyprland grows and shrinks a floating window about its centre, so the
/// page's first fit, a few hundred milliseconds after the move, lifted the
/// window's top over the bar (2026-10-08: placed at y 32, a 612 px window
/// then sat at y -14 under a 26 px bar). So the window is watched while it
/// settles, on this thread and never longer than `SETTLE_FOR`: each time
/// the compositor reports it somewhere else than its size hangs from, it is
/// moved there, and once its size has held for `SETTLED_AFTER` in place,
/// the watch ends. A person's drag ends it too.
#[cfg(target_os = "linux")]
fn settle_on_bar(placed: &Placed) -> Option<(i64, i64, bool)> {
    const SETTLE_FOR: Duration = Duration::from_millis(2500);
    const SETTLED_AFTER: Duration = Duration::from_millis(300);
    let pid = std::process::id();
    let start = Instant::now();
    let (mut last_size, mut since) = (None, Instant::now());
    let mut result = None;
    let mut off_icon = false;
    while start.elapsed() < SETTLE_FOR {
        if placed.lock().map(|p| p.moved()).unwrap_or(false) {
            return result;
        }
        if let Some((at, size)) = hyprland::window(pid) {
            if last_size != Some(size) {
                (last_size, since) = (Some(size), Instant::now());
            }
            let (x, y) = hang_target(size)?;
            let there = (at.x - x as f64).abs() <= 1.0 && (at.y - y as f64).abs() <= 1.0;
            if !there {
                result = Some((x, y, hyprland::move_window(pid, x, y)));
            } else {
                if !std::mem::replace(&mut off_icon, true) {
                    pointer_off_the_icon(at, size);
                }
                result = result.or(Some((x, y, true)));
                if since.elapsed() >= SETTLED_AFTER {
                    return result;
                }
            }
        }
        std::thread::sleep(Duration::from_millis(30));
    }
    result
}

/// Take the pointer off the tray icon and just inside the window, once
/// the window hangs in place (2026-10-09).
///
/// Omarchy's bar shows an icon's tooltip while the pointer rests on it,
/// with the text it had when the pointer arrived, and the tooltip sits
/// over the top of a window hung from the bar. Nothing the tray item says
/// takes it away (an empty tooltip falls back to the item's name), but the
/// pointer leaving the icon does, a compositor move included: on this
/// laptop the tooltip was gone 0.5 s after one. So a pointer still resting
/// where the panel was opened from is moved straight into the window, which
/// also puts it where focus follows it. One already on its way elsewhere
/// is left alone.
#[cfg(target_os = "linux")]
fn pointer_off_the_icon(at: hyprland::Point, size: (f64, f64)) {
    let (Some(Some(start)), Some(now)) = (HYPR_POINTER.get().copied(), hyprland::pointer()) else {
        return;
    };
    if !hyprland::resting_on_bar(start, now, &hyprland::monitors()) {
        log::info!("panel: the pointer has left the tray icon; it stays where it is");
        return;
    }
    let (x, y) = hyprland::into_window(now, at, size);
    if hyprland::move_pointer(x, y) {
        log::info!("panel: moved the pointer off the tray icon into the window, at ({x}, {y})");
    }
}

/// On Hyprland, hang the window from the bar where the tray icon was
/// clicked (`hyprland.rs`, 2026-10-08). The compositor moves only a window
/// it has mapped, so this waits for that, briefly and off the window's
/// thread, and says in the log which placement the window got.
#[cfg(target_os = "linux")]
fn hang_from_bar(placed: Placed) {
    if !matches!(HYPR_POINTER.get(), Some(Some(_))) {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("hyprland".into())
        .spawn(move || {
            let pid = std::process::id();
            // Long enough for a window held for the rule (`HOLD_AT_MOST`).
            let deadline = std::time::Instant::now() + Duration::from_secs(4);
            while hyprland::window(pid).is_none() {
                if std::time::Instant::now() > deadline {
                    if HYPR_PATTERN.get().is_some() {
                        hyprland::unplace();
                    }
                    log::info!("panel: Hyprland did not map the window in 4 s; its placement stands");
                    return;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            // Mapped: the rule has placed it and is switched off, so a
            // panel opened later from a launcher is not put where this one
            // was; the still rule keeps the moves below unanimated.
            if HYPR_PATTERN.get().is_some() {
                hyprland::unplace();
            }
            match settle_on_bar(&placed) {
                Some((x, y, true)) => {
                    HYPR_PLACED.store(true, std::sync::atomic::Ordering::Relaxed);
                    log::info!("panel: Hyprland hung the window from the bar under the pointer, at ({x}, {y})");
                }
                Some((x, y, false)) => {
                    log::info!("panel: Hyprland did not take the move to ({x}, {y}); its placement stands")
                }
                None => {
                    let at = HYPR_POINTER.get().copied().flatten();
                    log::info!(
                        "panel: the pointer ({:.0}, {:.0}) was not on a bar; Hyprland's placement stands",
                        at.map_or(f64::NAN, |p| p.x),
                        at.map_or(f64::NAN, |p| p.y)
                    )
                }
            }
        });
    if let Err(e) = spawned {
        log::warn!("panel: no Hyprland placement ({e})");
    }
}

/// Ask the gate again on a timer.
///
/// Two of the three rules need it: a focus-out inside the grace is
/// remembered and settled when the grace ends, and a window focus never
/// reached closes on its own. Neither has an event of its own to ride on,
/// because both are "nothing happened, and that is the news".
///
/// The thread ends when the gate says Close or the window has gone; it
/// holds no lock across the sleep or across a question to the window.
///
/// On Linux it also asks the window about its focus until the first focus
/// event arrives (2026-10-08, `dismiss::Event::Seen`), and asks the
/// compositor for focus once, on its first tick, if none has come: the
/// `set_focus` in `main`'s setup never reaches GTK, because tao sends it
/// only to a window GTK already shows and the `show` before it is still
/// queued then. Windows and macOS report focus in milliseconds, and there
/// this thread does what it always did.
fn watch(gate: Dismiss, window: tauri::WebviewWindow) {
    std::thread::Builder::new()
        .name("dismiss".into())
        .spawn(move || {
            let mut asked_for_focus = !asks_the_window();
            let mut seen: Option<bool> = None;
            loop {
                std::thread::sleep(TICK);
                if held_open(window.app_handle()) {
                    continue;
                }
                let (never_focused, asks) = {
                    let Ok(g) = gate.lock() else { return };
                    (!g.was_focused(), g.asks())
                };
                if asks_the_window() && asks {
                    // GTK's `is_active`, read on the window's own thread.
                    let focused = window.is_focused().unwrap_or(false);
                    if !asked_for_focus && !focused && window.is_visible().unwrap_or(false) {
                        asked_for_focus = true;
                        log::info!(
                            "panel: no focus at {:.3}s; asking the compositor for it now the window is on screen",
                            uptime()
                        );
                        let _ = window.set_focus();
                    }
                    let act = decide(&gate, dismiss::Event::Seen(focused));
                    // One line when the answer changes, and only once it
                    // has been yes: the line that says no focus event
                    // reached the panel although the window had focus.
                    if seen != Some(focused) && (focused || seen == Some(true)) {
                        log::info!(
                            "panel: the window says focus {focused} at {:.3}s, with no focus event; {act:?}",
                            uptime()
                        );
                    }
                    seen = Some(focused);
                    if act == Act::Close {
                        let _ = window.close();
                        return;
                    }
                }
                if decide(&gate, dismiss::Event::Tick) == Act::Close {
                    if never_focused {
                        // Said plainly, because it is the degraded path and
                        // the next person to read this log should not have
                        // to work out why a window closed with nobody near
                        // it.
                        log::warn!(
                            "panel: this compositor never gave the window focus, so nothing \
                             could ever dismiss it; closing after {:.0}s",
                            dismiss::LINGER_S
                        );
                    }
                    let _ = window.close();
                    return;
                }
            }
        })
        .map(|_| ())
        .unwrap_or_else(|e| log::warn!("panel: no dismiss thread ({e}); focus alone will decide"));
}

/// Whether the dismiss thread asks the window about its focus and asks
/// the compositor for it (`watch`): Linux only. Windows and macOS report
/// focus in milliseconds, and their thread stays as it was.
fn asks_the_window() -> bool {
    cfg!(target_os = "linux")
}

/// Put the window under the tray icon, on the display the icon is on.
///
/// Everything decidable is decided in `anchor::place`, which is pure and
/// has the awkward monitors as tests. This only turns Tauri's monitors
/// and the anchor file into rectangles and applies the answer.
fn place_window(window: &tauri::WebviewWindow, state_dir: &Path, placed: &Placed, fit: &FitState) {
    if let Err(error) = size_and_place(window, state_dir, placed, fit, WINDOW_H) {
        log::warn!("panel: could not place window: {error}");
    }
}

/// Size the window for `height` logical pixels of content and put it
/// where it belongs: under the tray icon until the person has dragged it,
/// and where they left it afterwards (`anchor::keep`).
fn size_and_place(
    window: &tauri::WebviewWindow,
    state_dir: &Path,
    placed: &Placed,
    fit: &FitState,
    height: f64,
) -> Result<f64, String> {
    // Everything is in physical device pixels: what the tray publishes,
    // what a monitor reports, and what `set_position` takes. See
    // `anchor::Rect`.
    let now = wall_now();
    let scale = window.scale_factor().unwrap_or(1.0);
    let monitors = window.available_monitors().unwrap_or_default();
    let bounds: Vec<Rect> = monitors
        .iter()
        .map(|m| Rect {
            x: f64::from(m.position().x),
            y: f64::from(m.position().y),
            w: f64::from(m.size().width),
            h: f64::from(m.size().height),
        })
        .collect();
    let screens: Vec<Rect> = monitors
        .iter()
        .map(|m| {
            let p = m.work_area().position;
            let s = m.work_area().size;
            Rect {
                x: f64::from(p.x),
                y: f64::from(p.y),
                w: f64::from(s.width),
                h: f64::from(s.height),
            }
        })
        .collect();
    log::debug!("panel: scale {scale}, monitors {screens:?}");
    let moved = placed.lock().map(|p| p.moved()).unwrap_or(false);
    // Where the window is now, when the person has put it there; `None`
    // until then, and whenever the platform will not say.
    let dragged_to = moved
        .then(|| window.outer_position().ok().zip(window.outer_size().ok()))
        .flatten()
        .map(|(p, s)| Rect {
            x: f64::from(p.x),
            y: f64::from(p.y),
            w: f64::from(s.width),
            h: f64::from(s.height),
        });
    let advisory = anchor::positioning_is_advisory();
    let published = dragged_to
        .is_none()
        .then(|| read_anchor(state_dir))
        .flatten();
    let saved = (dragged_to.is_none() && !advisory)
        .then(|| read_saved(state_dir))
        .flatten();
    let decision = resolve_placement(
        dragged_to, published, saved, advisory, now, scale, height, &bounds, &screens, CORNER,
    );
    if let Some((ax, ay)) = decision.off_display_anchor {
        log::info!(
            "panel: the tray item is off every display ({ax:.0}, {ay:.0}); using the platform's tray corner"
        );
    } else if matches!(
        decision.anchor_source,
        AnchorSource::Stale | AnchorSource::FallbackCorner
    ) && dragged_to.is_none()
    {
        log::info!("panel: no fresh tray anchor; using the platform's tray corner");
    }
    match decision.restore_action {
        RestoreAction::Restored => {
            if let Ok(mut p) = placed.lock() {
                p.restored();
            }
        }
        RestoreAction::ForgetSaved => forget_saved(state_dir),
        RestoreAction::None => {}
    }
    let (x, y, height_px) = (decision.x, decision.y, decision.height_px);
    let logical_height = height_px / scale;
    log::debug!("panel: content requested {height}, fitting to {logical_height} logical pixels");
    #[cfg(target_os = "linux")]
    let (set_w, set_h, set_unit) = {
        window
            .set_size_constraints(tauri::WindowSizeConstraints {
                min_width: Some(tauri::LogicalUnit(WINDOW_W).into()),
                max_width: Some(tauri::LogicalUnit(WINDOW_W).into()),
                min_height: Some(tauri::LogicalUnit(logical_height).into()),
                max_height: Some(tauri::LogicalUnit(logical_height).into()),
            })
            .map_err(|e| e.to_string())?;
        // GTK sizes in logical units and is constrained to them above.
        window
            .set_size(tauri::LogicalSize::new(WINDOW_W, logical_height))
            .map_err(|e| e.to_string())?;
        (WINDOW_W, logical_height, "logical")
    };
    #[cfg(not(target_os = "linux"))]
    let (set_w, set_h, set_unit) = {
        // In device pixels where the platform takes them as given: a logical
        // size is rounded to the nearest device pixel on the way in, which can
        // undo the round-up `fit_height` made.
        let w = (WINDOW_W * scale).ceil() as u32;
        let h = height_px as u32;
        window
            .set_size(tauri::PhysicalSize::new(w, h))
            .map_err(|e| e.to_string())?;
        (f64::from(w), f64::from(h), "physical")
    };
    // A moved window that is already where `keep` wants it is left alone:
    // a `set_position` to its own position is a move report for nothing.
    let unchanged = dragged_to.is_some_and(|c| (c.x, c.y) == (x, y));
    if !unchanged {
        // Said before it is asked, so the move the window reports back is
        // recognised as ours and not taken for the person's.
        if let Ok(mut p) = placed.lock() {
            p.asked((x, y));
        }
        window
            .set_position(PhysicalPosition::new(x, y))
            .map_err(|e| e.to_string())?;
    }
    store_fit_record(
        state_dir,
        fit,
        PanelFitRecord {
            at: now,
            platform: std::env::consts::OS.to_string(),
            scale_factor: scale,
            monitors: screens,
            anchor_source: decision.anchor_source,
            anchor: decision.anchor,
            requested_css_px: height,
            fit_height_px: decision.fit_height_px,
            keep_result: decision.keep_result,
            size_set: SizeSet {
                width: set_w,
                height: set_h,
                unit: set_unit.to_string(),
                logical_height_px: logical_height,
                x,
                y,
                position_unchanged: unchanged,
            },
            settled: None,
        },
    );
    // On Hyprland, the window it placed under the bar stays hung from it as
    // its height changes: a bar at the bottom moves the top edge.
    #[cfg(target_os = "linux")]
    if !moved && hyprland_placed() {
        let placed = placed.clone();
        let _ = std::thread::Builder::new()
            .name("hyprland".into())
            .spawn(move || settle_on_bar(&placed));
    }
    if anchor::positioning_is_advisory() {
        // Observed, not assumed (2026-09-09, Hyprland 0.56.2): the window
        // was asked for the tray corner and the compositor put it in the
        // middle of the screen. Wayland gives a client no say in where its
        // own toplevel lands, so this arithmetic is discarded there — which
        // is worth one line in the log rather than a mystery.
        log::debug!(
            "panel: asked for ({x:.0}, {y:.0}); a Wayland compositor places its own windows, \
             so this is advisory"
        );
    }
    // The height the window got, in logical pixels: less than the page
    // asked for on a screen too short for it, which the page answers by
    // giving up chart height rather than scrolling (2026-09-24).
    Ok(logical_height)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The agent rewrites `recent.json` every five seconds only while this
    /// window says it is open, with the time, at each refresh.
    #[test]
    fn the_window_tells_the_agent_it_is_open() {
        let dir = tempfile::tempdir().unwrap();
        mark_open(dir.path(), 1234.5);
        mark_apps(dir.path(), 1234.5);
        assert_eq!(
            std::fs::read_to_string(dir.path().join(hopsense_core::recent::READER_APPS_FILE))
                .unwrap(),
            "1234.5"
        );
        let text = std::fs::read_to_string(dir.path().join(hopsense_core::recent::PANEL_OPEN_FILE))
            .unwrap();
        assert_eq!(text.trim().parse::<f64>().unwrap(), 1234.5);
        mark_open(&dir.path().join("missing"), 1.0); // a folder that is gone costs nothing
    }

    /// A made-up brand website, built from parts: a dotted literal reads
    /// as a host to the egress gate.
    fn site() -> String {
        ["https:", "", "brand", "example"]
            .join("/")
            .replace("/brand/", "/brand.")
    }

    /// Settings' links open only the listed pages of the brand's website,
    /// and nothing at all without one; a refused page never reaches the
    /// launcher.
    #[test]
    fn settings_open_only_the_brands_listed_pages() {
        let opened = std::cell::RefCell::new(Vec::new());
        let mut opener = |u: &str| {
            opened.borrow_mut().push(u.to_string());
            Ok(())
        };
        assert!(open_site_page(None, "/", &mut opener).is_err());
        assert!(open_site_page(Some(&site()), "/d/x", &mut opener).is_err());
        assert!(open_site_page(Some("file:///etc/passwd"), "/", &mut opener).is_err());
        assert!(
            opened.borrow().is_empty(),
            "nothing refused was opened: {opened:?}"
        );
        open_site_page(Some(&site()), "/ai-agents", &mut opener).unwrap();
        assert_eq!(*opened.borrow(), vec![format!("{}/ai-agents", site())]);
    }

    /// Settings' about block: the brand's words and website host, and what
    /// the history holds, read from the state directory; nothing about the
    /// history without one.
    #[test]
    fn settings_read_what_the_history_keeps() {
        let dir = tempfile::tempdir().unwrap();
        let mut paths = Paths {
            state_dir: dir.path().to_path_buf(),
            live_dir: dir.path().to_path_buf(),
            brand: "HopSense".into(),
            tagline: Some("Is it the Wi-Fi?".into()),
            website: Some(site()),
            home_services: Vec::new(),
        };
        let a = about_of(&paths, 10_000.0);
        assert_eq!(a.tagline.as_deref(), Some("Is it the Wi-Fi?"));
        assert_eq!(
            a.site.as_deref(),
            Some(["brand", "example"].join(".").as_str())
        );
        assert_eq!(a.footprint, None, "no history yet");

        drop(hopsense_core::store::Store::open(&dir.path().join("history.db")).unwrap());
        let f = about_of(&paths, 10_000.0).footprint.expect("a history");
        assert!(f.history_bytes > 0);
        assert_eq!(
            (f.history_from, f.checks_week, f.check_bytes_week),
            (None, 0, 0)
        );

        paths.website = None;
        assert_eq!(about_of(&paths, 10_000.0).site, None);
    }

    #[test]
    fn without_the_flag_the_state_directory_is_the_agents_own() {
        // `state_dir` reads the real process arguments, which a test has
        // no business setting; with none given it is the agent's rule.
        assert_eq!(
            state_dir("HopSense", "hopsense"),
            hopsense_core::statedir::default_state_dir("HopSense", "hopsense")
        );
        #[cfg(target_os = "linux")]
        assert!(
            state_dir("HopSense", "hopsense").ends_with("state/hopsense"),
            "under the XDG state home, never the data home"
        );
    }

    /// The agent's state as `open_dashboard` reads it: this dashboard
    /// address, recorded for this sink.
    fn live_with(dashboard: Option<&str>, sink: Option<&str>) -> view::LiveFile {
        let mut live = view::LiveFile::default();
        live.tray.dashboard_url = dashboard.map(str::to_string);
        live.upload.sink = sink.map(str::to_string);
        live
    }

    /// Click the button with `url` from the page and `live` on disk; what
    /// reached the launcher, and the answer the page got.
    fn click(url: &str, live: Option<&view::LiveFile>) -> (Vec<String>, Result<(), String>) {
        let mut opened = Vec::new();
        let out = open_dashboard_url(url, live, &mut |u| {
            opened.push(u.to_string());
            Ok(())
        });
        (opened, out)
    }

    const SINK: Option<&str> = Some(concat!("https", "://sink.example"));

    #[test]
    fn a_dashboard_url_the_launch_policy_refuses_never_reaches_the_launcher() {
        for bad in [
            "file:///etc/passwd",
            "javascript:alert(1)",
            "x-custom-handler:run",
            "",
            "ftp://x/y",
            "/d/abc",
            concat!("https", "://evil.example/d/abc"),
            concat!("http", "://sink.example/d/abc"),
            concat!("https", "://user:pw@sink.example/d/abc"),
        ] {
            // Recorded by the agent and passed back by the page alike.
            let live = live_with(Some(bad), SINK);
            let (opened, out) = click(bad, Some(&live));
            assert!(opened.is_empty(), "{bad:?} reached the launcher");
            let why = out.expect_err("refused");
            assert!(
                bad.is_empty() || !why.contains(bad),
                "the answer names the reason, not the address: {why}"
            );
        }
    }

    /// The page can call the command with any address. Only the one the
    /// agent recorded, and the policy allows, is opened.
    #[test]
    fn the_page_cannot_choose_what_the_panel_opens() {
        let page = concat!("https", "://sink.example/d/0123abcd");
        let live = live_with(Some(page), SINK);
        for other in [
            "file:///etc/passwd",
            concat!("https", "://sink.example/d/another-device"),
        ] {
            let (opened, out) = click(other, Some(&live));
            assert!(opened.is_empty(), "{other} reached the launcher");
            assert!(out.is_err());
        }
        // No state, or no enrolled sink recorded: nothing to hold it to.
        assert!(click(page, None).0.is_empty());
        assert!(click(page, Some(&live_with(Some(page), None))).0.is_empty());
        // The recorded page, on its sink, is opened exactly as recorded.
        let (opened, out) = click(page, Some(&live));
        assert_eq!(out, Ok(()));
        assert_eq!(opened, [page]);
    }

    #[test]
    fn a_launcher_failure_does_not_echo_the_address() {
        let page = concat!("https", "://sink.example/d/0123abcd");
        let live = live_with(Some(page), SINK);
        let out = open_dashboard_url(page, Some(&live), &mut |u| {
            Err(std::io::Error::other(format!(
                "Launcher \"xdg-open\" \"{u}\" failed"
            )))
        });
        let why = out.expect_err("a failure");
        assert!(!why.contains("0123abcd"), "{why}");
    }

    #[test]
    fn a_missing_anchor_file_is_not_an_error() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(read_anchor(dir.path()), None);
        std::fs::write(dir.path().join("tray-anchor.json"), b"not json").unwrap();
        assert_eq!(read_anchor(dir.path()), None);
    }

    /// R3b (2026-12-06): `panel-fit.json` records every sizing decision across
    /// all five anchor sources, merges the page's settled figures, writes
    /// atomically with no temp files left behind, and stays strictly bounded
    /// with only numeric geometry and fixed tokens (no names or addresses).
    #[test]
    fn panel_fit_record_pins_shape_sources_settled_and_bounds() {
        let now = 1_800_000_000.0;
        let bounds = vec![Rect {
            x: 0.0,
            y: 0.0,
            w: 1920.0,
            h: 1080.0,
        }];
        let screens = vec![Rect {
            x: 0.0,
            y: 0.0,
            w: 1920.0,
            h: 1020.0,
        }];
        let fresh_anchor = Anchor {
            item: Rect {
                x: 1750.0,
                y: 1030.0,
                w: 32.0,
                h: 32.0,
            },
            t: now - 1.0,
        };
        let stale_anchor = Anchor {
            item: fresh_anchor.item,
            t: now - 3600.0,
        };
        let off_display_anchor = Anchor {
            item: Rect {
                x: -4000.0,
                y: 10.0,
                w: 32.0,
                h: 32.0,
            },
            t: now - 1.0,
        };
        let saved_left = Saved { x: 180.0, y: 200.0 };
        let dragged_rect = Rect {
            x: 120.0,
            y: 300.0,
            w: 780.0,
            h: 720.0,
        };

        let d_pub = resolve_placement(
            None,
            Some(fresh_anchor),
            None,
            false,
            now,
            1.5,
            560.0,
            &bounds,
            &screens,
            Corner::BottomRight,
        );
        assert_eq!(d_pub.anchor_source, AnchorSource::Published);
        assert_eq!(d_pub.anchor, fresh_anchor.item);
        assert!(d_pub.fit_height_px.is_some());
        assert_eq!(d_pub.keep_result, None);

        let d_stale = resolve_placement(
            None,
            Some(stale_anchor),
            None,
            false,
            now,
            1.5,
            560.0,
            &bounds,
            &screens,
            Corner::BottomRight,
        );
        assert_eq!(d_stale.anchor_source, AnchorSource::Stale);
        assert!(d_stale.fit_height_px.is_some());
        assert_eq!(d_stale.keep_result, None);

        let d_missing = resolve_placement(
            None,
            None,
            None,
            false,
            now,
            1.5,
            560.0,
            &bounds,
            &screens,
            Corner::BottomRight,
        );
        assert_eq!(d_missing.anchor_source, AnchorSource::FallbackCorner);
        assert_eq!(d_missing.off_display_anchor, None);

        let d_off = resolve_placement(
            None,
            Some(off_display_anchor),
            None,
            false,
            now,
            1.5,
            560.0,
            &bounds,
            &screens,
            Corner::BottomRight,
        );
        assert_eq!(d_off.anchor_source, AnchorSource::FallbackCorner);
        assert_eq!(d_off.off_display_anchor, Some((-4000.0, 10.0)));

        let d_restored = resolve_placement(
            None,
            Some(stale_anchor),
            Some(saved_left),
            false,
            now,
            1.5,
            560.0,
            &bounds,
            &screens,
            Corner::BottomRight,
        );
        assert_eq!(d_restored.anchor_source, AnchorSource::RestoredSavedSpot);
        assert_eq!(d_restored.restore_action, RestoreAction::Restored);
        assert!(d_restored.fit_height_px.is_some());
        assert!(d_restored.keep_result.is_some());

        let d_dragged = resolve_placement(
            Some(dragged_rect),
            Some(fresh_anchor),
            Some(saved_left),
            false,
            now,
            1.5,
            560.0,
            &bounds,
            &screens,
            Corner::BottomRight,
        );
        assert_eq!(d_dragged.anchor_source, AnchorSource::Dragged);
        assert_eq!(d_dragged.anchor, dragged_rect);
        assert_eq!(d_dragged.fit_height_px, None);
        assert!(d_dragged.keep_result.is_some());

        // Atomic write + exact JSON shape before and after `panel_fit_settled`.
        let dir = tempfile::tempdir().unwrap();
        let fit: FitState = Arc::new(Mutex::new(None));
        assert!(!record_fit_settled(dir.path(), &fit, now, 560.0, 0.0, 0).unwrap());

        store_fit_record(
            dir.path(),
            &fit,
            PanelFitRecord {
                at: now,
                platform: std::env::consts::OS.to_string(),
                scale_factor: 1.5,
                monitors: screens.clone(),
                anchor_source: d_restored.anchor_source,
                anchor: d_restored.anchor,
                requested_css_px: 560.0,
                fit_height_px: d_restored.fit_height_px,
                keep_result: d_restored.keep_result,
                size_set: SizeSet {
                    width: 780.0,
                    height: d_restored.height_px,
                    unit: "physical".into(),
                    logical_height_px: d_restored.height_px / 1.5,
                    x: d_restored.x,
                    y: d_restored.y,
                    position_unchanged: false,
                },
                settled: None,
            },
        );
        let raw_before = std::fs::read(dir.path().join(FIT_RECORD)).unwrap();
        assert!(raw_before.len() <= FIT_MAX_BYTES);
        let v_before: serde_json::Value = serde_json::from_slice(&raw_before).unwrap();
        let obj = v_before.as_object().unwrap();
        let mut keys: Vec<&str> = obj.keys().map(String::as_str).collect();
        keys.sort();
        assert_eq!(
            keys,
            vec![
                "anchor",
                "anchor_source",
                "at",
                "fit_height_px",
                "keep_result",
                "monitors",
                "platform",
                "requested_css_px",
                "scale_factor",
                "settled",
                "size_set",
            ]
        );
        assert_eq!(obj["anchor_source"], "restored_saved_spot");
        assert!(obj["settled"].is_null());

        // Non-finite or negative metrics are rejected without clobbering the file.
        assert!(record_fit_settled(dir.path(), &fit, now, f64::NAN, 0.0, 0).is_err());
        assert!(record_fit_settled(dir.path(), &fit, now, 560.0, -1.0, 0).is_err());

        // Settled metrics merge cleanly and overwrite atomically.
        assert!(record_fit_settled(dir.path(), &fit, now + 0.4, 560.0, 0.0, 1).unwrap());
        let raw_after = std::fs::read(dir.path().join(FIT_RECORD)).unwrap();
        assert!(raw_after.len() <= FIT_MAX_BYTES);
        let parsed: PanelFitRecord = serde_json::from_slice(&raw_after).unwrap();
        assert_eq!(
            parsed.settled,
            Some(SettledFit {
                at: now + 0.4,
                inner_height_px: 560.0,
                overflow_px: 0.0,
                corrections: 1,
            })
        );
        let entries: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries, vec![FIT_RECORD.to_string()]);

        // Monitor list and serialized bytes stay strictly bounded.
        let many_monitors = vec![screens[0]; FIT_MAX_MONITORS + 32];
        store_fit_record(
            dir.path(),
            &fit,
            PanelFitRecord {
                monitors: many_monitors,
                ..parsed
            },
        );
        let raw_bounded = std::fs::read(dir.path().join(FIT_RECORD)).unwrap();
        assert!(raw_bounded.len() <= FIT_MAX_BYTES);
        let parsed_bounded: PanelFitRecord = serde_json::from_slice(&raw_bounded).unwrap();
        assert!(parsed_bounded.monitors.len() <= FIT_MAX_MONITORS);
    }

    /// The whole window with nothing on disk: no state directory, no
    /// `live.json`, no history. It must still produce a view, because that
    /// is what a fresh install and a stopped agent both look like.
    #[test]
    fn an_empty_state_directory_still_produces_a_window() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths {
            state_dir: dir.path().to_path_buf(),
            live_dir: dir.path().to_path_buf(),
            brand: "HopSense".into(),
            tagline: None,
            website: None,
            home_services: Vec::new(),
        };
        let v = gather(&paths, 10_000.0, TimeRange::default());
        assert!(v.stale);
        assert_eq!(v.state, "unknown");
        assert!(!v.headline.is_empty());
        assert_eq!(v.index, None);
        assert!(serde_json::to_string(&v).is_ok());
    }

    /// And with a `live.json` in it, the same call reads it. This is the
    /// one test that proves the file name and the parser agree.
    #[test]
    fn a_live_file_on_disk_reaches_the_window() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("live.json"),
            br#"{"t": 9995.0, "state": "ok", "lag": 22.0,
                 "internet": {"count": 60, "p50": 9.5},
                 "tray": {"index": 91, "band": "excellent", "verdict": "All well"}}"#,
        )
        .unwrap();
        let paths = Paths {
            state_dir: dir.path().to_path_buf(),
            live_dir: dir.path().to_path_buf(),
            brand: "HopSense".into(),
            tagline: None,
            website: None,
            home_services: Vec::new(),
        };
        let v = gather(&paths, 10_000.0, TimeRange::default());
        assert!(!v.stale);
        assert_eq!(v.index, Some(91));
        assert_eq!(v.headline, "All well");
        assert_eq!(v.round_trip_ms, Some(9.5));
    }

    /// The live files are read where the agent writes them
    /// (`statedir::live_dir`, in memory on Linux), not beside the history:
    /// a copy an older agent left in the state folder is not the reading,
    /// and the window's mark goes beside the files it asks for.
    #[test]
    fn the_live_files_are_read_from_the_live_folder_not_the_state_folder() {
        let state = tempfile::tempdir().unwrap();
        let live = tempfile::tempdir().unwrap();
        std::fs::write(
            state.path().join("live.json"),
            br#"{"t": 9995.0, "state": "ok", "tray": {"index": 12, "verdict": "Old"}}"#,
        )
        .unwrap();
        std::fs::write(
            live.path().join("live.json"),
            br#"{"t": 9995.0, "state": "ok", "tray": {"index": 91, "verdict": "All well"}}"#,
        )
        .unwrap();
        let paths = Paths {
            state_dir: state.path().to_path_buf(),
            live_dir: live.path().to_path_buf(),
            brand: "HopSense".into(),
            tagline: None,
            website: None,
            home_services: Vec::new(),
        };
        let v = gather(&paths, 10_000.0, TimeRange::default());
        assert_eq!(v.index, Some(91));
        assert_eq!(v.headline, "All well");
        assert_eq!(
            read_live(&paths.live_dir).map(|l| l.t),
            Some(9995.0),
            "the dashboard link reads the same file"
        );
        mark_open(&paths.live_dir, 1.0);
        assert!(
            live.path()
                .join(hopsense_core::recent::PANEL_OPEN_FILE)
                .exists()
        );
        assert!(
            !state
                .path()
                .join(hopsense_core::recent::PANEL_OPEN_FILE)
                .exists()
        );
    }

    /// The window and the agent find the live files by one rule, the
    /// agent's own: a copy of it is how a panel once said "not running"
    /// beside a running agent (2026-10-12).
    #[test]
    fn the_live_folder_is_the_agents_rule() {
        let state = state_dir("HopSense", "hopsense");
        assert_eq!(
            hopsense_core::statedir::live_dir(&state),
            hopsense_core::statedir::live_dir(&hopsense_core::statedir::default_state_dir(
                "HopSense", "hopsense"
            ))
        );
        let own = tempfile::tempdir().unwrap();
        assert_eq!(
            hopsense_core::statedir::live_dir(own.path()),
            own.path(),
            "a --state-dir of one's own keeps its live files"
        );
    }

    #[test]
    fn repeated_refreshes_on_the_same_tunnel_reuse_baseline_and_vpn_server() {
        let dir = tempfile::tempdir().unwrap();
        let store = hopsense_core::store::Store::open(&dir.path().join("history.db")).unwrap();
        let now = 100_000.0;
        let base_ts = now as i64 - 1800;
        for i in 0..30 {
            let r = history::tests::tunnel_row(base_ts + i * 60, "utun9", "FRA", 22.0);
            store.put_minute_local(&r).unwrap();
        }
        let write_live = |exit: Option<&str>| {
            let body = match exit {
                Some(colo) => format!(
                    r#"{{"t": 99999.0, "state": "ok", "lag": 22.0,
                         "internet": {{"count": 60, "p50": 19.5}},
                         "vpn": {{"iface": "utun9", "type": "wireguard", "scope": "full", "via": [], "since": 99400, "exit": "{colo}"}},
                         "tray": {{"index": 91, "band": "excellent", "verdict": "All well"}}}}"#
                ),
                None => r#"{"t": 99999.0, "state": "ok", "lag": 22.0,
                            "internet": {"count": 60, "p50": 19.5},
                            "tray": {"index": 91, "band": "excellent", "verdict": "All well"}}"#
                    .to_string(),
            };
            std::fs::write(dir.path().join("live.json"), body).unwrap();
        };
        write_live(Some("FRA"));
        let paths = Paths {
            state_dir: dir.path().to_path_buf(),
            live_dir: dir.path().to_path_buf(),
            brand: "HopSense".into(),
            tagline: None,
            website: None,
            home_services: Vec::new(),
        };
        let cache = Mutex::new(PanelCache::default());
        history::reset_tunnel_call_counts();
        for i in 0..10 {
            let _ = gather_cached(&paths, now + i as f64 * 2.0, TimeRange::default(), &cache);
        }
        assert_eq!(
            history::tunnel_call_counts(),
            (1, 1),
            "10 refreshes inside 60 s with unchanged (tunnel, newest_ts) must read once"
        );

        // A new minute row invalidates only the baseline, not vpn_server.
        store
            .put_minute_local(&history::tests::tunnel_row(
                base_ts + 30 * 60,
                "utun9",
                "FRA",
                24.0,
            ))
            .unwrap();
        let _ = gather_cached(&paths, now + 20.0, TimeRange::default(), &cache);
        assert_eq!(history::tunnel_call_counts(), (2, 1));
        let _ = gather_cached(&paths, now + 22.0, TimeRange::default(), &cache);
        assert_eq!(history::tunnel_call_counts(), (2, 1));

        // At +60 s: vpn_server hits its 60 s TTL; baseline was refreshed at +20 s.
        let _ = gather_cached(&paths, now + 60.0, TimeRange::default(), &cache);
        assert_eq!(history::tunnel_call_counts(), (2, 2));

        // At +80 s: baseline hits its 60 s TTL since +20 s.
        let _ = gather_cached(&paths, now + 80.0, TimeRange::default(), &cache);
        assert_eq!(history::tunnel_call_counts(), (3, 2));

        // Changing tunnel identity refreshes both immediately.
        write_live(Some("AMS"));
        let _ = gather_cached(&paths, now + 82.0, TimeRange::default(), &cache);
        assert_eq!(history::tunnel_call_counts(), (4, 3));

        // A backward clock step refreshes both instead of serving stale entries.
        let _ = gather_cached(&paths, now + 50.0, TimeRange::default(), &cache);
        assert_eq!(history::tunnel_call_counts(), (5, 4));

        // Dropping off the VPN calls neither and clears the cache for reconnect.
        write_live(None);
        let _ = gather_cached(&paths, now + 52.0, TimeRange::default(), &cache);
        assert_eq!(history::tunnel_call_counts(), (5, 4));
        write_live(Some("AMS"));
        let _ = gather_cached(&paths, now + 54.0, TimeRange::default(), &cache);
        assert_eq!(history::tunnel_call_counts(), (6, 5));
    }

    #[test]
    fn repeated_refreshes_reuse_store_and_skip_history_and_file_reparse_until_changed() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("history.db");
        let writer = hopsense_core::store::Store::open(&db_path).unwrap();
        let now = 100_000.0;
        let base_ts = now as i64 - 1800;
        for i in 0..10 {
            writer
                .put_minute_local(&history::tests::tunnel_row(
                    base_ts + i * 60,
                    "utun9",
                    "FRA",
                    22.0,
                ))
                .unwrap();
        }
        std::fs::write(
            dir.path().join("live.json"),
            r#"{"t": 100000.0, "state": "ok", "lag": 22.0,
                "internet": {"count": 60, "p50": 19.5},
                "tray": {"index": 91, "band": "excellent", "verdict": "All well"}}"#,
        )
        .unwrap();
        std::fs::write(
            dir.path().join("recent.json"),
            r#"{"v": 1, "t": 100000.0, "buckets": [{"t": 99990, "local": 2.0, "total": 19.5, "wan": 17.5}]}"#,
        )
        .unwrap();

        let paths = Paths {
            state_dir: dir.path().to_path_buf(),
            live_dir: dir.path().to_path_buf(),
            brand: "HopSense".into(),
            tagline: None,
            website: None,
            home_services: Vec::new(),
        };
        let cache = Mutex::new(PanelCache::default());

        // 8 refreshes inside STALE_AFTER_S on unchanged DB/files: open store
        // once, read history once, parse live.json and recent.json once.
        for i in 0..8 {
            let v = gather_cached(&paths, now + i as f64 * 2.0, TimeRange::Hour, &cache);
            assert_eq!(v.index, Some(91));
            assert_eq!(v.chart.len(), 10);
        }
        {
            let g = lock_panel_cache(&cache);
            assert_eq!(g.store_opens, 1, "store should stay open across refreshes");
            assert_eq!(
                g.history_reads, 1,
                "history cached while data_version holds"
            );
            assert_eq!(g.live_parses, 1, "unchanged live.json parsed once");
            assert_eq!(g.recent_parses, 1, "unchanged recent.json parsed once");
        }

        // Another process writes a new minute: PRAGMA data_version moves ->
        // history rebuilds without reopening the store.
        writer
            .put_minute_local(&history::tests::tunnel_row(
                base_ts + 10 * 60,
                "utun9",
                "FRA",
                25.0,
            ))
            .unwrap();
        let v = gather_cached(&paths, now + 16.0, TimeRange::Hour, &cache);
        assert_eq!(v.chart.len(), 11);
        {
            let g = lock_panel_cache(&cache);
            assert_eq!(g.store_opens, 1, "WAL write must not reopen the store");
            assert_eq!(g.history_reads, 2, "data_version bump must rebuild history");
        }

        // Switching TimeRange rebuilds history without reopening the store.
        let _ = gather_cached(&paths, now + 18.0, TimeRange::Day, &cache);
        {
            let g = lock_panel_cache(&cache);
            assert_eq!(g.store_opens, 1);
            assert_eq!(g.history_reads, 3);
        }

        // Rewriting recent.json triggers exactly one re-parse.
        std::fs::write(
            dir.path().join("recent.json"),
            r#"{"v": 1, "t": 100020.0, "buckets": [{"t": 100015, "local": 2.1, "total": 20.5, "wan": 18.4}]}"#,
        )
        .unwrap();
        let _ = gather_cached(&paths, now + 20.0, TimeRange::Day, &cache);
        assert_eq!(lock_panel_cache(&cache).recent_parses, 2);

        // Agent starts later while panel opened against a closed non-WAL DB
        // (`immutable=1` -> WAL transition): ensure_store must reopen and see
        // the new minute. Keep a fresh live.json in dir2 so the immutable
        // handle actually stays cached across the two calls.
        let dir2 = tempfile::tempdir().unwrap();
        let db2 = dir2.path().join("history.db");
        {
            let w = hopsense_core::store::Store::open(&db2).unwrap();
            w.put_minute_local(&history::tests::tunnel_row(base_ts, "utun9", "FRA", 22.0))
                .unwrap();
        }
        std::fs::write(
            dir2.path().join("live.json"),
            r#"{"t": 100000.0, "state": "ok", "lag": 22.0,
                "internet": {"count": 60, "p50": 19.5},
                "tray": {"index": 91, "band": "excellent", "verdict": "All well"}}"#,
        )
        .unwrap();
        assert!(
            !dir2.path().join("history.db-wal").exists(),
            "closed DB should have no WAL file"
        );
        let paths2 = Paths {
            state_dir: dir2.path().to_path_buf(),
            live_dir: dir2.path().to_path_buf(),
            brand: "HopSense".into(),
            tagline: None,
            website: None,
            home_services: Vec::new(),
        };
        let cache2 = Mutex::new(PanelCache::default());
        let v1 = gather_cached(&paths2, now, TimeRange::Hour, &cache2);
        assert_eq!(v1.chart.len(), 1);
        assert_eq!(lock_panel_cache(&cache2).store_opens, 1);
        assert!(
            lock_panel_cache(&cache2).store.is_some(),
            "fresh live.json keeps the immutable store cached before WAL appears"
        );

        let w2 = hopsense_core::store::Store::open(&db2).unwrap();
        w2.put_minute_local(&history::tests::tunnel_row(
            base_ts + 60,
            "utun9",
            "FRA",
            26.0,
        ))
        .unwrap();
        let v2 = gather_cached(&paths2, now + 2.0, TimeRange::Hour, &cache2);
        assert_eq!(v2.chart.len(), 2, "restarted agent's new minute is visible");
        assert_eq!(
            lock_panel_cache(&cache2).store_opens,
            2,
            "transition from immutable=1 into WAL must reopen store"
        );
    }

    #[test]
    fn a_window_held_open_lets_the_store_go_after_each_refresh() {
        let dir = tempfile::tempdir().unwrap();
        let writer = hopsense_core::store::Store::open(&dir.path().join("history.db")).unwrap();
        let now = 100_000.0;
        for i in 0..3 {
            writer
                .put_minute_local(&history::tests::tunnel_row(
                    now as i64 - 1800 + i * 60,
                    "utun9",
                    "FRA",
                    22.0,
                ))
                .unwrap();
        }
        // A live.json as fresh as the one an agent ended by `schtasks /End`
        // leaves behind.
        std::fs::write(
            dir.path().join("live.json"),
            r#"{"t": 100000.0, "state": "ok", "lag": 22.0,
                "internet": {"count": 60, "p50": 19.5},
                "tray": {"index": 91, "band": "excellent", "verdict": "All well"}}"#,
        )
        .unwrap();
        let paths = Paths {
            state_dir: dir.path().to_path_buf(),
            live_dir: dir.path().to_path_buf(),
            brand: "HopSense".into(),
            tagline: None,
            website: None,
            home_services: Vec::new(),
        };
        let cache = Mutex::new(PanelCache::default());

        let v = refresh(&paths, now + 2.0, TimeRange::Hour, &cache, || false);
        assert_eq!(v.chart.len(), 3);
        assert!(lock_panel_cache(&cache).store.is_some(), "not held: kept");

        let v = refresh(&paths, now + 4.0, TimeRange::Hour, &cache, || true);
        assert_eq!(v.chart.len(), 3, "a held window still shows the history");
        {
            let g = lock_panel_cache(&cache);
            assert!(g.store.is_none(), "held open: no handle on history.db");
            assert!(g.history.is_none());
        }

        // Asked after the read: the store this refresh reopened is there
        // when the window's state is asked, so a Support opened during the
        // read cannot leave it open behind its own release.
        let mut asked_after_read = false;
        let _ = refresh(&paths, now + 6.0, TimeRange::Hour, &cache, || {
            asked_after_read = lock_panel_cache(&cache).store.is_some();
            true
        });
        assert!(asked_after_read, "held is asked once the read is done");
        let g = lock_panel_cache(&cache);
        assert!(g.store.is_none(), "every held refresh lets it go again");
        assert_eq!(
            g.store_opens, 2,
            "reopened for the next held refresh, and let go again"
        );
    }

    #[test]
    fn stale_or_missing_live_drops_cached_store_handle() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("history.db");
        let writer = hopsense_core::store::Store::open(&db_path).unwrap();
        let now = 100_000.0;
        let base_ts = now as i64 - 1800;
        for i in 0..3 {
            writer
                .put_minute_local(&history::tests::tunnel_row(
                    base_ts + i * 60,
                    "utun9",
                    "FRA",
                    22.0,
                ))
                .unwrap();
        }
        let live_path = dir.path().join("live.json");
        std::fs::write(
            &live_path,
            r#"{"t": 100000.0, "state": "ok", "lag": 22.0,
                "internet": {"count": 60, "p50": 19.5},
                "tray": {"index": 91, "band": "excellent", "verdict": "All well"}}"#,
        )
        .unwrap();

        let paths = Paths {
            state_dir: dir.path().to_path_buf(),
            live_dir: dir.path().to_path_buf(),
            brand: "HopSense".into(),
            tagline: None,
            website: None,
            home_services: Vec::new(),
        };
        let cache = Mutex::new(PanelCache::default());

        // Fresh live.json: store and history stay cached.
        let v = gather_cached(&paths, now + 2.0, TimeRange::Hour, &cache);
        assert!(!v.stale);
        assert_eq!(v.chart.len(), 3);
        {
            let g = lock_panel_cache(&cache);
            assert!(g.store.is_some());
            assert!(g.history.is_some());
            assert_eq!(g.store_opens, 1);
        }

        // Stale live.json (> STALE_AFTER_S): history still renders on this
        // call, but the store handle and history cache are released so an
        // uninstaller on Windows can delete history.db.
        let v_stale = gather_cached(
            &paths,
            now + view::STALE_AFTER_S + 1.0,
            TimeRange::Hour,
            &cache,
        );
        assert!(v_stale.stale);
        assert_eq!(v_stale.chart.len(), 3);
        {
            let g = lock_panel_cache(&cache);
            assert!(g.store.is_none(), "stale live.json must drop cached store");
            assert!(
                g.history.is_none(),
                "stale live.json must drop cached history"
            );
            assert_eq!(g.store_opens, 1);
        }

        // Next call reopens; when live.json is absent (agent quit cleanly),
        // history still renders and the handle is dropped immediately.
        std::fs::remove_file(&live_path).unwrap();
        let v_missing = gather_cached(&paths, now + 2.0, TimeRange::Hour, &cache);
        assert!(v_missing.stale);
        assert_eq!(v_missing.chart.len(), 3);
        {
            let g = lock_panel_cache(&cache);
            assert!(
                g.store.is_none(),
                "missing live.json must drop cached store"
            );
            assert!(g.history.is_none());
            assert_eq!(g.store_opens, 2, "next call after drop must reopen store");
        }

        // Fresh again, then release_panel_store (used when Support, Download,
        // Connect or Leave holds the window open) drops the handle at once.
        std::fs::write(
            &live_path,
            r#"{"t": 100000.0, "state": "ok", "lag": 22.0,
                "internet": {"count": 60, "p50": 19.5},
                "tray": {"index": 91, "band": "excellent", "verdict": "All well"}}"#,
        )
        .unwrap();
        let _ = gather_cached(&paths, now + 2.0, TimeRange::Hour, &cache);
        assert!(lock_panel_cache(&cache).store.is_some());
        release_panel_store(&cache);
        {
            let g = lock_panel_cache(&cache);
            assert!(g.store.is_none());
            assert!(g.history.is_none());
        }
    }

    #[test]
    fn panel_view_is_async_off_ui_thread() {
        let src = include_str!("main.rs");
        let code = src.split("\nmod tests {").next().unwrap_or(src);
        assert!(
            code.contains("async fn panel_view("),
            "panel_view must be async so SQLite/file reads stay off the UI thread"
        );
        assert!(
            code.contains("spawn_blocking"),
            "panel_view must run blocking store/file reads via spawn_blocking"
        );
    }

    /// The request is a file, and it is written whole or not at all: a
    /// half-written request read by the daemon is a parse error on the
    /// other side of a process boundary. What the daemon takes is this
    /// name, this kind and the time asked; a second ask replaces the first,
    /// and nothing temporary is left beside it.
    #[test]
    fn a_check_request_is_the_file_the_agent_takes() {
        let dir = tempfile::tempdir().unwrap();
        for now in [1234.5, 2000.0] {
            write_check_request(dir.path(), now).unwrap();
            let names: Vec<String> = std::fs::read_dir(dir.path())
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            assert_eq!(
                names,
                ["panel-request.json"],
                "the request and nothing else"
            );
            let back: serde_json::Value =
                serde_json::from_slice(&std::fs::read(dir.path().join(&names[0])).unwrap())
                    .unwrap();
            assert_eq!(
                back,
                serde_json::json!({ "kind": "content-check", "t": now })
            );
        }
        // A state directory that is gone is said, not passed over.
        assert!(write_check_request(&dir.path().join("missing"), 1.0).is_err());
    }

    /// The tray's choice is the file the agent takes
    /// (`agent/src/tray/display.rs`, `take_request`): this name, this kind,
    /// the time asked and the display chosen.
    #[test]
    fn a_tray_request_is_the_file_the_agent_takes() {
        let dir = tempfile::tempdir().unwrap();
        for (digits, display) in [(false, "icon"), (true, "digits")] {
            write_tray_request(dir.path(), 1234.5, digits).unwrap();
            let back: serde_json::Value =
                serde_json::from_slice(&std::fs::read(dir.path().join("panel-tray.json")).unwrap())
                    .unwrap();
            assert_eq!(
                back,
                serde_json::json!({ "kind": "tray", "t": 1234.5, "display": display })
            );
        }
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    /// The tray icon's request names the icon alone, so the agent keeps
    /// the speed check's settings as they are (`settings::take_request`).
    #[test]
    fn a_tray_icon_request_names_the_icon_alone() {
        let dir = tempfile::tempdir().unwrap();
        for (shown, said) in [(false, "off"), (true, "on")] {
            write_tray_icon_request(dir.path(), 1234.5, shown).unwrap();
            let back: serde_json::Value = serde_json::from_slice(
                &std::fs::read(dir.path().join("panel-settings.json")).unwrap(),
            )
            .unwrap();
            assert_eq!(
                back,
                serde_json::json!({ "kind": "settings", "t": 1234.5, "tray_icon": said })
            );
        }
    }

    /// The settings are the file the agent takes (`agent/src/settings.rs`,
    /// `take_request`): this name, this kind, the time asked and every
    /// setting, a cleared one as null.
    #[test]
    fn a_settings_request_is_the_file_the_agent_takes() {
        let dir = tempfile::tempdir().unwrap();
        write_settings_request(
            dir.path(),
            1234.5,
            view::SettingsView {
                plan_down_mbps: Some(300.0),
                check_interval_min: Some(360),
                metered_checks: true,
                ..Default::default()
            },
        )
        .unwrap();
        let back: serde_json::Value =
            serde_json::from_slice(&std::fs::read(dir.path().join("panel-settings.json")).unwrap())
                .unwrap();
        assert_eq!(
            back,
            serde_json::json!({
                "kind": "settings", "t": 1234.5, "plan_down_mbps": 300.0,
                "plan_up_mbps": null, "check_interval_min": 360, "metered_checks": true
            })
        );
    }
}

/// The rule the panel was recorded for, checked mechanically.
///
/// Measurements stay local. The only shared-core network entrypoint is
/// the explicit support command; there is no direct webview networking.
#[cfg(test)]
mod egress {
    /// Every `.rs` and `.ts`/`.tsx` file the panel is built from.
    fn sources() -> Vec<(String, String)> {
        fn walk(dir: &std::path::Path, out: &mut Vec<(String, String)>) {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return;
            };
            for e in entries.flatten() {
                let p = e.path();
                let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
                // Not the build output and not the dependencies: those are
                // other people's code and are not what this asserts about.
                if name == "target" || name == "node_modules" || name == "dist" {
                    continue;
                }
                if p.is_dir() {
                    walk(&p, out);
                } else if matches!(
                    p.extension().and_then(|x| x.to_str()),
                    Some("rs" | "ts" | "tsx")
                ) && let Ok(text) = std::fs::read_to_string(&p)
                {
                    // Forward slashes, always. `Path::display` writes
                    // backslashes on Windows, and the allow-list below is
                    // written with `/`, so on Windows every listed
                    // exception counted as a violation and the release
                    // failed on a test about network access for a reason
                    // that had nothing to do with network access
                    // (2026-09-10). Normalised here, at the one place a
                    // path becomes a string.
                    out.push((p.display().to_string().replace('\\', "/"), text));
                }
            }
        }
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut out = Vec::new();
        walk(&root.join("src"), &mut out);
        walk(&root.join("web/src"), &mut out);
        assert!(out.len() > 5, "the walk found nothing: {}", out.len());
        out
    }

    #[test]
    fn only_the_explicit_support_command_can_send_a_report() {
        let mut calls = Vec::new();
        for (path, text) in sources() {
            if path.ends_with("/src/main.rs") {
                continue;
            }
            for line in text.lines() {
                if !line.trim_start().starts_with("//") && line.contains("support::send(") {
                    calls.push(path.clone());
                }
            }
        }
        assert_eq!(calls.len(), 1);
        assert!(calls[0].ends_with("/src/support.rs"));
    }

    #[test]
    fn the_panel_has_no_direct_network_access() {
        let real = violations(&sources());
        assert!(
            real.is_empty(),
            "the panel must not reach the network:\n{}",
            real.join("\n")
        );
    }

    /// Every line of `sources` that asks the network for something and is
    /// not one of the listed exceptions, as `path:line: what in text`.
    fn violations(sources: &[(String, String)]) -> Vec<String> {
        // Each of these is a way a page or a process asks the network for
        // something. None of them belongs in this crate; the one address
        // the panel touches is handed to the viewer's own browser.
        let forbidden = [
            "fetch(",
            "XMLHttpRequest",
            "WebSocket",
            "EventSource",
            "navigator.sendBeacon",
            "ureq",
            "reqwest",
            "TcpStream",
            "UdpSocket",
            "https://",
            "http://",
        ];
        let mut found = Vec::new();
        for (path, text) in sources {
            let own = own_lines(path, text);
            for (n, line) in text.lines().enumerate() {
                // A line that is only about refusing an address is the
                // point, not a violation.
                if line.trim_start().starts_with("//") || line.trim_start().starts_with("*") {
                    continue;
                }
                if own.contains(&n) {
                    continue;
                }
                for needle in forbidden {
                    // An address on the reserved `.example` domain can
                    // never be a destination: it is a fixture (a test's
                    // identity file, 2026-09-28). Only when every address
                    // on the line is one.
                    if needle.ends_with("://") && only_example_hosts(line) {
                        continue;
                    }
                    if line.contains(needle) {
                        found.push(format!("{path}:{}: {needle} in {}", n + 1, line.trim()));
                    }
                }
            }
        }
        found.retain(|f| !is_allowed(f));
        found
    }

    /// This module's own lines in `main.rs`, from `mod egress {` to the
    /// brace that closes it: the list of what to look for, and the tests'
    /// fixtures, name the very things the scan refuses. The module is
    /// compiled into the tests only, and it is the one part of `main.rs`
    /// the scan passes over.
    fn own_lines(path: &str, text: &str) -> std::ops::Range<usize> {
        if !path.ends_with("/src/main.rs") {
            return 0..0;
        }
        let Some(start) = text.lines().position(|l| l == "mod egress {") else {
            return 0..0;
        };
        let end = text
            .lines()
            .enumerate()
            .skip(start)
            .find(|(_, l)| *l == "}")
            .map_or(start, |(n, _)| n + 1);
        start..end
    }

    /// Whether a line has addresses and every one is on `.example`, the
    /// domain reserved for documentation (RFC 2606), which no request can
    /// reach.
    fn only_example_hosts(line: &str) -> bool {
        let mut rest = line;
        let mut any = false;
        while let Some(i) = rest.find("://") {
            rest = &rest[i + 3..];
            let host: String = rest
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '.' || *c == '-')
                .collect();
            if !(host == "example" || host.ends_with(".example")) {
                return false;
            }
            any = true;
        }
        any
    }

    #[test]
    fn only_the_reserved_example_domain_is_a_fixture() {
        assert!(only_example_hosts(r#"{"sink_url":"https://sink.example"}"#));
        assert!(only_example_hosts(
            "see http://a.example/x and https://b.example"
        ));
        assert!(!only_example_hosts("https://sink.example.com"));
        // RFC 2606's `example.net` is reserved too, but not the `.example`
        // TLD this crate's rule allows, so it stands for any real host.
        assert!(!only_example_hosts("https://example.net"));
        assert!(!only_example_hosts(
            "https://a.example and https://example.net"
        ));
        assert!(!only_example_hosts("no address here"));
    }

    /// Whether a finding is one of the two places that may name an
    /// address: the preview page fetches its own fixture from the same
    /// origin, and `main.rs` names the page that reads a report file, which
    /// goes into the message a person sends and is never opened from here.
    /// Listed rather than pattern-matched away, so a third exception is a
    /// decision somebody makes on purpose; and `main.rs` is excused for
    /// that one line, never as a file, because it holds every command.
    fn is_allowed(finding: &str) -> bool {
        finding.contains("web/src/preview.tsx:")
            || (finding.contains("src/main.rs:") && finding.contains("const REPORT_READER: &str ="))
    }

    /// The allow-list is written in one spelling of a path, so the findings
    /// have to arrive in that spelling.
    ///
    /// This is the whole of the 2026-09-10 release failure: on Windows the
    /// findings carried `src\main.rs` and every exception missed, so a test
    /// that says "the panel cannot reach the network" reported that it
    /// could. A gate that fails for the wrong reason is worse than no gate,
    /// because the next person silences it.
    #[test]
    fn the_allow_list_reads_a_windows_path_too() {
        for (path, what) in [
            (
                "/home/x/probe/panel/src/main.rs:75",
                "https:// in const REPORT_READER: &str = ...",
            ),
            (
                "D:\\a\\hopsense\\probe\\panel\\src\\main.rs:75",
                "https:// in const REPORT_READER: &str = ...",
            ),
            (
                "D:\\a\\hopsense\\probe\\panel\\web\\src\\preview.tsx:22",
                "fetch( in ...",
            ),
        ] {
            let finding = format!("{}: {what}", path.replace('\\', "/"));
            assert!(is_allowed(&finding), "{finding}");
        }
        assert!(
            !is_allowed("/home/x/probe/panel/src/somewhere_else.rs:1: fetch( in ..."),
            "a file nobody listed is still a violation"
        );
    }

    /// The files that hold every command and the whole view are read like
    /// the rest: a socket or an address written anywhere in them is a
    /// violation, their tests included, and only this module's own lines
    /// are passed over.
    #[test]
    fn a_socket_in_the_files_that_hold_the_commands_is_a_violation() {
        let planted = |file: &str, line: &str| {
            let text = format!("fn main() {{\n    {line}\n}}\n\nmod egress {{\n    {line}\n}}\n");
            violations(&[(format!("/home/x/probe/panel/src/{file}"), text)])
        };
        for line in [
            "let s = std::net::TcpStream::connect(a)?;",
            "const OTHER: &str = \"https://example.net/x\";",
        ] {
            let found = planted("main.rs", line);
            assert_eq!(found.len(), 1, "{found:?}");
            assert!(found[0].contains("/src/main.rs:2: "), "{found:?}");
            assert_eq!(planted("view.rs", line).len(), 2, "no lines of its own");
        }
        // The one line `main.rs` may hold, and only there.
        let reader = "const REPORT_READER: &str = \"https://example.net/report\";";
        assert!(planted("main.rs", reader).is_empty());
        assert_eq!(planted("view.rs", reader).len(), 2);
    }

    /// And no finding may reach the allow-list in the other spelling.
    #[test]
    fn sources_are_named_with_forward_slashes() {
        for (path, _) in sources() {
            assert!(!path.contains('\\'), "a backslash in {path}");
        }
    }

    /// The shared core owns the consent-gated support client. The panel
    /// must not add a second HTTP client or webview networking.
    #[test]
    fn the_panel_has_no_separate_http_client() {
        let manifest = include_str!("../Cargo.toml");
        for crate_name in ["ureq", "reqwest", "hyper", "curl", "isahc", "surf"] {
            assert!(
                !manifest.contains(&format!("\n{crate_name} ")),
                "{crate_name} is in the panel's dependencies"
            );
        }
    }
}

/// The real Linux opener, run in a child process of this test binary with
/// everything it could reach replaced: the session bus is a path with
/// nothing behind it (no portal), and `systemd-run` and `xdg-open` are
/// fakes first on `PATH` that write down what they were given. Nothing
/// here may reach this machine's real portal or user manager: either would
/// open a real browser on the screen of whoever runs the tests.
///
/// Two things are held. A launcher that takes its time must not hold the
/// window (2026-09-27: the browser picker froze the panel until a browser
/// was chosen). And without a portal the address goes to a user service
/// before it ever reaches `xdg-open` as the panel's child (2026-10-08),
/// always the address that was checked and always after the end of
/// `systemd-run`'s options.
#[cfg(all(test, target_os = "linux"))]
mod opener_tests {
    use std::path::Path;
    use std::time::{Duration, Instant};

    const PAGE: &str = "https://sink.example/d/0123abcd";

    /// The half that runs in the child, and only there.
    #[test]
    #[ignore = "run in a child process by the tests below"]
    fn opener_in_a_child() {
        if std::env::var_os("HOPSENSE_OPENER_CHILD").is_none() {
            return;
        }
        let t = Instant::now();
        super::system_opener(PAGE).expect("something took the address");
        assert!(
            t.elapsed() < Duration::from_secs(2),
            "the opener waited {:?} for its launcher",
            t.elapsed()
        );
    }

    /// A fake that appends its name and each argument, bracketed, to the
    /// shared record, then does `then`.
    fn fake(dir: &Path, name: &str, then: &str) {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join(name);
        std::fs::write(
            &path,
            format!(
                "#!/bin/sh\nline='{name}'\nfor a in \"$@\"; do line=\"$line [$a]\"; done\n\
                 printf '%s\\n' \"$line\" >> \"$HOPSENSE_OPENER_RECORD\"\n{then}\n"
            ),
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// Run the child with `systemd-run` exiting `service_exit` and
    /// `xdg-open` doing `launcher`; returns what the fakes wrote down,
    /// waiting up to `want` lines for a detached launcher to write.
    fn child(service_exit: u8, launcher: &str, want: usize) -> Vec<String> {
        let dir = tempfile::tempdir().unwrap();
        let record = dir.path().join("record");
        fake(dir.path(), "systemd-run", &format!("exit {service_exit}"));
        fake(dir.path(), "xdg-open", launcher);
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "opener_tests::opener_in_a_child",
                "--ignored",
                "--nocapture",
            ])
            .env("HOPSENSE_OPENER_CHILD", "1")
            .env("HOPSENSE_OPENER_RECORD", &record)
            .env("PATH", format!("{}:/usr/bin:/bin", dir.path().display()))
            .env(
                "DBUS_SESSION_BUS_ADDRESS",
                format!("unix:path={}", dir.path().join("no-bus").display()),
            )
            .env("XDG_RUNTIME_DIR", dir.path())
            .output()
            .unwrap();
        let said = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(out.status.success(), "{said}");
        assert!(said.contains("1 passed"), "the child ran nothing: {said}");
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let lines: Vec<String> = std::fs::read_to_string(&record)
                .unwrap_or_default()
                .lines()
                .map(str::to_string)
                .collect();
            if lines.len() >= want || Instant::now() > deadline {
                return lines;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn without_a_portal_the_dashboard_goes_to_a_user_service_after_the_end_of_options() {
        let record = child(0, "exit 0", 1);
        assert_eq!(record.len(), 1, "xdg-open ran as our child: {record:?}");
        let line = &record[0];
        assert!(line.starts_with("systemd-run [--user] "), "{line}");
        assert!(line.contains(" [--property=ExitType=cgroup] "), "{line}");
        assert!(
            line.ends_with(&format!(" [--] [xdg-open] [{PAGE}]")),
            "the address must be the last word, after `--` and xdg-open: {line}"
        );
    }

    #[test]
    fn a_slow_launcher_does_not_hold_the_panel() {
        let record = child(1, "sleep 5", 2);
        assert_eq!(record.len(), 2, "{record:?}");
        assert!(record[0].starts_with("systemd-run "), "{record:?}");
        assert_eq!(record[1], format!("xdg-open [{PAGE}]"));
    }

    /// OpenURI's signature is `ssa{sv}`; a body of any other shape is
    /// refused by the portal before it looks at the address.
    #[test]
    fn the_portal_is_asked_with_the_specifications_arguments() {
        let args = super::portal_args(PAGE);
        assert_eq!(args.type_().as_str(), "(ssa{sv})");
        assert_eq!(args.child_value(0).str(), Some(""));
        assert_eq!(args.child_value(1).str(), Some(PAGE));
        assert_eq!(args.child_value(2).n_children(), 0);
    }
}
