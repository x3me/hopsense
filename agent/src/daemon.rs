//! The measurement loop. Port of the wiring in `nexthopd/daemon.py`
//! (0.2.26) that this phase needs: probes per config, the instrument bench,
//! outage watches and arbiters, throughput and the load tag, minute rows,
//! the offline upload queue, and the content check. It publishes what the
//! tray shows through [`Shared`], and `live.json` and `recent.json` for the
//! panel and the commands that read them.
//!
//! Everything external comes through [`Deps`] so the loop is driven tick by
//! tick in tests with a fake clock, fake probes and an in-process fake sink.

use std::collections::{HashMap, HashSet};

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use hopsense_core::away::{self, AwayWatch, Departed, Departure, Return};
use hopsense_core::bench::{Bench, Kind};
use hopsense_core::content::{self, ContentResult, Sizes};
use hopsense_core::dashlink;
use hopsense_core::fingerprint;
use hopsense_core::identity::Identity;
use hopsense_core::leg::{
    self, ArbiterSink, LOCAL, LegArbiter, LegWatch, Move, TUNNEL, WAN, Wording,
};
use hopsense_core::load;
use hopsense_core::merged::merged_stats;
use hopsense_core::minute::{MinuteInputs, MinuteRow, ObservedSamples, ServerSaid};
use hopsense_core::partial::{self, Destination, PartChange, PartWatch, Reach, Tally};
use hopsense_core::platform::{self, Counters, Route};
use hopsense_core::probe::dns::{FailChange, FailWatch};
use hopsense_core::probe::dns_check;
use hopsense_core::probe::dns_server::{self, SharedTrail};
use hopsense_core::probe::http::PhaseSeries;
use hopsense_core::probe::{Pin, ProbeHandle, SharedSeries};
use hopsense_core::score;
use hopsense_core::seam::{Seam, SeamWatch};
use hopsense_core::series::{Sample, Series, Stats};
use hopsense_core::store::Store;
use hopsense_core::vpn::{self, Egress};
use hopsense_core::weburl::Target;
use hopsense_core::wifi;
use hopsense_core::wire::{
    CHECK_CONTEXT_MAX_S, Client, IngestResponse, InstrumentCfg, Link, MAX_LINE_BYTES, Network,
    ProbeConfig, TestRecord, UploadLimits, VettedTargets, WireError,
};

use crate::config::AgentConfig;
use crate::control::{Legs, Shared, Snapshot, Speed};
use crate::deps::{
    ContentTicket, Deps, HttpSink, IngestRequest, RealClock, RealNet, RealProber, ThreadedCapacity,
    ThreadedContent, ThreadedTrace, ThreadedUpload, UploadTicket, VersionTicket,
};
use crate::linkwatch::LinkWatch;
use crate::live::{
    Live, LiveBlocked, LiveContent, LiveRoute, LiveTray, LiveUpload, LiveVpn, ScoredFrom,
};
use crate::tray::verdict::Bucket;
use crate::version::{UpdateNotice, VERSION_CHECK_EVERY_S};
use crate::weblaunch;

pub const AGENT_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const META_INCOMPATIBLE_VERSION: &str = "incompatible_agent_version";
pub const TICK_S: f64 = 0.5;
/// How far back "loaded right now" looks for `pressure`: long enough to hold
/// `load::MIN_LOAD_SPLIT_SAMPLES` loaded samples, short enough that the tray
/// stops saying congested within a minute of the load ending.
pub const PRESSURE_LOADED_WINDOW_S: f64 = 60.0;
const LIVE_EVERY_S: f64 = 2.0;
/// `live.json` write cadence when the details window is closed, a multiple
/// of [`LIVE_EVERY_S`] because the file is written only when a snapshot is
/// composed. Half of `reportfile::STALE_AFTER_S` (20 s), which the panel,
/// a report and `hopsense-agent mcp` read as "not running", so a tick that
/// runs late still leaves the file fresh; the Windows installer's wait asks
/// only that `t` advance and be under 10 s old when it reads it, which a
/// write at start and every ten seconds after gives (2026-12-13; 5 s from
/// 2026-12-05). What a reader acts on writes at once instead: the tray's
/// verdict `Case`, and the state of a check someone asked for
/// ([`LiveKey`]).
const LIVE_UNWATCHED_EVERY_S: f64 = 10.0;

/// What a reader of `live.json` acts on while the details window is
/// closed, so a change is written at once rather than at the next ten
/// seconds: the tray's verdict and whose DNS server it names, whether
/// measuring is paused, the alert switches a panel set, and the state of
/// a check someone asked for, which `hopsense-agent mcp`'s
/// `run_speed_check` waits on (2026-12-13).
#[derive(Clone, Debug, PartialEq)]
struct LiveKey {
    case: crate::tray::verdict::Case,
    lookups_cause: Option<hopsense_core::probe::dns_check::Finding>,
    paused: bool,
    notices: crate::notices::NoticeSettings,
    tray_display: Option<crate::tray::display::TrayDisplay>,
    running: bool,
    asked: Option<f64>,
    waiting_for: Option<String>,
    outcome: Option<crate::live::CheckOutcome>,
    /// The peak test: a press taken, waiting, running, its phase or its
    /// outcome, which `hopsense-agent peak` and the panel wait on.
    peak: Option<hopsense_core::peak::Live>,
}

impl LiveKey {
    fn of(snapshot: &crate::control::Snapshot, live: &crate::live::Live) -> Self {
        LiveKey {
            case: crate::tray::verdict::case_of(snapshot),
            lookups_cause: snapshot.lookups_cause.clone(),
            paused: live.paused,
            notices: live.notices,
            tray_display: live.tray_display,
            running: live.content.running,
            asked: live.content.asked,
            waiting_for: live.content.waiting_for.clone(),
            outcome: live.content.outcome.clone(),
            peak: live.modules.peak.clone(),
        }
    }
}

/// The marks that say someone reads the published files
/// (`Daemon::marked`), by their slot in `Daemon::panel_checked`.
#[derive(Clone, Copy)]
enum Mark {
    Panel = 0,
    ReaderLive = 1,
    ReaderRecent = 2,
    ReaderApps = 3,
}

/// The longest a cached store read (`StoreReads`) stands without a write
/// under it: the windows those figures look back over slide with time.
const STORE_READS_MAX_AGE_S: f64 = 60.0;

/// Reads the publication repeats every two seconds whose rows change only
/// when the store is written: Reliability over a week of watched minutes,
/// this network's speed checks, the newest band change, the upload queue's
/// length and the meta rows the tray and `live.json` show. Each is read
/// again once anything has been written (`Store::generation`) or after
/// [`STORE_READS_MAX_AGE_S`], whichever is first. Read every time, the
/// first three were about half the loop's CPU on this laptop (2026-10-14).
#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct ReadCounts {
    reliability: u64,
    speed: u64,
    band_change: u64,
    queue_len: u64,
    meta: u64,
    hour: u64,
}

#[derive(Default)]
struct StoreReads {
    /// `(generation, at, score)`.
    reliability: Option<(u64, f64, Option<f64>)>,
    speed: Option<CachedChecks>,
    /// `(generation, at, ts)`.
    band_change: Option<(u64, f64, Option<f64>)>,
    /// `(generation, at, lines)`.
    queue_len: Option<(u64, f64, i64)>,
    /// `(generation, at, rows)`.
    meta: Option<(u64, f64, PublishedMeta)>,
    hour: Option<CachedHour>,
    #[cfg(test)]
    recomputes: ReadCounts,
}

/// The meta rows every publication shows, as the store holds them.
#[derive(Clone, Default)]
struct PublishedMeta {
    last_upload_ts: Option<i64>,
    tenant: Option<String>,
    badge: Option<String>,
    dashboard_url: Option<String>,
}

/// This network's checks through this tunnel as `Store::speed_history`
/// read them, with what they were read against.
struct CachedChecks {
    generation: u64,
    at: f64,
    network: String,
    tunnel: Option<String>,
    checks: Vec<score::SpeedCheck>,
}

type HourSummary = (Vec<Bucket>, usize, usize, Option<f64>);

struct CachedHour {
    generation: u64,
    end: i64,
    at: f64,
    /// Earliest `now` at which a closed event returned by `Store::events`
    /// leaves the hour window before `end + 60`.
    next_expiry: Option<f64>,
    value: HourSummary,
}

impl StoreReads {
    fn fresh(generation: u64, at: f64, now_generation: u64, now: f64) -> bool {
        generation == now_generation && (0.0..STORE_READS_MAX_AGE_S).contains(&(now - at))
    }

    /// Another process may have written the queue and the meta rows
    /// through a connection of its own (an enrolment), which moves no
    /// generation here: what was read of them no longer stands.
    fn forget_others_rows(&mut self) {
        self.queue_len = None;
        self.meta = None;
    }
}
/// How often an unenrolled loop looks at its identity file for an
/// enrolment made by another process: `hopsense-agent enrol` in a terminal
/// while the service is already running, which is the order Linux's
/// install.sh gives (it starts the service, then says to enrol). Only the
/// tray could tell the loop, so a headless Linux machine enrolled that way
/// measured into its queue and never uploaded until something restarted it
/// (f.x3me.dev, 2026-09-14). An enrolled loop never looks.
const IDENTITY_POLL_S: f64 = 10.0;
/// How often the loop looks for a leave request another process left in the
/// state directory (`hopsense_core::leave`): the CLI and the panel. A
/// `stat`, and nothing more when there is none; as often as `live.json` is
/// written, because somebody is watching a terminal or a window wait.
pub const LEAVE_POLL_S: f64 = LIVE_EVERY_S;
/// The longest the loop waits for the sink's answer to a leave before
/// leaving without it: the worker gives up at `leave::LEAVE_BUDGET_S`.
pub const LEAVE_WAIT_MAX_S: f64 = crate::leave::LEAVE_BUDGET_S as f64 + 5.0;
/// How often the loop looks for the panel's Connect request
/// (`hopsense_core::connect`), as for a leave: a `stat` when there is none.
pub const CONNECT_POLL_S: f64 = LIVE_EVERY_S;
/// And for a terminal's `hopsense-agent update`
/// (`hopsense_core::updateask`), the same.
pub const UPDATE_ASK_POLL_S: f64 = LIVE_EVERY_S;
/// Whether the loop looks for one at all: where it installs, which is
/// where the command exists. Elsewhere not even the `stat`.
const UPDATE_ASKS: bool = cfg!(any(target_os = "macos", target_os = "linux"));
/// The longest the loop waits for an enrolment's answer: the client gives
/// up after 30 s (`wire::Client::new`).
pub const CONNECT_WAIT_MAX_S: f64 = 40.0;
/// The longest one pairing question may stay unanswered before it is
/// treated as lost and asked again (the client gives up at 30 s).
pub const PAIR_ANSWER_MAX_S: f64 = 40.0;
const LIVE_STATS_WINDOW_S: f64 = 30.0;
const MINUTE_STATS_WINDOW_S: f64 = 60.0;
/// How long a flushed minute's lag stands for the index: a minute and a
/// half, so one late flush does not drop back to the live window.
const SCORED_MINUTE_FRESH_S: f64 = 90.0;
/// How long "Updating to …" may stand with no outcome: past the helper's
/// longest wait for the new agent (15 min) and a download.
const UPDATING_SHOWN_S: f64 = 1200.0;
const STANDBY_FACTOR: f64 = 10.0;
const TCP_PROBE_INTERVAL_S: f64 = 1.0;
const BENCH_EVAL_EVERY_S: f64 = 60.0;
pub const UPLOAD_BACKOFF_MIN_S: f64 = 5.0;
pub const UPLOAD_BACKOFF_MAX_S: f64 = 300.0;
/// The longest a `Retry-After` is honoured for. The header is the sink
/// asking for a pause, and it is honoured, but a wrong value (a proxy's
/// day-long default, a date read as seconds) must not silence a device for
/// longer than the backoff itself ever would.
pub const UPLOAD_RETRY_AFTER_MAX_S: f64 = UPLOAD_BACKOFF_MAX_S;
pub const REVOKED_RETRY_S: f64 = 86400.0;
const THROUGHPUT_WINDOW_S: f64 = 3.0;
/// Before enrolment there is nowhere to upload: the queue keeps three days
/// of lines (4320 minute rows plus events), oldest dropped, and a hard
/// count backstop so an event storm cannot grow it either.
pub const QUEUE_DAYS_UNENROLLED: i64 = 3;
pub const QUEUE_CAP_LINES_UNENROLLED: i64 = 3 * 1440 + 2000;

/// The reference's floor on the content-check cadence, minutes.
pub const CONTENT_INTERVAL_MIN_FLOOR: u64 = 15;
/// How often the loop asks whether another process wrote the person's
/// settings (`crate::settings`): one `PRAGMA data_version`, a few
/// microseconds.
pub const SETTINGS_LOOK_EVERY_S: f64 = 2.0;
/// How long a tray icon hidden in Nexthop's name stays hidden after the
/// last reader of `live` (the plugin's bar widget) went: past a bar's own
/// restart (Omarchy restarts its bar on every theme change, a few
/// seconds) and a login's start, short enough that a plugin taken off the
/// bar leaves no computer measuring unseen for long.
pub const NEXTHOP_READER_GONE_S: f64 = 300.0;
/// One retry after a failed check, seconds (reference `CONTENT_RETRY_S`).
pub const CONTENT_RETRY_S: f64 = 300.0;
/// A prompt check this long after a network change (reference: 90 s settle).
/// Ten minutes on Linux: there the first check after a move or a wake read
/// half the line (`CONTENT_AWAKE_BEFORE_S`).
#[cfg(not(target_os = "linux"))]
pub const CONTENT_AFTER_NETWORK_CHANGE_S: f64 = 90.0;
#[cfg(target_os = "linux")]
pub const CONTENT_AFTER_NETWORK_CHANGE_S: f64 = 600.0;
/// A scheduled check waits for a machine awake this long without a break.
/// A laptop asleep overnight wakes for well under a minute at a time, and a
/// check that was overdue ran in each of those wakes: on whatever radio the
/// sleeping machine had kept, with the system throttling it, cut short by
/// the next sleep, and in minutes the agent recorded nothing else of, so
/// the dashboard drew none of them while they set Speed (a MacBook Air,
/// 2026-09-23: 17, 42, 21, 15 Mbps on a 196 Mbps line). A check asked for
/// by the person is not held back.
///
/// Ten minutes on Linux (decided 2026-10-07). Over 30 days on every sink, the
/// scheduled checks the one Linux laptop with enough of them ran in its first
/// five minutes awake read 0.48 of its normal, 14 of 24 below 60 % of it, and
/// from ten minutes on its normal; the Macs' read 0.97 and the Windows
/// machine's 0.84, no lower than their later ones.
#[cfg(not(target_os = "linux"))]
pub const CONTENT_AWAKE_BEFORE_S: f64 = 120.0;
#[cfg(target_os = "linux")]
pub const CONTENT_AWAKE_BEFORE_S: f64 = 600.0;
/// A scheduled check that read below `DEGRADATION_THRESHOLD_RATIO` of this
/// network's normal is checked again this long after, once
/// (decided 2026-10-07). Over 30 days on
/// every sink, one scheduled check in five read that low whenever it ran,
/// and Speed resting on two checks, the lower of which decides, was low a
/// third of the time against 11–17 % on three: the person's own check made
/// the score green again, so the agent now runs that check itself.
///
/// The same holds on the way back (2026-10-09): a scheduled check that
/// reads normal while Speed still rests on earlier low ones is checked
/// again after this long too. On a test laptop a low reading and its low
/// confirmation (86, then 111 Mbps) were followed by a normal 216 an hour
/// later; the lower middle of the three was 111, so the score stayed low
/// for an hour more, until its owner's own check outvoted it.
pub const CONTENT_CONFIRM_S: f64 = 600.0;
/// A scheduled check waits until this machine has carried no traffic above
/// the busy floor for this long. Someone's download competing with the
/// check reads as a slow line, a result wrong in direction, and the check
/// takes its share of the line from them for the seconds it runs.
pub const CONTENT_QUIET_S: f64 = 30.0;
/// And it waits at most this long. A machine busy for half an hour skips
/// that check rather than measuring under its own load; the next one is
/// due a cadence later.
pub const CONTENT_BUSY_DEFER_MAX_S: f64 = 1800.0;
/// How long the platform's answer to "is this link metered?" stands for a
/// due check that is waiting, for this machine to go quiet or for the link
/// to settle. Asked on every tick of that wait it was a helper program
/// twice a second on Linux, for up to half an hour. A check never starts on
/// a reused answer: the platform is asked again on the tick it would start.
pub const CONTENT_METERED_REUSE_S: f64 = 60.0;
/// How long "Pause 1 h" pauses.
#[cfg_attr(
    not(any(
        windows,
        target_os = "macos",
        all(target_os = "linux", feature = "tray-linux")
    )),
    allow(dead_code)
)]
pub const PAUSE_S: f64 = 3600.0;

pub const META_PROBE_CONFIG: &str = "probe_config";
/// The agent version that stored [`META_PROBE_CONFIG`], with the modules
/// it advertised ([`probe_config_agent_key`]). A sink serves each agent
/// only the instrument kinds that agent version parses (`KindMinVersion`)
/// and the modules it advertises, under the tenant's one version number,
/// so a configuration kept across an upgrade, or from before the machine
/// became a server, may lack entries this agent would be served; see
/// [`Daemon::probe_config_confirmed`].
pub const META_PROBE_CONFIG_AGENT: &str = "probe_config_agent";

/// What [`META_PROBE_CONFIG_AGENT`] holds for a configuration served to
/// this agent: its version, and the modules its uploads advertise after a
/// `+` (`0.1.87+capacity@1`). An agent that advertises none keeps the bare
/// version, so markers stored before modules existed stay valid; one that
/// starts advertising (a machine made a server) reports version 0 once and
/// is served its section.
pub(crate) fn probe_config_agent_key(server_mode: bool) -> String {
    match advertised_modules(server_mode) {
        Some(m) if !m.is_empty() => format!("{AGENT_VERSION}+{}", m.join(",")),
        _ => AGENT_VERSION.to_string(),
    }
}

/// The modules an upload advertises: every version this install could run
/// if asked (`hopsense_core::modules`, design/modules.md), whatever the
/// person chose, which `modules_said` tells. On a person's computer that is
/// the modules a person could consent to; `capacity` and `trace` run on a
/// server only. A module that never uploads (`apps`, `sockets`) has no
/// section to be served, so it is not named (`Manifest::advertised`).
fn advertised_modules(server_mode: bool) -> Option<Vec<String>> {
    let here = hopsense_core::modules::Here::this(server_mode);
    let all: Vec<String> = hopsense_core::modules::MANIFESTS
        .iter()
        .filter(|m| m.advertised() && m.availability(here).is_ok())
        .flat_map(|m| m.versions.iter().map(|v| v.to_string()))
        .collect();
    (!all.is_empty()).then_some(all)
}
pub const META_UPLOAD_LIMITS: &str = "upload_limits";
pub const META_DASHBOARD_URL: &str = "dashboard_url";
/// The token minted for a new dashboard link, kept until the sink has
/// taken its hash ([`Daemon::note_dashboard_link`]). Empty: none. Never
/// printed: with the sink's address it opens the page.
pub const META_DASHBOARD_PENDING: &str = "dashboard_pending";
pub const META_TENANT: &str = "tenant";
/// What this device is enrolled with, in the service's own words, from the
/// enrolment and every upload answer since (2026-10-08): "Enrolled with
/// Example ISP", a household's "Your home".
pub const META_BADGE: &str = "badge";
/// The fingerprints that turned out to be another's network
/// (`crate::samenetwork`).
pub const META_SAME_NETWORK: &str = "same_network";
pub const META_LAST_UPLOAD: &str = "last_upload_ts";
pub const META_LAST_UPLOAD_ERROR: &str = "last_upload_error";
pub const META_LAST_CONTENT: &str = "last_content_ts";
pub const META_UPLOAD_FAILURES: &str = "upload_failures";
pub const META_UPLOAD_FAILING_SINCE: &str = "upload_failing_since";
/// How many queued records were discarded because the sink could never
/// accept them (longer than [`MAX_LINE_BYTES`]). Kept so the panel can say
/// it: a record that never reached the sink must not vanish unmentioned.
pub const META_UPLOAD_DROPPED: &str = "upload_dropped_lines";
/// The heartbeat: the last moment this agent recorded being alive. It is
/// what turns "no rows for eight hours" into an interval with two ends. It
/// is written with each minute's row (`Daemon::beat`), so an absence nobody
/// announced begins where the stored minutes end, at most a minute
/// (`away::HEARTBEAT_EVERY_S`) before the agent really stopped.
pub const META_LAST_ALIVE: &str = "last_alive";
/// When this device was enrolled, unix seconds: nothing measured before it
/// is uploaded (security review S06). Written by `enrol::perform`, read by
/// every upload, forgotten on leaving.
pub const META_UPLOAD_FROM: &str = "upload_from_ts";
/// The sink's removal of this computer (`410 device_removed`, 2026-10-09),
/// as JSON (`hopsense_core::leave::Removal`): what the panel and the tray
/// say until it is enrolled again. Deliberately not among the keys a leave
/// forgets (`leave::ENROLMENT_META`): it is written by the leave the
/// removal ends in, and it is cleared when the loop sees an enrolment.
pub const META_REMOVED: &str = "removed";
/// Consecutive failed uploads before the state says "sink unreachable".
pub const UNREACHABLE_AFTER_FAILURES: u32 = 3;
/// How long the loop lets a sink call stay out before treating it as
/// failed. The client gives up at thirty seconds on its own; a worker that
/// has not answered in four times that is abandoned — it cannot be
/// cancelled, only forgotten — and the next attempt is scheduled by the
/// usual backoff. A late answer to an abandoned call is dropped.
pub const UPLOAD_INFLIGHT_MAX_S: f64 = 120.0;

/// How often the version notice is stored again when only the time it was
/// heard has moved. The notice rides on every upload's answer, so stored
/// each time it was a row rewritten every minute to say the same.
const UPDATE_NOTICE_SAVE_EVERY_S: i64 = 3600;

/// How long after a failed move to the sink's named address the agent
/// tries it again (the upload answer's `sink_url`). Its uploads go on to the
/// address it has meanwhile, so a name not yet serving costs nothing but
/// one batch sent a tick late, once an hour.
pub const SINK_MOVE_RETRY_S: f64 = 3600.0;

/// A move the sink asked for: the address it names as its own, and when
/// the next attempt may go.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SinkMove {
    pub url: String,
    pub not_before: f64,
}

impl SinkMove {
    /// Across a step of the wall clock (`Daemon::carry_across_step`).
    fn carry_across_step(&mut self, step_s: f64) {
        carry(&mut self.not_before, step_s);
    }
}

/// The panel's request file: "Run a speed check" (`panel/src/main.rs`).
pub(crate) const PANEL_REQUEST: &str = "panel-request.json";

/// How long the menu says "Updated to …" after this machine updated itself.
const UPDATED_SHOWN_S: f64 = 24.0 * 3600.0;

/// An outage reaches the desktop once it has lasted this long: a blip is
/// the page's to record, not a reason to interrupt someone (2026-09-18).
const OUTAGE_NOTICE_AFTER_S: f64 = 120.0;

/// At most one outage on the desktop in this long, so a line that keeps
/// dropping says so once, not every few minutes.
const OUTAGE_NOTICE_GAP_S: f64 = 1800.0;

/// How many of the loop's notices are kept. `live.json` shows the last
/// five and nothing reads further back; kept without a bound they grew for
/// the life of the process, one for every alarm, recovery and desktop notice.
const NOTIFICATIONS_KEPT: usize = 32;

/// A user-facing notice the loop raised: an outage alarm or recovery from
/// the arbiters, a desktop notice, a block this computer makes. Each is logged, and
/// the newest are published in `live.json`'s `notifications`.
#[derive(Clone, Debug, PartialEq)]
pub struct Notification {
    pub at: f64,
    pub summary: String,
    pub body: String,
    pub urgent: bool,
}

/// The store is the arbiters' sink; notifications are recorded.
struct StoreSink<'a> {
    store: &'a Store,
    notes: &'a mut Vec<Notification>,
    now: f64,
}

impl ArbiterSink for StoreSink<'_> {
    fn open_event(&mut self, ts: i64, kind: &str, severity: &str, leg: &str, detail: &str) -> i64 {
        match self.store.open_event(ts, kind, severity, leg, detail) {
            Ok(id) => {
                log::info!("event open: {kind} [{leg}] {detail}");
                id
            }
            Err(e) => {
                log::error!("store: open_event: {e}");
                0
            }
        }
    }
    fn close_event(&mut self, event_id: i64, ended_ts: i64) {
        if let Err(e) = self.store.close_event(event_id, ended_ts) {
            log::error!("store: close_event: {e}");
        } else {
            log::info!("event closed: #{event_id}");
        }
    }
    fn withdraw_event(&mut self, event_id: i64, ended_ts: i64, detail: &str) {
        if let Err(e) = self
            .store
            .close_event_with_detail(event_id, ended_ts, detail)
        {
            log::error!("store: close_event_with_detail: {e}");
        } else {
            log::info!("event withdrawn: #{event_id} ({detail})");
        }
    }
    fn notify(&mut self, summary: &str, body: &str, urgent: bool) {
        if urgent {
            log::warn!("NOTIFY {summary}: {body}");
        } else {
            log::info!("NOTIFY {summary}: {body}");
        }
        self.notes.push(Notification {
            at: self.now,
            summary: summary.into(),
            body: body.into(),
            urgent,
        });
    }
}

/// A recovered gap or unrecorded loss run queued for one re-check once
/// delayed lost probes have finished landing (`pending_grace_s` + `TICK_S`,
/// 2026-12-06). `LegWatch` is pinned by reference vectors and sees only the
/// losses recorded when the first recovery reply arrives; short drops (around
/// 1.5–3.0 s at 0.5 s cadence) recover before enough lost echoes expire.
#[derive(Clone, Copy, Debug)]
struct PendingDisruption {
    /// Start of the window to scan in the leg's sample stream.
    after: f64,
    /// Whether samples stamped at `after` belong to the window (`true` at a
    /// `resume`/floor clamp, `false` after a prior reply).
    after_inclusive: bool,
    /// Recovery reply timestamp that ended the gap (inclusive).
    up_to: f64,
    /// Wall-clock instant at which every delayed loss in the gap has landed.
    due: f64,
    /// For the internet leg: whether the router was already classified as a
    /// quiet gateway when recovery arrived.
    gateway_quiet: bool,
}

struct Instrument {
    cfg: InstrumentCfg,
    series: SharedSeries,
    /// The phase series of an `http` instrument, beside its total.
    phases: Option<PhaseSeries>,
    /// The servers a DNS instrument's samples asked (2026-12-10), beside
    /// its series and started over with it.
    trail: Option<SharedTrail>,
    probe: Option<ProbeHandle>,
}

impl Instrument {
    fn new(cfg: &InstrumentCfg) -> Instrument {
        Instrument {
            cfg: cfg.clone(),
            series: new_series(),
            phases: (cfg.kind == Kind::Http).then(PhaseSeries::new),
            trail: matches!(cfg.kind, Kind::Dns | Kind::DnsCommon).then(dns_server::new_trail),
            probe: None,
        }
    }
}

pub struct Daemon {
    /// An engine's yield (design/engine.md), asked just before heavy work:
    /// none in every other build.
    yield_gate: Option<Arc<crate::yielding::Gate>>,
    cfg: AgentConfig,
    state_dir: PathBuf,
    /// Where `live.json`, `recent.json` and the readers' marks are
    /// (`statedir::live_dir`): in memory on Linux, else `state_dir`.
    live_dir: PathBuf,
    /// Whether the state folder's copies of those were taken away after
    /// the first `live.json` written into a `live_dir` of its own.
    live_files_moved: bool,
    deps: Deps,
    pub(crate) store: Store,
    pub(crate) identity: Identity,
    pub(crate) probe_config: ProbeConfig,
    /// Whether the sink served [`Daemon::probe_config`] to this agent
    /// version. After an upgrade it was served to an older one, which may
    /// have been spared kinds it could not parse, and the sink never sends
    /// a configuration whose version the agent already reports (one sink,
    /// 2026-09-15: two machines upgraded to 0.1.16 still held v8 without its
    /// QUIC, DNS and HTTP entries). Until the sink confirms it, uploads
    /// report version 0 and the configuration the sink sends back is taken
    /// at the same version too. Held as the stored marker
    /// ([`META_PROBE_CONFIG_AGENT`]); it confirms only while it equals
    /// [`probe_config_agent_key`] for what this agent advertises now.
    pub(crate) probe_config_confirmed_for: Option<String>,
    /// The addresses the current config's instruments were vetted to, at
    /// the last rebuild; an instrument not in here is not probed.
    pub(crate) vetted: VettedTargets,
    /// What the sink allows, as it said at enrolment. Never lowered here.
    pub(crate) upload_limits: UploadLimits,
    /// When an unenrolled loop last read its identity file ([`IDENTITY_POLL_S`]).
    pub(crate) identity_checked_at: f64,
    /// Lines per batch now: `upload_limits.max_lines` unless a `413` or
    /// `too_many_days` halved it, and doubled back after each accepted
    /// batch, so one refusal does not slow every catch-up after it.
    pub(crate) upload_batch_lines: usize,
    /// Records discarded as longer than the sink accepts, ever.
    pub(crate) upload_dropped: u64,
    /// The enrolment's cutoff ([`META_UPLOAD_FROM`]): no queued record from
    /// before it is sent. `None` while unenrolled, and for an enrolment made
    /// before the cutoff existed, whose queue was consented to already.
    pub(crate) upload_from: Option<i64>,
    /// A leave out on the wire, telling the sink; uploads wait for it.
    leave_inflight: Option<InflightLeave>,
    /// When the loop last looked for a leave request file.
    pub(crate) leave_checked_at: f64,
    /// The panel's Connect, out on the wire (2026-10-24).
    connect_inflight: Option<InflightConnect>,
    /// When the loop last looked for a connect request file.
    pub(crate) connect_checked_at: f64,
    /// A sign-in to connect, waiting for a home to take this computer in.
    sign_in_inflight: Option<InflightSignIn>,
    /// Where a sign-in may go: the brand pack's home services.
    pub(crate) home_services: Vec<crate::config::HomeService>,
    running: Arc<AtomicBool>,
    loaded: Arc<AtomicBool>,

    pub(crate) route: Option<Route>,
    pub(crate) local: SharedSeries,
    local_probe: Option<ProbeHandle>,
    /// The paired probe's differences, internet minus router
    /// (`probe::pair`, `design/paired-legs.md`), and the probe.
    /// While it runs the leg past the router is these; without it (a
    /// platform without the probe, no ICMP anchor, no router) it is
    /// subtracted as before.
    pub(crate) pair: SharedSeries,
    /// The paired probe's pairs whose router did not answer, each with the
    /// anchor's round trip or none (`probe::pair`, 2026-10-14): beside
    /// `pair` they give every pair's two outcomes for the minute row.
    pub(crate) pair_silent: SharedSeries,
    pair_probe: Option<ProbeHandle>,
    internet: Vec<Instrument>,
    edge: Vec<Instrument>,
    bench: Bench,

    counter_samples: Vec<(f64, Counters)>,
    /// The whole minute's counters, closed at each flush (`core::traffic`).
    traffic: hopsense_core::traffic::TrafficAccumulator,
    /// The same readings at each five-second point, for `recent.json`'s
    /// traffic (`core::traffic::BucketTraffic`).
    recent_traffic: hopsense_core::traffic::BucketTraffic,
    pub(crate) rates: (Option<f64>, Option<f64>),
    pub(crate) packet_rates: (Option<f64>, Option<f64>),
    /// This computer's own traffic for the person (`crate::own_traffic`):
    /// its own window over the same counters, the rates once it is full,
    /// and the reading against the line, made at each publication.
    own_window: crate::own_traffic::Window,
    own_rates: Option<(f64, f64)>,
    pub(crate) own: Option<crate::own_traffic::Reading>,
    watch_local: LegWatch,
    watch_wan: LegWatch,
    local_events: LegArbiter,
    wan_events: LegArbiter,
    /// Recovered gaps waiting for delayed loss expiry before a one-shot
    /// disruption re-check (2026-12-06). Cleared at every seam (`lose_sight`).
    pending_local_disruptions: Vec<PendingDisruption>,
    pending_wan_disruptions: Vec<PendingDisruption>,
    /// Timestamp of the last accepted ok sample per leg, so drops shorter than
    /// `pending_grace_s` (whose first loss expires after recovery, leaving
    /// `run_since` `None`) still schedule a delayed re-check.
    last_local_ok_ts: Option<f64>,
    last_wan_ok_ts: Option<f64>,
    /// Seams between passes of the loop, on the wall clock and the awake
    /// clock (`core::seam`, `design/unwatched-time.md`).
    seams: SeamWatch,
    /// The awake clock at this tick.
    awake: f64,
    /// The last pass each leg's watch was sampled on, `(wall, awake)`, and
    /// whether it lost sight while unsampled. See [`Daemon::unsampled`].
    local_watched: Option<(f64, f64)>,
    wan_watched: Option<(f64, f64)>,
    local_unwatched: bool,
    wan_unwatched: bool,
    /// The internet side was unsampled because the router's own outage was
    /// confirmed, the one case it resumes without a settle (Nexthop 0.2.56,
    /// `LegWatch::resume`).
    wan_lost_to_router: bool,
    /// The line this machine's own update left, and when: the menu shows it
    /// for `UPDATED_SHOWN_S`.
    updated: Option<(String, f64)>,
    /// An install the person asked for from the menu, and when it started:
    /// the menu says "Updating to …" until its outcome comes back or the
    /// agent stops for it (design/updates.md).
    updating: Option<(String, f64)>,
    /// A click on "Check for updates" waiting for the version check's
    /// answer, and when it was made: one check a click, said once.
    asked_check: Option<f64>,
    /// A terminal's `hopsense-agent update` waiting for what a click would
    /// be told on the desktop: its request's id. The answer goes to its
    /// file instead (`tell_terminal`).
    terminal_ask: Option<String>,
    /// When the loop last looked for an update request file.
    pub(crate) update_ask_checked_at: f64,
    /// Whether this start has swept the helper's recovery copies.
    recovery_swept: bool,
    /// The outage the desktop was told about (its start, and the words its
    /// end will be said in), and when an outage was last announced.
    desktop_outage: Option<(f64, (&'static str, &'static str))>,
    last_outage_notice: f64,
    /// The person's notification switches (`crate::notices`), as saved.
    notice_settings: crate::notices::NoticeSettings,
    /// Digits or the gauge on a Linux bar (`crate::tray::display`).
    tray_display: crate::tray::display::TrayDisplay,
    /// The person's own settings (`crate::settings`), as saved, and the
    /// store's `data_version` and the time they were last looked at, so a
    /// `settings set` from a terminal is seen within a few seconds.
    settings: crate::settings::LocalSettings,
    settings_seen: (f64, Option<i64>),
    /// The newest minute written and the index it was kept with
    /// (`minute_index`), for the test that holds it to the one published.
    minute_index: Option<(i64, Option<i64>)>,
    /// When a reader of `live` was last seen while the tray icon is off in
    /// Nexthop's name (`tray_hidden_now`), from the first look; `None`
    /// under any other choice.
    nexthop_reader_at: Option<f64>,
    /// What `tray_hidden_now` said at the last publication, handed to the
    /// tray in the snapshot.
    tray_hidden: bool,
    /// The Wi-Fi, internet and websites alerts' memory.
    quality: crate::notices::QualityWatch,
    /// This computer's blocks that were said on the desktop
    /// (`crate::blocked_notice`), read from the store at a start.
    blocks: crate::blocked_notice::BlockWatch,
    /// When watching last resumed after a hole (sleep, an unannounced
    /// gap): scheduled checks and automatic updates wait for a machine that
    /// has stayed awake (`CONTENT_AWAKE_BEFORE_S`,
    /// `autoupdate::AWAKE_BEFORE_AUTO_S`).
    awake_since: Option<f64>,
    /// When the internet side was sampled again after the router returned:
    /// an outage dated from exactly then is "not back yet", never the ISP's.
    wan_router_return: Option<f64>,
    /// Whether the newest route reading had a gateway. `route` keeps the
    /// last network the probes were built for while there is none, because
    /// the link watch and the network fingerprint read it; this is what
    /// says the route is gone (`state()` → `no-route`).
    pub(crate) route_present: bool,
    /// Whether refused sends are being counted as lost probes: nothing gets
    /// out and the Wi-Fi is still associated, so the router behind the
    /// access point is down ([`Daemon::follow_no_network`]).
    refusals_lost: bool,
    /// Tests only: run the outage machinery as it was before 2026-09-13 —
    /// no seam on the awake clock, the suppression window alone, the
    /// internet judged while the router is unknown, the route re-read at the
    /// minute flush — so a replay can prove it reproduces the old artefacts.
    #[cfg(test)]
    pub(crate) legacy_seams: bool,
    /// The heartbeat, the resume detector and the suppression window.
    pub(crate) away: AwayWatch,
    /// Where a departure announced on the platform's own thread lands.
    pub(crate) departures: crate::gasp::DepartureSlot,
    /// The dying gasp and the platform hook that fires it. Both are built
    /// by `run`, so a test that drives `tick` by hand never registers for a
    /// real machine's power events.
    gasp: Option<Arc<crate::gasp::Gasp>>,
    power: Option<crate::power::Watcher>,
    pub(crate) notifications: Vec<Notification>,

    last_minute_flush: f64,
    skip_partial_minute: bool,
    last_bench_eval: f64,
    last_prune: f64,
    last_live: f64,
    /// When `live.json` was last written to disk.
    last_live_file: f64,
    /// What the last `live.json` said that a reader acts on, so a change
    /// writes it at once even while unwatched.
    last_live_key: Option<LiveKey>,
    /// When `recent.json` was last written.
    last_recent: f64,
    /// VPN intervals that ended within the recent window, `(from, to)`, so
    /// each point of `recent.json` says whether a tunnel carried it by its
    /// own time.
    vpn_spans: std::collections::VecDeque<(f64, f64)>,
    pub(crate) last_upload_try: f64,
    pub(crate) upload_backoff: f64,
    pub(crate) upload_not_before: f64,
    /// The upload out on the wire, if one is: its ticket, the queue ids it
    /// carries and when it left. The loop reads the answer on a later tick
    /// and never waits for it; one at a time.
    upload_inflight: Option<InflightUpload>,
    /// The address the sink names as its own, when it is not the stored
    /// one (the upload answer's `sink_url`).
    pub(crate) sink_move: Option<SinkMove>,
    /// The version check out on the wire, if one is, and when it left.
    version_inflight: Option<(VersionTicket, f64)>,
    last_upload_error: Option<String>,
    /// Consecutive failed uploads, and when the run of failures began.
    pub(crate) upload_failures: u32,
    pub(crate) upload_failing_since: Option<f64>,
    pub(crate) revoked: bool,
    /// `426 agent_too_old`: measuring locally, not uploading.
    pub(crate) too_old: bool,
    /// The sink removed this computer and it left (`410 device_removed`):
    /// published until it is enrolled again, and kept in the store
    /// ([`META_REMOVED`]) so a restart still says why.
    pub(crate) removed: Option<hopsense_core::leave::Removal>,

    pub(crate) link_watch: LinkWatch,
    /// The person's names for access points, beside `config.toml`
    /// (design/wifi-names.md): looked at every ten seconds at most while on
    /// Wi-Fi, read again only when it changed.
    ap_inventory: hopsense_core::wifinames::ApInventory,
    /// The Wi-Fi signal as the link watch read it, `(t, dBm)`, for the last
    /// half hour: each `recent.json` point carries its bucket's last one
    /// (`recent::attach_signal`).
    sig_readings: std::collections::VecDeque<(f64, i32)>,
    pub(crate) content: ContentState,
    /// Whether this agent runs as a server (`modules::server_mode`), read
    /// once at start: in part 1 the only install a module runs on.
    pub(crate) server_mode: bool,
    /// The measurement modules' schedule and the run in flight
    /// (`modules::runner`).
    pub(crate) modules: crate::modules::runner::State,
    /// The last trace answer and the network fingerprint it was fetched
    /// on. In memory only: the next content check refreshes it, and a
    /// restart has no business republishing an address it has not seen.
    pub(crate) public: Option<(String, hopsense_core::wire::PublicAddr)>,
    /// Where the sink says this machine is connected, from the last upload
    /// answer, with the network it is about (2026-10-08). Shown only while
    /// the machine is still on that network; in memory only, since the
    /// next answer says it again within a minute.
    pub(crate) sink_now_on: Option<hopsense_core::wire::NowOn>,
    /// The network we last said we were on, so a change can be an event.
    ///
    /// A roam and a change of network are different facts and a subscriber
    /// reads them differently: one is their own kit handing them between
    /// access points, the other is a different network entirely, and only
    /// the second invalidates comparisons with what came before.
    ///
    /// It is the fingerprint rather than the network's name because the
    /// SSID is never read — `wifi::the_ssid_is_never_read_and_the_bssid_
    /// never_serialised` keeps that true, since reading it is location-gated
    /// on both desktop platforms and would put a permission prompt in front
    /// of every subscriber. The fingerprint (gateway address, gateway MAC,
    /// interface and its kind, hashed with the device's salt) answers the
    /// question that actually matters here: is this the same network I was
    /// measuring a moment ago.
    network_fp: Option<String>,
    /// The router address and interface that network was reached by. On
    /// this route a new MAC moves nothing until `watch_network` says so.
    network_route: Option<(Option<std::net::IpAddr>, String)>,
    /// A new MAC on that route, waiting to be judged (`crate::samenetwork`).
    mac_hold: Option<crate::samenetwork::Hold>,
    /// The fingerprints judged to be another's network, kept in the store.
    same_network: crate::samenetwork::Aliases,
    /// The near leg's loss evidence of the last minutes, one per stored
    /// row (`score::local_loss`, `design/wifi-loss.md`): read from
    /// the store once, at the first minute written, then kept here as each
    /// row is written, so the live figure costs no read per tick. `None`
    /// until that first minute.
    loss_minutes: Option<Vec<score::LossMinute>>,
    /// The kind of interface that network was reached by, so a change can
    /// say the machine moved from the cable to Wi-Fi or back (2026-10-01).
    network_iface: Option<platform::IfaceKind>,
    /// The last usable gateway MAC read on a route, keyed by that route's
    /// gateway and interface. The neighbour cache briefly loses the gateway
    /// after a roam and during a dropout, and `network()` hashed the empty
    /// MAC as another network: a minute row written then belonged to no
    /// network the machine was on, and Reliability, which counts only this
    /// network's minutes, would not charge an outage in it
    /// (design/reliability-per-network.md). An unreadable MAC on
    /// the same route is the same router.
    gateway_mac_seen: Option<(Option<std::net::IpAddr>, String, String)>,
    /// This tick's reading of the gateway's MAC, on the route it was read
    /// for, usable or not (`read_gateway_mac`).
    gateway_mac_tick: Option<(Option<std::net::IpAddr>, String, Option<String>)>,
    /// The publication's repeated store reads (`StoreReads`).
    reads: std::cell::RefCell<StoreReads>,
    /// When `panel-open`, `reader-live`, `reader-recent` and `reader-apps`
    /// were last looked at, and whether each was fresh then (`marked`).
    panel_checked: [(f64, bool); 4],
    /// What counts as "carrying traffic" on this line right now, in bytes
    /// per second: `load::busy_floor_bps` of the capacity the content
    /// checks have measured on this network.
    ///
    /// Cached rather than recomputed per tick, because it comes from a
    /// store query and the answer changes about once an hour. Refreshed
    /// when a content check lands and when the network changes, which are
    /// the only two moments it can move.
    busy_floor_bps: f64,
    /// When this machine last carried traffic above `busy_floor_bps`.
    last_busy: f64,
    /// The last minute's Wi-Fi station counters, for the next minute's
    /// retry window.
    last_station: Option<hopsense_core::wifi::StationInfo>,
    /// When `last_station` was read, for `live.json`'s `station`.
    last_station_at: f64,
    /// The last flushed minute's internet leg and when it was flushed: what
    /// the sink scores that minute's lag from, so the agent's index is built
    /// from it too, and what the panel shows that lag's make-up from.
    minute_internet: Option<(f64, Stats)>,
    /// The same minute's legs at p95, `[near, ISP, far]`, from its row as
    /// the per-app verdicts read it (`MinuteRow::far_leg`, the edge split
    /// of the row's figures), stamped as `minute_internet` is: the tails
    /// the tray chooses the hop by while that minute is the one the delay
    /// is scored from, so the gate and the split read one window.
    minute_tails: Option<(f64, [Option<f64>; 3])>,
    /// When the interface counters were first read: before any busy
    /// moment, this machine has been quiet since then as far as we know.
    counting_since: Option<f64>,
    /// This agent's first tick.
    started_at: Option<f64>,
    pub(crate) update: Option<UpdateNotice>,
    /// The last refusals `note_update_refusals` logged, so the same ones
    /// are not logged again with every upload.
    update_refused: String,
    /// The version last logged as available, for the same reason.
    update_offer_said: String,
    /// The `checked_ts` of the notice as the store holds it
    /// (`UPDATE_NOTICE_SAVE_EVERY_S`).
    update_saved_ts: i64,
    /// The upload-health meta rows as this run last stored them
    /// (`meta_keep`): a healthy upload a minute rewrote four of them with
    /// the value they already held.
    meta_kept: HashMap<&'static str, String>,
    last_version_check: f64,
    /// The sink's last word on installing (`autoupdate`), from the newest
    /// ingest response. In memory: a restart asks again within a minute.
    install: Option<hopsense_core::wire::InstallDirective>,
    /// What `autoupdate::decide` remembers between ticks and restarts.
    auto_update: crate::autoupdate::State,
    /// When `maybe_update` last decided.
    last_update_decision: f64,
    /// This install's seed and the six-hourly check's offset it gives,
    /// made on first need by an agent with no account
    /// (`autoupdate::seed`): it has no device id to spread by.
    update_seed: Option<(String, i64)>,
    pub(crate) shared: Arc<Shared>,
    pub(crate) paused: bool,

    /// Measuring through a VPN (`design/vpn.md`), or `None`.
    pub(crate) vpn: Option<VpnWatch>,
    /// A change of tunnel (its interface, or none; whether the router's own
    /// route went into it; and whether the router is then probed pinned to
    /// the physical link) seen on one reading, waiting for the next.
    vpn_pending: Option<(Option<String>, bool, bool)>,
    /// The follower's reading last compared.
    vpn_seen_seq: u64,
    /// The tunnel as it was when its interval last closed, and when: a
    /// minute row whose window that moment falls in was partly carried by
    /// it (`Daemon::minute_vpn`). Dropped at a seam, with the samples it
    /// was about.
    vpn_last_seen: Option<(f64, hopsense_core::wire::Vpn)>,
    /// The router's own address routes through the tunnel (a Tailscale exit
    /// node without LAN access): pinging it would measure the tunnel, so
    /// there is no router probe and the local leg is unknown, unless
    /// `router_pinned`.
    pub(crate) gateway_tunnelled: bool,
    /// The condition for pinning the router's echoes to the physical link
    /// holds: its address routes into a tunnel and every scored internet
    /// instrument leaves by that link through the router
    /// (`vpn::router_reached_directly`), so a pinned echo measures the hop
    /// the internet takes. A tunnel routing the LAN itself: a tailnet peer
    /// advertising the subnet the machine stands on, or a work VPN pushing
    /// an overlapping range (2026-10-11). Never while any internet
    /// instrument goes through a tunnel. Whether this machine could pin is
    /// `local_probe`: a refused pin (Windows, strict reverse-path filtering)
    /// leaves this true and no router probe.
    pub(crate) router_pinned: bool,
    /// An edge instrument's route leaves through the tunnel: the ISP's edge
    /// is then reached through someone else's network, and its figures are
    /// withheld from the minute and the live view.
    pub(crate) edge_tunnelled: bool,
    /// Whether the content check's host routes through the tunnel; `None`
    /// before a reading.
    content_tunnelled: Option<bool>,
    /// The content check's host address, resolved at each rebuild so its
    /// route can be read.
    content_addr: Option<std::net::IpAddr>,
    /// On a phone hotspot, or `None`.
    pub(crate) tether: Option<TetherWatch>,
    /// Name lookups failing while both legs answer (`dns-failing`).
    pub(crate) lookups: FailWatch,
    /// The open `dns-failing` event, if any.
    lookups_event: Option<i64>,
    /// The networks (by fingerprint) where the `dns` instrument has
    /// answered during this run: only there can its failures mean names
    /// stopped resolving rather than a zone this network never answers.
    lookups_armed: HashSet<String>,
    /// While `dns-failing` is open, the check asking which DNS server fails
    /// (`probe::dns_check`, 2026-11-04): the one in flight, when the last
    /// one started, and what the newest settled.
    lookup_check: Option<crate::deps::LookupCheckTicket>,
    lookup_checked_at: Option<f64>,
    pub(crate) lookup_cause: Option<dns_check::Finding>,
    /// A sign-in page answering for the internet (`crate::captive`,
    /// `design/sign-in-pages.md`).
    pub(crate) captive: crate::captive::CaptiveWatch,
    /// The open `captive` event, if any.
    captive_event: Option<i64>,
    /// Whether this run saw the default route go and has not seen it back:
    /// set on the tick the route is lost, never by a run that started
    /// without one, whose link nobody saw.
    route_lost: bool,
    /// Since when the route has been watched gone, from the tick it went or
    /// from the first pass after a seam closed the interval.
    no_route_since: Option<f64>,
    /// The open `no-route` event and when it began, if any.
    no_route_event: Option<(i64, i64)>,
    /// Part of the internet not answering while the rest does
    /// (`part-unreachable`, `hopsense_core::partial`).
    pub(crate) part: PartWatch,
    /// The open `part-unreachable` event and when it began, if any.
    part_event: Option<(i64, i64)>,
    /// When the destinations were last looked at for it.
    part_looked_at: Option<f64>,
}

/// The content check's schedule, port of the fields `maybe_content_test`
/// keeps on the reference's daemon.
#[derive(Default)]
pub struct ContentState {
    pub last_test: f64,
    pub boost_at: Option<f64>,
    pub waiting_since: Option<f64>,
    pub retry_used: bool,
    /// The network whose low reading the next check confirms
    /// (`CONTENT_CONFIRM_S`): that check confirms and asks for no other.
    pub confirming: Option<String>,
    /// A check in flight, and the network fingerprint it started on.
    running: Option<(ContentTicket, Option<String>)>,
    pub last_result: Option<ContentResult>,
    /// The latency around the last check: the idle median from before it
    /// started and the loaded median from while it ran. Measured already
    /// for the record; kept here so a person can see it, because the pair
    /// is what a slow evening actually looks like and neither figure means
    /// much alone.
    /// Keyed by the network the check ran on, so the pair is only ever
    /// shown on that network: it used to follow the machine to the next
    /// network indefinitely (2026-09-23).
    pub last_pings: Option<(String, hopsense_core::content::WindowPings)>,
    pub skipped_metered: bool,
    /// The platform's last answer to "metered?" for a due check: when it
    /// was asked, the route it was about and what it said
    /// (`CONTENT_METERED_REUSE_S`).
    metered_asked: Option<(f64, Route, Option<bool>)>,
    /// Since when a due check has been waiting for this machine to go quiet.
    pub busy_since: Option<f64>,
    /// This machine's traffic without a break, across the waits above and
    /// their giving up: what keeps the own-traffic rule's line through a
    /// transfer that outlasts it (`own_traffic::line_of`).
    pub busy_stretch: crate::own_traffic::BusyStretch,
    /// The machine as the running check found it: `quiet_s`, `awake_s`,
    /// `asked`, for its record.
    running_context: Option<(Option<u32>, Option<u32>, bool)>,
    /// The last minute row's `metered`: what the tray says about checks
    /// being paused. Read from the minute rather than asked again, because
    /// the snapshot is published every two seconds and the platform's
    /// answer is a helper program on Linux.
    pub metered_minute: bool,
    /// The tunnel interface the running check started through, if any.
    running_vpn: Option<String>,
    /// The Wi-Fi band the running check started on (the link's
    /// `band_mhz`), for its record.
    running_band: Option<u32>,
    /// When the running check began.
    running_since: Option<f64>,
    /// When the last checks moved bytes, each from its start to the end of
    /// the traffic window after it (`MinuteInputs::own_checks`).
    own_spans: std::collections::VecDeque<(f64, f64)>,
    /// A check the panel asked for, not yet finished: when it was asked.
    pub asked: Option<f64>,
    /// What became of the last check the panel asked for.
    pub outcome: Option<crate::live::CheckOutcome>,
}

impl ContentState {
    /// A content check is in flight: no update may start under it.
    pub fn is_running(&self) -> bool {
        self.running.is_some()
    }

    /// The check's schedule and waits across a step of the wall clock
    /// (`Daemon::carry_across_step`).
    fn carry_across_step(&mut self, step_s: f64) {
        carry(&mut self.last_test, step_s);
        for t in [
            &mut self.boost_at,
            &mut self.waiting_since,
            &mut self.busy_since,
            &mut self.running_since,
            &mut self.asked,
        ] {
            carry_opt(t, step_s);
        }
        if let Some((at, _, _)) = self.metered_asked.as_mut() {
            carry(at, step_s);
        }
    }
}

/// A wall-clock time the loop schedules by, carried across a step of the
/// wall clock by the step, so what was due in a minute is still due in a
/// minute. Zero (never yet) and the infinities stay what they are.
fn carry(t: &mut f64, step_s: f64) {
    if *t != 0.0 && t.is_finite() {
        *t += step_s;
    }
}

fn carry_opt(t: &mut Option<f64>, step_s: f64) {
    if let Some(t) = t.as_mut() {
        carry(t, step_s);
    }
}

/// The wall-clock fields of the loop's state that a step of the wall clock
/// does not carry (`Daemon::carry_across_step`), each with its reason, as
/// `(struct, field, why)`. A test reads every `f64` field of these structs
/// and fails on one in neither place.
#[cfg(test)]
pub(crate) const NOT_CARRIED: &[(&str, &str, &str)] = &[
    ("Daemon", "awake", "the awake clock, which no step moves"),
    (
        "Daemon",
        "local_watched",
        "cleared at every seam (`lose_sight`)",
    ),
    (
        "Daemon",
        "wan_watched",
        "cleared at every seam (`lose_sight`)",
    ),
    (
        "Daemon",
        "last_local_ok_ts",
        "cleared at every seam (`lose_sight`)",
    ),
    (
        "Daemon",
        "last_wan_ok_ts",
        "cleared at every seam (`lose_sight`)",
    ),
    (
        "Daemon",
        "desktop_outage",
        "cleared at every seam (`lose_sight`)",
    ),
    (
        "Daemon",
        "awake_since",
        "set to the new clock at every hole (`lose_sight_across_hole`)",
    ),
    (
        "Daemon",
        "wan_router_return",
        "cleared at every seam (`lose_sight`)",
    ),
    (
        "Daemon",
        "no_route_since",
        "cleared at every hole (`close_intervals`) and set again on the next pass's clock",
    ),
    (
        "Daemon",
        "part_looked_at",
        "looked at again when the clock is behind it (`watch_part`)",
    ),
    (
        "Daemon",
        "panel_checked",
        "read again when the clock is behind it (`marked`)",
    ),
    ("Daemon", "rates", "rates, not times"),
    ("Daemon", "packet_rates", "rates, not times"),
    ("Daemon", "own_rates", "rates, not times"),
    ("Daemon", "busy_floor_bps", "a rate, not a time"),
    ("Daemon", "upload_backoff", "a length of time, not a time"),
    (
        "Daemon",
        "counter_samples",
        "cleared at every step and gap (`watch_seams`)",
    ),
    (
        "Daemon",
        "vpn_last_seen",
        "a measured moment, dropped at every seam with the samples it was about (`lose_sight_across_hole`)",
    ),
    (
        "Daemon",
        "vpn_spans",
        "measured spans, stamped on the clock they were measured on like the store's rows",
    ),
    (
        "Daemon",
        "sig_readings",
        "measured readings, stamped on the clock they were read on like the store's rows",
    ),
    (
        "Daemon",
        "upload_failing_since",
        "when the failures began, kept in the store and shown as a time",
    ),
    (
        "ContentState",
        "own_spans",
        "measured spans, stamped on the clock they were measured on like the store's rows",
    ),
];

/// The probes measuring through a tunnel: what the routes showed, when the
/// `vpn` interval began, and its event while it is open. `event_id` is
/// `None` after a seam closed the interval at the last watched moment; the
/// next reading that still shows the tunnel opens a new one.
#[derive(Clone, Debug)]
pub(crate) struct VpnWatch {
    pub sighting: vpn::Sighting,
    pub since: f64,
    pub event_id: Option<i64>,
}

/// The run is on a phone hotspot: the `tether` interval, the same shape.
#[derive(Clone, Debug)]
pub(crate) struct TetherWatch {
    pub label: String,
    pub event_id: Option<i64>,
}

/// The event kind for name lookups failing while both legs answer.
pub const LOOKUPS_KIND: &str = "dns-failing";
/// The event kind for part of the internet not answering while the rest
/// does (`Daemon::watch_part`).
pub const PART_KIND: &str = "part-unreachable";
/// How often the destinations are looked at for it: the rule's figures
/// are a minute long, and a second is within any of them.
const PART_EVERY_S: f64 = 1.0;
/// How much of the lookup instrument's series one pass reads: several
/// intervals, so no sample between two passes is ever missed.
const LOOKUPS_WINDOW_S: f64 = 60.0;
/// The event kind for a sign-in page answering for the internet.
pub const CAPTIVE_KIND: &str = "captive";
/// The event kind for the default route gone off Wi-Fi: a cable pulled, a
/// dock or a switch unplugged (`Daemon::watch_no_route`).
pub const NO_ROUTE_KIND: &str = "no-route";
/// The `no-route` event's detail: the tray's "No network", and what it was.
pub const NO_ROUTE_DETAIL: &str = "No network \u{b7} this computer had no connection to a router";
/// How recently an instrument must have heard the internet for "something
/// is answering our probes" (the reference's `_any_instrument_alive(6.0)`).
const CAPTIVE_ANSWERING_WINDOW_S: f64 = 6.0;

/// Whether the line behind an unchanged network is a different one: the
/// same fingerprint, a different public address. The fingerprint is local
/// only — gateway address, gateway MAC, interface — so this is the agent's
/// single signal that the link behind the router was replaced. A first
/// sighting is not a change, and a different network is the network
/// change's business, not this one.
fn line_changed(
    previous: Option<&(String, hopsense_core::wire::PublicAddr)>,
    fingerprint: &str,
    addr: &hopsense_core::wire::PublicAddr,
) -> bool {
    previous.is_some_and(|(seen_on, seen)| seen_on == fingerprint && seen.ip != addr.ip)
}

/// The route-target key of the content check's host (`content::
/// FIRST_REQUEST_HOST`, which is also the trace's host).
const CONTENT_TARGET: &str = "content";
/// Route-target keys of edge instruments carry this prefix, so they can
/// never be mistaken for an internet instrument's key.
const EDGE_TARGET_PREFIX: &str = "edge:";

/// Who asked for a leave, so the answer goes back to them.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum LeaveOrigin {
    /// The tray's item, after its own confirmation.
    Tray,
    /// A request file: the CLI or the panel.
    File(hopsense_core::leave::Request),
    /// Nobody here: the sink removed this computer (`410 device_removed`,
    /// 2026-10-09), and the leave is how the agent lets go of it.
    Sink,
}

impl LeaveOrigin {
    fn id(&self) -> &str {
        match self {
            LeaveOrigin::Tray | LeaveOrigin::Sink => "",
            LeaveOrigin::File(r) => &r.id,
        }
    }
}

/// Why the newest check had no figure, its record's `failure`, while it ran
/// within the window Speed counts checks from (`score::SPEED_FRESH_S`):
/// the panel's rule (`speed_failure` in the panel's view), so the tray and
/// the panel say the same thing about the same check. A check that passed
/// since is the newest, and says nothing.
fn speed_failure(last: Option<&ContentResult>, now: f64) -> Option<String> {
    let r = last.filter(|r| !r.ok)?;
    if now - r.started > score::SPEED_FRESH_S {
        return None;
    }
    r.failure.clone()
}

/// The removal a previous run kept ([`META_REMOVED`]), for a computer that
/// is still unenrolled. One that has been enrolled since, while no loop
/// ran to see it, has nothing to explain any more, and the key goes.
fn load_removal(store: &Store, enrolled: bool) -> Option<hopsense_core::leave::Removal> {
    let kept = store.meta_get(META_REMOVED).ok().flatten()?;
    if enrolled {
        let _ = store.meta_delete(META_REMOVED);
        return None;
    }
    serde_json::from_str(&kept).ok()
}

/// An enrolment the panel asked for, answered on a later tick.
struct InflightConnect {
    ticket: crate::deps::EnrolTicket,
    id: String,
    started: f64,
}

impl InflightConnect {
    /// Across a step of the wall clock (`Daemon::carry_across_step`).
    fn carry_across_step(&mut self, step_s: f64) {
        carry(&mut self.started, step_s);
    }
}

/// A sign-in to connect (2026-10-24): the secret lives here and nowhere
/// else, and the loop asks the home service with it every few seconds.
struct InflightSignIn {
    /// The request that started it, which every answer names.
    id: String,
    service: String,
    host: String,
    secret: String,
    started: f64,
    next_ask: f64,
    /// A question out, and when it was asked.
    ticket: Option<(crate::deps::PairTicket, f64)>,
    cancel_checked_at: f64,
    /// A failed question was logged already; the rest are not.
    troubled: bool,
}

impl InflightSignIn {
    /// Across a step of the wall clock (`Daemon::carry_across_step`).
    fn carry_across_step(&mut self, step_s: f64) {
        carry(&mut self.started, step_s);
        carry(&mut self.next_ask, step_s);
        carry(&mut self.cancel_checked_at, step_s);
        if let Some((_, asked)) = self.ticket.as_mut() {
            carry(asked, step_s);
        }
    }
}

/// A leave the loop is telling the sink about, without waiting.
struct InflightLeave {
    ticket: crate::deps::LeaveTicket,
    origin: LeaveOrigin,
    started: f64,
}

impl InflightLeave {
    /// Across a step of the wall clock (`Daemon::carry_across_step`).
    fn carry_across_step(&mut self, step_s: f64) {
        carry(&mut self.started, step_s);
    }
}

/// An upload the loop is waiting to hear about, without waiting.
struct InflightUpload {
    ticket: UploadTicket,
    /// The queue ids the batch carried, acked only on success.
    ids: Vec<i64>,
    started: f64,
    /// Sent to the address the sink named instead of the stored one: the
    /// attempt to move there.
    moving_to: Option<String>,
    /// The token of a new dashboard link whose hash the batch carried.
    dashboard_token: Option<String>,
}

impl InflightUpload {
    /// Across a step of the wall clock (`Daemon::carry_across_step`).
    fn carry_across_step(&mut self, step_s: f64) {
        carry(&mut self.started, step_s);
    }
}

fn new_series() -> SharedSeries {
    Arc::new(Mutex::new(Series::default()))
}

fn since(series: &SharedSeries, seconds: f64, now: f64) -> Vec<Sample> {
    series
        .lock()
        .map(|s| s.since(seconds, now))
        .unwrap_or_default()
}

/// Samples stamped strictly inside the half-open wall-clock span `[start, end)`.
/// Used by [`Daemon::flush_minute`] so a row stamped `T` holds samples from
/// `[T, T + 60)` without dropping early samples when a tick lands slightly past
/// `T + 60` or pulling in samples already stamped for the next minute
/// (DIAGR-3, 2026-12-05).
fn in_window(series: &SharedSeries, start: f64, end: f64) -> Vec<Sample> {
    series
        .lock()
        .map(|s| {
            s.iter()
                .filter(|x| x.t >= start && x.t < end)
                .copied()
                .collect()
        })
        .unwrap_or_default()
}

/// Wall-clock minute index `floor(t / 60)` (exact integer division for positive
/// and negative epochs).
fn minute_bucket(t: f64) -> i64 {
    (t.floor() as i64).div_euclid(60)
}

/// Anchor `last_minute_flush` at start or after a seam, absence, or pause so
/// the first row flushed is the first whole wall-clock minute (`[B, B + 60)`):
/// returns `(bucket_floor_s, skip_partial_minute)`. When `now` is strictly
/// inside `[B, B + 60)`, the partial minute is discarded at `B + 60` (draining
/// `traffic` so the first whole minute starts at zero) and the first row
/// flushed is `B + 60` at `B + 120` (DIAGR-3, 2026-12-05).
fn arm_minute_flush(now: f64) -> (f64, bool) {
    let b = (minute_bucket(now) * 60) as f64;
    (b, now > b)
}

fn sort_samples_by_time(out: &mut [Sample]) {
    out.sort_by(|a, b| a.t.total_cmp(&b.t));
}

/// A minute row's legs at p95, `[near, ISP, far]`, as the per-app verdicts
/// read them (`reportfile::minute_figures`): with an answering edge the ISP
/// and the leg beyond it split from the row's figures; an edge with no median
/// (e.g. all probes lost) falls back to the two-hop far leg (DIAGS-5,
/// 2026-12-05).
fn minute_tails(row: &MinuteRow) -> [Option<f64>; 3] {
    if let Some(edge) = row.edge.as_ref().filter(|e| e.p50.is_some()) {
        let e = score::edge_legs(&row.internet, edge, &row.local);
        if e.isp.p95.is_some() && e.beyond.p95.is_some() {
            return [row.local.p95, e.isp.p95, e.beyond.p95];
        }
    }
    [row.local.p95, None, row.far_leg().p95]
}

impl Daemon {
    /// The production daemon: real clock, real platform, real probes, and
    /// the HTTPS sink if this device is enrolled; `shared` is the tray's
    /// window on it.
    pub fn new_with_shared(
        cfg: AgentConfig,
        state_dir: &Path,
        running: Arc<AtomicBool>,
        shared: Arc<Shared>,
    ) -> Result<Daemon, String> {
        let identity = Identity::load_or_create(state_dir).map_err(|e| e.to_string())?;
        let sink: Option<Arc<dyn crate::deps::Sink>> =
            match (&identity.sink_url, &identity.device_id) {
                (Some(url), Some(_)) => Some(Arc::new(HttpSink(Client::new(
                    url,
                    AGENT_VERSION,
                    platform::os_name(),
                    platform::arch(),
                )))),
                _ => None,
            };
        let user_agent = format!(
            "hopsense-agent/{AGENT_VERSION} ({}; {})",
            platform::os_name(),
            platform::arch()
        );
        let deps = Deps {
            clock: Rc::new(RealClock),
            net: Rc::new(RealNet),
            prober: Rc::new(RealProber),
            sink,
            content: Rc::new(ThreadedContent {
                transfer: Arc::new(content::HttpTransfer::new(&user_agent)),
            }),
            capacity: Rc::new(ThreadedCapacity),
            trace: Rc::new(ThreadedTrace),
            server_mode: crate::modules::server_mode(),
            upload: Rc::new(ThreadedUpload),
            feed: crate::deps::HttpFeed::for_brand(&crate::config::brand())
                .map(|f| Arc::new(f) as Arc<dyn crate::deps::UpdateFeed>),
            notifier: Rc::new(crate::desktop::SystemNotifier),
            sink_for: Rc::new(|url: &str| -> Arc<dyn crate::deps::Sink> {
                Arc::new(HttpSink(Client::new(
                    url,
                    AGENT_VERSION,
                    platform::os_name(),
                    platform::arch(),
                )))
            }),
        };
        Daemon::with_deps(cfg, state_dir, running, deps, shared)
    }

    /// The production daemon with a default (unshared) control block.
    pub fn new(
        cfg: AgentConfig,
        state_dir: &Path,
        running: Arc<AtomicBool>,
    ) -> Result<Daemon, String> {
        Daemon::new_with_shared(cfg, state_dir, running, Shared::new())
    }

    pub fn with_deps(
        cfg: AgentConfig,
        state_dir: &Path,
        running: Arc<AtomicBool>,
        deps: Deps,
        shared: Arc<Shared>,
    ) -> Result<Daemon, String> {
        let store = Store::open(&state_dir.join("history.db")).map_err(|e| e.to_string())?;
        let identity = Identity::load_or_create(state_dir).map_err(|e| e.to_string())?;
        let live_dir = Self::live_dir_for(state_dir);
        let probe_config = store
            .meta_get(META_PROBE_CONFIG)
            .ok()
            .flatten()
            .and_then(|j| serde_json::from_str::<ProbeConfig>(&j).ok())
            .filter(|c| c.validate().is_ok())
            .unwrap_or_else(|| unenrolled_probe_config(&cfg));
        // Stored limits are checked again on the way in: an agent that
        // stored them before the bounds existed may hold any (S13).
        let upload_limits: UploadLimits = store
            .meta_get(META_UPLOAD_LIMITS)
            .ok()
            .flatten()
            .and_then(|j| serde_json::from_str::<UploadLimits>(&j).ok())
            .filter(|l| l.validate().is_ok())
            .unwrap_or_default();
        let bench = Bench::new(&pool_of(&probe_config));
        let internet = probe_config.internet.iter().map(Instrument::new).collect();
        let edge = probe_config.edge.iter().map(Instrument::new).collect();
        // What the last run left behind: when it was last alive, and
        // whether it managed to say why it went. Either may be missing —
        // a first run has neither, a power cut has only the first — and
        // the watch is built from what there is.
        let last_alive = store
            .meta_get(META_LAST_ALIVE)
            .ok()
            .flatten()
            .and_then(|v| v.parse::<f64>().ok());
        // An interval a previous run left open ends where that run was last
        // alive, not a second after it began; the rest keep their rule.
        if let Err(e) = store.close_orphan_intervals(
            &["vpn", "tether", LOOKUPS_KIND, NO_ROUTE_KIND, PART_KIND],
            last_alive.map(|t| t as i64),
        ) {
            log::warn!("store: close_orphan_intervals: {e}");
        }
        let closed = store.close_orphans().unwrap_or(0);
        if closed > 0 {
            log::info!("closed {closed} event(s) a previous run left open");
        }
        // A notice an older agent stored is held to the launch policy as
        // if it had just arrived.
        let update_origin = crate::autoupdate::origin_for(
            identity.enrolled(),
            identity.sink_url.as_deref(),
            deps.feed.as_ref().map(|f| f.origin()),
        )
        .map(str::to_string);
        let update = UpdateNotice::load(&store).map(|n| {
            let (n, refused) = n.vetted(update_origin.as_deref(), None);
            for why in refused {
                log::warn!("stored version notice: {why}");
            }
            n
        });
        let upload_failures: u32 = store
            .meta_get(META_UPLOAD_FAILURES)
            .ok()
            .flatten()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        let upload_failing_since: Option<f64> = store
            .meta_get(META_UPLOAD_FAILING_SINCE)
            .ok()
            .flatten()
            .and_then(|v| v.parse().ok());
        let upload_dropped: u64 = store
            .meta_get(META_UPLOAD_DROPPED)
            .ok()
            .flatten()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        let last_content = store
            .meta_get(META_LAST_CONTENT)
            .ok()
            .flatten()
            .and_then(|v| v.parse::<f64>().ok())
            .unwrap_or(0.0);
        let last_module_run = store
            .meta_get(crate::modules::runner::META_LAST_RUN)
            .ok()
            .flatten()
            .and_then(|v| v.parse::<f64>().ok())
            .filter(|t| t.is_finite())
            .unwrap_or(0.0);
        let server_mode = deps.server_mode;
        let away = AwayWatch::new(last_alive, crate::gasp::read_departure(state_dir));
        let upload_from = if identity.enrolled() {
            store
                .meta_get(META_UPLOAD_FROM)
                .ok()
                .flatten()
                .and_then(|v| v.parse::<i64>().ok())
        } else {
            None
        };
        let too_old = store
            .meta_get(META_INCOMPATIBLE_VERSION)
            .ok()
            .flatten()
            .as_deref()
            == Some(AGENT_VERSION);
        let probe_config_confirmed_for = store.meta_get(META_PROBE_CONFIG_AGENT).ok().flatten();
        let auto_update_state = crate::autoupdate::State::load(&store);
        let notice_settings = crate::notices::NoticeSettings::load(&store);
        let tray_display = crate::tray::display::TrayDisplay::load(&store);
        let settings = crate::settings::LocalSettings::load(&store);
        let settings_seen = (f64::NEG_INFINITY, store.data_version().ok());
        let blocks = crate::blocked_notice::BlockWatch::load(&store);
        let removed = load_removal(&store, identity.enrolled());
        let same_network = store
            .meta_get(META_SAME_NETWORK)
            .ok()
            .flatten()
            .map(|stored| crate::samenetwork::Aliases::parse(&stored))
            .unwrap_or_default();
        Ok(Daemon {
            yield_gate: None,
            removed,
            probe_config_confirmed_for,
            network_fp: None,
            network_route: None,
            mac_hold: None,
            same_network,
            loss_minutes: None,
            network_iface: None,
            gateway_mac_seen: None,
            gateway_mac_tick: None,
            reads: Default::default(),
            panel_checked: [(f64::NEG_INFINITY, false); 4],
            // Until a content check has run there is no capacity to scale
            // by, and the fixed floor is the honest fallback.
            busy_floor_bps: load::BUSY_FLOOR_BPS,
            last_busy: f64::NEG_INFINITY,
            last_station: None,
            last_station_at: f64::NEG_INFINITY,
            minute_internet: None,
            minute_tails: None,
            counting_since: None,
            started_at: None,
            cfg,
            state_dir: state_dir.to_path_buf(),
            live_dir,
            live_files_moved: false,
            deps,
            store,
            identity,
            probe_config,
            vetted: VettedTargets::default(),
            upload_batch_lines: upload_limits.max_lines,
            upload_limits,
            identity_checked_at: f64::NEG_INFINITY,
            upload_dropped,
            upload_from,
            leave_inflight: None,
            leave_checked_at: f64::NEG_INFINITY,
            connect_inflight: None,
            connect_checked_at: f64::NEG_INFINITY,
            sign_in_inflight: None,
            home_services: crate::config::brand().home_services(),
            running,
            loaded: Arc::new(AtomicBool::new(false)),
            route: None,
            local: new_series(),
            local_probe: None,
            pair: new_series(),
            pair_silent: new_series(),
            pair_probe: None,
            internet,
            edge,
            bench,
            counter_samples: Vec::new(),
            traffic: hopsense_core::traffic::TrafficAccumulator::default(),
            recent_traffic: hopsense_core::traffic::BucketTraffic::default(),
            rates: (None, None),
            packet_rates: (None, None),
            own_window: Default::default(),
            own_rates: None,
            own: None,
            watch_local: LegWatch::new(),
            watch_wan: LegWatch::new(),
            local_events: LegArbiter::new(LOCAL),
            wan_events: LegArbiter::new(WAN),
            pending_local_disruptions: Vec::new(),
            pending_wan_disruptions: Vec::new(),
            last_local_ok_ts: None,
            last_wan_ok_ts: None,
            seams: SeamWatch::new(),
            awake: 0.0,
            local_watched: None,
            wan_watched: None,
            local_unwatched: false,
            wan_unwatched: false,
            wan_lost_to_router: false,
            updated: None,
            updating: None,
            asked_check: None,
            terminal_ask: None,
            update_ask_checked_at: f64::NEG_INFINITY,
            recovery_swept: false,
            desktop_outage: None,
            last_outage_notice: f64::NEG_INFINITY,
            notice_settings,
            tray_display,
            settings,
            settings_seen,
            minute_index: None,
            nexthop_reader_at: None,
            tray_hidden: false,
            quality: crate::notices::QualityWatch::default(),
            blocks,
            awake_since: None,
            wan_router_return: None,
            route_present: false,
            refusals_lost: false,
            #[cfg(test)]
            legacy_seams: false,
            away,
            departures: crate::gasp::slot(),
            gasp: None,
            power: None,
            notifications: Vec::new(),
            last_minute_flush: 0.0,
            skip_partial_minute: false,
            last_bench_eval: 0.0,
            last_prune: 0.0,
            last_live: 0.0,
            last_live_file: 0.0,
            last_live_key: None,
            last_recent: 0.0,
            vpn_spans: std::collections::VecDeque::new(),
            last_upload_try: 0.0,
            upload_backoff: UPLOAD_BACKOFF_MIN_S,
            upload_not_before: 0.0,
            upload_inflight: None,
            sink_move: None,
            version_inflight: None,
            last_upload_error: None,
            upload_failures,
            upload_failing_since,
            revoked: false,
            too_old,
            link_watch: LinkWatch::new(),
            ap_inventory: hopsense_core::wifinames::ApInventory::in_state_dir(state_dir),
            sig_readings: std::collections::VecDeque::new(),
            content: ContentState {
                last_test: last_content,
                ..ContentState::default()
            },
            server_mode,
            modules: crate::modules::runner::State {
                last_run: last_module_run,
                running: None,
                onces: Default::default(),
                trace: Default::default(),
                switch: Default::default(),
                kicks: Default::default(),
                peak: Default::default(),
                apps: Default::default(),
            },
            public: None,
            sink_now_on: None,
            update_saved_ts: update.as_ref().map_or(0, |u| u.checked_ts),
            update,
            update_refused: String::new(),
            update_offer_said: String::new(),
            meta_kept: HashMap::new(),
            last_version_check: 0.0,
            install: None,
            auto_update: auto_update_state,
            last_update_decision: 0.0,
            update_seed: None,
            shared,
            paused: false,
            vpn: None,
            vpn_pending: None,
            vpn_seen_seq: 0,
            vpn_last_seen: None,
            gateway_tunnelled: false,
            router_pinned: false,
            edge_tunnelled: false,
            content_tunnelled: None,
            content_addr: None,
            tether: None,
            lookups: FailWatch::new(),
            lookups_event: None,
            lookups_armed: HashSet::new(),
            lookup_check: None,
            lookup_checked_at: None,
            lookup_cause: None,
            captive: crate::captive::CaptiveWatch::new(),
            captive_event: None,
            route_lost: false,
            no_route_since: None,
            no_route_event: None,
            part: PartWatch::new(),
            part_event: None,
            part_looked_at: None,
        })
    }

    // ------------------------------------------------------------- probes

    /// Resolve and vet every target of `cfg` through the platform resolver,
    /// and refuse one this machine reaches directly on its own network
    /// (security review S12): the routing table answers that, and it is
    /// asked again at every rebuild, which a change of network makes. What
    /// the probes start from.
    fn vet(&self, cfg: &ProbeConfig) -> Result<VettedTargets, String> {
        let net = self.deps.net.clone();
        let lan = self.deps.net.clone();
        cfg.vet_on(&move |host: &str| net.resolve(host), &move |ip| {
            lan.on_link(ip)
        })
    }

    /// [`Daemon::vet`] without the routing table: whether a config the sink
    /// sends is acceptable at all. A target on this machine's own network
    /// says where the machine is now, not what is wrong with the config: the
    /// config is applied, and that one instrument is left out at each
    /// rebuild for as long as it is (`start_probes_on`).
    fn vet_config(&self, cfg: &ProbeConfig) -> Result<VettedTargets, String> {
        let net = self.deps.net.clone();
        cfg.vet(&move |host: &str| net.resolve(host))
    }

    /// Start one instrument at the address it was vetted to. No address
    /// (it failed vetting at this rebuild) means no probe: the leg reads
    /// short rather than the machine probing somewhere it must not.
    fn start_instrument(&self, inst: &mut Instrument, seated: bool) {
        let interval = self.probe_config.probe_interval_ms as f64 / 1000.0;
        let base = match inst.cfg.kind {
            Kind::Icmp => interval,
            Kind::Tcp | Kind::Quic => TCP_PROBE_INTERVAL_S,
            Kind::Dns => hopsense_core::probe::dns::DNS_PROBE_INTERVAL_S,
            Kind::Http => hopsense_core::probe::http::HTTP_PROBE_INTERVAL_S,
            Kind::DnsCommon => hopsense_core::probe::dns_common::DNS_COMMON_INTERVAL_S,
        };
        // An observed instrument has no seat to lose: it always runs at
        // full cadence, or its minute would be a tenth of a comparison.
        let rate = if seated || inst.cfg.observed {
            base
        } else {
            base * STANDBY_FACTOR
        };
        // A zone is looked up afresh on every sample and has no address to
        // vet or connect to; a common-name instrument's targets are the
        // system's resolvers, read on the device.
        if inst.cfg.kind.unaddressed() {
            let spawned = match inst.cfg.kind {
                Kind::Dns => self.deps.prober.spawn_dns(
                    &inst.cfg.key,
                    &inst.cfg.target,
                    inst.series.clone(),
                    self.loaded.clone(),
                    inst.trail.get_or_insert_with(dns_server::new_trail).clone(),
                ),
                _ => self.deps.prober.spawn_dns_common(
                    &inst.cfg.key,
                    inst.series.clone(),
                    self.loaded.clone(),
                    inst.trail.get_or_insert_with(dns_server::new_trail).clone(),
                ),
            };
            inst.probe = match spawned {
                Ok(h) => Some(h),
                Err(e) => {
                    log::error!("instrument {}: {e}", inst.cfg.key);
                    None
                }
            };
            return;
        }
        let Some(ip) = self.vetted.address(&inst.cfg.key) else {
            log::warn!(
                "instrument {}: not started (no vetted address for {})",
                inst.cfg.key,
                inst.cfg.target
            );
            inst.probe = None;
            return;
        };
        let handle = match inst.cfg.kind {
            // The handshake goes to the vetted address, not to the name
            // again: what was checked is what is used.
            Kind::Tcp => Some(self.deps.prober.spawn_tcp(
                &inst.cfg.key,
                &ip.to_string(),
                inst.cfg.port(),
                inst.series.clone(),
                rate,
                self.loaded.clone(),
            )),
            Kind::Icmp => match self.deps.prober.spawn_icmp(
                &inst.cfg.key,
                ip,
                None,
                inst.series.clone(),
                rate,
                self.loaded.clone(),
            ) {
                Ok(h) => Some(h),
                Err(e) => {
                    log::error!("instrument {}: {e}", inst.cfg.key);
                    None
                }
            },
            Kind::Quic => match self.deps.prober.spawn_quic(
                &inst.cfg.key,
                &hopsense_core::probe::quic::Target {
                    ip,
                    port: inst.cfg.port(),
                    sni: inst.cfg.sni().to_string(),
                },
                inst.series.clone(),
                rate,
                self.loaded.clone(),
            ) {
                Ok(h) => Some(h),
                Err(e) => {
                    log::error!("instrument {}: {e}", inst.cfg.key);
                    None
                }
            },
            Kind::Http => match self.deps.prober.spawn_http(
                &inst.cfg.key,
                &hopsense_core::probe::http::Target {
                    ip,
                    port: inst.cfg.port(),
                    host: inst.cfg.target.clone(),
                    path: inst.cfg.path.clone().unwrap_or_else(|| "/".into()),
                },
                inst.series.clone(),
                inst.phases.clone().unwrap_or_default(),
                self.loaded.clone(),
            ) {
                Ok(h) => Some(h),
                Err(e) => {
                    log::error!("instrument {}: {e}", inst.cfg.key);
                    None
                }
            },
            // Started above, without an address.
            Kind::Dns | Kind::DnsCommon => None,
        };
        inst.probe = handle;
    }

    /// Port of `Daemon.start_probes`, with the targets re-vetted first:
    /// DNS answers change, so every rebuild resolves and checks again, and
    /// an instrument whose name now points somewhere forbidden is left out.
    fn start_probes(&mut self) {
        self.start_probes_on(None);
    }

    /// [`Daemon::start_probes`] on a route already read (`follow_route`), or
    /// reading it here when there is none.
    fn start_probes_on(&mut self, reading: Option<Option<Route>>) {
        self.vetted = match self.vet(&self.probe_config) {
            Ok(v) => v,
            Err(why) => {
                log::error!(
                    "probe config v{}: {why}; instruments that vet individually still run",
                    self.probe_config.version
                );
                self.vet_individually()
            }
        };
        self.route = match reading {
            Some(r) => r,
            None => match self.deps.net.default_route() {
                Ok(r) => r,
                Err(e) => {
                    log::warn!("route discovery: {e}");
                    None
                }
            },
        };
        self.route_present = self.route.as_ref().is_some_and(|r| r.gateway.is_some());
        let interval = self.probe_config.probe_interval_ms as f64 / 1000.0;
        self.local_probe = None;
        self.pair_probe = None;
        if let Some(gw) = self.route.as_ref().and_then(|r| r.gateway) {
            let pin = self
                .route
                .as_ref()
                .filter(|_| self.gateway_tunnelled && self.router_pinned)
                .map(|r| Pin {
                    iface: r.iface.clone(),
                    index: r.iface_index,
                });
            if self.gateway_tunnelled && pin.is_none() {
                log::warn!(
                    "the router's own address routes through the VPN tunnel: no router probe, the local leg is unknown"
                );
            } else if self.probe_config.gateway.icmp {
                match self.deps.prober.spawn_icmp(
                    "local",
                    gw,
                    pin.as_ref(),
                    self.local.clone(),
                    interval,
                    self.loaded.clone(),
                ) {
                    Ok(h) => {
                        if let Some(p) = &pin {
                            log::info!(
                                "the router's own address routes into a tunnel and the internet leaves directly by {0}: the router is probed on {0}",
                                p.iface
                            );
                        }
                        self.local_probe = Some(h);
                    }
                    // Never left to the route the pin was for: that is the
                    // tunnel, and its figure is not the router's.
                    Err(e) if pin.is_some() => log::warn!(
                        "the router cannot be probed pinned to its link ({e}): no router probe, the local leg is unknown"
                    ),
                    Err(e) => log::error!("gateway probe: {e}"),
                }
                self.start_pair(gw, pin.as_ref(), interval);
            }
        } else {
            log::warn!("no default route; measuring the internet pool only");
        }
        let seated: Vec<String> = self.bench.active_keys();
        let mut internet = std::mem::take(&mut self.internet);
        for inst in &mut internet {
            let is_seated = seated.contains(&inst.cfg.key);
            self.start_instrument(inst, is_seated);
        }
        self.internet = internet;
        let mut edge = std::mem::take(&mut self.edge);
        for inst in &mut edge {
            self.start_instrument(inst, true);
        }
        self.edge = edge;
        self.follow_targets();
        if let Some(r) = &self.route {
            log::info!(
                "probing: gateway {:?} via {} ({}), {} internet instrument(s), {} edge",
                r.gateway,
                r.iface,
                r.kind.as_str(),
                self.internet.len(),
                self.edge.len()
            );
        }
    }

    /// The paired probe beside the router's (`probe::pair`): against the
    /// first ICMP internet instrument with a vetted address, the anchor the
    /// pool already probes, so no new destination. None when the config has
    /// no ICMP instrument or this machine cannot open the sockets; the far
    /// leg is then subtracted, which the log says once per start.
    fn start_pair(&mut self, gw: std::net::IpAddr, pin: Option<&Pin>, interval: f64) {
        let anchor = self
            .probe_config
            .internet
            .iter()
            .filter(|i| i.kind == Kind::Icmp && !i.observed)
            .find_map(|i| self.vetted.address(&i.key));
        let Some(anchor) = anchor else {
            log::info!(
                "paired probe: no ICMP anchor in the pool; the leg past the router is subtracted"
            );
            return;
        };
        match self.deps.prober.spawn_pair(
            "pair",
            gw,
            anchor,
            pin,
            self.pair.clone(),
            self.pair_silent.clone(),
            interval,
            self.loaded.clone(),
        ) {
            Ok(h) => self.pair_probe = Some(h),
            Err(e) => log::info!("paired probe: {e}; the leg past the router is subtracted"),
        }
    }

    /// When the whole config fails vetting at a rebuild there is no
    /// previous config to fall back to, so each instrument is vetted on
    /// its own and only the clean ones run.
    fn vet_individually(&self) -> VettedTargets {
        let mut out = VettedTargets::default();
        for (inst, edge) in self
            .probe_config
            .internet
            .iter()
            .map(|i| (i, false))
            .chain(self.probe_config.edge.iter().map(|i| (i, true)))
        {
            let mut one = ProbeConfig {
                version: self.probe_config.version,
                probe_interval_ms: self.probe_config.probe_interval_ms,
                ..ProbeConfig::default()
            };
            one.edge = if edge { vec![inst.clone()] } else { vec![] };
            if !edge {
                one.internet = vec![inst.clone()];
            } else {
                // The internet placeholder is only there to satisfy
                // `validate`; vet the edge instrument alone.
                one.internet = vec![InstrumentCfg {
                    sni: None,
                    path: None,
                    observed: false,
                    key: "_placeholder".into(),
                    kind: Kind::Icmp,
                    target: "203.0.113.1".into(),
                    port: None,
                }];
            }
            match self.vet(&one) {
                Ok(v) => {
                    if let Some(a) = v.addresses.get(&inst.key) {
                        out.addresses.insert(inst.key.clone(), a.clone());
                    }
                }
                Err(why) => log::warn!("{why}"),
            }
        }
        out
    }

    fn stop_probes(&mut self) {
        self.local_probe = None;
        self.pair_probe = None;
        for inst in self.internet.iter_mut().chain(self.edge.iter_mut()) {
            inst.probe = None;
        }
    }

    /// Port of `Daemon._rebuild_probes`: fresh network, fresh distributions.
    /// The bench keeps its seats.
    fn rebuild_probes(&mut self) {
        self.rebuild_probes_on(None);
    }

    /// A rebuild is a seam: every series starts empty, so a run of losses,
    /// an open row or a pending alarm from before it describes probes that
    /// no longer exist. The reference's `_rebuild_probes` keeps its watches;
    /// this is a departure, recorded in `design/unwatched-time.md`.
    fn rebuild_probes_on(&mut self, reading: Option<Option<Route>>) {
        let now = self.deps.clock.now();
        self.stop_probes();
        self.lose_sight(now, now);
        self.local = new_series();
        self.pair = new_series();
        self.pair_silent = new_series();
        for inst in self.internet.iter_mut().chain(self.edge.iter_mut()) {
            inst.series = new_series();
            if let Some(p) = inst.phases.as_mut() {
                *p = PhaseSeries::new();
            }
            if let Some(t) = inst.trail.as_mut() {
                *t = dns_server::new_trail();
            }
        }
        self.counter_samples.clear();
        self.traffic.reset();
        self.recent_traffic.reset();
        self.forget_own_traffic();
        self.start_probes_on(reading);
    }

    /// Rebuild the probes on the tick a new gateway appears (the reference's
    /// 0.2.43 `follow_route`).
    ///
    /// It used to happen once a minute, at the minute flush, and until then
    /// the router leg kept pinging the previous network's gateway: every
    /// wake on a different network than the one the machine slept on logged
    /// up to a minute of "router unreachable" — ten of ten such wakes on the
    /// reference's laptop, against five to seven seconds on the same network
    /// — and switching networks while awake paid the same minute. The route
    /// is read off the loop (`Net::latest_route`), so comparing it every tick
    /// costs nothing.
    ///
    /// No route at all is not a different network, and rebuilding on it
    /// would throw away the window a user wants to see: the probes stay, and
    /// `route_present` says the route is gone.
    fn follow_route(&mut self, now: f64) {
        let Some(reading) = self.deps.net.latest_route() else {
            return;
        };
        let Some(fresh) = reading.filter(|r| r.gateway.is_some()) else {
            if self.route_present {
                log::info!("route lost: no default route");
                self.route_present = false;
                self.route_lost = true;
                self.no_route_since = Some(now);
            }
            return;
        };
        if self.route.as_ref().is_some_and(|r| r.same_network(&fresh)) {
            if !self.route_present {
                log::info!("route back on the same network");
                self.route_present = true;
            }
            return;
        }
        log::info!("route changed: {:?} via {}", fresh.gateway, fresh.iface);
        let wifi = fresh.kind == platform::IfaceKind::Wifi;
        self.rebuild_probes_on(Some(Some(fresh)));
        self.link_watch.reset(now, wifi, &self.store);
        // A fresh network gets a prompt check once the link has settled.
        self.content.boost_at = Some(now + CONTENT_AFTER_NETWORK_CHANGE_S);
        self.content.waiting_since = None;
    }

    /// Tell the route follower which destinations to read the routes of:
    /// every internet and edge instrument at its vetted address, and the
    /// content check's host. Called at every (re)build, when the addresses
    /// can change.
    fn follow_targets(&mut self) {
        let mut targets = Vec::new();
        for inst in &self.internet {
            if let Some(ip) = self.vetted.address(&inst.cfg.key) {
                targets.push((inst.cfg.key.clone(), ip));
            }
        }
        for inst in &self.edge {
            if let Some(ip) = self.vetted.address(&inst.cfg.key) {
                targets.push((format!("{EDGE_TARGET_PREFIX}{}", inst.cfg.key), ip));
            }
        }
        self.content_addr = if self.probe_config.content_check.enabled {
            self.deps
                .net
                .resolve(content::FIRST_REQUEST_HOST)
                .ok()
                .and_then(|a| a.iter().find(|ip| ip.is_ipv4()).or(a.first()).copied())
        } else {
            None
        };
        if let Some(ip) = self.content_addr {
            targets.push((CONTENT_TARGET.to_string(), ip));
        }
        self.deps.net.set_route_targets(targets);
    }

    /// Read the probes' routes (off the loop, by the route follower) and
    /// decide whether they leave through a tunnel (`vpn::sight`).
    ///
    /// A change of tunnel — one appearing, going, or another taking its
    /// place — must hold across two readings, so a route flapping while a
    /// VPN dials does not rebuild twice. It is a seam for the internet side:
    /// the probes are rebuilt (their sockets pick the new route), whatever
    /// the internet leg had open is withdrawn under its old wording, the
    /// leg's wording becomes the tunnel's or the WAN's, the address the
    /// internet saw is forgotten (it was the other side's), and a prompt
    /// content check is scheduled, as after a network change. The router
    /// probe follows the physical default route and is rebuilt on it.
    fn watch_vpn(&mut self, now: f64) {
        let Some(paths) = self.deps.net.latest_paths() else {
            return;
        };
        if paths.seq == self.vpn_seen_seq {
            return;
        }
        self.vpn_seen_seq = paths.seq;
        let physical = self.route.as_ref();
        let route_of = |key: &str, cfg_key: &str| -> Option<&Egress> {
            self.vetted
                .address(cfg_key)
                .and_then(|ip| paths.of(key, ip))
        };
        let scored: Vec<(&str, Option<&Egress>)> = self
            .internet
            .iter()
            .filter(|i| !i.cfg.observed && i.cfg.kind != Kind::Dns)
            .filter(|i| self.vetted.address(&i.cfg.key).is_some())
            .map(|i| (i.cfg.key.as_str(), route_of(&i.cfg.key, &i.cfg.key)))
            .collect();
        let sighting = vpn::sight(physical, &scored);
        let edge_tunnelled = self.edge.iter().any(|i| {
            route_of(&format!("{EDGE_TARGET_PREFIX}{}", i.cfg.key), &i.cfg.key)
                .is_some_and(|e| vpn::through_tunnel(physical, e))
        });
        let content_tunnelled = self
            .content_addr
            .and_then(|ip| paths.of(CONTENT_TARGET, ip))
            .map(|e| vpn::through_tunnel(physical, e));
        let gateway = physical.and_then(|r| r.gateway);
        let (gateway_tunnelled, router_pinned) = match &paths.gateway {
            Some((gw, Some(e))) if Some(*gw) == gateway => {
                let tunnelled = vpn::through_tunnel(physical, e);
                // Only while the internet goes direct, which its own routes
                // prove: no sighting and every route read on the link.
                let pinned = tunnelled
                    && sighting.is_none()
                    && vpn::router_reached_directly(physical, &scored);
                (tunnelled, pinned)
            }
            _ => (self.gateway_tunnelled, self.router_pinned),
        };
        self.edge_tunnelled = edge_tunnelled;
        self.content_tunnelled = content_tunnelled;

        let seen = (
            sighting.as_ref().map(|v| v.iface.clone()),
            gateway_tunnelled,
            router_pinned,
        );
        let current = (
            self.vpn.as_ref().map(|v| v.sighting.iface.clone()),
            self.gateway_tunnelled,
            self.router_pinned,
        );
        if seen != current {
            if self.vpn_pending.as_ref() != Some(&seen) {
                self.vpn_pending = Some(seen);
                return;
            }
            self.vpn_pending = None;
            self.change_tunnel(now, sighting, gateway_tunnelled, router_pinned);
            return;
        }
        self.vpn_pending = None;
        let Some(v) = self.vpn.as_mut() else {
            return;
        };
        if let Some(s) = sighting {
            let rescoped = s.scope() != v.sighting.scope();
            v.sighting = s;
            if rescoped {
                // Full became partial or back: a different claim, so the
                // interval that made the first one ends here.
                self.close_vpn_interval(now);
            }
        }
        self.open_vpn_interval(now);
    }

    /// See [`Daemon::watch_vpn`].
    fn change_tunnel(
        &mut self,
        now: f64,
        sighting: Option<vpn::Sighting>,
        gateway_tunnelled: bool,
        router_pinned: bool,
    ) {
        match (&self.vpn, &sighting) {
            (_, Some(s)) => log::info!(
                "measuring through a VPN: {} ({}), {} of {} probe route(s)",
                s.iface,
                s.tunnel.as_str(),
                s.via.len(),
                s.probed
            ),
            (Some(v), None) => {
                log::info!("no longer measuring through the VPN ({})", v.sighting.iface)
            }
            (None, None) => {}
        }
        if gateway_tunnelled != self.gateway_tunnelled {
            log::info!(
                "the router's own route {} the tunnel",
                if gateway_tunnelled {
                    "goes into"
                } else {
                    "left"
                }
            );
        }
        self.close_vpn_interval(now);
        // Withdrawn under the wording they were opened with, before it moves.
        self.lose_sight(now, now);
        self.vpn = sighting.map(|sighting| VpnWatch {
            sighting,
            since: now,
            event_id: None,
        });
        self.wan_events.wording = self.internet_wording();
        self.gateway_tunnelled = gateway_tunnelled;
        self.router_pinned = router_pinned;
        self.public = None;
        self.rebuild_probes_on(Some(self.route.clone()));
        self.content.boost_at = Some(now + CONTENT_AFTER_NETWORK_CHANGE_S);
        self.content.waiting_since = None;
        self.open_vpn_interval(now);
    }

    /// The internet side's words: the tunnel's while measuring through one,
    /// and on a phone hotspot the ones that name neither an ISP nor a router.
    fn internet_wording(&self) -> Wording {
        if self.vpn.is_some() {
            TUNNEL
        } else if self.tether.is_some() {
            leg::WAN_TETHER
        } else {
            WAN
        }
    }

    /// The near leg's words: the phone's on a hotspot, where the stop that
    /// stopped answering is not a router.
    fn local_wording(&self) -> Wording {
        if self.tether.is_some() {
            leg::LOCAL_TETHER
        } else {
            LOCAL
        }
    }

    fn open_vpn_interval(&mut self, now: f64) {
        let Some(v) = self.vpn.as_mut() else {
            return;
        };
        if v.event_id.is_some() {
            return;
        }
        let detail = v.sighting.detail();
        match self
            .store
            .open_event(now as i64, "vpn", "info", TUNNEL.leg, &detail)
        {
            Ok(id) => {
                log::info!("event open: vpn [tunnel] {detail}");
                v.event_id = Some(id);
                v.since = now;
            }
            Err(e) => log::error!("store: vpn interval: {e}"),
        }
    }

    fn close_vpn_interval(&mut self, at: f64) {
        if let Some(v) = self.vpn.as_ref().filter(|v| v.event_id.is_some()) {
            self.vpn_spans.push_back((v.since, at));
            self.vpn_last_seen = Some((at, v.sighting.wire(v.since as i64)));
        }
        if let Some(id) = self.vpn.as_mut().and_then(|v| v.event_id.take()) {
            if let Err(e) = self.store.close_event(id, at as i64) {
                log::error!("store: close vpn interval: {e}");
            }
        }
    }

    /// Open the `tether` interval while the route is a phone's, close it
    /// when the route is another network's. Driven by the network's kind
    /// (the gateway in a phone-tethering range), and only by that: a
    /// metered answer alone does not say a phone is the reason
    /// (NetworkManager's guess also covers modems and costed access points,
    /// Windows lets a person mark any network metered, macOS folds Low Data
    /// Mode in), and inventing a phone from a metered Ethernet would be a
    /// result wrong in direction. No route at all is not leaving the hotspot.
    fn watch_tether(&mut self, now: f64) {
        if !self.route_present {
            return;
        }
        let label = self
            .route
            .as_ref()
            .and_then(|r| r.gateway)
            .and_then(|gw| fingerprint::tether_from_gateway(&gw.to_string()))
            .map(|t| t.label);
        let same = match (&self.tether, &label) {
            (None, None) => return,
            (Some(t), Some(l)) => t.label == *l,
            _ => false,
        };
        if !same {
            self.close_tether_interval(now);
            self.tether = label.map(|label| TetherWatch {
                label,
                event_id: None,
            });
            // What an alarm says from here on. The legs, kinds and stored
            // details are the same in both wordings, so an event open
            // across the move is closed as it was opened.
            self.local_events.wording = self.local_wording();
            self.wan_events.wording = self.internet_wording();
        }
        let Some(t) = self.tether.as_mut() else {
            return;
        };
        if t.event_id.is_some() {
            return;
        }
        let detail = vpn::strings()
            .strings
            .event_tether
            .replace("{label}", &t.label);
        match self
            .store
            .open_event(now as i64, "tether", "info", LOCAL.leg, &detail)
        {
            Ok(id) => {
                log::info!("event open: tether [local] {detail}");
                t.event_id = Some(id);
            }
            Err(e) => log::error!("store: tether interval: {e}"),
        }
    }

    fn close_tether_interval(&mut self, at: f64) {
        if let Some(id) = self.tether.as_mut().and_then(|t| t.event_id.take()) {
            if let Err(e) = self.store.close_event(id, at as i64) {
                log::error!("store: close tether interval: {e}");
            }
        }
    }

    /// Close every interval at the last watched moment. They reopen on the
    /// next pass that still sees their condition, from then: an interval is
    /// never carried across time nobody watched.
    fn close_intervals(&mut self, watched_until: f64) {
        self.close_vpn_interval(watched_until);
        self.close_tether_interval(watched_until);
        if let Some(FailChange::Close(at)) = self.lookups.lost_sight(watched_until) {
            self.close_lookups_interval(at);
        }
        // A sign-in page confirmed before the seam is a claim about a
        // network nobody watched across it: the interval ends where
        // watching did, and the question is asked again.
        self.close_captive_interval(watched_until);
        self.captive.request();
        // Nobody saw the route come back, or stay gone, across the seam: the
        // row ends where watching did and says so, and the route watched
        // gone again opens the next one.
        self.close_no_route_interval(watched_until, true);
        self.no_route_since = None;
        // What answered before the seam is not carried across it, and an
        // open row ends where watching did and says so.
        if let Some(at) = self.part.lost_sight(watched_until) {
            self.close_part_interval(at, true);
        }
        self.part_looked_at = None;
    }

    /// The default route gone off Wi-Fi: a desktop's cable pulled for ten
    /// minutes left no samples, no minute rows and no event, so afterwards
    /// nothing said why the stretch was empty
    /// (design/blocked-and-no-network.md promised the link's own
    /// "Disconnected", which only the Wi-Fi has). The `no-route` interval
    /// is that explanation and nothing more: on no leg, charged to nothing,
    /// read by no score.
    ///
    /// * Only off Wi-Fi, by the link the probes were built for: on Wi-Fi the
    ///   link's own `disassociate`, or the router's outage while it stays
    ///   associated, already says it, and a second row for the same minutes
    ///   is noise. A run that never saw a route knows no link and opens
    ///   nothing.
    /// * Not a flap: it opens once the route has been gone
    ///   [`leg::OUTAGE_AFTER_S`], the outage watch's "long enough to say",
    ///   dated from when it went; never inside the wake window, and never
    ///   from before it.
    /// * It closes on the tick a route is back, whichever network it is,
    ///   and at a seam where watching stopped (`close_intervals`).
    fn watch_no_route(&mut self, now: f64) {
        if self.route_present {
            self.route_lost = false;
            self.no_route_since = None;
            self.close_no_route_interval(now, false);
            return;
        }
        if !self.route_lost || self.no_route_event.is_some() {
            return;
        }
        if !self
            .route
            .as_ref()
            .is_some_and(|r| r.kind != platform::IfaceKind::Wifi)
        {
            return;
        }
        let since = *self.no_route_since.get_or_insert(now);
        if self.away.suppressed(now) || now - since < leg::OUTAGE_AFTER_S {
            return;
        }
        let at = since.max(self.away.event_floor()) as i64;
        match self
            .store
            .open_event(at, NO_ROUTE_KIND, "warn", "", NO_ROUTE_DETAIL)
        {
            Ok(id) => {
                log::info!("event open: {NO_ROUTE_KIND} {NO_ROUTE_DETAIL}");
                self.no_route_event = Some((id, at));
            }
            Err(e) => log::error!("store: {NO_ROUTE_KIND} interval: {e}"),
        }
    }

    /// Close the open `no-route` row at `at`: seen when a route came back,
    /// unseen when watching stopped, with the words every row whose end
    /// nobody saw carries ([`leg::Unseen::Seam`]).
    fn close_no_route_interval(&mut self, at: f64, unseen: bool) {
        let Some((id, began)) = self.no_route_event.take() else {
            return;
        };
        // Never before it began: a clock set back ends it where it began.
        let at = (at as i64).max(began);
        let closed = if unseen {
            let detail = format!("{NO_ROUTE_DETAIL}{}", leg::Unseen::Seam.words());
            self.store.close_event_with_detail(id, at, &detail)
        } else {
            self.store.close_event(id, at)
        };
        match closed {
            Ok(()) => log::info!("event closed: {NO_ROUTE_KIND} #{id}"),
            Err(e) => log::error!("store: close {NO_ROUTE_KIND} interval: {e}"),
        }
    }

    /// Name lookups failing while both legs answer: the `dns` instrument's
    /// fresh names stop resolving and nothing else says so, because every
    /// leg reads healthy (a house on 2026-09-14: the router and Cloudflare
    /// answered, the resolver did not, and the tray showed 95 while no
    /// website opened; `design/dns.md`). The rule is
    /// `probe::dns::FailWatch`'s; this is only where its inputs come from.
    ///
    /// A rebuild keeps the interval open, as it keeps `vpn` and `tether`:
    /// the watching had no hole, and the new instrument's samples carry on
    /// the same stream. A seam or a pause closes it (`close_intervals`).
    fn watch_lookups(&mut self, now: f64) {
        if self.legacy() {
            return;
        }
        let Some((series, zone)) = self
            .internet
            .iter()
            .find(|i| i.cfg.kind == Kind::Dns)
            .map(|i| (i.series.clone(), i.cfg.target.clone()))
        else {
            // No lookup instrument any more (a new probe configuration):
            // nothing watches names, so nothing may say they fail.
            if let Some(FailChange::Close(at)) = self.lookups.lost_sight(now) {
                self.close_lookups_interval(at);
            }
            return;
        };
        let floor = self.away.event_floor();
        let samples: Vec<Sample> = since(&series, LOOKUPS_WINDOW_S, now)
            .into_iter()
            .filter(|s| s.t >= floor)
            .collect();
        let network = self.network_fp.clone().unwrap_or_default();
        if samples.iter().any(|s| s.rtt.is_some()) {
            self.lookups_armed.insert(network.clone());
        }
        let armed = self.lookups_armed.contains(&network);
        let legs_up = self.route_present
            && self.route.is_some()
            && !self.local_events.real_outage()
            && !self.wan_events.real_outage();
        let may_open = !self.away.suppressed(now);
        for change in self
            .lookups
            .observe(&samples, now, armed, legs_up, may_open)
        {
            match change {
                FailChange::Open(at) => self.open_lookups_interval(at),
                FailChange::Close(at) => self.close_lookups_interval(at),
            }
        }
        self.check_lookups(now, zone);
    }

    /// Which DNS server fails, while names do (`probe::dns_check`; a
    /// test laptop, 2026-11-04: a VPN's resolver nothing could
    /// reach read only "Name lookups failing"). One check when the
    /// interval opens and one a minute while it lasts, each off the loop;
    /// what the newest settles is what the tray, the panel and the event's
    /// detail say.
    fn check_lookups(&mut self, now: f64, zone: String) {
        if self.lookups_event.is_none() {
            return;
        }
        if let Some(ticket) = &self.lookup_check {
            let Some(check) = ticket.try_take() else {
                // Still asking, unless the thread is long gone: a check
                // takes its deadline and a little, never a minute.
                let started = self.lookup_checked_at.unwrap_or(now);
                if now - started >= dns_check::CHECK_EVERY_S {
                    self.lookup_check = None;
                }
                return;
            };
            self.lookup_check = None;
            let gateway = self.route.as_ref().and_then(|r| r.gateway);
            let route = self.route.clone();
            let found = dns_check::finding(
                &check,
                gateway,
                |a| {
                    a.egress
                        .as_ref()
                        .filter(|e| vpn::through_tunnel(route.as_ref(), e))
                        .map(|e| e.iface.clone())
                },
                now,
            );
            if found.as_ref().map(|f| (f.cause, f.whose, f.resolver))
                != self
                    .lookup_cause
                    .as_ref()
                    .map(|f| (f.cause, f.whose, f.resolver))
            {
                match &found {
                    Some(f) => log::warn!("dns-failing: {}", f.sentence()),
                    None => log::info!("dns-failing: the resolvers' answers settle no cause"),
                }
            }
            self.lookup_cause = found;
            return;
        }
        // Again a minute after the last, or after the clock stepped back.
        if self
            .lookup_checked_at
            .is_none_or(|t| !(0.0..dns_check::CHECK_EVERY_S).contains(&(now - t)))
        {
            self.lookup_checked_at = Some(now);
            self.lookup_check = Some(self.deps.content.lookup_check(zone));
        }
    }

    fn open_lookups_interval(&mut self, at: f64) {
        if self.lookups_event.is_some() {
            return;
        }
        let detail = crate::tray::verdict::spec().lookups.event.clone();
        match self
            .store
            .open_event(at as i64, LOOKUPS_KIND, "warn", "", &detail)
        {
            Ok(id) => {
                log::warn!("event open: {LOOKUPS_KIND} {detail}");
                self.lookups_event = Some(id);
            }
            Err(e) => log::error!("store: {LOOKUPS_KIND} interval: {e}"),
        }
    }

    fn close_lookups_interval(&mut self, at: f64) {
        // What the newest check settled is the event's detail: one of a
        // closed set of sentences with no address (verdict.json 1.20.0).
        let cause = self.lookup_cause.take();
        self.lookup_check = None;
        self.lookup_checked_at = None;
        if let Some(id) = self.lookups_event.take() {
            let closed = match &cause {
                Some(f) => self
                    .store
                    .close_event_with_detail(id, at as i64, &f.event()),
                None => self.store.close_event(id, at as i64),
            };
            match closed {
                Ok(()) => log::info!("event closed: {LOOKUPS_KIND} #{id}"),
                Err(e) => log::error!("store: close {LOOKUPS_KIND} interval: {e}"),
            }
        }
    }

    /// A sign-in page answering for the internet (`crate::captive`, a port
    /// of the reference's `CaptiveWatch`; `design/sign-in-pages.md`).
    /// The rule is the watch's; this is only where its inputs come from:
    /// whether any instrument heard the internet in the last few seconds,
    /// and what the lookup watch knows about names on this network, so a
    /// resolver dying on a working line is not called a portal. The
    /// address a check proves is adopted here, as the content check's
    /// trace is.
    fn watch_captive(&mut self, now: f64) {
        if self.legacy() {
            return;
        }
        let answering = self.internet.iter().any(|i| {
            since(&i.series, CAPTIVE_ANSWERING_WINDOW_S, now)
                .iter()
                .any(|s| s.rtt.is_some())
        });
        let network = self.network_fp.clone().unwrap_or_default();
        let names_answered = self.lookups_armed.contains(&network);
        let names_failing = self.lookups_event.is_some();
        let content = self.deps.content.clone();
        self.captive
            .tick(now, answering, names_answered, names_failing, || {
                content.reach()
            });
        if let Some(addr) = self.captive.take_proof() {
            // While a new MAC is held the address may be another network's.
            if let Some(hold) = self.mac_hold.as_mut() {
                hold.heard(addr);
            } else if let Some(fp) = self.network_fp.clone() {
                if self.public.as_ref().map(|(_, a)| a) != Some(&addr) {
                    log::info!("public address: {}", addr.ip);
                }
                // The same router with a different line behind it — a WAN
                // failover, a re-provisioned link — changes nothing the
                // fingerprint can see (gateway IP, gateway MAC, interface),
                // so the speed figure would go on describing the old line
                // for up to an hour (`design/speed-check.md`,
                // 2026-09-21). A changed public address on an *unchanged*
                // network is the one signal the agent has for it, so it
                // takes a fresh check the way joining a network does.
                //
                // Only the check, never the baseline: a check costs one
                // measurement and corrects itself, while a baseline is
                // thirty days of this network's history and carrier-grade
                // NAT rotates an address without the line changing at all.
                // Discarding that needs the upstream AS, which only the
                // sink can name.
                let moved = line_changed(self.public.as_ref(), &fp, &addr);
                self.public = Some((fp, addr));
                if moved && self.content.running.is_none() {
                    log::info!("public address changed on the same network: checking again");
                    self.content.boost_at = Some(now + CONTENT_AFTER_NETWORK_CHANGE_S);
                }
            }
        }
        if self.captive.confirmed() {
            // Not inside the wake window, where nothing opens; the next
            // tick outside it opens it, dated from the confirmation.
            if self.captive_event.is_none() && !self.away.suppressed(now) {
                self.open_captive_interval(self.captive.since().unwrap_or(now));
            }
        } else {
            self.close_captive_interval(now);
        }
    }

    fn open_captive_interval(&mut self, at: f64) {
        if self.captive_event.is_some() {
            return;
        }
        let detail = crate::tray::verdict::spec().captive.event.clone();
        match self
            .store
            .open_event(at as i64, CAPTIVE_KIND, "warn", "", &detail)
        {
            Ok(id) => {
                log::warn!("event open: {CAPTIVE_KIND} {detail}");
                self.captive_event = Some(id);
            }
            Err(e) => log::error!("store: {CAPTIVE_KIND} interval: {e}"),
        }
    }

    fn close_captive_interval(&mut self, at: f64) {
        if let Some(id) = self.captive_event.take() {
            match self.store.close_event(id, at as i64) {
                Ok(()) => log::info!("event closed: {CAPTIVE_KIND} #{id}"),
                Err(e) => log::error!("store: close {CAPTIVE_KIND} interval: {e}"),
            }
        }
    }

    /// Part of the internet not answering while the rest does: every
    /// destination of one network the agent already asks gone silent while
    /// another answers. One of
    /// the two scored networks gone took the index to about 31 and the tray
    /// named the leg past the router for it, and once the bench had seated
    /// around that network every surface said "fine". The rule is
    /// `hopsense_core::partial`'s; this is where its inputs come from, once
    /// a second: each internet instrument's newest samples, read under its
    /// lock without a copy (`partial::Tally`), and the uploads' reach
    /// (`note_upload_reach`). No request is added.
    ///
    /// Nothing opens, and an open row closes, while something that keeps
    /// its own words holds: an outage, no network, a pause, a sign-in page,
    /// this computer refusing the internet's probes, or names failing, open
    /// or not yet (`FailWatch::failing`), because a resolver that fails
    /// reads as every destination asked by name gone. Not opened inside the
    /// wake window, nor dated before it. A rebuild leaves it open: the
    /// watching had no hole. A seam or a pause closes it (`close_intervals`).
    fn watch_part(&mut self, now: f64) {
        if self.legacy() {
            return;
        }
        if self
            .part_looked_at
            .is_some_and(|t| (0.0..PART_EVERY_S).contains(&(now - t)))
        {
            return;
        }
        self.part_looked_at = Some(now);
        let excluded = self.state() != "ok"
            || self.internet_blocked().is_some()
            || self.lookups_event.is_some()
            || self.lookups.failing(now);
        let may_open = !self.away.suppressed(now);
        let floor = self.away.event_floor();
        let network = self.network_fp.clone();
        let dests: Vec<Destination> = self
            .internet
            .iter()
            .filter_map(|i| {
                let group = partial::group_of(&i.cfg.key, i.cfg.kind, &i.cfg.target)?;
                let tally = i
                    .series
                    .lock()
                    .map(|s| Tally::of(s.iter().rev(), now))
                    .unwrap_or_default();
                Some(Destination {
                    key: &i.cfg.key,
                    group,
                    sparse: i.cfg.kind == Kind::Http,
                    scored: !i.cfg.observed,
                    tally,
                })
            })
            .collect();
        let changes = self
            .part
            .observe(now, network.as_deref(), &dests, excluded, may_open, floor);
        drop(dests);
        for change in changes {
            match change {
                PartChange::Open { at, which } => self.open_part_interval(at, which),
                PartChange::Close(at) => self.close_part_interval(at, false),
            }
        }
    }

    /// What an upload said about reaching the service, for `watch_part`:
    /// any answer is the service answering; only a timeout, a refused or a
    /// reset connection is a failure; a name that did not resolve asked
    /// nothing.
    fn note_upload_reach(&mut self, now: f64, reach: Reach) {
        let network = self.network_fp.clone();
        self.part.note_upload(network.as_deref(), reach, now);
    }

    fn open_part_interval(&mut self, at: f64, which: partial::Which) {
        if self.part_event.is_some() {
            return;
        }
        let detail = crate::tray::verdict::spec().part.event.clone();
        let at = at as i64;
        match self.store.open_event(at, PART_KIND, "warn", "", &detail) {
            Ok(id) => {
                // Which part is the log's to say; the wire's detail names
                // no host, address or company.
                log::warn!("event open: {PART_KIND} ({}) {detail}", which.as_str());
                self.part_event = Some((id, at));
            }
            Err(e) => log::error!("store: {PART_KIND} interval: {e}"),
        }
    }

    /// Close the open `part-unreachable` row at `at`: seen when the part
    /// answered again or something that keeps its own words began, unseen
    /// when watching stopped, with the words every row whose end nobody
    /// saw carries ([`leg::Unseen::Seam`]).
    fn close_part_interval(&mut self, at: f64, unseen: bool) {
        let Some((id, began)) = self.part_event.take() else {
            return;
        };
        let at = (at as i64).max(began);
        let closed = if unseen {
            let detail = format!(
                "{}{}",
                crate::tray::verdict::spec().part.event,
                leg::Unseen::Seam.words()
            );
            self.store.close_event_with_detail(id, at, &detail)
        } else {
            self.store.close_event(id, at)
        };
        match closed {
            Ok(()) => log::info!("event closed: {PART_KIND} #{id}"),
            Err(e) => log::error!("store: close {PART_KIND} interval: {e}"),
        }
    }

    /// The tunnel interface a content check starting now goes through: the
    /// VPN's, when the check's host routes through it (or, before its route
    /// was read, when the tunnel carries every probe).
    fn content_vpn(&self) -> Option<String> {
        let v = self.vpn.as_ref()?;
        let through = match self.content_tunnelled {
            Some(t) => t,
            None => v.sighting.scope() == vpn::Scope::Full,
        };
        through.then(|| v.sighting.iface.clone())
    }

    /// The (network, vpn) key's second half for Speed: the content check's
    /// tunnel with the exit the last trace through it named.
    fn speed_vpn(&self) -> Option<String> {
        let iface = self.content_vpn()?;
        let colo = self.public.as_ref().and_then(|(_, a)| a.colo.clone());
        Some(vpn::identity(&iface, colo.as_deref()))
    }

    /// Apply a probe config the sink handed down: validate, persist, rebuild.
    /// An invalid or older config is ignored and the current one kept.
    pub(crate) fn apply_probe_config(&mut self, cfg: ProbeConfig) {
        if let Err(why) = cfg.validate() {
            log::warn!(
                "sink sent an invalid probe config v{}, keeping v{}: {why}",
                cfg.version,
                self.probe_config.version
            );
            return;
        }
        // The same version is taken only in place of a kept sink
        // configuration this agent version was never served; version 0 is
        // the unenrolled pool, which no sink sends.
        let same = cfg.version == self.probe_config.version;
        if cfg.version < self.probe_config.version
            || (same && (self.probe_config_confirmed() || self.probe_config.version == 0))
        {
            return;
        }
        if cfg.version == self.probe_config.version && cfg == self.probe_config {
            // Served to this agent version exactly as kept: nothing to
            // rebuild, and nothing left to ask for.
            self.confirm_probe_config();
            return;
        }
        if cfg.same_probes(&self.probe_config) {
            // Only the version and the modules differ: kept and taken
            // without rebuilding a probe, because a rebuild is a seam
            // (`design/unwatched-time.md`) and nothing measured
            // by the probes changed.
            log::info!(
                "probe config v{} -> v{}: modules only, the probes run on",
                self.probe_config.version,
                cfg.version
            );
            if let Ok(j) = serde_json::to_string(&cfg) {
                let _ = self.store.meta_set(META_PROBE_CONFIG, &j);
            }
            self.probe_config = cfg;
            self.modules_reconfigured();
            self.confirm_probe_config();
            return;
        }
        if let Err(why) = self.vet_config(&cfg) {
            log::warn!(
                "sink sent probe config v{} that fails vetting, keeping v{}: {why}",
                cfg.version,
                self.probe_config.version
            );
            return;
        }
        log::info!(
            "probe config v{} -> v{}",
            self.probe_config.version,
            cfg.version
        );
        if let Ok(j) = serde_json::to_string(&cfg) {
            let _ = self.store.meta_set(META_PROBE_CONFIG, &j);
        }
        self.install_probe_config(cfg);
        self.confirm_probe_config();
    }

    /// The version an upload reports: the configuration's own once the sink
    /// served it to this agent version, 0 until then, so a sink resends the
    /// tenant's configuration as it serves this agent.
    pub(crate) fn reported_probe_config_version(&self) -> u64 {
        if self.probe_config_confirmed() {
            self.probe_config.version
        } else {
            0
        }
    }

    /// Whether the kept configuration was served to this agent version
    /// advertising the modules it advertises now.
    pub(crate) fn probe_config_confirmed(&self) -> bool {
        self.probe_config_confirmed_for.as_deref()
            == Some(probe_config_agent_key(self.server_mode).as_str())
    }

    fn confirm_probe_config(&mut self) {
        let key = probe_config_agent_key(self.server_mode);
        let _ = self.store.meta_set(META_PROBE_CONFIG_AGENT, &key);
        self.probe_config_confirmed_for = Some(key);
    }

    /// Rebuild every probe on `cfg`, whatever its version. A sink's newer
    /// config comes through [`Daemon::apply_probe_config`]; leaving comes
    /// here with the unenrolled pool, whose version is lower than any
    /// sink's.
    fn install_probe_config(&mut self, cfg: ProbeConfig) {
        self.stop_probes();
        self.probe_config = cfg;
        self.modules_reconfigured();
        self.bench = Bench::new(&pool_of(&self.probe_config));
        self.internet = self
            .probe_config
            .internet
            .iter()
            .map(Instrument::new)
            .collect();
        self.edge = self.probe_config.edge.iter().map(Instrument::new).collect();
        self.local = new_series();
        self.pair = new_series();
        self.pair_silent = new_series();
        let now = self.deps.clock.now();
        self.lose_sight(now, now);
        self.start_probes();
    }

    fn apply_seats(&mut self, changes: &[(String, bool)]) {
        let interval = self.probe_config.probe_interval_ms as f64 / 1000.0;
        for (key, active) in changes {
            if let Some(inst) = self.internet.iter().find(|i| &i.cfg.key == key) {
                if let Some(p) = &inst.probe {
                    let base = match inst.cfg.kind {
                        Kind::Icmp => interval,
                        Kind::Tcp | Kind::Quic => TCP_PROBE_INTERVAL_S,
                        // Observed only, never seated or benched.
                        Kind::Dns | Kind::Http | Kind::DnsCommon => continue,
                    };
                    p.set_interval(if *active { base } else { base * STANDBY_FACTOR });
                }
            }
            log::info!(
                "bench: {key} {}",
                if *active { "seated" } else { "benched" }
            );
        }
    }

    // ------------------------------------------------------------ reading

    fn instrument_stats(&self, window_s: f64, now: f64) -> HashMap<String, Stats> {
        self.internet
            .iter()
            .filter(|i| !i.cfg.observed)
            .map(|i| {
                (
                    i.cfg.key.clone(),
                    Series::stats(&since(&i.series, window_s, now)),
                )
            })
            .collect()
    }

    fn observed_lists_in(&self, start: f64, end: f64) -> Vec<ObservedSamples> {
        self.internet
            .iter()
            .filter(|i| i.cfg.observed)
            .map(|i| ObservedSamples {
                key: i.cfg.key.clone(),
                samples: in_window(&i.series, start, end),
                phases: i
                    .phases
                    .as_ref()
                    .map(|p| {
                        p.named()
                            .into_iter()
                            .map(|(name, s)| (name, in_window(s, start, end)))
                            .collect()
                    })
                    .unwrap_or_default(),
                server: self.server_said(i, start, end),
            })
            .collect()
    }

    /// Whom a DNS instrument's samples in `[start, end)` asked, as the
    /// minute row says it (2026-12-10, `design/dns.md`):
    /// only where the sink's configuration says it reads it (`dns_server`),
    /// whose server by the route to it read when the list was and the
    /// router as the minute closes, and the address only for `address`.
    fn server_said(&self, inst: &Instrument, start: f64, end: f64) -> Option<ServerSaid> {
        let say = self.probe_config.dns_server?;
        let seen = inst.trail.as_ref()?.lock().ok()?.seen(start, end)?;
        let tunnel = seen
            .egress
            .as_ref()
            .is_some_and(|e| vpn::through_tunnel(self.route.as_ref(), e));
        let gateway = self.route.as_ref().and_then(|r| r.gateway);
        Some(ServerSaid {
            whose: dns_server::whose(seen.resolver, gateway, tunnel),
            changed: seen.changed,
            resolver: (say == dns_server::Say::Address).then_some(seen.resolver),
        })
    }

    fn seated_lists_in(&self, start: f64, end: f64) -> Vec<Vec<Sample>> {
        let seated = self.bench.active_keys();
        self.internet
            .iter()
            .filter(|i| seated.contains(&i.cfg.key))
            .map(|i| in_window(&i.series, start, end))
            .collect()
    }

    fn edge_lists_in(&self, start: f64, end: f64) -> Vec<Vec<Sample>> {
        self.edge
            .iter()
            .map(|i| in_window(&i.series, start, end))
            .collect()
    }

    fn icmp_anchor_samples_in(&self, start: f64, end: f64) -> Vec<Sample> {
        self.internet
            .iter()
            .find(|i| i.cfg.kind == Kind::Icmp)
            .map(|i| in_window(&i.series, start, end))
            .unwrap_or_default()
    }

    /// One sample list per observed instrument, keyed, in config order.
    /// These never reach `seated_lists`, the bench or any leg.
    pub(crate) fn observed_lists(&self, seconds: f64, now: f64) -> Vec<ObservedSamples> {
        self.internet
            .iter()
            .filter(|i| i.cfg.observed)
            .map(|i| ObservedSamples {
                key: i.cfg.key.clone(),
                samples: since(&i.series, seconds, now),
                phases: i
                    .phases
                    .as_ref()
                    .map(|p| {
                        p.named()
                            .into_iter()
                            .map(|(name, s)| (name, since(s, seconds, now)))
                            .collect()
                    })
                    .unwrap_or_default(),
                server: None,
            })
            .collect()
    }

    /// One sample list per seated instrument, the shape `merged_stats` takes.
    pub(crate) fn seated_lists(&self, seconds: f64, now: f64) -> Vec<Vec<Sample>> {
        let seated = self.bench.active_keys();
        self.internet
            .iter()
            .filter(|i| seated.contains(&i.cfg.key))
            .map(|i| since(&i.series, seconds, now))
            .collect()
    }

    /// Keys in exactly the same order as `seated_lists`, not the bench's
    /// independent order: a bound must name the instrument that measured it.
    fn seated_keys(&self) -> Vec<String> {
        let seated = self.bench.active_keys();
        self.internet
            .iter()
            .filter(|i| seated.contains(&i.cfg.key))
            .map(|i| i.cfg.key.clone())
            .collect()
    }

    /// The seated instruments' samples pooled into one stream in time order.
    fn total_since(&self, seconds: f64, now: f64) -> Vec<Sample> {
        let mut out: Vec<Sample> = self
            .seated_lists(seconds, now)
            .into_iter()
            .flatten()
            .collect();
        sort_samples_by_time(&mut out);
        out
    }

    fn edge_lists(&self, seconds: f64, now: f64) -> Vec<Vec<Sample>> {
        self.edge
            .iter()
            .map(|i| since(&i.series, seconds, now))
            .collect()
    }

    fn icmp_anchor_samples(&self, seconds: f64, now: f64) -> Vec<Sample> {
        self.internet
            .iter()
            .find(|i| i.cfg.kind == Kind::Icmp)
            .map(|i| since(&i.series, seconds, now))
            .unwrap_or_default()
    }

    /// Did some instrument hear the far side during `[a, b)`? Judged on the
    /// interval itself, so a reply from just before a run of silence cannot
    /// vouch for it. Half-open (Nexthop 0.2.56): a disruption's `b` is the
    /// reply that ended the run, and on the internet leg that reply is one
    /// of these instruments' own samples, so a closed end let every
    /// internet blip vouch for itself and none was ever stored.
    fn any_replied_between(lists: &[&Instrument], a: f64, b: f64, now: f64) -> bool {
        let span = f64::max(0.0, now - a) + 1.0;
        lists.iter().any(|i| {
            since(&i.series, span, now)
                .iter()
                .any(|s| s.rtt.is_some() && a <= s.t && s.t < b)
        })
    }

    fn any_alive(lists: &[&Instrument], window_s: f64, now: f64) -> bool {
        lists.iter().any(|i| {
            since(&i.series, window_s, now)
                .iter()
                .any(|s| s.rtt.is_some())
        })
    }

    // ---------------------------------------------------------- measuring

    /// Port of `Daemon.throughput`: rates over a sliding window and the load
    /// tag every probe reads as its sample lands. Bytes and packets share
    /// the window and the reset rule, so a bounced interface publishes
    /// neither rather than a spike in one of them.
    fn throughput(&mut self, now: f64) {
        let counters = self.route.as_ref().and_then(|r| self.deps.net.counters(r));
        let Some(c) = counters else {
            self.counter_samples.clear();
            self.traffic.reset();
            self.recent_traffic.reset();
            self.forget_own_traffic();
            self.rates = (None, None);
            self.packet_rates = (None, None);
            self.loaded.store(false, Ordering::Relaxed);
            return;
        };
        // The minute's accumulation takes the same reading; it keeps its own
        // run, restarting itself on a counter that goes backwards.
        self.traffic.sample(now, c);
        // A peak test's seconds that held the line are read from these
        // (`peak::lag`): one push a tick while a press runs.
        if let Some(run) = self.modules.peak.running.as_mut() {
            run.note_reading(now, c);
        }
        self.recent_traffic.sample(now, c);
        // This computer's traffic as the person is shown it: its own,
        // longer window, and no reading while the agent's speed check
        // runs. The window starts again from the first reading after the
        // check, so the check's bytes are never inside a difference.
        if self.content.running.is_some() || self.modules.is_running() {
            self.forget_own_traffic();
        } else {
            self.own_rates = self.own_window.sample(now, c);
        }
        self.counting_since.get_or_insert(now);
        self.counter_samples.push((now, c));
        let cutoff = now - THROUGHPUT_WINDOW_S - 0.25;
        while self.counter_samples.len() > 2 && self.counter_samples[0].0 < cutoff {
            self.counter_samples.remove(0);
        }
        if self.counter_samples.len() > 128 {
            let n = self.counter_samples.len() - 128;
            self.counter_samples.drain(..n);
        }
        if self.counter_samples.len() >= 2 {
            let (t0, a) = self.counter_samples[0];
            let (t1, b) = *self.counter_samples.last().unwrap();
            let dt = t1 - t0;
            let forward = b.rx_bytes >= a.rx_bytes
                && b.tx_bytes >= a.tx_bytes
                && b.rx_packets >= a.rx_packets
                && b.tx_packets >= a.tx_packets;
            if dt > 0.0 && forward {
                let per = |now: u64, before: u64| (now - before) as f64 / dt;
                let rates = (per(b.rx_bytes, a.rx_bytes), per(b.tx_bytes, a.tx_bytes));
                self.rates = (Some(rates.0), Some(rates.1));
                self.packet_rates = (
                    Some(per(b.rx_packets, a.rx_packets)),
                    Some(per(b.tx_packets, a.tx_packets)),
                );
                // Not `TRAFFIC_FLOOR_BPS`: that one is the radio's
                // power-save threshold and it was answering this question
                // too, at 0.05 % of a 400 Mbps line. See `load::busy_floor_bps`.
                let loaded = rates.0 + rates.1 >= self.busy_floor_bps;
                self.loaded.store(loaded, Ordering::Relaxed);
                if loaded {
                    self.last_busy = now;
                }
            } else {
                // A counter went backwards (the interface bounced): start
                // the window over and publish nothing until it refills,
                // rather than a spike from the difference.
                let last = *self.counter_samples.last().unwrap();
                self.counter_samples = vec![last];
                self.rates = (None, None);
                self.packet_rates = (None, None);
            }
        }
    }

    /// Start this computer's traffic over: no reading until a whole window
    /// has been counted again.
    fn forget_own_traffic(&mut self) {
        self.own_window.reset();
        self.own_rates = None;
        self.own = None;
    }

    /// This computer's traffic against the line, at each publication
    /// (`crate::own_traffic`). `most_since` carries from the last reading
    /// while most of the line holds.
    fn update_own_traffic(&mut self, now: f64) {
        let Some(rates) = self.own_rates.filter(|_| !self.paused) else {
            self.own = None;
            return;
        };
        let line = self.own_line(now);
        let since = self.own.and_then(|o| o.most_since);
        self.own = Some(crate::own_traffic::Reading::new(now, rates, line, since));
    }

    /// The line this computer's traffic is compared with: the newest passed
    /// check Speed would still count, from the rows Speed reads (this
    /// network, through this tunnel). Read at each publication, like Speed,
    /// so a band change or a new check is the line at once.
    fn own_line(&self, now: f64) -> crate::own_traffic::Line {
        let Some(fingerprint) = self.network().map(|n| n.fingerprint) else {
            return crate::own_traffic::Line::default();
        };
        let key = self.speed_vpn();
        let history = self
            .speed_history(&fingerprint, key.as_deref(), now)
            .unwrap_or_default();
        crate::own_traffic::line_of(
            &history,
            now,
            self.link_since(now),
            self.link().band_mhz,
            self.content.busy_stretch.since(now),
        )
    }

    /// The heartbeat, the return, and everything a return invalidates.
    ///
    /// Runs first in the tick, before anything reads a probe stream or a
    /// counter, because those are exactly what an absence made stale. On a
    /// return it:
    ///
    /// * records the interval, so the sink can say *why* the strip is empty
    ///   rather than only that it is;
    /// * throws away every probe sample taken before the hole. A reply from
    ///   before an absence and a loss from after it must never end up in
    ///   the same statistic, and the arbiter must not read a run of losses
    ///   that begins on the far side of a gap;
    /// * throws away the byte counters, whose window would otherwise span
    ///   the whole absence and report a night's traffic as an idle link;
    /// * pushes the minute flush a full minute out, so the first row after
    ///   a return is built from a whole minute of measuring and not from a
    ///   handful of seconds either side of a seam.
    ///
    /// What it never does is fill anything in. There is no row for the time
    /// the machine was away and there will not be one: this labels the gap.
    fn note_absence(&mut self, now: f64) {
        let taken = self
            .departures
            .lock()
            .map(|mut s| std::mem::take(&mut *s))
            .unwrap_or_default();
        for d in taken {
            self.away.announce(d);
        }
        // The departure this tick may spend, so that only its own file is
        // cleared below: a gasp landing on the platform's thread meanwhile
        // has written its own.
        let held = self.away.departed();
        let beat_before = self.away.last_alive();
        let floor_before = self.away.event_floor();
        let returned = if self.legacy() {
            self.away.alive(now)
        } else {
            self.away.alive_at(now, self.awake)
        };
        if returned.is_none() && self.away.event_floor() > floor_before {
            // A gap long enough to arm the wake window and too short to be
            // an absence (5–30 s, unannounced). It used to arm the window
            // and nothing else, so a run of losses pending when the loop
            // stopped was completed after it, dated before it, and an outage
            // open across it was closed at the first reply as though it had
            // been watched throughout. It is a seam like any other.
            self.lose_sight_across_hole(beat_before.unwrap_or(now), now);
            (self.last_minute_flush, self.skip_partial_minute) = arm_minute_flush(now);
        }
        while let Some(d) = self.away.take_withdrawal() {
            self.withdraw_departure(d);
        }
        if let Some(r) = returned {
            self.record_away(r);
            self.local.lock().map(|mut s| s.clear()).ok();
            for inst in self.internet.iter().chain(self.edge.iter()) {
                inst.series.lock().map(|mut s| s.clear()).ok();
            }
            self.counter_samples.clear();
            self.traffic.reset();
            self.recent_traffic.reset();
            self.forget_own_traffic();
            self.rates = (None, None);
            self.packet_rates = (None, None);
            self.loaded.store(false, Ordering::Relaxed);
            if self.legacy() {
                let mut sink = StoreSink {
                    store: &self.store,
                    notes: &mut self.notifications,
                    now: r.from,
                };
                self.local_events
                    .withdraw(r.from, leg::Unseen::Seam, &mut sink);
                self.wan_events
                    .withdraw(r.from, leg::Unseen::Seam, &mut sink);
                self.watch_local = LegWatch::new();
                self.watch_wan = LegWatch::new();
            }
            self.lose_sight_across_hole(r.from, now);
            (self.last_minute_flush, self.skip_partial_minute) = arm_minute_flush(now);
            self.last_bench_eval = now;
        }
        // The file has done its job the moment the watch has spent the
        // departure — whether that made a record or the departure turned
        // out to be stale. Leaving it would offer a reason to the next
        // absence it had nothing to do with.
        if let Some(d) = held {
            if self.away.departed().is_none() {
                crate::gasp::clear_departure_if(&self.state_dir, d);
            }
        }
    }

    /// Persist the heartbeat when it is due: on the tick that closes a
    /// minute, right after its row, and otherwise at most
    /// `away::HEARTBEAT_EVERY_S` apart (the first tick, and the one after a
    /// return). Paused or not, so a pause is never read as an absence.
    fn beat(&mut self, now: f64, minute: bool) {
        if !self.away.beat_due(now, minute) {
            return;
        }
        // The watch's own heartbeat, which never runs backwards with a
        // wall clock set back (and is re-anchored when one is:
        // `AwayWatch::alive_at`), rather than this tick's reading.
        let beat = self.away.last_alive().unwrap_or(now);
        // Write quietly: only start-up reads META_LAST_ALIVE, so the
        // heartbeat must not advance Store::generation() and invalidate
        // StoreReads (2026-12-05).
        if let Err(e) = self
            .store
            .meta_set_quiet(META_LAST_ALIVE, &beat.to_string())
        {
            log::warn!("store: heartbeat: {e}");
        }
    }

    /// A departure the machine did not act on: the platform said it was
    /// going, the gasp told the sink, and the machine then stayed and kept
    /// measuring — a sleep held off by another client, a shutdown that was
    /// cancelled. A MacBook Air, 2026-09-12: 142 minutes of uploaded rows written
    /// up as an absence, because the next five-second stall closed the
    /// gasp's row with everything since. The row the gasp opened on the sink
    /// is voided with a zero-length close, the departure file is removed,
    /// and nothing is kept locally: there was no absence to keep.
    fn withdraw_departure(&mut self, d: Departed) {
        log::info!(
            "{}; the row the gasp opened is withdrawn",
            d.why.withdrawn_detail()
        );
        crate::gasp::clear_departure_if(&self.state_dir, d);
        let rec = away::withdrawal_record(d);
        match serde_json::to_string(&rec) {
            Ok(line) => {
                if let Err(e) = self.store.queue_push(rec.ts, &line) {
                    log::error!("store: queue_push (withdrawal): {e}");
                }
            }
            Err(e) => log::error!("withdrawal: {e}"),
        }
    }

    /// How long the offline queue keeps a line, which is also how far back
    /// a record may be dated and still be worth sending. An unenrolled
    /// agent keeps less, because it has nowhere to send anything yet.
    fn queue_days(&self) -> i64 {
        if self.identity.enrolled() {
            self.cfg.queue_days
        } else {
            QUEUE_DAYS_UNENROLLED
        }
    }

    /// Store and queue one `away` interval.
    ///
    /// An interval whose start is older than the sink will accept is kept
    /// locally and not queued: the sink rejects a record older than its
    /// replay horizon, and sending one we know will bounce buys a rejection
    /// line in a log instead of an answer. The local history still has it.
    fn record_away(&mut self, r: Return) {
        let seconds = r.seconds();
        log::info!(
            "away for {:.0} s ({}); connection events suppressed for the next {:.0} s",
            seconds,
            r.reason(),
            away::WAKE_SUPPRESS_S
        );
        let rec = r.record();
        let ended = rec.ended_ts.unwrap_or(rec.ts + 1);
        if let Err(e) = self.store.put_away(rec.ts, ended, r.detail()) {
            log::error!("store: put_away: {e}");
            return;
        }
        let horizon = r.to - self.queue_days() as f64 * 86400.0;
        if r.from < horizon {
            log::info!(
                "the absence began more than {} days ago, which is past the sink's replay \
                 horizon; kept in the local history, not queued",
                self.queue_days()
            );
            return;
        }
        if let Err(e) = self.store.queue_away(rec.ts, ended, r.reason(), r.detail()) {
            log::error!("store: queue_away: {e}");
        }
    }

    /// Whether the pre-2026-09-13 machinery is running (tests only).
    fn legacy(&self) -> bool {
        #[cfg(test)]
        {
            self.legacy_seams
        }
        #[cfg(not(test))]
        {
            false
        }
    }

    /// Everything the outage machinery knows, dropped at a seam in the
    /// stream — and dropped *together*.
    ///
    /// There are two halves to that knowledge and they used to be reset
    /// separately: [`LegWatch`] counts the run of silence, and
    /// [`LegArbiter`] holds the row that run opened. `note_absence` reset
    /// the watches and left the arbiters alone, so an outage that was open
    /// when the machine went away lost the only thing that could ever close
    /// it — the watch's `down_since`, which is what makes a healthy sample
    /// emit `Move::Up`. The row then stayed open for ever and the tray kept
    /// saying "Router unreachable" while the router answered at 2.2 ms.
    ///
    /// So there is one call, it takes the last moment the agent knows it
    /// was measuring, and the two halves cannot drift apart again.
    ///
    /// Since 2026-09-13 it is the one path for *every* seam, not only a
    /// return: a gap on the awake clock, a wall clock set, a gap that armed
    /// the wake suppression without being an absence, a pause, a rebuild
    /// and a new probe config (`design/unwatched-time.md`). The
    /// watches keep a resume gate from `resumed_at` (`LegWatch::lost_sight`,
    /// `RESUME_SETTLE_S`) instead of being replaced.
    ///
    /// This is the seam without a hole in the watching (a rebuild, a new
    /// probe configuration, a pause); one across a hole is
    /// [`Daemon::lose_sight_across_hole`], which the caller that saw the
    /// hole chooses.
    fn lose_sight(&mut self, watched_until: f64, resumed_at: f64) {
        // This computer's traffic is counted again from after the seam: a
        // window across it would divide bytes nobody watched. Its
        // programs' too.
        self.forget_own_traffic();
        self.modules.apps.lose_sight();
        if self.legacy() {
            return;
        }
        if self.local_events.open() || self.wan_events.open() {
            let mut sink = StoreSink {
                store: &self.store,
                notes: &mut self.notifications,
                now: watched_until,
            };
            self.local_events
                .withdraw(watched_until, leg::Unseen::Seam, &mut sink);
            self.wan_events
                .withdraw(watched_until, leg::Unseen::Seam, &mut sink);
        }
        self.watch_local.lost_sight(resumed_at);
        self.watch_wan.lost_sight(resumed_at);
        self.pending_local_disruptions.clear();
        self.pending_wan_disruptions.clear();
        self.last_local_ok_ts = None;
        self.last_wan_ok_ts = None;
        self.local_watched = None;
        self.wan_watched = None;
        self.local_unwatched = false;
        self.wan_unwatched = false;
        self.wan_lost_to_router = false;
        self.wan_router_return = None;
        // An outage the desktop was told about ends where watching did,
        // unseen: nobody is told it recovered.
        self.desktop_outage = None;
        // Nor is a quality alert's trouble watched to its end, and the
        // time before the hole does not count toward the next one.
        self.quality.lost_sight();
        self.blocks.lost_sight();
    }

    /// A seam across a hole in the watching: a gap on the awake clock, a
    /// return, a gap that armed the wake window, and the wall clock set in
    /// either direction. The caller that saw the hole says so. Whether there
    /// was one used to be worked out here from `resumed_at > watched_until`,
    /// which a clock set back makes false: `watched_until` is on the old
    /// clock, so the Wi-Fi, the intervals and the awake clock were not told.
    ///
    /// On top of [`Daemon::lose_sight`]:
    /// * the Wi-Fi is not compared across the hole: the first reading after
    ///   it is a first sighting, not a roam from wherever the machine was;
    /// * the `vpn`, `tether`, lookup and sign-in intervals end where watching
    ///   did, on the clock they were opened on, and reopen from the next pass
    ///   that still sees them;
    /// * the machine counts as awake from `resumed_at`.
    fn lose_sight_across_hole(&mut self, watched_until: f64, resumed_at: f64) {
        if !self.legacy() {
            self.link_watch.lose_sight(watched_until, &self.store);
        }
        self.lose_sight(watched_until, resumed_at);
        if !self.legacy() {
            self.close_intervals(watched_until);
            self.awake_since = Some(resumed_at);
        }
        // The samples a tunnel carried are dropped at the seam, so no row
        // after it was carried by a tunnel seen only before it.
        self.vpn_last_seen = None;
    }

    /// One leg's watch was not sampled this pass. Within
    /// [`leg::UNWATCHED_AFTER_S`] that is a pass skipped, as the reference
    /// skips the wan watch while the local leg is losing: the run carries.
    /// Past it the leg was not watched — the same horizon a stream is
    /// readable for — and the leg loses sight on its own: its open row ends
    /// where it was last sampled, its run is forgotten, and when it is
    /// sampled again the resume gate starts from then.
    ///
    /// The case this exists for is the internet side while the router's
    /// own leg is unknown or down (item 1 of the 2026-09-13 audit): a run
    /// of internet losses begun before the router went quiet was otherwise
    /// dated back across the whole stretch nobody could judge.
    ///
    /// `why` says what keeps the leg unsampled, and only the
    /// row's words take it ([`leg::Unseen`]): the agent ran every pass of
    /// this, so a row ended here never says the agent stopped measuring.
    /// The row ends where it ends for every reason, and nothing is
    /// announced.
    fn unsampled(&mut self, wan: bool, why: impl FnOnce(&Self) -> leg::Unseen) {
        if self.legacy() {
            return;
        }
        let (watched, unwatched) = if wan {
            (self.wan_watched, self.wan_unwatched)
        } else {
            (self.local_watched, self.local_unwatched)
        };
        let Some((wall, awake)) = watched else {
            return;
        };
        if unwatched || self.awake - awake <= leg::UNWATCHED_AFTER_S {
            return;
        }
        // Asked only now, once a row may end: not on every pass unsampled.
        let why = why(self);
        let mut sink = StoreSink {
            store: &self.store,
            notes: &mut self.notifications,
            now: wall,
        };
        if wan {
            self.wan_events.withdraw(wall, why, &mut sink);
            self.watch_wan.lost_sight(wall);
            self.pending_wan_disruptions.clear();
            self.last_wan_ok_ts = None;
            self.wan_unwatched = true;
        } else {
            self.local_events.withdraw(wall, why, &mut sink);
            self.watch_local.lost_sight(wall);
            self.pending_local_disruptions.clear();
            self.last_local_ok_ts = None;
            self.local_unwatched = true;
        }
    }

    /// Why the router's leg reads unknown this pass: its sends refused by
    /// this machine (the route gone, a firewall, a permission), or its
    /// probe producing nothing at all (none running, or its stream stale).
    fn router_unsampled_why(&self) -> leg::Unseen {
        if self
            .local_probe
            .as_ref()
            .is_some_and(|p| p.blocked().is_some())
        {
            leg::Unseen::Refused
        } else {
            leg::Unseen::Unprobed
        }
    }

    /// Why the internet side was not judged this pass. `judged` is whether
    /// the router let it be (it answered, or is a quiet gateway); then the
    /// internet's own stream had nothing readable, and every leg-reading
    /// instrument refused is this machine refusing them.
    fn internet_unsampled_why(&self, local_ok: Option<bool>, judged: bool) -> leg::Unseen {
        if !judged {
            return match local_ok {
                Some(false) => leg::Unseen::RouterSilent,
                _ => self.router_unsampled_why(),
            };
        }
        let mut seated = self
            .internet
            .iter()
            .filter(|i| !i.cfg.observed)
            .filter_map(|i| i.probe.as_ref())
            .peekable();
        if seated.peek().is_some() && seated.all(|p| p.blocked().is_some()) {
            leg::Unseen::Refused
        } else {
            leg::Unseen::Unprobed
        }
    }

    /// A leg's watch is being sampled this pass. After it lost sight while
    /// unsampled, the resume gate starts now, not when it lost sight.
    fn sampling(&mut self, wan: bool, now: f64) {
        let mark = Some((now, self.awake));
        if wan {
            if std::mem::take(&mut self.wan_unwatched) {
                // After a confirmed router outage the person was here and
                // offline throughout: no settle, and the time the internet
                // takes to follow the router back is counted (2026-09-18).
                // Any other stretch (no gateway, an unknown router leg)
                // keeps the settle a machine re-joining a network needs,
                // and a seam of our own (`lose_sight`) clears the flag, so
                // a sleep keeps its settle too.
                if std::mem::take(&mut self.wan_lost_to_router) {
                    self.watch_wan.resume(now);
                    self.wan_router_return = Some(now);
                } else {
                    self.watch_wan.lost_sight(now);
                }
            }
            self.wan_watched = mark;
        } else {
            if std::mem::take(&mut self.local_unwatched) {
                self.watch_local.lost_sight(now);
            }
            self.local_watched = mark;
        }
    }

    /// Carry every wall-clock time the loop schedules by across a step of
    /// the wall clock, so each comes due when it would have without the
    /// step. Each is compared as `now - t >= period`, which a clock set back
    /// an hour keeps false for the hour: a hand-kept list of eight of them
    /// left the leave, connect and identity polls, `recent.json`, the update
    /// decision, the sign-in, the outage notice and the speed check's waits
    /// stopped. A wall-clock time added to the loop's state goes here, or
    /// into [`NOT_CARRIED`] with its reason: a test reads both against the
    /// structs' fields.
    ///
    /// What another type keeps is moved by that type at the same seam:
    /// the link watch and the sign-in-page watch start over through
    /// `lose_sight_across_hole`, and the heartbeat re-anchors itself.
    fn carry_across_step(&mut self, step_s: f64) {
        for t in [
            &mut self.last_minute_flush,
            &mut self.last_bench_eval,
            &mut self.last_prune,
            &mut self.last_live,
            &mut self.last_live_file,
            &mut self.last_recent,
            &mut self.last_version_check,
            &mut self.last_update_decision,
            &mut self.last_upload_try,
            &mut self.upload_not_before,
            &mut self.identity_checked_at,
            &mut self.leave_checked_at,
            &mut self.connect_checked_at,
            &mut self.update_ask_checked_at,
            &mut self.last_outage_notice,
            &mut self.last_busy,
            &mut self.last_station_at,
            &mut self.settings_seen.0,
        ] {
            carry(t, step_s);
        }
        for t in [
            &mut self.counting_since,
            &mut self.started_at,
            &mut self.lookup_checked_at,
            &mut self.asked_check,
            &mut self.nexthop_reader_at,
        ] {
            carry_opt(t, step_s);
        }
        for shown in [&mut self.updated, &mut self.updating] {
            if let Some((_, at)) = shown.as_mut() {
                carry(at, step_s);
            }
        }
        if let Some((_, at)) = self.version_inflight.as_mut() {
            carry(at, step_s);
        }
        // How fresh the last minute's internet leg is, which the index's
        // lag is scored from while it is.
        if let Some((at, _)) = self.minute_internet.as_mut() {
            carry(at, step_s);
        }
        if let Some((at, _)) = self.minute_tails.as_mut() {
            carry(at, step_s);
        }
        self.content.carry_across_step(step_s);
        self.modules.carry_across_step(step_s);
        if let Some(m) = self.sink_move.as_mut() {
            m.carry_across_step(step_s);
        }
        if let Some(u) = self.upload_inflight.as_mut() {
            u.carry_across_step(step_s);
        }
        if let Some(l) = self.leave_inflight.as_mut() {
            l.carry_across_step(step_s);
        }
        if let Some(c) = self.connect_inflight.as_mut() {
            c.carry_across_step(step_s);
        }
        if let Some(p) = self.sign_in_inflight.as_mut() {
            p.carry_across_step(step_s);
        }
        // A new router MAC held for ten seconds on the old clock would be
        // held for the step's length on the new one: it is held afresh.
        self.mac_hold = None;
    }

    /// Compare this pass with the last one on both clocks. A gap or a step
    /// is a seam: everything the outage machinery and the probe series hold
    /// from before it is dropped, and the loop's own wall-clock schedule is
    /// carried across a step.
    fn watch_seams(&mut self, now: f64) {
        self.awake = self.deps.clock.awake();
        let seam = self.seams.pass(now, self.awake);
        if self.legacy() {
            return;
        }
        let Some(seam) = seam else {
            return;
        };
        match seam {
            Seam::Gap { unwatched_s, .. } => {
                log::info!(
                    "not watching for {unwatched_s:.1} s: connection events across it are withdrawn"
                );
            }
            Seam::Step { step_s, .. } => {
                log::warn!(
                    "the wall clock was set by {step_s:+.1} s: nothing measured across the step is compared with what came after it"
                );
                self.carry_across_step(step_s);
            }
        }
        self.lose_sight_across_hole(seam.watched_until(), now);
        self.local.lock().map(|mut s| s.clear()).ok();
        for inst in self.internet.iter().chain(self.edge.iter()) {
            inst.series.lock().map(|mut s| s.clear()).ok();
            if let Some(p) = inst.phases.as_ref() {
                p.clear();
            }
        }
        self.counter_samples.clear();
        self.traffic.reset();
        self.recent_traffic.reset();
        self.forget_own_traffic();
        self.rates = (None, None);
        self.packet_rates = (None, None);
        self.loaded.store(false, Ordering::Relaxed);
        (self.last_minute_flush, self.skip_partial_minute) = arm_minute_flush(now);
    }

    /// Recovery is never suppressed.
    ///
    /// The wake window refuses to *open* a connection event, and that is
    /// right: a machine that has just come back sees the whole world
    /// reappear at once and none of what it sees is the ISP's doing.
    /// Closing one is not the same claim. A leg that has started answering
    /// is answering, whoever else was slow to wake, and refusing to say so
    /// leaves a false "Router unreachable" on a subscriber's screen for the
    /// length of the window — a result wrong in direction, which is not a
    /// result.
    ///
    /// So the window is one-way, and the sample floor with it: a *reply*
    /// inside the window is read, a *loss* inside it is not. That asymmetry
    /// is the whole point. Only a leg whose stream is fresh and answering
    /// closes anything here, so nothing is closed on the absence of
    /// evidence.
    fn close_recovered(&mut self, now: f64) {
        if self.local_events.open() {
            let answering = match self.local_probe.as_ref() {
                Some(p) if p.blocked().is_none() => {
                    leg::leg_state(&since(&self.local, leg::LEG_STREAM_WINDOW_S, now), now)
                        .is_some_and(|s| s.ok)
                }
                _ => false,
            };
            if answering {
                let mut sink = StoreSink {
                    store: &self.store,
                    notes: &mut self.notifications,
                    now,
                };
                self.local_events.up(now, &mut sink);
            }
        }
        if self.wan_events.open() {
            let answering = leg::leg_state(&self.total_since(leg::LEG_STREAM_WINDOW_S, now), now)
                .is_some_and(|s| s.ok);
            if answering {
                let mut sink = StoreSink {
                    store: &self.store,
                    notes: &mut self.notifications,
                    now,
                };
                self.wan_events.up(now, &mut sink);
                // The internet is back — or something answering for it is.
                // Ask the reachability check now rather than wait its hour.
                self.captive.request();
            }
        }
    }

    /// Port of `Daemon.watch_outages`.
    fn watch_outages(&mut self, now: f64) {
        self.follow_no_network();
        // A machine that has just come back sees the whole world reappear
        // at once, and none of what it sees in the next minute is the
        // ISP's doing: the radio is reassociating, the resolver is cold,
        // a VPN may be redialling. Opening a connection event here would
        // charge a subscriber's laptop waking up to their provider, which
        // is the wrong-in-direction class exactly. The cost of the window
        // is that a real outage which began while we were waking is
        // reported up to a minute late, from the moment we started
        // watching again — never from before it, which we did not see.
        //
        // It refuses *opening* only. An event already on the books is a
        // different matter: see [`Daemon::close_recovered`], which is the
        // half this window shipped without.
        if self.away.suppressed(now) {
            self.pending_local_disruptions.clear();
            self.pending_wan_disruptions.clear();
            self.last_local_ok_ts = None;
            self.last_wan_ok_ts = None;
            self.close_recovered(now);
            // Watched, and refusing to open: the seam that armed the window
            // already reset both watches, and the floor below keeps what
            // was sampled inside it out of every run. Not a skipped pass.
            self.sampling(false, now);
            self.sampling(true, now);
            return;
        }
        // …and the window is not enough on its own. The last seconds of the
        // stream are still samples taken while the machine was finding its
        // feet, and a leg watch reading across them would open an outage
        // dated *inside* the window we just refused to speak for. The floor
        // is where the window closed.
        let floor = self.away.event_floor();
        let after_the_window =
            |v: Vec<Sample>| -> Vec<Sample> { v.into_iter().filter(|s| s.t >= floor).collect() };
        // In time order, which `leg_state` needs: it reads the last element
        // as the newest. An unanswered ping is charged when its grace period
        // runs out, stamped when it was sent, and `Series::add` puts it
        // where that time belongs, behind no reply sent after it
        // (2026-09-23). The pooled internet stream is sorted in
        // `total_since`.
        let local_samples = after_the_window(since(&self.local, leg::LEG_STREAM_WINDOW_S, now));
        // No gateway probe, or one this machine will not let send: either
        // way the leg is unknown, never down. An instrument whose sends are
        // refused has learned nothing about the subscriber's network, and
        // calling its silence an outage — or a quiet router — reports our
        // own refusal as their fault.
        // Unless its refusals are being counted as lost probes: with the
        // Wi-Fi still associated and nothing getting out, the router behind
        // the access point is gone and its silence is the network's
        // (`follow_no_network`, design/blocked-and-no-network.md).
        let local = match self.local_probe.as_ref() {
            Some(p) if p.blocked().is_none() || p.control().refusals_count_as_lost() => {
                leg::leg_state(&local_samples, now)
            }
            _ => None,
        };
        let total = leg::leg_state(
            &after_the_window(self.total_since(leg::LEG_STREAM_WINDOW_S, now)),
            now,
        );
        let local_ok = local.map(|l| l.ok);

        let mut router_returning: Option<(f64, bool)> = None;
        if let Some(local) = local {
            self.sampling(false, now);
            let was_real_outage = self.local_events.real_outage();
            let was_quiet_gw = self.watch_local.down_since.is_some() && !was_real_outage;
            let was_down = self.watch_local.down_since.is_some();
            let prev_run_since = self.watch_local.run_since;
            let prev_resumed_at = self.watch_local.resumed_at;
            let prev_settle_until = self.watch_local.settle_until;
            let had_local_run = prev_run_since.is_some() || was_down;
            if local.ok && had_local_run && !was_quiet_gw {
                router_returning = Some((local.ts, was_real_outage));
            }
            let beyond_local: Vec<&Instrument> =
                self.internet.iter().chain(self.edge.iter()).collect();
            let mv = self.watch_local.sample(&local, now);
            let mut sink = StoreSink {
                store: &self.store,
                notes: &mut self.notifications,
                now,
            };
            match mv {
                Some(Move::Down) => {
                    let s = self.watch_local.down_since.unwrap_or(now);
                    let beyond = Self::any_replied_between(&beyond_local, s, now, now);
                    self.local_events.down(now, beyond, Some(s), &mut sink);
                }
                Some(Move::Up) => self.local_events.up(now, &mut sink),
                Some(Move::Disruption) => {
                    if let Some((began, ended)) = self.watch_local.blip.take() {
                        if !Self::any_replied_between(&beyond_local, began, ended, now) {
                            record_disruption(&self.store, LOCAL, began, ended);
                        }
                    }
                }
                None => {
                    if self.watch_local.down_since.is_some() {
                        let alive = Self::any_alive(&beyond_local, leg::OUTAGE_AFTER_S, now);
                        self.local_events.tick(now, alive, &mut sink);
                    }
                }
            }
            if !self.legacy() && local.ok && prev_resumed_at.is_none_or(|r| local.ts >= r) {
                let prev_ok = self.last_local_ok_ts;
                if mv.is_none() && !was_down && self.watch_local.run_since.is_none() {
                    let grace = self.local_grace_s();
                    maybe_queue_pending_disruption(
                        &mut self.pending_local_disruptions,
                        &local,
                        prev_run_since,
                        prev_resumed_at,
                        prev_settle_until,
                        prev_ok,
                        floor,
                        grace,
                        false,
                    );
                }
                self.last_local_ok_ts = Some(local.ts);
            }
        } else {
            self.unsampled(false, Self::router_unsampled_why);
        }
        if !self.legacy() && !self.local_unwatched {
            self.flush_pending_local_disruptions(now);
        }

        let gateway_quiet =
            self.watch_local.down_since.is_some() && !self.local_events.real_outage();
        // The internet side is judged only when the router's own leg
        // answered, or is merely a quiet gateway. The reference also judges
        // it when the router's leg is UNKNOWN (no gateway probe, its sends
        // refused, its stream stale), and that is the unknown folded into ok
        // (the 2026-09-13 audit, item 1): a Mac with Local Network access
        // denied never has a router leg, so a router reboot there opened
        // "router answers, nothing past it does" about a router nobody had
        // asked, and charged it to the ISP. Unknown is not ok. A departure
        // from the reference, recorded in `design/unwatched-time.md`.
        let judge_internet = if self.legacy() {
            local_ok != Some(false) || gateway_quiet
        } else {
            local_ok == Some(true) || gateway_quiet
        };
        let Some(total) = total.filter(|_| judge_internet) else {
            self.unsampled(true, |d| d.internet_unsampled_why(local_ok, judge_internet));
            // Whatever kept it unsampled last is what it resumes from.
            self.wan_lost_to_router = local_ok == Some(false) && self.local_events.real_outage();
            if !self.legacy() && !self.wan_unwatched {
                self.flush_pending_wan_disruptions(now);
            }
            return;
        };
        // An internet loss run that started while the router leg was losing
        // belongs to the router leg, even when the drop was shorter than
        // `UNWATCHED_AFTER_S` (6 s) so `wan_unwatched` never tripped. Reset
        // `watch_wan` to gate on samples sent at or after the router's return
        // whenever no `wan` outage is already open (DIAGS-3, 2026-12-05).
        if let Some((returned_at, was_real_outage)) = router_returning {
            if !self.legacy() && !self.wan_events.open() && !self.wan_unwatched {
                self.watch_wan.resume(returned_at);
                self.last_wan_ok_ts = None;
                if was_real_outage {
                    self.wan_router_return = Some(returned_at);
                }
            }
        }
        self.sampling(true, now);
        let was_wan_down = self.watch_wan.down_since.is_some();
        let prev_wan_run_since = self.watch_wan.run_since;
        let prev_wan_resumed_at = self.watch_wan.resumed_at;
        let prev_wan_settle_until = self.watch_wan.settle_until;
        let internet: Vec<&Instrument> = self.internet.iter().collect();
        let mv = self.watch_wan.sample(&total, now);
        let mut sink = StoreSink {
            store: &self.store,
            notes: &mut self.notifications,
            now,
        };
        match mv {
            Some(Move::Down) => {
                let s = self.watch_wan.down_since.unwrap_or(now);
                let beyond = Self::any_replied_between(&internet, s, now, now);
                // Dated from the router's return (the resume clamps a run
                // that began while the router was down to exactly then):
                // the internet never came back after the router did.
                let not_back = self.wan_router_return.take().is_some_and(|r| s <= r)
                    && !beyond
                    && self.wan_events.wording.leg == leg::WAN.leg;
                if not_back {
                    self.wan_events.down_not_back(now, s, &mut sink);
                } else {
                    self.wan_events.down(now, beyond, Some(s), &mut sink);
                }
            }
            Some(Move::Up) => {
                self.wan_events.up(now, &mut sink);
                // Back, or something answering for it: ask now.
                self.captive.request();
            }
            Some(Move::Disruption) => {
                if let Some((began, ended)) = self.watch_wan.blip.take() {
                    if !Self::any_replied_between(&internet, began, ended, now) {
                        if self.legacy()
                            || gateway_quiet
                            || self.router_answered_throughout(began, ended, now)
                        {
                            record_disruption(&self.store, self.wan_events.wording, began, ended);
                        } else {
                            // Faster internet probes (e.g. TCP at 2.0 s) can
                            // time out before the router ICMP echo's grace
                            // period expires (2.25 s at 0.5 s cadence); wait
                            // until the router leg's delayed losses have landed.
                            let grace = f64::max(self.wan_grace_s(), self.local_grace_s());
                            self.pending_wan_disruptions.push(PendingDisruption {
                                after: f64::max(floor, began),
                                after_inclusive: true,
                                up_to: ended,
                                due: ended + grace + TICK_S,
                                gateway_quiet: false,
                            });
                        }
                    }
                }
            }
            None => {
                if self.watch_wan.down_since.is_some() {
                    let alive = Self::any_alive(&internet, leg::OUTAGE_AFTER_S, now);
                    self.wan_events.tick(now, alive, &mut sink);
                }
            }
        }
        if !self.legacy() && total.ok && prev_wan_resumed_at.is_none_or(|r| total.ts >= r) {
            let prev_ok = self.last_wan_ok_ts;
            if mv.is_none() && !was_wan_down && self.watch_wan.run_since.is_none() {
                let grace = f64::max(self.wan_grace_s(), self.local_grace_s());
                maybe_queue_pending_disruption(
                    &mut self.pending_wan_disruptions,
                    &total,
                    prev_wan_run_since,
                    prev_wan_resumed_at,
                    prev_wan_settle_until,
                    prev_ok,
                    floor,
                    grace,
                    gateway_quiet,
                );
            }
            self.last_wan_ok_ts = Some(total.ts);
        }
        if !self.legacy() && !self.wan_unwatched {
            self.flush_pending_wan_disruptions(now);
        }
    }

    fn local_grace_s(&self) -> f64 {
        let interval = self.probe_config.probe_interval_ms as f64 / 1000.0;
        hopsense_core::probe::pending_grace_s(interval)
    }

    fn wan_grace_s(&self) -> f64 {
        let interval = self.probe_config.probe_interval_ms as f64 / 1000.0;
        let seated = self.bench.active_keys();
        let mut grace = 0.0_f64;
        for inst in self.internet.iter().filter(|i| seated.contains(&i.cfg.key)) {
            let g = match inst.cfg.kind {
                Kind::Icmp => hopsense_core::probe::pending_grace_s(interval),
                Kind::Tcp => hopsense_core::probe::tcp::CONNECT_TIMEOUT_S,
                Kind::Quic => hopsense_core::probe::quic::DEADLINE_S,
                Kind::Dns | Kind::Http | Kind::DnsCommon => continue,
            };
            grace = f64::max(grace, g);
        }
        if grace > 0.0 {
            grace
        } else {
            self.local_grace_s()
        }
    }

    /// Whether the router probe answered throughout `[began, ended)` with no
    /// recorded loss and, while delayed losses may still be in flight, no
    /// reply gap wide enough to hide a router drop (2026-12-06).
    fn router_answered_throughout(&self, began: f64, ended: f64, now: f64) -> bool {
        let active = self
            .local_probe
            .as_ref()
            .is_some_and(|p| p.blocked().is_none() || p.control().refusals_count_as_lost());
        if !active {
            return false;
        }
        let local_interval = self.probe_config.probe_interval_ms as f64 / 1000.0;
        let lookback = f64::max(
            leg::LEG_STREAM_WINDOW_S,
            now - began + local_interval * 2.0 + 2.0,
        );
        let samples = since(&self.local, lookback, now);
        let mut prev_sample: Option<(f64, bool)> = None;
        let mut saw_reply = false;
        let mut replied_at_began = false;
        let mut prev_reply_t: Option<f64> = None;
        let mut max_gap = 0.0_f64;
        for s in samples {
            if s.t < began {
                prev_sample = Some((s.t, s.rtt.is_some()));
                if s.rtt.is_some() {
                    prev_reply_t = Some(s.t);
                }
                continue;
            }
            if s.t >= ended {
                break;
            }
            if s.rtt.is_none() {
                return false;
            }
            if s.t == began {
                replied_at_began = true;
            }
            saw_reply = true;
            if let Some(pt) = prev_reply_t {
                max_gap = f64::max(max_gap, s.t - pt);
            }
            prev_reply_t = Some(s.t);
        }
        let straddling_loss = !replied_at_began
            && prev_sample.is_some_and(|(t, ok)| !ok && began - t <= local_interval + TICK_S);
        if !saw_reply || straddling_loss {
            return false;
        }
        if now < ended + self.local_grace_s() {
            if let Some(pt) = prev_reply_t {
                max_gap = f64::max(max_gap, ended - pt);
            }
            let gap_limit = f64::max(leg::DISRUPTION_AFTER_S, local_interval * 1.5);
            if max_gap >= gap_limit {
                return false;
            }
        }
        true
    }

    fn has_covering_event(&self, leg: &str, began: f64, ended: f64) -> bool {
        let began_i = began as i64;
        let ended_i = i64::max(ended as i64, began_i + 1);
        let Ok(events) = self.store.events_between(began_i, ended_i, 64) else {
            return false;
        };
        events.iter().any(|e| {
            e.leg == leg
                && (e.kind == "disruption" || e.kind == "outage")
                && e.ts < ended_i
                && e.ended_ts.is_none_or(|end| end > began_i)
        })
    }

    fn flush_pending_local_disruptions(&mut self, now: f64) {
        if self.pending_local_disruptions.is_empty() {
            return;
        }
        let mut due = Vec::new();
        self.pending_local_disruptions.retain(|p| {
            if now >= p.due {
                due.push(*p);
                false
            } else {
                true
            }
        });
        if due.is_empty() {
            return;
        }
        let beyond_local: Vec<&Instrument> = self.internet.iter().chain(self.edge.iter()).collect();
        for p in due {
            let span = f64::max(leg::LEG_STREAM_WINDOW_S, now - p.after + 1.0);
            let samples = since(&self.local, span, now);
            for (began, ended, lost) in
                closed_loss_runs(&samples, p.after, p.after_inclusive, p.up_to)
            {
                if leg::felt(lost, began, ended)
                    && !Self::any_replied_between(&beyond_local, began, ended, now)
                    && !self.has_covering_event(LOCAL.leg, began, ended)
                {
                    record_disruption(&self.store, LOCAL, began, ended);
                }
            }
        }
    }

    fn flush_pending_wan_disruptions(&mut self, now: f64) {
        if self.pending_wan_disruptions.is_empty() {
            return;
        }
        let mut due = Vec::new();
        self.pending_wan_disruptions.retain(|p| {
            if now >= p.due {
                due.push(*p);
                false
            } else {
                true
            }
        });
        if due.is_empty() {
            return;
        }
        let internet: Vec<&Instrument> = self.internet.iter().collect();
        for p in due {
            let span = f64::max(leg::LEG_STREAM_WINDOW_S, now - p.after + 1.0);
            let samples = self.total_since(span, now);
            for (began, ended, lost) in
                closed_loss_runs(&samples, p.after, p.after_inclusive, p.up_to)
            {
                if leg::felt(lost, began, ended)
                    && !Self::any_replied_between(&internet, began, ended, now)
                    && (p.gateway_quiet || self.router_answered_throughout(began, ended, now))
                    && !self.has_covering_event(self.wan_events.wording.leg, began, ended)
                {
                    record_disruption(&self.store, self.wan_events.wording, began, ended);
                }
            }
        }
    }

    /// The network the samples are taken on, or `None` without a gateway:
    /// the wire carries `network: null` then, never an "unknown" kind.
    ///
    /// Two labels ride along with the identity. The gateway is the
    /// subscriber's own LAN address, which a support desk reads out loud.
    /// The public address is what the internet saw of us at the last
    /// content check, and it belongs to the network it was fetched on: a
    /// different fingerprint drops it, which is the reference's rule that
    /// the route is what invalidates the address.
    pub(crate) fn network(&self) -> Option<Network> {
        let route = self.route.as_ref()?;
        // Read once a tick for every caller in it (`read_gateway_mac`).
        // Asked before the tick has read this route (the first tick, a
        // test), it reads now.
        let mac = match self.remembered_gateway_mac(route) {
            Some(mac) => mac,
            None if self.tick_gateway_mac(route).is_some() => String::new(),
            None => self
                .deps
                .net
                .gateway_mac(route)
                .filter(|mac| hopsense_core::platform::usable_mac(mac))
                .unwrap_or_default(),
        };
        self.network_from_gateway(route, &mac)
    }

    /// The gateway's hardware address, read once a tick for every reader in
    /// it. `network()` is asked several times a publication, and each read
    /// was `arp -n` on a Mac: a process about four times a second, a
    /// millisecond of CPU each (2026-10-14).
    fn read_gateway_mac(&mut self) {
        let Some(route) = self.route.as_ref() else {
            return;
        };
        let mac = self
            .deps
            .net
            .gateway_mac(route)
            .filter(|mac| hopsense_core::platform::usable_mac(mac));
        if let Some(mac) = &mac {
            self.gateway_mac_seen = Some((route.gateway, route.iface.clone(), mac.clone()));
        }
        self.gateway_mac_tick = Some((route.gateway, route.iface.clone(), mac));
    }

    /// This tick's reading on this very route: `Some(None)` when it was read
    /// and gave nothing usable, `None` when it has not been read.
    fn tick_gateway_mac(&self, route: &platform::Route) -> Option<Option<&str>> {
        self.gateway_mac_tick
            .as_ref()
            .filter(|(gw, iface, _)| *gw == route.gateway && *iface == route.iface)
            .map(|(_, _, mac)| mac.as_deref())
    }

    /// The MAC last read on this very route (`gateway_mac_seen`).
    fn remembered_gateway_mac(&self, route: &platform::Route) -> Option<String> {
        self.gateway_mac_seen
            .as_ref()
            .filter(|(gw, iface, _)| *gw == route.gateway && *iface == route.iface)
            .map(|(_, _, mac)| mac.clone())
    }

    /// What this reading hashes to, before asking whose network that is.
    fn gateway_fingerprint(&self, route: &platform::Route, mac: &str) -> Option<String> {
        Some(fingerprint::fingerprint(
            &self.identity.salt,
            &route.gateway?.to_string(),
            mac,
            &route.iface_id,
            route.kind.as_str(),
        ))
    }

    /// The route `network_fp` was reached by, and that network's fingerprint.
    fn network_on(&self, route: &platform::Route) -> Option<&String> {
        self.network_route
            .as_ref()
            .filter(|(gw, iface)| *gw == route.gateway && *iface == route.iface)
            .and(self.network_fp.as_ref())
    }

    fn network_from_gateway(&self, route: &platform::Route, mac: &str) -> Option<Network> {
        let gw = route.gateway?.to_string();
        let fingerprint = match self.network_on(route) {
            // A new MAC is this network until `watch_network` says otherwise.
            Some(fp) => fp.clone(),
            None => {
                let raw = self.gateway_fingerprint(route, mac)?;
                self.same_network.resolve(&raw).to_string()
            }
        };
        let public = match &self.public {
            Some((fp, addr)) if *fp == fingerprint => Some(addr.clone()),
            _ => None,
        };
        Some(Network {
            kind: fingerprint::network_kind(&gw),
            fingerprint,
            gateway: Some(gw),
            public,
        })
    }

    /// The minute's link: the latest reading, and on Wi-Fi the air around it
    /// read once for this minute, recorded and judged by nothing (no score,
    /// case or sentence reads it while a busy channel is said nowhere). The
    /// station counters are windowed against the previous minute's.
    fn minute_link(&mut self) -> Link {
        let mut link = self.link();
        let Some(route) = self
            .route
            .clone()
            .filter(|r| r.kind == platform::IfaceKind::Wifi)
        else {
            self.last_station = None;
            return link;
        };
        let Some(air) = self
            .deps
            .net
            .air_report(&route, self.link_watch.latest.as_ref())
        else {
            return link;
        };
        let window = match (&self.last_station, &air.station) {
            (Some(prev), Some(now)) => wifi::station_window(prev, now),
            _ => (None, None),
        };
        self.last_station = air.station.clone();
        self.last_station_at = self.deps.clock.now();
        wifi::apply_air(&mut link, &air, window);
        link
    }

    /// The network's name and the person's name for the access point, for
    /// this computer's own surfaces (`live.json`), never the minute row:
    /// nothing off Wi-Fi or with neither known.
    fn link_names(&self) -> Option<crate::live::LinkNames> {
        let route = self.route.as_ref()?;
        if route.kind != platform::IfaceKind::Wifi {
            return None;
        }
        let latest = self.link_watch.latest.as_ref()?;
        let names = crate::live::LinkNames {
            ssid: latest.ssid.clone(),
            ap_name: latest
                .bssid
                .as_deref()
                .and_then(|b| self.link_watch.ap_names.get(b))
                .map(str::to_string),
        };
        (names.ssid.is_some() || names.ap_name.is_some()).then_some(names)
    }

    /// The station counters the last minute read, while the link is still
    /// Wi-Fi: `minute_link` forgets them off Wi-Fi.
    fn live_station(&self) -> Option<crate::live::LiveStation> {
        let st = self.last_station.as_ref()?;
        let wifi = self
            .route
            .as_ref()
            .is_some_and(|r| r.kind == platform::IfaceKind::Wifi);
        // A driver that keeps no retries reports zero for good: after
        // enough frames that zero is not a count (`wifi::station_window`'s
        // rule), and it is not published as one.
        let unkept = st.tx_retries == Some(0)
            && st
                .tx_packets
                .is_some_and(|p| p >= wifi::RETRIES_UNKEPT_AFTER_FRAMES);
        wifi.then_some(crate::live::LiveStation {
            read_ts: self.last_station_at,
            tx_packets: st.tx_packets,
            tx_retries: st.tx_retries.filter(|_| !unkept),
            tx_failed: st.tx_failed,
            beacon_loss: st.beacon_loss,
        })
    }

    fn link(&self) -> Link {
        match &self.route {
            Some(r) if r.kind == platform::IfaceKind::Wifi => {
                wifi::link_of(self.link_watch.latest.as_ref())
            }
            Some(r) => Link::of_kind(r.kind.as_str()),
            None => Link::other(),
        }
    }

    /// Once a second: read the Wi-Fi link and feed the watch.
    fn sample_link(&mut self, now: f64) {
        let Some(route) = self.route.clone() else {
            return;
        };
        if route.kind != platform::IfaceKind::Wifi {
            return;
        }
        // Read only when the watch takes a reading: every other tick's was
        // read and dropped, and on Linux each was a process (`iw`), 86,000 a
        // day for nothing (2026-10-14). The signal strip's five-second
        // buckets need one a second.
        if !self.link_watch.due(now) {
            return;
        }
        let info = self.deps.net.wifi_link(&route);
        if let Some(dbm) = info.as_ref().and_then(|l| l.rssi_dbm) {
            self.sig_readings.push_back((now, dbm));
        }
        while self
            .sig_readings
            .front()
            .is_some_and(|&(t, _)| t < now - hopsense_core::recent::RECENT_WINDOW_S)
        {
            self.sig_readings.pop_front();
        }
        let traffic = self.rates.0.unwrap_or(0.0) + self.rates.1.unwrap_or(0.0);
        if self.ap_inventory.refresh(now) {
            self.link_watch.ap_names = self.ap_inventory.names();
        }
        self.link_watch
            .sample(now, info.as_ref(), traffic, &self.store);
        // The same machine on the other band is another link: a MacBook Air
        // came back to 5 GHz and kept being judged on the checks it ran on
        // 2.4 GHz for another hour (2026-09-23). A prompt check, once the
        // new association has settled, as after a network change.
        // Not more often than the cadence's own floor: a laptop at the edge
        // of its 5 GHz range can change band every few minutes, and each
        // check costs tens of megabytes.
        let floor = CONTENT_INTERVAL_MIN_FLOOR as f64 * 60.0;
        if self.link_watch.band_changed.take().is_some()
            && self.content.running.is_none()
            && now - self.content.last_test >= floor
        {
            log::info!("band changed: checking again");
            self.content.boost_at = Some(now + CONTENT_AFTER_NETWORK_CHANGE_S);
        }
    }

    // ------------------------------------------------------- content check

    /// The platform said metered, or the network is a phone: one rule,
    /// `fingerprint::metered_on`, for the content check and the wire alike.
    /// The platform's answer about this route stands for
    /// `CONTENT_METERED_REUSE_S` unless `fresh` asks for one from this tick.
    fn metered_now(&mut self, now: f64, fresh: bool) -> bool {
        let Some(route) = &self.route else {
            return false;
        };
        let platform = match &self.content.metered_asked {
            Some((at, about, answer))
                if about == route
                    && (*at == now
                        || (!fresh && (0.0..CONTENT_METERED_REUSE_S).contains(&(now - at)))) =>
            {
                *answer
            }
            _ => {
                let answer = self.deps.net.metered(route);
                self.content.metered_asked = Some((now, route.clone(), answer));
                answer
            }
        };
        fingerprint::metered_on(platform, self.network().map(|n| n.kind))
    }

    /// Whether a due speed check is held back as metered: [`Self::metered_now`],
    /// unless the person turned metered checks on (`crate::settings`), and
    /// then the platform is not even asked.
    fn check_metered(&mut self, now: f64, fresh: bool) -> bool {
        !self.settings.metered_checks && self.metered_now(now, fresh)
    }

    /// A due check given up because someone's phone is paying for the link:
    /// skipped, not shrunk.
    fn skip_metered_check(&mut self, now: f64) {
        if !self.content.skipped_metered {
            log::info!("content check skipped: metered connection");
            self.content.skipped_metered = true;
        }
        self.finish_ask(now, "metered");
        self.content.boost_at = None;
        self.content.last_test = now;
        // The wait for the link to settle was this check's: the next one
        // starts its own.
        self.content.waiting_since = None;
    }

    /// The panel's "Run a speed check" (`panel-request.json`, written whole
    /// by the panel): taken once, and the check made due now. It still
    /// waits for what any check waits for (a settled link, no outage, a
    /// network, not a metered one), and `live.json` says which. A request
    /// left while the agent was not running is not someone waiting now.
    fn take_panel_request(&mut self, now: f64) {
        let path = self.state_dir.join(PANEL_REQUEST);
        let Ok(mut file) = std::fs::File::open(&path) else {
            return;
        };
        let read = hopsense_core::wire::read_capped(&mut file, 4096);
        drop(file);
        let _ = std::fs::remove_file(&path);
        #[derive(serde::Deserialize)]
        struct Request {
            kind: String,
            t: f64,
        }
        let Ok((bytes, false)) = read else {
            return;
        };
        let Ok(req) = serde_json::from_slice::<Request>(&bytes) else {
            return;
        };
        if req.kind != "content-check"
            || !req.t.is_finite()
            || now - req.t > 600.0
            || req.t - now > 60.0
        {
            return;
        }
        log::info!("content check asked for from the panel");
        self.content.asked = Some(req.t);
        self.content.outcome = None;
        let cc = &self.probe_config.content_check;
        if !cc.enabled || cc.engine != "cloudflare" {
            self.finish_ask(now, "disabled");
        } else if self.paused {
            self.finish_ask(now, "paused");
        } else if self.content.running.is_none() {
            self.content.boost_at = Some(now);
        }
    }

    /// The asked-for check is over, one way or another.
    fn finish_ask(&mut self, now: f64, result: &str) {
        if let Some(asked) = self.content.asked.take() {
            self.content.outcome = Some(crate::live::CheckOutcome {
                asked,
                at: now,
                result: result.to_string(),
            });
        }
    }

    /// What an asked-for check that has not started is waiting for.
    fn check_waiting_for(&self) -> Option<String> {
        self.content.asked?;
        if self.content.running.is_some() {
            return None;
        }
        Some(
            if self.paused {
                "paused"
            } else if self.watch_wan.down_since.is_some() || self.watch_local.down_since.is_some() {
                "outage"
            } else if self.nowhere_to_check() {
                "no-network"
            } else if self.content.waiting_since.is_some() {
                "settling"
            } else {
                "starting"
            }
            .to_string(),
        )
    }

    /// How long the machine has been awake without a break: since watching
    /// last resumed after a hole. Unbounded before the first hole: an agent
    /// that has just started was started by a boot, a login or an update,
    /// on a machine somebody is using, and not by a wake it slept through.
    fn awake_for(&self, now: f64) -> f64 {
        self.awake_since.map_or(f64::INFINITY, |since| now - since)
    }

    /// The internet leg the index's lag is scored from, and the seconds it
    /// covers: the last flushed minute's while it is at most
    /// `SCORED_MINUTE_FRESH_S` old, which is the row the sink scores, and
    /// the live window's before the first minute or after a gap, so a score
    /// does not vanish while a minute fills.
    fn scored_internet<'a>(&'a self, now: f64, live: &'a Stats) -> (f64, &'a Stats) {
        match &self.minute_internet {
            Some((at, stats)) if now - at <= SCORED_MINUTE_FRESH_S => {
                (MINUTE_STATS_WINDOW_S, stats)
            }
            _ => (LIVE_STATS_WINDOW_S, live),
        }
    }

    /// Whether an ISP-edge instrument measures the subscriber's ISP right
    /// now. Not through a VPN (the edge is behind the tunnel), and not on a
    /// phone's hotspot, where the edge is reached through the phone's
    /// mobile network: its split would be the carrier's leg, and the sink
    /// named it "your ISP's network" (scoring-review 5, 2026-09-23). The
    /// agent used to drop the edge for a VPN only.
    fn edge_is_the_isps(&self) -> bool {
        !self.edge_tunnelled
            && !self
                .network()
                .is_some_and(|n| n.kind == hopsense_core::wire::NetworkKind::Tether)
    }

    /// No network for a speed check to run on, or to file its result under.
    /// `route` keeps the last network while there is no default route, and
    /// an outage withdrawn across a seam clears `down_since`, so neither
    /// says the network is gone: `route_present` and `no_network` do. A
    /// check started without a route was stored as that network's failed
    /// check (twice in a week on a mesh that moved a laptop between bands,
    /// 2026-11-08).
    fn nowhere_to_check(&self) -> bool {
        self.route.is_none() || !self.route_present || self.no_network()
    }

    // ------------------------------------------------------------ modules

    /// The capacity module's settings while it may run on this machine:
    /// a server (decided by the machine, never the sink) whose sink
    /// switched it on to Cloudflare, and whose person has not turned it
    /// off. `None` on every other install, which then spends nothing on
    /// modules beyond this question.
    fn capacity_wanted(&self) -> Option<&hopsense_core::wire::CapacityCfg> {
        // A revoked agent, or one its sink refused as too old, uploads
        // nothing: a run would spend the day's allowance on records no
        // sink receives.
        if !self.server_mode || self.revoked || self.too_old {
            return None;
        }
        let cfg = crate::modules::runner::capacity_wanted(&self.probe_config.modules)?;
        self.module_decision("capacity", true).runs.then_some(cfg)
    }

    /// The rule (`hopsense_core::modules::decide`) for one module on this
    /// install, with the person's choice as the store holds it. Asked only
    /// once the sink's section has it on, or for a module that is local.
    fn module_decision(&self, name: &str, sink_on: bool) -> hopsense_core::modules::Decision {
        use hopsense_core::modules::{self as m, Here, Inputs};
        let here = Here::this(self.server_mode);
        let manifest = m::manifest(name).expect("a module this build lists");
        // Cheapest first: a module this install cannot run is decided
        // without reading the store.
        let choice = if manifest.availability(here).is_ok() {
            self.modules
                .switch
                .choice(&self.store, name, self.deps.clock.now())
        } else {
            m::Choice::Unset
        };
        m::decide(
            manifest,
            here,
            Inputs {
                choice,
                sink_on: sink_on && !self.revoked && !self.too_old,
                server: self.server_mode,
                enrolled: self.identity.enrolled(),
            },
        )
    }

    /// The envelope's `modules_said`: for each module the sink serves this
    /// machine, the person's answer. `None` when it serves none.
    pub(crate) fn modules_said(&self) -> Option<std::collections::BTreeMap<String, String>> {
        let said: std::collections::BTreeMap<String, String> =
            hopsense_core::modules::served(&self.probe_config.modules)
                .into_iter()
                .filter_map(|name| {
                    let d = self.module_decision(name, true);
                    Some((name.to_string(), d.said?.word().to_string()))
                })
                .collect();
        (!said.is_empty()).then_some(said)
    }

    /// The panel's module switch (`modules-request.json`): the choice kept
    /// in the store, the answer written for the panel to read back, and a
    /// module the person turned off stopped on this tick.
    fn take_modules_request(&mut self, now: f64) {
        use hopsense_core::modules as m;
        if now - self.modules.switch.request_checked_at < crate::modules::switch::REQUEST_EVERY_S {
            return;
        }
        self.modules.switch.request_checked_at = now;
        let req = match m::take(&self.state_dir, now as i64) {
            m::Taken::Nothing => return,
            m::Taken::Discarded(why) => {
                log::warn!("modules: {why}");
                return;
            }
            m::Taken::Request(r) => r,
        };
        let outcome = m::answer(
            &self.store,
            m::Here::this(self.server_mode),
            &req,
            now as i64,
        );
        self.modules.switch.forget();
        match (&req.name, req.on, outcome.ok) {
            (Some(name), Some(on), true) => {
                log::info!(
                    "modules: {name} turned {} from the panel",
                    if on { "on" } else { "off" }
                )
            }
            (_, _, true) => log::info!("modules: the panel's line was seen"),
            (_, _, false) => {
                log::info!("modules: the panel's request not kept: {}", outcome.message)
            }
        }
        if let Err(e) = m::write_outcome(&self.state_dir, &outcome) {
            log::warn!("modules: the answer was not written: {e}");
        }
        self.modules_reconfigured();
    }

    /// Whether the content check is running, or will be due within `s`
    /// seconds: a capacity run and the check never overlap.
    fn content_due_within(&self, now: f64, s: f64) -> bool {
        if self.content.running.is_some() || self.content.asked.is_some() {
            return true;
        }
        let cc = &self.probe_config.content_check;
        if !cc.enabled || cc.engine != "cloudflare" {
            return false;
        }
        let interval = self.settings.check_every_min(cc.interval_min) as f64 * 60.0;
        now + s - self.content.last_test >= interval
            || self.content.boost_at.is_some_and(|b| now + s >= b)
    }

    /// A due run given up until the next interval: on a metered link, or
    /// with the day's allowance spent or unreadable. Not tried again every
    /// tick, because asking whether a link is metered is a helper program
    /// on Linux and the allowance a store read.
    fn skip_module_run(&mut self, now: f64, why: &str) {
        log::info!("capacity run skipped: {why}");
        self.note_module_run(now);
    }

    /// The last run's start (or skip), kept for a restart.
    fn note_module_run(&mut self, now: f64) {
        self.modules.last_run = now;
        let _ = self
            .store
            .meta_set(crate::modules::runner::META_LAST_RUN, &now.to_string());
    }

    /// A due capacity run given up by a guard that is asked once an
    /// interval (a metered link, the day's allowance): the schedule's until
    /// its next interval ([`Self::skip_module_run`]), a one-shot for good.
    fn skip_capacity(
        &mut self,
        now: f64,
        scheduled: bool,
        once: Option<&hopsense_core::wire::CapacityOnce>,
        why: &str,
    ) {
        if let Some(once) = once {
            log::info!("capacity one-shot given up: {why}");
            self.modules.onces.mark(&self.store, once);
        }
        if scheduled {
            self.skip_module_run(now, why);
        }
    }

    /// Start a capacity run when one is due and every guard holds:
    /// the content check's guards and stricter ones. Cheapest first:
    /// on a machine with no module switched on this is one comparison.
    ///
    /// Due is the schedule's `every_min` inside its `window`, or a one-shot
    /// the sink asked for (`capacity@3`, design/modules.md) before its
    /// `until` and not yet run, at any hour: the same guards hold it, and it
    /// is kept as run before its first part, so it never runs twice. Its
    /// run counts as the schedule's last.
    fn maybe_module_run(&mut self, now: f64) {
        use crate::modules::{budget, runner};
        let Some(cfg) = self.capacity_wanted() else {
            return;
        };
        if self.modules.is_running() {
            return;
        }
        let scheduled = now - self.modules.last_run >= f64::from(cfg.every_min) * 60.0;
        let live = cfg.once.as_ref().is_some_and(|o| o.live(now));
        if !scheduled && !live {
            return;
        }
        let window = cfg.window.clone();
        let daily_mb = cfg.daily_mb;
        // The section `capacity_wanted` answered, read by field so the
        // ledger can be asked beside it; cloned only when it is to run.
        let once = self
            .probe_config
            .modules
            .capacity
            .as_ref()
            .and_then(|c| c.once.as_ref())
            .filter(|o| live && !self.modules.onces.done(&self.store, o))
            .cloned();
        if !scheduled && once.is_none() {
            return;
        }
        // Never beside the content check, nor while it is about to run.
        if self.content_due_within(now, runner::CONTENT_CLEAR_S) {
            return;
        }
        // Not during an outage, not through a tunnel, not without a
        // network to file the result under.
        if self.watch_wan.down_since.is_some()
            || self.watch_local.down_since.is_some()
            || self.vpn.is_some()
            || self.mac_hold.is_some()
            || self.nowhere_to_check()
        {
            return;
        }
        // Awake and running long enough, as the content check's record
        // counts it: an agent just started is not yet a settled machine.
        let started = self.started_at.unwrap_or(now);
        if self.awake_for(now).min(now - started) < CONTENT_AWAKE_BEFORE_S {
            return;
        }
        // Not over this machine's own traffic.
        if now - self.last_busy < CONTENT_QUIET_S {
            return;
        }
        let Some(network) = self.network() else {
            return;
        };
        if network.kind == hopsense_core::wire::NetworkKind::Tether {
            return;
        }
        let tz = self.deps.net.tz_offset_s();
        // A one-shot is for now: the window holds only the schedule.
        if once.is_none() && !runner::inside_window(window.as_deref(), now, tz) {
            return;
        }
        // This tick's answer: a run is about to start on it, and the
        // question is asked at most once an interval.
        if self.metered_now(now, true) {
            self.skip_capacity(now, scheduled, once.as_ref(), "metered connection");
            return;
        }
        let Some(mut budget) =
            budget::Budget::load(&self.store, &budget::today(now as i64, tz.unwrap_or(0)))
        else {
            self.skip_capacity(
                now,
                scheduled,
                once.as_ref(),
                "the day's allowance could not be read",
            );
            return;
        };
        let left = budget.left(daily_mb);
        if left < runner::MIN_LEFT {
            self.skip_capacity(
                now,
                scheduled,
                once.as_ref(),
                "the day's allowance is spent",
            );
            return;
        }
        // The one-shot is kept as run before anything is charged or sent: a
        // mark the store refused would let a restart run it again, so it
        // runs only on a kept mark (and is never tried again here).
        let once = match once {
            Some(o) if !self.modules.onces.mark(&self.store, &o) => {
                log::info!("capacity one-shot given up: it could not be kept");
                if !scheduled {
                    return;
                }
                None
            }
            once => once,
        };
        let Some(cfg) = self.capacity_wanted() else {
            return;
        };
        let plans = runner::plans(cfg, left);
        if plans.is_empty() {
            return;
        }
        if !self.heavy_allowed("a capacity run") {
            return;
        }
        log::info!(
            "{}{}",
            runner::start_line(cfg, &plans),
            if once.is_some() { "; one-shot" } else { "" }
        );
        // The first part's allowance is charged before it starts.
        let first = plans[0].max_bytes;
        budget.add(first);
        if !budget.save(&self.store) {
            if once.is_some() {
                log::info!("capacity one-shot given up: the day's allowance could not be kept");
            }
            if scheduled {
                self.skip_module_run(now, "the day's allowance could not be kept");
            }
            return;
        }
        let stop = Arc::new(AtomicBool::new(false));
        let ticket = self.deps.capacity.start(plans.clone(), stop.clone());
        ticket.proceed();
        self.note_module_run(now);
        self.modules.running = Some(runner::Running {
            ticket,
            stop,
            started: now,
            fingerprint: network.fingerprint.clone(),
            network,
            budget,
            plans,
            next: 1,
            in_flight: Some(first),
            last_ts: None,
            once: once.map(|o| o.id),
            stopped_by: None,
            named: false,
            daily_mb,
            said: Vec::new(),
            used: 0,
        });
    }

    /// Stop a run a guard no longer allows (checked every tick: the
    /// network changed, a tunnel came up, an outage opened, the machine
    /// slept), and take its finished parts: each a record, stored and
    /// queued, and its bytes charged to the day as it ends.
    fn poll_module_run(&mut self, now: f64) {
        let Some(run) = self.modules.running.as_ref() else {
            return;
        };
        let started = run.started;
        let fingerprint = run.fingerprint.clone();
        let guard = if self.revoked {
            Some("revoked")
        } else if self.too_old {
            Some("too-old")
        } else if self.capacity_wanted().is_none() {
            // Switched off, by the sink or by the person (`modules off`
            // from a terminal is seen here within a second).
            Some("off")
        } else if self.watch_wan.down_since.is_some() || self.watch_local.down_since.is_some() {
            Some("outage")
        } else if self.vpn.is_some() {
            Some("vpn")
        } else if self.nowhere_to_check() {
            Some("no-network")
        } else if self.mac_hold.is_some()
            || self.network().map(|n| n.fingerprint).as_deref() != Some(fingerprint.as_str())
        {
            Some("network-changed")
        } else if self.awake_for(now) < now - started {
            Some("asleep")
        } else {
            None
        };
        if let Some(guard) = guard {
            self.modules.stop_capacity(guard);
        }
        // The day's allowance as now set: lowered during a run, it holds
        // for the parts still to start.
        let daily_mb = self.capacity_wanted().map(|c| c.daily_mb);
        let Some(run) = self.modules.running.as_mut() else {
            return;
        };
        if let Some(daily_mb) = daily_mb {
            run.daily_mb = daily_mb;
        }
        let (parts, gone) = run.ticket.take();
        for part in &parts {
            let mut rec =
                crate::modules::runner::record(part, &run.network, run.last_ts, run.stopped_by);
            rec.once = run.once.clone();
            run.last_ts = Some(rec.ts);
            run.named |= run.stopped_by.is_some() && rec.failure.is_some();
            // The part's reservation, settled to its bytes on the wire.
            let reserved = run.in_flight.take().unwrap_or(0);
            run.budget.settle(reserved, part.result.wire_bytes);
            // Not kept: logged, and the next reservation writes it again.
            let _ = run.budget.save(&self.store);
            run.used += part.result.wire_bytes;
            run.said.push(crate::modules::runner::said(&rec));
            log::debug!(
                "capacity {} on {}: {} bytes ({} on the wire)",
                crate::modules::runner::direction_word(part.result.direction),
                part.result.streams,
                part.result.bytes,
                part.result.wire_bytes,
            );
            if let Err(e) = self.store.put_module(&rec) {
                log::error!("store: put_module: {e}");
            }
        }
        // The next part's allowance must fit in what the day has left: a
        // part settles to at most what it was charged, so only an
        // allowance lowered mid-run stops one here.
        // It is reserved here, before the guard's record below, and starts
        // only once the reservation is kept (`Budget::save`).
        let next = (run.in_flight.is_none() && !gone && run.stopped_by.is_none())
            .then(|| run.plans.get(run.next).map(|p| p.max_bytes))
            .flatten();
        let mut reserved = None;
        let mut stop_for = None;
        if let Some(bytes) = next {
            if run.budget.left(run.daily_mb) < bytes {
                stop_for = Some("budget");
            } else {
                run.budget.add(bytes);
                if run.budget.save(&self.store) {
                    reserved = Some(bytes);
                } else {
                    run.budget.settle(bytes, 0);
                    stop_for = Some("unkept");
                }
            }
        }
        if let Some(guard) = stop_for {
            self.modules.stop_capacity(guard);
        }
        let Some(run) = self.modules.running.as_mut() else {
            return;
        };
        // A guard that stopped the run between two parts, which no part
        // was cut off by: the part it kept from starting is recorded,
        // naming it, so the page says why the run ended there.
        if run.in_flight.is_none()
            && !gone
            && !run.named
            && let Some(guard) = run.stopped_by
            && let Some(plan) = run.plans.get(run.next)
        {
            let part = crate::modules::runner::skipped(plan, now);
            let mut rec =
                crate::modules::runner::record(&part, &run.network, run.last_ts, Some(guard));
            rec.once = run.once.clone();
            run.last_ts = Some(rec.ts);
            run.named = true;
            run.said.push(crate::modules::runner::said(&rec));
            if let Err(e) = self.store.put_module(&rec) {
                log::error!("store: put_module: {e}");
            }
        }
        // The next part, its allowance charged before it starts; none
        // once a guard has stopped the run.
        if let Some(bytes) = reserved {
            run.in_flight = Some(bytes);
            run.next += 1;
            run.ticket.proceed();
        }
        // Over once no part is in flight, or the thread has gone (a part
        // it took with it stays charged).
        if run.in_flight.is_none() || gone {
            // Its bytes still sit in the traffic window this long after it
            // ends: the minutes it ran in are our own check's, not busy.
            self.content
                .own_spans
                .push_back((started, now + THROUGHPUT_WINDOW_S));
            log::info!("{}", crate::modules::runner::finish_line(run));
            self.modules.running = None;
        }
    }

    /// The module settings changed (a new configuration, a leave): a run
    /// the new settings no longer allow stops.
    fn modules_reconfigured(&mut self) {
        self.modules.kicks.recheck();
        self.modules.apps.recheck();
        self.modules.peak.looked_at = f64::NEG_INFINITY;
        if self.capacity_wanted().is_none() {
            self.modules.stop_capacity("off");
        }
        if self.trace_wanted().is_none() {
            self.modules.trace.stop("off");
        }
    }

    /// The `kicks` module (`design/wifi-drops.md`): listening for the
    /// Wi-Fi's disconnection notices while the rule says it runs, which on
    /// a Linux install with no choice made is always, and the upload gate
    /// for the cause it puts on an event. Asked every
    /// `modules::kicks::LOOK_EVERY_S`, or at once after a choice or a
    /// configuration; off the agent stops listening and keeps nothing.
    fn follow_kicks(&mut self, now: f64) {
        if !self.modules.kicks.due(now) {
            return;
        }
        let sink_on = hopsense_core::modules::served(&self.probe_config.modules).contains(&"kicks");
        let d = self.module_decision("kicks", sink_on);
        let net = self.deps.net.clone();
        self.modules
            .kicks
            .follow(now, d.runs && !self.paused, d.uploads, |frames| {
                net.listen_mlme(frames)
            });
        self.link_watch.kicks = self
            .modules
            .kicks
            .runs
            .then(|| self.modules.kicks.frames.clone());
        self.link_watch.kicks_upload = self.modules.kicks.uploads;
    }

    /// The `apps` and `sockets` modules (`modules::apps`, design/apps.md):
    /// the system's TCP table read off the loop while the rule says either
    /// runs, every `WATCHED_EVERY_S` while the window's Apps view is open
    /// or a stream reads `apps`, and every `UNWATCHED_EVERY_S` otherwise;
    /// the rule asked every `modules::apps::LOOK_EVERY_S`, or at once after
    /// a choice. Neither has a section on the wire, so the sink never
    /// decides: only the person, the plugin's default, and nothing by
    /// default.
    fn follow_apps(&mut self, now: f64) {
        use crate::modules::apps::Ask;
        if self.modules.apps.due(now) {
            let apps = self.module_decision("apps", false).runs;
            let sockets = self.module_decision("sockets", false).runs;
            let net = self.deps.net.clone();
            let paused = self.paused;
            self.modules
                .apps
                .follow(now, apps, sockets, paused, || net.socket_sampler());
        }
        if !self.modules.apps.on() {
            return;
        }
        self.modules.apps.poll(now);
        let due = match self.modules.apps.ask_due(now) {
            Ask::No => false,
            Ask::Now => true,
            Ask::IfWatched => self.apps_watched(now),
        };
        if due {
            let route = self.route.clone();
            self.modules.apps.ask(now, route);
            // A reader that answers at once (the tests' fake) is folded on
            // this tick; the real one on a later one.
            self.modules.apps.poll(now);
        }
    }

    /// The peak test (`modules::peak`, design/modules.md): available while
    /// the rule says it runs, and run only when someone presses for it.
    /// Looked at once a second while nothing is asked (the rule from the
    /// cached choices, one `stat` for the request file), every tick while
    /// a press waits or runs. Paused or not: a press waits through a pause.
    fn follow_peak(&mut self, now: f64) {
        if !self.modules.peak.due(now) {
            return;
        }
        self.modules.peak.looked_at = now;
        let sink_on = hopsense_core::modules::served(&self.probe_config.modules).contains(&"peak");
        let d = self.module_decision("peak", sink_on);
        let was_on = self.modules.peak.on;
        self.modules.peak.on = d.runs;
        self.modules.peak.uploads = d.uploads;
        if !d.runs {
            if was_on {
                log::info!("peak test: off");
            }
            self.modules.peak.stop("off");
            if let Some(asked) = self.modules.peak.asked.take() {
                let words = crate::modules::peak::not_run_words("off");
                self.modules
                    .peak
                    .settle(&asked, now, "off", "", words.into());
            }
            self.poll_peak(now);
            return;
        }
        if self.modules.peak.last.is_none() {
            self.modules.peak.last = Some(self.last_peak(now));
        }
        self.take_peak_request(now);
        self.poll_peak(now);
        self.maybe_peak(now);
    }

    /// The newest press the history keeps, for `live.json`'s `last_*`.
    fn last_peak(&self, now: f64) -> crate::modules::peak::Last {
        let from = now as i64 - hopsense_core::peak::OUTCOME_SHOWN_S.max(7 * 86_400);
        match self.store.modules_between("peak", from, now as i64 + 1) {
            Ok(parts) => hopsense_core::peak::presses(&parts)
                .last()
                .map(crate::modules::peak::Last::of)
                .unwrap_or_default(),
            Err(e) => {
                log::warn!("peak: the last test could not be read: {e}");
                Default::default()
            }
        }
    }

    /// Why a press may not run on this link at all: a metered one or a
    /// phone's hotspot, asked fresh.
    fn peak_refused_link(&mut self, now: f64) -> Option<&'static str> {
        if self
            .network()
            .is_some_and(|n| n.kind == hopsense_core::wire::NetworkKind::Tether)
        {
            Some("tether")
        } else if self.metered_now(now, true) {
            Some("metered")
        } else {
            None
        }
    }

    /// A press from the panel or `hopsense-agent peak`: refused at once on
    /// a metered link, a tether or past a cap, else asked.
    fn take_peak_request(&mut self, now: f64) {
        use crate::modules::peak::{Asked, not_run_words};
        use hopsense_core::peak as p;
        let req = match p::take(&self.state_dir, now as i64) {
            p::Taken::Nothing => return,
            p::Taken::Discarded(why) => {
                log::warn!("peak: {why}");
                return;
            }
            p::Taken::Request(r) => r,
        };
        let asked = Asked {
            id: req.id,
            at: req.at,
            taken: now,
            from: req.from,
        };
        if self.modules.peak.asked.is_some() || self.modules.peak.running.is_some() {
            self.modules
                .peak
                .settle(&asked, now, "busy", "", not_run_words("busy").into());
            return;
        }
        if let Some(why) = self.peak_refused_link(now) {
            let result = if why == "tether" { "metered" } else { why };
            self.modules
                .peak
                .settle(&asked, now, result, "", not_run_words(why).into());
            return;
        }
        let tz = self.deps.net.tz_offset_s().unwrap_or(0);
        match p::Ledger::load(&self.store, now as i64, tz).map(|l| l.admit(now as i64, tz)) {
            None => self.modules.peak.settle(
                &asked,
                now,
                "failed",
                "",
                not_run_words("unreadable").into(),
            ),
            Some(Err(cap)) => {
                self.modules
                    .peak
                    .settle(&asked, now, "cap", cap.word(), cap.words(tz))
            }
            Some(Ok(())) => {
                log::info!("peak test asked for ({})", asked.from);
                self.modules.peak.outcome = None;
                self.modules.peak.asked = Some(asked);
            }
        }
    }

    /// What a press that has not started waits for, `None` when nothing
    /// holds it back.
    fn peak_waiting_for(&self) -> Option<&'static str> {
        self.modules.peak.asked.as_ref()?;
        Some(if self.paused {
            "paused"
        } else if self.watch_wan.down_since.is_some() || self.watch_local.down_since.is_some() {
            "outage"
        } else if self.captive.confirmed() {
            "sign-in"
        } else if self.nowhere_to_check() || self.mac_hold.is_some() {
            "no-network"
        } else if self.content.running.is_some() || self.modules.is_running() {
            "check"
        } else {
            return None;
        })
    }

    /// Start the press that waits once nothing holds it back, or give it up
    /// once it has waited too long.
    fn maybe_peak(&mut self, now: f64) {
        use crate::modules::peak::{Run, not_run_words};
        use hopsense_core::peak as p;
        let Some(asked) = self.modules.peak.asked.clone() else {
            return;
        };
        if self.peak_waiting_for().is_some() {
            if now - asked.taken > p::WAIT_MAX_S {
                self.modules.peak.asked = None;
                self.modules.peak.settle(
                    &asked,
                    now,
                    "expired",
                    "",
                    not_run_words("expired").into(),
                );
            }
            return;
        }
        self.modules.peak.asked = None;
        // The link as it is now, and the caps as they are now.
        if let Some(why) = self.peak_refused_link(now) {
            let result = if why == "tether" { "metered" } else { why };
            self.modules
                .peak
                .settle(&asked, now, result, "", not_run_words(why).into());
            return;
        }
        let tz = self.deps.net.tz_offset_s().unwrap_or(0);
        let Some(mut ledger) = p::Ledger::load(&self.store, now as i64, tz) else {
            self.modules.peak.settle(
                &asked,
                now,
                "failed",
                "",
                not_run_words("unreadable").into(),
            );
            return;
        };
        if let Err(cap) = ledger.admit(now as i64, tz) {
            self.modules
                .peak
                .settle(&asked, now, "cap", cap.word(), cap.words(tz));
            return;
        }
        let Some(network) = self.network() else {
            return;
        };
        if !self.heavy_allowed("a peak test") {
            let words =
                crate::modules::peak::stopped_words("stopping", &crate::config::brand().name);
            self.modules.peak.settle(&asked, now, "stopped", "", words);
            return;
        }
        let plan = p::plan(hopsense_core::wire::Direction::Down, ledger.left());
        ledger.press(now as i64);
        ledger.reserve(plan.max_bytes);
        if !(crate::modules::budget::writable() && ledger.save(&self.store)) {
            self.modules
                .peak
                .settle(&asked, now, "failed", "", not_run_words("unkept").into());
            return;
        }
        log::info!(
            "peak test starting: down then up on {} connections, at most {} and {} bytes",
            plan.streams,
            plan.max_bytes,
            p::UP_CAP_BYTES
        );
        let stop = Arc::new(AtomicBool::new(false));
        let ticket = self.deps.capacity.start(vec![plan], stop.clone());
        ticket.proceed();
        let vpn_iface = self.content_vpn();
        self.modules.peak.running = Some(Run {
            asked,
            ticket,
            stop,
            started: now,
            fingerprint: network.fingerprint.clone(),
            network,
            vpn: self.speed_vpn(),
            vpn_iface,
            band: self.link().band_mhz,
            ledger,
            part: Some((plan.direction, plan.max_bytes)),
            last_ts: None,
            stopped_by: None,
            down: None,
            up: None,
            part_started: now,
            spans: Vec::new(),
            readings: Vec::new(),
            unstored: Vec::new(),
        });
    }

    /// The press in flight: stopped when a guard no longer allows it, each
    /// finished part recorded and settled, the upload started once the
    /// download is in, each part kept once its probes' last answers have
    /// landed with the round trips beside it (`peak::lag`), and the press's
    /// outcome once both are.
    fn poll_peak(&mut self, now: f64) {
        use crate::modules::peak::stopped_words;
        use hopsense_core::peak as p;
        use hopsense_core::wire::Direction;
        let Some(run) = self.modules.peak.running.as_ref() else {
            return;
        };
        let started = run.started;
        let fingerprint = run.fingerprint.clone();
        let vpn_iface = run.vpn_iface.clone();
        let guard = if !self.modules.peak.on {
            Some("off")
        } else if self.paused {
            Some("paused")
        } else if self.watch_wan.down_since.is_some() || self.watch_local.down_since.is_some() {
            Some("outage")
        } else if self.nowhere_to_check() {
            Some("no-network")
        } else if self.mac_hold.is_some()
            || self.network().map(|n| n.fingerprint).as_deref() != Some(fingerprint.as_str())
        {
            Some("network-changed")
        } else if self.content_vpn() != vpn_iface {
            Some("vpn-changed")
        } else if self.awake_for(now) < now - started {
            Some("asleep")
        } else {
            None
        };
        if let Some(guard) = guard {
            self.modules.peak.stop(guard);
        }
        let band = {
            let run = self.modules.peak.running.as_ref().expect("checked above");
            self.check_band(run.band, run.started, now)
        };
        let due = now + self.peak_settle_s();
        // Asked as the upload is about to start, through its own handle:
        // the press is borrowed below.
        let gate = self.yield_gate.clone();
        let Some(run) = self.modules.peak.running.as_mut() else {
            return;
        };
        let (parts, gone) = run.ticket.take();
        for part in &parts {
            let mut rec =
                crate::modules::runner::record(part, &run.network, run.last_ts, run.stopped_by);
            rec.kind = "peak".into();
            rec.vpn = run.vpn.clone();
            rec.band_mhz = band;
            run.last_ts = Some(rec.ts);
            let reserved = run.part.take().map_or(0, |(_, r)| r);
            run.ledger.settle(reserved, part.result.wire_bytes);
            let _ = run.ledger.save(&self.store);
            log::debug!(
                "peak {}: {} bytes ({} on the wire)",
                crate::modules::runner::direction_word(part.result.direction),
                part.result.bytes,
                part.result.wire_bytes,
            );
            let direction = part.result.direction;
            run.spans.push(hopsense_core::peak::lag::Span {
                direction,
                start: run.part_started,
                end: now,
            });
            run.unstored.push((due, direction));
            match direction {
                Direction::Down => run.down = Some(rec),
                Direction::Up => run.up = Some(rec),
            }
        }
        // The thread went with a part in flight: that part is a failure,
        // and stays charged.
        if gone && let Some((direction, _)) = run.part.take() {
            let plan = p::plan(direction, 0);
            let part = crate::modules::runner::skipped(&plan, now);
            let mut rec = crate::modules::runner::record(
                &part,
                &run.network,
                run.last_ts,
                Some(run.stopped_by.unwrap_or("other")),
            );
            rec.kind = "peak".into();
            rec.vpn = run.vpn.clone();
            run.last_ts = Some(rec.ts);
            run.unstored.push((due, direction));
            match direction {
                Direction::Down => run.down = Some(rec),
                Direction::Up => run.up = Some(rec),
            }
        }
        // The download is in: the upload next, at what the day has left,
        // or, stopped by a guard or the day, a record naming why.
        if run.part.is_none() && run.down.is_some() && run.up.is_none() {
            let left = run.ledger.left();
            let up = p::plan(Direction::Up, left);
            let mut why = run
                .stopped_by
                .or((left < p::MIN_LEFT_BYTES).then_some("daily-cap"));
            if why.is_none()
                && gate
                    .as_ref()
                    .is_some_and(|g| !g.allows(Some("a peak test's upload")))
            {
                why = Some("stopping");
            }
            // The upload starts only on a kept reservation (`Ledger::save`).
            if why.is_none() {
                run.ledger.reserve(up.max_bytes);
                if !(crate::modules::budget::writable() && run.ledger.save(&self.store)) {
                    run.ledger.settle(up.max_bytes, 0);
                    why = Some("unkept");
                }
            }
            if let Some(why) = why {
                let plan = p::plan(Direction::Up, 0);
                let part = crate::modules::runner::skipped(&plan, now);
                let mut rec =
                    crate::modules::runner::record(&part, &run.network, run.last_ts, Some(why));
                rec.kind = "peak".into();
                rec.vpn = run.vpn.clone();
                run.last_ts = Some(rec.ts);
                run.unstored.push((due, Direction::Up));
                run.up = Some(rec);
            } else {
                run.part = Some((Direction::Up, up.max_bytes));
                run.part_started = now;
                run.ticket = self.deps.capacity.start(vec![up], run.stop.clone());
                run.ticket.proceed();
            }
        }
        self.store_peak_parts(now, false);
        let Some(run) = self.modules.peak.running.as_ref() else {
            return;
        };
        if run.part.is_some() || !run.unstored.is_empty() {
            return;
        }
        // Over: both parts recorded and kept.
        let run = self.modules.peak.running.take().expect("checked above");
        // Our own traffic to the last part's end, as a check's is.
        let ended = run.spans.iter().map(|s| s.end).fold(run.started, f64::max);
        self.content
            .own_spans
            .push_back((run.started, ended + THROUGHPUT_WINDOW_S));
        let parts: Vec<_> = run.down.iter().chain(run.up.iter()).cloned().collect();
        let presses = p::presses(&parts);
        let last = presses
            .last()
            .map(crate::modules::peak::Last::of)
            .unwrap_or_default();
        let (result, message) = match run.stopped_by {
            Some(guard) => (
                "stopped",
                stopped_words(guard, &crate::config::brand().name),
            ),
            None if presses.last().is_some_and(|p| p.ok()) => {
                ("ok", p::result_words(last.down_mbps, last.up_mbps))
            }
            None => ("failed", p::result_words(last.down_mbps, last.up_mbps)),
        };
        log::info!(
            "peak test finished: {} bytes today, {} left",
            run.ledger.spent(),
            run.ledger.left()
        );
        if let Some(l) = &last.lag {
            for line in hopsense_core::peak::lag::lag_line(l)
                .into_iter()
                .chain(hopsense_core::peak::lag::lag_details(l))
            {
                log::info!("peak test: {line}");
            }
        }
        self.modules.peak.last = Some(last);
        self.modules
            .peak
            .settle(&run.asked, now, result, "", message);
    }

    /// How long a part waits before it is kept: until the probes sent in
    /// its last seconds have been answered or charged as lost, the slowest
    /// seated instrument's grace and a tick.
    fn peak_settle_s(&self) -> f64 {
        f64::max(self.local_grace_s(), self.wan_grace_s()) + TICK_S
    }

    /// Keep each part of the press in flight whose probes have landed
    /// (every one with `all`, as the agent stops), its round trips read
    /// from the probes' series beside it.
    fn store_peak_parts(&mut self, now: f64, all: bool) {
        use hopsense_core::peak::lag;
        use hopsense_core::wire::Direction;
        let Some(run) = self.modules.peak.running.as_mut() else {
            return;
        };
        let mut due = Vec::new();
        run.unstored.retain(|&(at, direction)| {
            let ready = all || at <= now;
            if ready {
                due.push(direction);
            }
            !ready
        });
        let uploads = self.modules.peak.uploads;
        for direction in due {
            let reading = {
                let run = self.modules.peak.running.as_ref().expect("checked above");
                let span = run.spans.iter().find(|s| s.direction == direction).copied();
                let from = run.started - lag::IDLE_S;
                let to = span.map_or(now, |s| s.end) + 1.0;
                let probes = lag::Probes {
                    local: in_window(&self.local, from, to),
                    wan: in_window(&self.pair, from, to),
                    internet: self.seated_lists_in(from, to),
                };
                let rec = match direction {
                    Direction::Down => run.down.as_ref(),
                    Direction::Up => run.up.as_ref(),
                };
                rec.map(|rec| {
                    lag::part_lag(
                        run.started,
                        span.as_ref(),
                        rec.ok,
                        rec.seconds,
                        &run.readings,
                        &probes,
                    )
                })
            };
            let run = self.modules.peak.running.as_mut().expect("checked above");
            let Some(rec) = run.record_mut(direction) else {
                continue;
            };
            rec.lag = reading;
            let kept = if uploads {
                self.store.put_module(rec)
            } else {
                self.store.put_module_unsent(rec)
            };
            if let Err(e) = kept {
                log::error!("store: peak: {e}");
            }
        }
    }

    /// The trace module's settings while it may run on this machine: a
    /// server whose sink switched it on, never revoked or refused as too
    /// old. `None` everywhere else, at the cost of this question.
    fn trace_wanted(&self) -> Option<&hopsense_core::wire::TraceCfg> {
        if !self.server_mode || self.revoked || self.too_old {
            return None;
        }
        let cfg = crate::modules::trace::trace_wanted(&self.probe_config.modules)?;
        self.module_decision("trace", true).runs.then_some(cfg)
    }

    /// Each target the trace section names, at the address the pool
    /// already probes it at (`partial::group_of`'s groups): `cloudflare`
    /// the anchor (the first seated ICMP instrument, which the paired
    /// probe also asks) or else the first Cloudflare instrument, `google`
    /// the first Google one. A target the pool does not probe is not
    /// traced: no destination is new.
    fn trace_jobs(
        &self,
        cfg: &hopsense_core::wire::TraceCfg,
    ) -> Vec<crate::modules::trace::TraceJob> {
        use hopsense_core::partial::Group;
        let internet = &self.probe_config.internet;
        let in_group = |g: &Group| {
            internet.iter().find_map(|i| {
                (partial::group_of(&i.key, i.kind, &i.target).as_ref() == Some(g))
                    .then(|| self.vetted.address(&i.key))
                    .flatten()
            })
        };
        let anchor = internet
            .iter()
            .filter(|i| i.kind == Kind::Icmp && !i.observed)
            .find(|i| partial::group_of(&i.key, i.kind, &i.target) == Some(Group::Cloudflare))
            .and_then(|i| self.vetted.address(&i.key));
        cfg.targets
            .iter()
            .enumerate()
            .filter_map(|(n, name)| {
                let dest = match name.as_str() {
                    "cloudflare" => anchor.or_else(|| in_group(&Group::Cloudflare)),
                    "google" => in_group(&Group::Google),
                    _ => None,
                }?;
                Some(crate::modules::trace::TraceJob {
                    target: name.clone(),
                    dest,
                    ident: crate::modules::trace::IDENT_BASE.wrapping_add(n as u16),
                })
            })
            .collect()
    }

    /// Start a trace when one is due and the modules' guards hold: never
    /// beside a capacity run or the content check, nor when the check is
    /// due within two minutes; not in an outage, through a tunnel, on a
    /// tether or a
    /// metered link, over this machine's own traffic, or before it has
    /// been awake a while. Cheapest first: one comparison with it off.
    fn maybe_trace_run(&mut self, now: f64) {
        let Some(cfg) = self.trace_wanted() else {
            return;
        };
        // A change found is traced again before it is kept.
        let confirm_due = self.modules.trace.confirm_at.is_some_and(|t| now >= t);
        if self.modules.is_running()
            || (!confirm_due && now - self.modules.trace.last_run < f64::from(cfg.every_min) * 60.0)
        {
            return;
        }
        if self.content_due_within(now, crate::modules::runner::CONTENT_CLEAR_S) {
            return;
        }
        if self.watch_wan.down_since.is_some()
            || self.watch_local.down_since.is_some()
            || self.vpn.is_some()
            || self.mac_hold.is_some()
            || self.nowhere_to_check()
        {
            return;
        }
        let started = self.started_at.unwrap_or(now);
        if self.awake_for(now).min(now - started) < CONTENT_AWAKE_BEFORE_S {
            return;
        }
        if now - self.last_busy < CONTENT_QUIET_S {
            return;
        }
        let Some(network) = self.network() else {
            return;
        };
        if network.kind == hopsense_core::wire::NetworkKind::Tether {
            return;
        }
        // The content check's answer when it is a minute old or newer.
        if self.metered_now(now, false) {
            log::debug!("trace skipped: metered connection");
            self.modules.trace.last_run = now;
            return;
        }
        let Some(cfg) = self.trace_wanted() else {
            return;
        };
        let mut jobs = self.trace_jobs(cfg);
        let regular = now - self.modules.trace.last_run >= f64::from(cfg.every_min) * 60.0;
        let confirming = std::mem::take(&mut self.modules.trace.confirm);
        self.modules.trace.confirm_at = None;
        if regular {
            self.modules.trace.last_run = now;
        } else {
            // A confirmation alone: only the targets it confirms, and the
            // schedule stays where it was.
            jobs.retain(|j| confirming.contains(&j.target));
        }
        if jobs.is_empty() {
            log::debug!("trace skipped: the pool probes none of its targets");
            return;
        }
        let stop = Arc::new(AtomicBool::new(false));
        let ticket = self.deps.trace.start(jobs, stop.clone());
        self.modules.trace.running = Some(crate::modules::trace::Running {
            ticket,
            stop,
            started: now,
            fingerprint: network.fingerprint.clone(),
            network,
            last_ts: None,
            stopped_by: None,
            confirming,
        });
    }

    /// Stop a trace a guard no longer allows, and take its finished
    /// targets: each kept, stored and queued when it differs from the last
    /// one kept or six hours have passed, and otherwise dropped.
    fn poll_trace_run(&mut self, now: f64) {
        let Some(run) = self.modules.trace.running.as_ref() else {
            return;
        };
        let started = run.started;
        let fingerprint = run.fingerprint.clone();
        let guard = if self.revoked {
            Some("revoked")
        } else if self.too_old {
            Some("too-old")
        } else if self.trace_wanted().is_none() {
            // Switched off, by the sink or by the person (`modules off`
            // from a terminal is seen here within a second).
            Some("off")
        } else if self.watch_wan.down_since.is_some() || self.watch_local.down_since.is_some() {
            Some("outage")
        } else if self.vpn.is_some() {
            Some("vpn")
        } else if self.nowhere_to_check() {
            Some("no-network")
        } else if self.mac_hold.is_some()
            || self.network().map(|n| n.fingerprint).as_deref() != Some(fingerprint.as_str())
        {
            Some("network-changed")
        } else if self.awake_for(now) < now - started {
            Some("asleep")
        } else {
            None
        };
        if let Some(guard) = guard {
            self.modules.trace.stop(guard);
        }
        let Some(run) = self.modules.trace.running.as_mut() else {
            return;
        };
        let (parts, gone) = run.ticket.take();
        for part in &parts {
            if run.stopped_by.is_some() {
                // Cut short by a guard: not a path, so nothing is kept.
                continue;
            }
            let kept = crate::modules::trace::Kept::load(&self.store, &part.target);
            let Some(rec) =
                crate::modules::trace::record_of(part, &run.network, run.last_ts, kept.as_ref())
            else {
                continue;
            };
            // A change is kept only when a second trace finds it too.
            if crate::modules::trace::needs_confirming(&rec)
                && !run.confirming.contains(&part.target)
            {
                log::debug!(
                    "trace to {}: a different path; tracing again to confirm",
                    part.target
                );
                if !self.modules.trace.confirm.contains(&part.target) {
                    self.modules.trace.confirm.push(part.target.clone());
                }
                self.modules.trace.confirm_at = Some(now + crate::modules::trace::CONFIRM_AFTER_S);
                continue;
            }
            run.last_ts = Some(rec.ts);
            log::info!("{}", crate::modules::trace::said(&rec));
            if let Err(e) = self.store.put_module(&rec) {
                log::error!("store: put_module: {e}");
                continue;
            }
            crate::modules::trace::Kept::of(&rec).save(&self.store, &part.target);
        }
        if gone {
            self.modules.trace.running = None;
        }
    }

    /// Port of `Daemon.maybe_content_test`.
    fn maybe_content_test(&mut self, now: f64) {
        // Every look, due or not: a break in this machine's traffic between
        // two due checks ends the stretch a kept line rests on.
        self.content.busy_stretch.observe(
            now,
            now - self.last_busy < CONTENT_QUIET_S,
            self.network_fp.as_deref(),
        );
        let cc = &self.probe_config.content_check;
        if !cc.enabled || cc.engine != "cloudflare" {
            return;
        }
        let interval = self.settings.check_every_min(cc.interval_min) as f64 * 60.0;
        let due = now - self.content.last_test >= interval
            || self.content.boost_at.is_some_and(|b| now >= b);
        if !due {
            return;
        }
        // Not during an outage, not while one already runs, not without a
        // network to attribute the result to.
        if self.watch_wan.down_since.is_some()
            || self.watch_local.down_since.is_some()
            || self.content.running.is_some()
            || self.modules.is_running()
            || self.nowhere_to_check()
        {
            return;
        }
        if self.content.asked.is_none() && self.awake_for(now) < CONTENT_AWAKE_BEFORE_S {
            return;
        }
        if self.check_metered(now, false) {
            self.skip_metered_check(now);
            return;
        }
        self.content.skipped_metered = false;
        // Not over the person's own traffic, unless the person asked.
        if self.content.asked.is_none() && now - self.last_busy < CONTENT_QUIET_S {
            let since = *self.content.busy_since.get_or_insert(now);
            self.content.busy_stretch.put_off();
            if now - since >= CONTENT_BUSY_DEFER_MAX_S {
                log::info!("content check skipped: this machine stayed busy");
                self.content.busy_since = None;
                self.content.boost_at = None;
                self.content.last_test = now;
                self.content.waiting_since = None;
            }
            return;
        }
        self.content.busy_since = None;
        let on_wifi = self
            .route
            .as_ref()
            .is_some_and(|r| r.kind == platform::IfaceKind::Wifi);
        let (assoc, low) = if on_wifi {
            (self.link_watch.assoc_since, self.link_watch.low_since)
        } else {
            (None, None)
        };
        if !load::check_ready(
            now,
            assoc,
            low,
            self.content.waiting_since,
            load::CHECK_SETTLE_S,
            load::CHECK_DEFER_MAX_S,
        ) {
            if self.content.waiting_since.is_none() {
                log::debug!("content check deferred: the link has not settled");
                self.content.waiting_since = Some(now);
            }
            return;
        }
        // A check that waited went on an answer from up to
        // `CONTENT_METERED_REUSE_S` before: it starts only on this tick's.
        if self.check_metered(now, true) {
            self.skip_metered_check(now);
            return;
        }
        if !self.heavy_allowed("a speed check") {
            return;
        }
        self.content.waiting_since = None;
        self.content.boost_at = None;
        self.content.last_test = now;
        let _ = self
            .store
            .meta_set(META_LAST_CONTENT, &(now as i64).to_string());
        let fp = self.network().map(|n| n.fingerprint);
        self.content.running_vpn = self.content_vpn();
        log::info!("content check starting");
        // Each stream is sized so the check spends about `sustain_target_s`
        // carrying bytes instead of a fixed number of them
        // (`design/speed-check.md`), from this network's own
        // best rather than its newest reading (2026-09-24): sized from the
        // newest, a slow reading shrank the next check, which read low
        // again. A laptop that moves between networks sizes each one from
        // itself, and the first check on a new one sends the cap. A server
        // (`modules::server_mode`) has the larger caps of
        // `Sizes::server` (decided 2026-12-11); every other install the
        // caps a person's line has always had.
        let (down_hint_mbps, up_hint_mbps) = self.sizing_hint(now);
        let ticket = self.deps.content.start(Sizes {
            sustain_target_s: self.probe_config.content_check.sustain_target_s,
            down_hint_mbps,
            up_hint_mbps,
            ..Sizes::for_install(self.server_mode)
        });
        self.content.running = Some((ticket, fp));
        self.content.running_since = Some(now);
        self.content.running_context = Some(self.check_context(now));
        self.content.running_band = self.link().band_mhz;
    }

    /// This network's normal, when a check read below
    /// `DEGRADATION_THRESHOLD_RATIO` of it: the baseline Speed is judged
    /// against once there is one, and until then the median of the
    /// network's other kept checks: on 2026-10-07 a 68 Mbps reading came on
    /// a line whose three other checks had read 127 to 279, one check short
    /// of a baseline with it. `None` when it did not, or with nothing to
    /// judge it by: the first check on a network confirms nothing.
    fn reads_low(&self, rec: &TestRecord, now: f64) -> Option<f64> {
        let down = rec.down_mbps?;
        let key = self.speed_vpn();
        let others: Vec<score::SpeedCheck> = self
            .store
            .speed_history(&rec.network.fingerprint, key.as_deref(), now)
            .ok()?
            .into_iter()
            .filter(|c| c.ts as i64 != rec.ts)
            .collect();
        let normal = score::speed_from_history(&others, &others, now, None, None, None)
            .baseline_down
            .or_else(|| {
                let mut downs: Vec<f64> = others.iter().map(|c| c.down_mbps).collect();
                downs.sort_by(f64::total_cmp);
                (!downs.is_empty()).then(|| hopsense_core::round::median(&downs))
            })?;
        (normal > 0.0 && down < score::DEGRADATION_THRESHOLD_RATIO * normal).then_some(normal)
    }

    /// When a check read normal but Speed still rests on earlier low ones
    /// (2026-10-09): the figure Speed shows now and the network's normal,
    /// judged as `reads_low` judges a single check. `None` when the check
    /// itself is low, or Speed already reads normal, or there is nothing to
    /// judge by.
    fn held_low(&self, rec: &TestRecord, now: f64) -> Option<(f64, f64)> {
        let down = rec.down_mbps?;
        let speed = self.speed_now(now);
        let figure = speed.down_mbps?;
        let normal = speed.baseline_down.or_else(|| {
            let key = self.speed_vpn();
            let mut downs: Vec<f64> = self
                .store
                .speed_history(&rec.network.fingerprint, key.as_deref(), now)
                .ok()?
                .into_iter()
                .map(|c| c.down_mbps)
                .collect();
            downs.sort_by(f64::total_cmp);
            (!downs.is_empty()).then(|| hopsense_core::round::median(&downs))
        })?;
        let low = |v: f64| normal > 0.0 && v < score::DEGRADATION_THRESHOLD_RATIO * normal;
        (low(figure) && !low(down)).then_some((figure, normal))
    }

    /// When this agent's own checks moved bytes over the last minutes, the
    /// running one included, for the minute's load tag (`minute::LOAD_CHECK`):
    /// our own traffic is not the household's.
    fn own_check_spans(&mut self, now: f64) -> Vec<(f64, f64)> {
        while self
            .content
            .own_spans
            .front()
            .is_some_and(|&(_, to)| to < now - 180.0)
        {
            self.content.own_spans.pop_front();
        }
        let mut spans: Vec<(f64, f64)> = self.content.own_spans.iter().copied().collect();
        if let Some(since) = self.content.running_since {
            spans.push((since, now + THROUGHPUT_WINDOW_S));
        }
        // A capacity run is our own check too (`modules::runner`).
        if let Some(run) = &self.modules.running {
            spans.push((run.started, now + THROUGHPUT_WINDOW_S));
        }
        // And a peak test (`modules::peak`).
        if let Some(run) = &self.modules.peak.running {
            spans.push((run.started, now + THROUGHPUT_WINDOW_S));
        }
        spans
    }

    /// How the machine stood as a check started, for its record: seconds
    /// quiet, seconds awake, whether the person asked. Capped at
    /// `CHECK_CONTEXT_MAX_S`, which reads as "that long or more".
    fn check_context(&self, now: f64) -> (Option<u32>, Option<u32>, bool) {
        let cap = |s: f64| s.clamp(0.0, CHECK_CONTEXT_MAX_S as f64) as u32;
        let quiet = self
            .counting_since
            .map(|from| cap(now - self.last_busy.max(from)));
        let started = self.started_at.unwrap_or(now);
        let awake = cap(self.awake_for(now).min(now - started));
        (quiet, Some(awake), self.content.asked.is_some())
    }

    /// The Wi-Fi band a finished check ran on, for its record: the band it
    /// started on, while the link is on that band still and no band change
    /// came in between. A check the band moved under describes neither
    /// band, so it says none and falls under the newest band change, as
    /// every check did before checks carried one
    /// (`score::speed_check_counts`).
    fn check_band(&self, at_start: Option<u32>, started: f64, now: f64) -> Option<u32> {
        let start = at_start?;
        let end = self.link().band_mhz?;
        let moved = self.link_since(now).is_some_and(|t| t >= started.floor());
        (score::wifi_band(start) == score::wifi_band(end) && !moved).then_some(start)
    }

    /// Collect a finished check: discard it if the network changed under
    /// it, store it if it succeeded, schedule one retry if it failed.
    fn poll_content(&mut self, now: f64) {
        let Some((ticket, fp_at_start)) = &self.content.running else {
            return;
        };
        let Some(result) = ticket.try_take() else {
            return;
        };
        let fp_at_start = fp_at_start.clone();
        self.content.running = None;
        // Its bytes still sit in the traffic window this long after it ends.
        if let Some(since) = self.content.running_since.take() {
            self.content
                .own_spans
                .push_back((since, now + THROUGHPUT_WINDOW_S));
        }
        // Whatever ran next after a low reading on this network confirms it,
        // the person's own check included: one confirmation, never a chain.
        let confirming = self
            .content
            .confirming
            .take()
            .is_some_and(|fp| Some(fp) == fp_at_start);
        let network = self.network();
        // A held MAC may be another network, whose speed is not this one's.
        if network.as_ref().map(|n| n.fingerprint.clone()) != fp_at_start || self.mac_hold.is_some()
        {
            log::info!("content check discarded: the network changed during the run");
            self.finish_ask(now, "discarded");
            return;
        }
        let running_vpn = self.content.running_vpn.take();
        let context = self.content.running_context.take();
        let started_on = self.content.running_band.take();
        let band_mhz = self.check_band(started_on, result.started, now);
        if running_vpn != self.content_vpn() {
            log::info!("content check discarded: the VPN changed during the run");
            self.finish_ask(now, "discarded");
            return;
        }
        self.finish_ask(now, if result.ok { "ok" } else { "failed" });
        // The address the internet saw, from the trace path on the host
        // this check already used. A fetch that answered nothing leaves
        // the last answer standing, exactly as the reference does; the
        // route is what invalidates it, and `network()` drops it as soon
        // as the fingerprint differs.
        if let (Some(addr), Some(fp), None) = (&result.trace, &fp_at_start, &self.mac_hold) {
            if self.public.as_ref().map(|(_, a)| a) != Some(addr) {
                log::info!("public address: {}", addr.ip);
            }
            self.public = Some((fp.clone(), addr.clone()));
        }
        if result.ok {
            let Some(network) = network else {
                return;
            };
            let window = f64::max(0.0, now - (result.started - content::IDLE_WINDOW_S)) + 1.0;
            let pings = content::window_pings(
                &self.seated_lists(window, now),
                result.started,
                result.ended,
            );
            self.content.last_pings = Some((network.fingerprint.clone(), pings.clone()));
            // The first request's phases, a rescued connect withheld against
            // the same idle median the record carries.
            let phases = result
                .first_request
                .map(|p| content::phases_for_record(&p, pings.ping_idle))
                .unwrap_or_default();
            let rec = TestRecord {
                kind_tag: "test".into(),
                kind: "content".into(),
                ts: result.started as i64,
                engine: result.engine.clone(),
                down_mbps: result.down_mbps,
                up_mbps: result.up_mbps,
                ping_idle: pings.ping_idle,
                ping_loaded: pings.ping_loaded,
                jitter: pings.jitter,
                bytes: Some(result.bytes),
                ok: true,
                network,
                dns_ms: phases.dns_ms,
                connect_ms: phases.connect_ms,
                tls_ms: phases.tls_ms,
                wait_ms: phases.wait_ms,
                ttfb_ms: phases.ttfb_ms,
                vpn: running_vpn.as_deref().map(|iface| {
                    vpn::identity(iface, result.trace.as_ref().and_then(|t| t.colo.as_deref()))
                }),
                quiet_s: context.and_then(|c| c.0),
                awake_s: context.and_then(|c| c.1),
                asked: context.is_some_and(|c| c.2),
                failure: result.failure.clone(),
                band_mhz,
            };
            match self.store.put_test(&rec) {
                Ok(()) => log::info!(
                    "content check{}: down {:?} up {:?} Mbps, {} bytes",
                    if confirming {
                        " (confirming a low one)"
                    } else {
                        ""
                    },
                    result.down_mbps,
                    result.up_mbps,
                    result.bytes
                ),
                Err(e) => log::error!("store: put_test: {e}"),
            }
            if !rec.asked && !confirming {
                if let Some(normal) = self.reads_low(&rec, now) {
                    log::info!(
                        "content check read {:.0} Mbps, under {:.0} % of this network's {normal:.0}: \
                         checking again in {:.0} min",
                        rec.down_mbps.unwrap_or_default(),
                        score::DEGRADATION_THRESHOLD_RATIO * 100.0,
                        CONTENT_CONFIRM_S / 60.0
                    );
                    self.content.confirming = Some(rec.network.fingerprint.clone());
                    let at = now + CONTENT_CONFIRM_S;
                    self.content.boost_at = Some(self.content.boost_at.map_or(at, |b| b.min(at)));
                } else if let Some((figure, normal)) = self.held_low(&rec, now) {
                    log::info!(
                        "content check read {:.0} Mbps, normal again, but Speed still rests on \
                         earlier low ones ({figure:.0} of this network's {normal:.0}): checking \
                         again in {:.0} min",
                        rec.down_mbps.unwrap_or_default(),
                        CONTENT_CONFIRM_S / 60.0
                    );
                    self.content.confirming = Some(rec.network.fingerprint.clone());
                    let at = now + CONTENT_CONFIRM_S;
                    self.content.boost_at = Some(self.content.boost_at.map_or(at, |b| b.min(at)));
                }
            }
            self.refresh_busy_floor(now);
            self.content.retry_used = false;
        } else {
            // Kept, not dropped (2026-09-25): a failed check is a record
            // with `ok` false and why, so a refusal by the endpoint's quota
            // is counted instead of leaving one log line. Nothing selects
            // it as a measurement; every reader of `tests` takes `ok` only.
            if let Some(network) = network {
                let rec = TestRecord {
                    kind_tag: "test".into(),
                    kind: "content".into(),
                    ts: result.started as i64,
                    engine: result.engine.clone(),
                    down_mbps: None,
                    up_mbps: result.up_mbps,
                    ping_idle: None,
                    ping_loaded: None,
                    jitter: None,
                    bytes: Some(result.bytes),
                    ok: false,
                    network,
                    dns_ms: None,
                    connect_ms: None,
                    tls_ms: None,
                    wait_ms: None,
                    ttfb_ms: None,
                    vpn: running_vpn.as_deref().map(|iface| {
                        vpn::identity(iface, result.trace.as_ref().and_then(|t| t.colo.as_deref()))
                    }),
                    quiet_s: context.and_then(|c| c.0),
                    awake_s: context.and_then(|c| c.1),
                    asked: context.is_some_and(|c| c.2),
                    failure: result.failure.clone(),
                    band_mhz,
                };
                if let Err(e) = self.store.put_test(&rec) {
                    log::error!("store: put_test: {e}");
                }
            }
        }
        if !result.ok {
            if !self.content.retry_used {
                self.content.retry_used = true;
                self.content.boost_at = Some(now + CONTENT_RETRY_S);
                log::warn!(
                    "content check failed ({}); one retry in {CONTENT_RETRY_S:.0} s",
                    result.failure.as_deref().unwrap_or("unknown")
                );
            } else {
                log::warn!(
                    "content check failed again ({}); next at the regular interval",
                    result.failure.as_deref().unwrap_or("unknown")
                );
            }
        }
        self.content.last_result = Some(result);
    }

    // ------------------------------------------------------ updates

    /// What this agent can do with an install instruction: install
    /// unattended (an official signed build whose updater is present,
    /// enrolled over HTTPS), only say an update exists, or nothing because
    /// the person turned updates off (`design/updates.md`).
    pub(crate) fn update_capability(&self) -> crate::autoupdate::Capability {
        crate::autoupdate::capability(
            self.can_install_unattended(),
            crate::autoupdate::allowed(&self.store),
        )
    }

    /// Where this agent asks for its updates: its enrolled sink, or with
    /// no account the brand's update origin (`design/updates.md`, "An
    /// agent with no account"); none for a brand without one.
    pub(crate) fn update_origin(&self) -> Option<String> {
        crate::autoupdate::origin_for(
            self.identity.enrolled(),
            self.identity.sink_url.as_deref(),
            self.deps.feed.as_ref().map(|f| f.origin()),
        )
        .map(str::to_string)
    }

    /// This install's update seed and the check's offset in seconds, made
    /// and kept on first need (`autoupdate::seed`).
    fn update_seed(&mut self) -> (String, i64) {
        if self.update_seed.is_none() {
            let seed = crate::autoupdate::seed(&self.store);
            let offset = crate::autoupdate::check_offset_for(&seed);
            self.update_seed = Some((seed, offset));
        }
        self.update_seed.clone().expect("set above")
    }

    /// How long after one version check the next is due: six hours, and
    /// with no account six hours plus this install's own offset of up to
    /// an hour, so installs that started together do not ask together.
    fn version_check_every(&mut self) -> f64 {
        if self.identity.enrolled() || self.deps.feed.is_none() {
            return VERSION_CHECK_EVERY_S;
        }
        // Asked every tick: the kept offset, with no copy of the seed.
        let offset = match &self.update_seed {
            Some((_, offset)) => *offset,
            None => self.update_seed().1,
        };
        VERSION_CHECK_EVERY_S + offset as f64
    }

    #[cfg(target_os = "macos")]
    fn can_install_unattended(&self) -> bool {
        crate::tray::update::can_install(
            crate::tray::update::available(),
            self.update_origin().as_deref(),
        )
    }

    /// Linux installs itself from the signed tarball (decision 6).
    #[cfg(target_os = "linux")]
    fn can_install_unattended(&self) -> bool {
        crate::linuxupdate::capable(self.update_origin().as_deref())
    }

    /// Windows installs nothing unattended until its installer is
    /// code-signed: decision 6.
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    fn can_install_unattended(&self) -> bool {
        false
    }

    /// Keep the sink's instruction. A `now` this machine has not acted on,
    /// with no newer release in the notice yet, asks for the notice at once:
    /// the release an owner just pressed *Update now* for may be younger
    /// than the six-hourly check.
    fn note_install(&mut self, install: Option<hopsense_core::wire::InstallDirective>, now: f64) {
        if let Some(d) = &install
            && d.mode == "now"
            && d.requested_at.is_some()
            && d.requested_at != self.auto_update.handled_request
            && !self
                .update
                .as_ref()
                .is_some_and(|n| n.available(AGENT_VERSION))
            && now - self.last_version_check > 60.0
        {
            self.last_version_check = 0.0;
        }
        self.install = install;
    }

    /// An event the moment it happened: opened and closed at once, so it is
    /// queued for upload like any closed event.
    fn instant_event(&mut self, ts: i64, kind: &str, severity: &str, detail: &str) {
        match self.store.open_event(ts, kind, severity, "", detail) {
            Ok(id) => {
                log::info!("event: {kind} {detail}");
                if let Err(e) = self.store.close_event(id, ts) {
                    log::error!("store: close_event: {e}");
                }
            }
            Err(e) => log::error!("store: open_event: {e}"),
        }
    }

    /// Report what the last install did, then decide whether this is the
    /// moment for the next one. Twice a minute is often enough: an
    /// instruction arrives at most once a minute.
    fn maybe_update(&mut self, now: f64) {
        // Once a start, before any install this agent starts: the copies
        // the helper keeps beside the app until it knows how a run ended.
        if !self.recovery_swept && self.updating.is_none() {
            self.recovery_swept = true;
            self.sweep_recovery_copies();
        }
        if self.shared.take_update_request() {
            self.install_asked(now);
        }
        if let Some(o) = crate::autoupdate::take_result(&self.state_dir) {
            self.updating = None;
            // A helper that gave up waiting for the app it had installed
            // left "failed"; this agent is that app (2026-09-20). Corrected
            // before anything is said about it.
            let (o, _) = crate::autoupdate::reconcile(o, AGENT_VERSION, now as i64);
            log::info!("update: {} {} ({:?})", o.outcome, o.version, o.message);
            // A terminal that asked for it is told how it ended.
            let told = self.settle_terminal_ask(&o, now);
            // A run the person asked for that failed while this agent kept
            // running: say so once, as a notification, never a window.
            if o.outcome == "failed" && o.mode.as_deref() == Some("attended") && !told {
                let (title, body) = crate::autoupdate::unfinished_notice(
                    &crate::config::brand().name,
                    AGENT_VERSION,
                );
                self.desktop_notice(now, &title, &body);
            }
            // The helper that left this result has finished, whatever
            // the ending: what it kept beside the app is not needed.
            self.sweep_recovery_copies();
            if let Some((severity, detail)) = crate::autoupdate::outcome_event(&o) {
                self.instant_event(o.ts, crate::autoupdate::EVENT_KIND, severity, &detail);
            }
            // An update that happened with nobody watching is said once, on
            // this machine, by the version it installed: on the desktop, and
            // in the menu for a day.
            if let Some((summary, body)) =
                crate::autoupdate::installed_notice(&o, AGENT_VERSION, &crate::config::brand().name)
            {
                self.updated = Some((summary.clone(), now));
                self.desktop_notice(now, &summary, &body);
            }
        }
        if now - self.last_update_decision < 30.0 {
            return;
        }
        self.last_update_decision = now;
        // With no account there is no sink to say when: `auto`, spread by
        // this install's seed in place of the device id it does not have.
        let no_account = crate::autoupdate::no_account_directive();
        let (device_id, directive) = match self.identity.device_id.clone() {
            Some(id) if self.identity.enrolled() => (id, self.install.as_ref()),
            _ if self.deps.feed.is_some() => (self.update_seed().0, Some(&no_account)),
            _ => return,
        };
        let offered = self.update.as_ref().map(|n| n.latest.clone());
        // `as` saturates: never away since start is i64::MAX.
        let awake_for = self.awake_for(now) as i64;
        let facts = crate::autoupdate::Facts {
            capable: self.can_install_unattended(),
            allowed: crate::autoupdate::allowed(&self.store),
            running: AGENT_VERSION,
            offered: offered.as_deref(),
            directive,
            device_id: &device_id,
            now: now as i64,
            busy: self.content.is_running() || self.modules.is_running(),
            awake_for,
        };
        let before = self.auto_update.clone();
        let decision = crate::autoupdate::decide(&facts, &mut self.auto_update);
        if self.auto_update != before {
            self.auto_update.save(&self.store);
        }
        match decision {
            crate::autoupdate::Decision::Wait => {}
            crate::autoupdate::Decision::Refuse { version } => {
                log::info!(
                    "update: {version} requested, but updates are turned off on this machine"
                );
                let (severity, detail) = crate::autoupdate::refused_event(&version);
                self.instant_event(now as i64, crate::autoupdate::EVENT_KIND, severity, &detail);
            }
            crate::autoupdate::Decision::Install { version, requested } => {
                log::info!(
                    "update: installing {version} unattended ({})",
                    if requested { "requested" } else { "automatic" }
                );
                if let Err(e) = self.launch_unattended_update() {
                    log::warn!("update: could not start the updater: {e}");
                    let detail = format!("failed {version}: {e}");
                    self.instant_event(now as i64, crate::autoupdate::EVENT_KIND, "warn", &detail);
                }
            }
        }
    }

    /// Remove the helper's recovery copies beside the app, where nothing
    /// is installing (`autoupdate::sweep_beside_running_app`): nothing at
    /// all off macOS, one directory listing on a Mac with nothing to sweep.
    fn sweep_recovery_copies(&self) {
        let swept = crate::autoupdate::sweep_beside_running_app(&self.state_dir);
        if swept > 0 {
            log::info!("update: the helper's recovery directories removed: {swept}");
        }
    }

    /// Take a terminal's update request (`hopsense-agent update`).
    ///
    /// It takes the menu's path, `install_asked`, so an install still
    /// starts from one place; what a click would be told on the desktop is
    /// written to the request's answer. An install the menu already
    /// started is the one the terminal waits for.
    fn watch_update_ask(&mut self, now: f64) {
        use hopsense_core::updateask::{self as files, State, Taken};
        if !UPDATE_ASKS || now - self.update_ask_checked_at < UPDATE_ASK_POLL_S {
            return;
        }
        self.update_ask_checked_at = now;
        let req = match files::take(&self.state_dir, now as i64) {
            Taken::Nothing => return,
            Taken::Discarded(why) => {
                log::warn!("update: {why}");
                return;
            }
            Taken::Request(r) => r,
        };
        log::info!("update: asked by {} (request {})", req.from, req.id);
        self.terminal_ask = Some(req.id);
        if let Some((version, _)) = self.updating.clone() {
            self.tell_terminal(now, State::Installing, Some(&version), "");
            return;
        }
        self.tell_terminal(now, State::Checking, None, "");
        self.install_asked(now);
    }

    /// Write where a terminal's update stands into its answer. `false` when
    /// no terminal is waiting, so the caller says it on the desktop as it
    /// does for a click. From `installing` on the answer's file carries
    /// the id and the install's own outcome completes it
    /// (`settle_terminal_ask`), in this agent or the one that follows it.
    fn tell_terminal(
        &mut self,
        now: f64,
        state: hopsense_core::updateask::State,
        version: Option<&str>,
        message: &str,
    ) -> bool {
        use hopsense_core::updateask::{self as files, State};
        let Some(id) = self.terminal_ask.clone() else {
            return false;
        };
        if state != State::Checking {
            self.terminal_ask = None;
        }
        let answer = files::Answer {
            id,
            at: now as i64,
            state,
            version: version.map(str::to_string),
            message: message.to_string(),
        };
        if let Err(e) = files::write_answer(&self.state_dir, &answer) {
            log::warn!("update: could not answer request {}: {e}", answer.id);
        }
        true
    }

    /// An install's outcome, for the terminal still waiting on it: the
    /// answer left at `checking` or `installing`, by this agent or the one
    /// the install replaced, is completed. One already final is somebody
    /// else's and stays as it was said.
    fn settle_terminal_ask(&mut self, o: &crate::autoupdate::Outcome, now: f64) -> bool {
        use hopsense_core::updateask::{self as files, State};
        let Some(waiting) = files::read_answer(&self.state_dir).filter(|a| !a.state.settled())
        else {
            return false;
        };
        let state = match o.outcome.as_str() {
            "installed" => State::Installed,
            "current" => State::Current,
            _ => State::Failed,
        };
        let message = match state {
            State::Failed => o.message.clone().unwrap_or_default(),
            _ => String::new(),
        };
        if self.terminal_ask.as_deref() == Some(waiting.id.as_str()) {
            self.terminal_ask = None;
        }
        let answer = files::Answer {
            at: now as i64,
            state,
            version: (!o.version.is_empty()).then(|| o.version.clone()),
            message,
            ..waiting
        };
        if let Err(e) = files::write_answer(&self.state_dir, &answer) {
            log::warn!("update: could not answer request {}: {e}", answer.id);
        }
        true
    }

    /// A person chose "Update and restart" or "Check for updates" in the
    /// menu (design/updates.md). A newer version already
    /// known is installed now: the signed helper with no window, recorded
    /// as by hand. With nothing newer known the sink is asked now, by the
    /// loop's own version check (`check_version`), and `answer_asked` acts
    /// on its answer: a newer version is installed the same way, and
    /// otherwise the person is told once. A click while that answer is out,
    /// or while the schedule's own check is out, waits for it: one check a
    /// click at most, and never two at once.
    fn install_asked(&mut self, now: f64) {
        use hopsense_core::updateask::State;
        if self.asked_check.is_some() {
            log::info!("update: asked for again; the check is still out");
            return;
        }
        let newer = self.update.as_ref().map(|n| n.latest.clone()).filter(|v| {
            crate::version::compare_versions(v, AGENT_VERSION) == std::cmp::Ordering::Greater
        });
        let Some(version) = newer else {
            log::info!("update: asked for with nothing newer known; asking the sink");
            self.asked_check = Some(now);
            if self.version_inflight.is_none() {
                self.check_version(now);
            }
            // No sink to ask: no answer is coming.
            if self.asked_check.is_some() && self.version_inflight.is_none() {
                self.answer_asked(now, false);
            }
            return;
        };
        log::info!("update: installing {version} (asked for by a person)");
        match self.launch_asked_update() {
            Ok(()) => {
                self.tell_terminal(now, State::Installing, Some(&version), "");
                self.updating = Some((version, now));
            }
            Err(e) => {
                log::warn!("update: could not start the updater: {e}");
                let detail = format!("failed {version} by hand: {e}");
                self.instant_event(now as i64, crate::autoupdate::EVENT_KIND, "warn", &detail);
                if !self.tell_terminal(now, State::Failed, Some(&version), &e) {
                    let brand = crate::config::brand().name;
                    self.desktop_notice(now, &format!("{brand} update did not start"), &e);
                }
            }
        }
    }

    /// The version check a click waited for is over: `answered` when the
    /// sink answered it (with a version, with none published, or refusing
    /// this one), not when the call failed or was abandoned. A newer
    /// version is installed as the click asked; otherwise the person is
    /// told this is the newest, or, for a check that got no answer, what a
    /// failed asked install says. Nothing is retried: the six-hourly
    /// schedule is the retry.
    fn answer_asked(&mut self, now: f64, answered: bool) {
        use hopsense_core::updateask::State;
        if self.asked_check.take().is_none() {
            return;
        }
        if self
            .update
            .as_ref()
            .is_some_and(|n| n.available(AGENT_VERSION))
        {
            self.install_asked(now);
            return;
        }
        // An enrolment that ended, or a sink that refuses this version
        // (the menu says "Update required"), is not "up to date". The menu
        // offers no click then; a terminal can always type one, and is told.
        if self.update_origin().is_none() || self.too_old {
            log::info!("update: the check a person asked for found nothing to install");
            let why = if self.identity.enrolled() {
                crate::autoupdate::ASKED_NOTHING_OFFERED
            } else {
                crate::autoupdate::ASKED_NOT_CONNECTED
            };
            self.tell_terminal(now, State::Failed, None, why);
            return;
        }
        let (title, body) = if answered {
            log::info!("update: asked for by a person; {AGENT_VERSION} is the newest");
            if self.tell_terminal(now, State::Current, Some(AGENT_VERSION), "") {
                return;
            }
            crate::autoupdate::current_notice(self.identity.enrolled())
        } else {
            log::info!("update: asked for by a person; the sink did not answer");
            if self.tell_terminal(now, State::Failed, None, crate::autoupdate::ASKED_NO_ANSWER) {
                return;
            }
            crate::autoupdate::unfinished_notice(&crate::config::brand().name, AGENT_VERSION)
        };
        self.desktop_notice(now, &title, &body);
    }

    #[cfg(target_os = "macos")]
    fn launch_asked_update(&self) -> Result<(), String> {
        let origin = self.update_origin().ok_or("no service to update from")?;
        crate::tray::update::launch_asked(&self.state_dir, &origin)
    }

    /// On Linux the menu installs without the loop (in-process), so what
    /// reaches here is a terminal's `update`: the same install, recorded as
    /// by hand, and only by a copy that installs its own updates
    /// (`linuxupdate::capable`); any other is told to run the install line.
    #[cfg(target_os = "linux")]
    fn launch_asked_update(&self) -> Result<(), String> {
        match self.update_origin() {
            Some(origin) if crate::linuxupdate::capable(Some(&origin)) => {
                crate::linuxupdate::launch(&self.state_dir, &origin, AGENT_VERSION, "attended")
            }
            _ => Err(crate::autoupdate::ASKED_NOT_SELF_UPDATING.into()),
        }
    }

    /// Windows installs nothing from the loop, so nothing reaches here but
    /// a test.
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    fn launch_asked_update(&self) -> Result<(), String> {
        Err("this platform installs nothing from the loop".into())
    }

    #[cfg(target_os = "macos")]
    fn launch_unattended_update(&self) -> Result<(), String> {
        let origin = self.update_origin().ok_or("no service to update from")?;
        crate::tray::update::launch_unattended(&self.state_dir, &origin)
    }

    #[cfg(target_os = "linux")]
    fn launch_unattended_update(&self) -> Result<(), String> {
        let origin = self.update_origin().ok_or("no service to update from")?;
        crate::linuxupdate::launch(&self.state_dir, &origin, AGENT_VERSION, "unattended")
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    fn launch_unattended_update(&self) -> Result<(), String> {
        Err("this platform installs nothing unattended yet".into())
    }

    // ------------------------------------------------------ version notice

    fn note_update(&mut self, a: &hopsense_core::wire::AgentVersion, now: f64) {
        let origin = self.update_origin();
        let (notice, refused) =
            UpdateNotice::from_wire(a, now as i64).vetted(origin.as_deref(), self.update.as_ref());
        self.note_update_refusals(refused);
        // Said once for a version: the notice comes with every upload.
        if notice.available(AGENT_VERSION) && self.update_offer_said != notice.latest {
            log::info!(
                "agent version {} available: {:?}",
                notice.latest,
                notice.download_url
            );
            self.update_offer_said = notice.latest.clone();
        }
        // Stored when what it offers changed, and otherwise once an hour
        // so `status` still says about when the sink last said it. In
        // memory, and so in `live.json`, it is always the newest.
        let changed = self
            .update
            .as_ref()
            .is_none_or(|kept| !kept.same_offer(&notice));
        if changed || (notice.checked_ts - self.update_saved_ts).abs() >= UPDATE_NOTICE_SAVE_EVERY_S
        {
            notice.save(&self.store);
            self.update_saved_ts = notice.checked_ts;
        }
        self.update = Some(notice);
    }

    /// Say why a notice's addresses were refused, once for as long as the
    /// sink keeps sending the same ones: the notice rides on every upload.
    fn note_update_refusals(&mut self, refused: Vec<String>) {
        let said = refused.join("; ");
        if !said.is_empty() && said != self.update_refused {
            log::warn!("version notice: {said}");
        }
        self.update_refused = said;
    }

    /// `GET /v1/version`: at start and every six hours, beside the notice
    /// that rides on every ingest response. The call runs off the loop;
    /// the answer is read on this tick if the runner had it at once (the
    /// tests' fake) and on a later tick otherwise.
    ///
    /// With no account the brand's update feed is asked instead
    /// (`design/updates.md`, "An agent with no account"), every six hours
    /// and this install's offset: never once the person turned updates
    /// off, since nothing would come of it, except for a check a person
    /// asked for (`asked_check`). An enrolled agent never asks it.
    fn check_version(&mut self, now: f64) {
        self.poll_version(now);
        if self.version_inflight.is_some() {
            return;
        }
        self.last_version_check = now;
        let ticket = if let Some(sink) = self.deps.sink.clone() {
            self.deps.upload.version(sink)
        } else if let Some(feed) = self.deps.feed.clone().filter(|_| {
            !self.identity.enrolled()
                && (self.asked_check.is_some() || crate::autoupdate::allowed(&self.store))
        }) {
            self.deps.upload.feed(feed)
        } else {
            return;
        };
        self.version_inflight = Some((ticket, now));
        self.poll_version(now);
    }

    fn poll_version(&mut self, now: f64) {
        let Some((ticket, started)) = self.version_inflight.take() else {
            return;
        };
        let answered = match ticket.try_take() {
            Some(Ok(a)) => {
                self.note_update(&a, now);
                true
            }
            Some(Err(e @ (WireError::ProtocolRetired { .. } | WireError::AgentTooOld { .. }))) => {
                self.require_update(&e, now);
                true
            }
            // The sink publishes no release for this platform: an answer.
            Some(Err(WireError::Server { status: 404, body })) if body == "no_release" => {
                log::debug!("version check: no release published");
                true
            }
            Some(Err(e)) => {
                log::debug!("version check: {e}");
                false
            }
            None if now - started > UPLOAD_INFLIGHT_MAX_S => {
                log::debug!(
                    "version check: no answer in {:.0} s; abandoned",
                    now - started
                );
                false
            }
            None => {
                self.version_inflight = Some((ticket, started));
                return;
            }
        };
        self.answer_asked(now, answered);
    }

    /// A reachable provider explicitly refused this version. Keep the
    /// enrollment and local measurements, and retry daily in case its
    /// policy is lifted. Persist the warning for this executable version;
    /// an upgraded executable gets a fresh chance immediately.
    fn require_update(&mut self, error: &WireError, now: f64) {
        self.too_old = true;
        self.upload_not_before = now + REVOKED_RETRY_S;
        self.meta_keep(META_INCOMPATIBLE_VERSION, AGENT_VERSION);
        let mut notice = self.update.clone().unwrap_or_default();
        if let WireError::AgentTooOld {
            min_supported,
            agent,
        } = error
        {
            if let Some(agent) = agent {
                let refused;
                (notice, refused) = UpdateNotice::from_wire(agent, now as i64)
                    .vetted(self.identity.sink_url.as_deref(), self.update.as_ref());
                self.note_update_refusals(refused);
            }
            if !min_supported.is_empty() {
                notice.min_supported = Some(min_supported.clone());
            }
        }
        notice.checked_ts = now as i64;
        notice.save(&self.store);
        self.update_saved_ts = notice.checked_ts;
        self.update = Some(notice);
        log::error!("{error}; measuring locally, uploads paused until compatible; retrying daily");
    }

    // --------------------------------------------------------------- pause

    /// Probes stop; what is queued still uploads. Measurement resumes when
    /// the tray says so or the hour is up.
    pub(crate) fn set_paused(&mut self, paused: bool) {
        if paused == self.paused {
            return;
        }
        self.paused = paused;
        // The `kicks` listener follows at once, either way, and the
        // `apps` reader.
        self.modules.kicks.recheck();
        self.modules.apps.recheck();
        if paused {
            log::info!("paused: probes stopped");
            // Nothing is watched while paused, so nothing open stays open
            // across it: a router outage open when a pause began used to be
            // closed at resume, an hour later, as one hour-long outage.
            let now = self.deps.clock.now();
            self.lose_sight(now, now);
            self.close_intervals(now);
            // The Wi-Fi too: the first reading after the pause is a first
            // sighting, never a roam or a disconnection across it.
            self.link_watch.lose_sight(now, &self.store);
            self.stop_probes();
            self.modules.stop("paused");
        } else {
            log::info!("resumed");
            let now = self.deps.clock.now();
            (self.last_minute_flush, self.skip_partial_minute) = arm_minute_flush(now);
            self.rebuild_probes();
        }
    }

    /// Port of `Daemon.flush_minute`, in the protocol's shape. Flushes the
    /// completed wall-clock minute `[boundary - 60, boundary)` stamped
    /// `boundary - 60` (DIAGR-3, 2026-12-05). A window with no sample on any
    /// leg is not a minute of measurement and makes no row.
    fn flush_minute(&mut self, boundary: i64, now: f64) {
        let minute_ts = boundary - 60;
        let start = minute_ts as f64;
        let end = boundary as f64;
        let local = in_window(&self.local, start, end);
        let pairs = in_window(&self.pair, start, end);
        let pairs_silent = in_window(&self.pair_silent, start, end);
        let internet = self.seated_lists_in(start, end);
        self.minute_internet = Some((now, merged_stats(&internet)));
        let bloat = self.seated_lists_in(end - load::BUFFERBLOAT_WINDOW_S, end);
        let edge = self.edge_lists_in(start, end);
        let icmp = self.icmp_anchor_samples_in(start, end);
        let observed = self.observed_lists_in(start, end);
        // An ISP edge reached through a VPN, or past a phone's mobile
        // network, is not the ISP's leg.
        let edge = if !self.edge_is_the_isps() {
            Vec::new()
        } else {
            edge
        };
        // A tether is metered on the wire whatever the platform said
        // (2026-09-13): the row used to carry the platform's answer alone.
        let network = self.network();
        let metered = fingerprint::metered_on(
            self.route.as_ref().and_then(|r| self.deps.net.metered(r)),
            network.as_ref().map(|n| n.kind),
        );
        self.content.metered_minute = metered;
        let own_checks = self.own_check_spans(end);
        let inputs = MinuteInputs {
            now: start,
            local: &local,
            pairs: self.pair_probe.is_some().then_some(pairs.as_slice()),
            pairs_silent: self.pair_probe.is_some().then_some(pairs_silent.as_slice()),
            own_checks: &own_checks,
            edge: &edge,
            internet: &internet,
            internet_bloat_window: &bloat,
            icmp_anchor: &icmp,
            instruments: self.seated_keys(),
            observed: &observed,
            rates: self.rates,
            packet_rates: self.packet_rates,
            traffic: self.traffic.take_minute(),
            link: self.minute_link(),
            network,
            metered,
            tz_offset_s: self.deps.net.tz_offset_s(),
            vpn: self.minute_vpn(end),
            blocked: self.blocked_probes(),
            captive: self.captive.confirmed(),
            // The leg of a confirmed outage still open as the minute closes,
            // so the sink withholds this minute the way the agent withholds
            // its index, without the open interval ever reaching the wire.
            outage: match self.state() {
                "local-down" => Some("local".into()),
                "wan-down" => Some("wan".into()),
                "tunnel-down" => Some("tunnel".into()),
                _ => None,
            },
        };
        if !inputs.any_samples() {
            log::debug!("minute {minute_ts}: no samples on any leg, no row");
            return;
        }
        let row = MinuteRow::build(inputs);
        self.minute_tails = Some((now, minute_tails(&row)));
        let index = self.minute_index(now);
        self.minute_index = Some((row.ts, index));
        let written = self
            .store
            .put_scored_minute(&row, index, self.identity.enrolled());
        match written {
            Ok(()) => log::debug!(
                "minute {}: local p50 {:?} internet p50 {:?} loss {:?} lag {:?}",
                row.ts,
                row.local.p50,
                row.internet.p50,
                row.internet.loss,
                row.lag()
            ),
            Err(e) => log::error!("store: put_minute: {e}"),
        }
        // An hour that has just ended is folded into the row the history
        // keeps for a year (`Store::fold_hours`); every other minute this
        // reads nothing.
        match self
            .store
            .fold_hours(now as i64, i64::from(row.tz_offset_s.unwrap_or(0)))
        {
            Ok(0) => {}
            Ok(n) => log::debug!("history: {n} hour(s) folded"),
            Err(e) => log::warn!("store: fold_hours: {e}"),
        }
        self.keep_loss_minute(&row, now);
    }

    /// The index this minute is kept with (`query`'s rows, local-v1): the
    /// one the loop publishes from it, scored now that it is the minute the
    /// lag is scored from (`scored_internet`), as the sink scores a minute
    /// from its own row. Withheld (`None`) wherever the published index is:
    /// a leg down, a sign-in page, the probes refused, nothing in the live
    /// window. Reliability and Speed are the loop's as they stand, read
    /// from its caches; nothing here reads the store again.
    fn minute_index(&self, now: f64) -> Option<i64> {
        // `flush_minute` has just made this minute the scored one.
        let scored_lag = self
            .minute_internet
            .as_ref()
            .filter(|(at, _)| now - at <= SCORED_MINUTE_FRESH_S)
            .map(|(_, s)| s)
            .filter(|s| s.count > 0)
            .and_then(score::lag_ms);
        let local = since(&self.local, LIVE_STATS_WINDOW_S, now);
        let sampled = !local.is_empty()
            || self
                .seated_lists(LIVE_STATS_WINDOW_S, now)
                .iter()
                .any(|l| !l.is_empty());
        self.score_with(now, scored_lag, sampled).0
    }

    /// The row's tunnel: the one up at the flush, or else the one whose
    /// interval closed inside the row's window, in the shape it had then.
    /// A tunnel that carried the scored probes for part of a minute carried
    /// part of its figures, and such a minute is never the ISP's
    /// (`design/vpn.md`): read once at the flush, a VPN up for
    /// under two minutes left the rows either side of it unmarked. Only an
    /// open interval counts as up: a minute after a seam and before the
    /// next reading does not claim the tunnel.
    fn minute_vpn(&self, now: f64) -> Option<hopsense_core::wire::Vpn> {
        if let Some(v) = self.vpn.as_ref().filter(|v| v.event_id.is_some()) {
            return Some(v.sighting.wire(v.since as i64));
        }
        self.vpn_last_seen
            .as_ref()
            .filter(|(at, _)| *at >= now - MINUTE_STATS_WINDOW_S && *at <= now)
            .map(|(_, v)| v.clone())
    }

    /// The near leg's loss evidence, kept to the window: the stored rows
    /// the first time (the minutes before this run count, as they do on the
    /// sink), this row after that.
    fn keep_loss_minute(&mut self, row: &MinuteRow, now: f64) {
        let keep_from = (now - score::LOCAL_LOSS_WINDOW_S - 120.0) as i64;
        let kept = self.loss_minutes.get_or_insert_with(Vec::new);
        if kept.is_empty() {
            if let Ok(rows) = self.store.minutes_since(keep_from) {
                kept.extend(rows.iter().map(MinuteRow::loss_minute));
            }
        }
        if !kept.iter().any(|m| m.ts == row.ts) {
            kept.push(row.loss_minute());
        }
        kept.retain(|m| m.ts >= keep_from);
    }

    // ------------------------------------------------------------ upload

    fn upload_due(&self, now: f64) -> bool {
        if self.deps.sink.is_none() || self.identity.device_id.is_none() {
            return false;
        }
        if self.upload_inflight.is_some() || self.leave_inflight.is_some() {
            return false;
        }
        now >= self.upload_not_before
            && now - self.last_upload_try >= self.upload_limits.interval_s as f64
    }

    fn back_off(&mut self, now: f64, why: &str) {
        // Jitter in [1, 1.5): from the clock, so two agents started
        // together do not retry together.
        let jitter = 1.0 + (now % 1.0) * 0.5;
        let wait = self.upload_backoff * jitter;
        log::warn!("upload: {why}; retrying in {wait:.0} s");
        self.upload_not_before = now + wait;
        self.upload_backoff = f64::min(self.upload_backoff * 2.0, UPLOAD_BACKOFF_MAX_S);
    }

    /// One batch, oldest first, handed to the runner; the queue is acked
    /// on success only, when the answer comes back through `poll_upload`.
    /// Nothing here touches the network: the measurement thread stalling
    /// for the client's timeout on a sink that hung is what wrote thirty-
    /// second absences on machines that had not gone anywhere (2026-09-12).
    fn start_upload(&mut self, now: f64) {
        self.last_upload_try = now;
        let Some(sink) = self.deps.sink.clone() else {
            return;
        };
        let Some(device_id) = self.identity.device_id.clone() else {
            return;
        };
        // Every time, not once at enrolment: a loop in another process can
        // still flush a minute measured before the enrolment after it, and
        // a restart must not send what the last run held back.
        self.cut_queue_before_enrolment();
        let batch = match self.store.queue_peek(self.upload_batch_lines) {
            Ok(b) => b,
            Err(e) => {
                log::error!("store: queue_peek: {e}");
                return;
            }
        };
        if batch.is_empty() {
            return;
        }
        // Respect the body cap by trimming the batch before compressing.
        let mut ids = Vec::new();
        let mut lines = Vec::new();
        let mut bytes = 0usize;
        let mut oversized = Vec::new();
        for (id, line) in batch {
            // A line the sink can never accept is not sent: it would make
            // the whole batch `413`, halve it down to that one line, and
            // hold every record behind it until the queue's horizon took
            // it days later (2026-09-13). It is discarded, and said.
            if line.len() > MAX_LINE_BYTES {
                oversized.push((id, line));
                continue;
            }
            if bytes + line.len() > self.upload_limits.max_body_bytes.saturating_mul(4)
                && !lines.is_empty()
            {
                break;
            }
            bytes += line.len();
            ids.push(id);
            lines.push(line);
        }
        if !oversized.is_empty() {
            self.discard_oversized(&oversized);
        }
        if lines.is_empty() {
            // Only discarded lines in this peek: look again next tick
            // rather than wait out the interval with a queue still full.
            self.last_upload_try = 0.0;
            return;
        }
        let dashboard_token = self.pending_dashboard_token();
        let req = IngestRequest {
            device_id,
            agent_version: AGENT_VERSION.into(),
            probe_config_version: self.reported_probe_config_version(),
            can_update: Some(self.update_capability().wire().into()),
            dashboard_token_hash: dashboard_token.as_deref().map(dashlink::hash),
            // The modules this install could run: none off a server yet,
            // so its sink serves it none.
            modules: advertised_modules(self.server_mode),
            // And what the person said about each module the sink serves.
            modules_said: self.modules_said(),
            lines,
        };
        // A move the sink asked for rides on a real batch: sent to the
        // named address, and stored only if it is taken there.
        let (sink, moving_to) = match &self.sink_move {
            Some(m) if now >= m.not_before => {
                log::info!("sink: trying {} as the sink's own address", m.url);
                ((self.deps.sink_for)(&m.url), Some(m.url.clone()))
            }
            _ => (sink, None),
        };
        // The worker signs with its own copy of the identity; the loop's
        // stays on the loop.
        let ticket = self.deps.upload.ingest(sink, self.identity.clone(), req);
        self.upload_inflight = Some(InflightUpload {
            ticket,
            ids,
            started: now,
            moving_to,
            dashboard_token,
        });
    }

    /// Remove records longer than the sink accepts from the queue, logging
    /// each by its type, time and size and counting them where the panel
    /// reads upload health. Only ever for [`MAX_LINE_BYTES`]: a refusal for
    /// any other reason is not the line's fault and never costs a record.
    fn discard_oversized(&mut self, lines: &[(i64, String)]) {
        for (_, line) in lines {
            let v: Option<serde_json::Value> = serde_json::from_str(line).ok();
            let field = |k: &str| {
                v.as_ref()
                    .and_then(|v| v.get(k))
                    .map(|x| x.as_str().map_or_else(|| x.to_string(), str::to_string))
                    .unwrap_or_else(|| "?".into())
            };
            log::error!(
                "upload: discarding a {} record at ts {} ({}): {} bytes, over the sink's {} per line",
                field("type"),
                field("ts"),
                field("kind"),
                line.len(),
                MAX_LINE_BYTES
            );
        }
        let ids: Vec<i64> = lines.iter().map(|(id, _)| *id).collect();
        if let Err(e) = self.store.queue_ack(&ids) {
            log::error!("store: queue_ack (discard): {e}");
            return;
        }
        self.upload_dropped += ids.len() as u64;
        let _ = self
            .store
            .meta_set(META_UPLOAD_DROPPED, &self.upload_dropped.to_string());
    }

    /// Read the answer to the upload out on the wire, if it has come, and
    /// act on it exactly as the inline upload used to. An upload that has
    /// been out longer than [`UPLOAD_INFLIGHT_MAX_S`] is abandoned and
    /// counted as a failure.
    fn poll_upload(&mut self, now: f64) {
        let Some(inflight) = self.upload_inflight.take() else {
            return;
        };
        match inflight.ticket.try_take() {
            Some(Err(e)) if inflight.moving_to.is_some() => self.move_failed(now, &e.to_string()),
            Some(result) => self.finish_upload(
                now,
                &inflight.ids,
                result,
                inflight.moving_to.as_deref(),
                inflight.dashboard_token.as_deref(),
            ),
            None if inflight.moving_to.is_some()
                && now - inflight.started > UPLOAD_INFLIGHT_MAX_S =>
            {
                self.move_failed(now, "no answer")
            }
            None if now - inflight.started > UPLOAD_INFLIGHT_MAX_S => {
                let why = format!("no answer in {:.0} s; abandoned", now - inflight.started);
                self.meta_keep(META_LAST_UPLOAD_ERROR, &why);
                self.last_upload_error = Some(why.clone());
                self.note_upload_outcome(now, false);
                // A call abandoned says nothing about what it met.
                self.note_upload_reach(now, Reach::NotAsked);
                self.back_off(now, &why);
            }
            None => self.upload_inflight = Some(inflight),
        }
    }

    /// An upload to the address the sink named went unanswered or was
    /// refused: the batch is still queued and goes to the stored address
    /// on the next tick, and the move waits an hour. Not an upload failure:
    /// the stored address has not been tried.
    fn move_failed(&mut self, now: f64, why: &str) {
        if let Some(m) = self.sink_move.as_mut() {
            log::warn!(
                "sink: {} did not take the batch ({why}); staying, trying again in {:.0} min",
                m.url,
                SINK_MOVE_RETRY_S / 60.0
            );
            m.not_before = now + SINK_MOVE_RETRY_S;
        }
        self.last_upload_try = 0.0;
    }

    /// The answer's words for this machine's window (2026-10-08): where it
    /// is connected, and what it is enrolled with. Only words fit for a
    /// screen are kept (`wire::sink_words`); an answer without `now_on`
    /// forgets the last one, because the sink no longer vouches for it.
    fn note_now_on(&mut self, now_on: Option<hopsense_core::wire::NowOn>, badge: Option<&str>) {
        self.sink_now_on = now_on.and_then(|n| {
            let words = hopsense_core::wire::sink_words(&n.words)?;
            (!n.network.is_empty()).then_some(hopsense_core::wire::NowOn { words, ..n })
        });
        if let Some(badge) = badge.and_then(hopsense_core::wire::sink_words) {
            if self.store.meta_get(META_BADGE).ok().flatten().as_deref() != Some(badge.as_str()) {
                let _ = self.store.meta_set(META_BADGE, &badge);
            }
        }
    }

    /// The sink's words for where this machine is, while it is still on
    /// the network they are about.
    fn network_words(&self) -> Option<String> {
        let n = self.sink_now_on.as_ref()?;
        (self.network_fp.as_deref() == Some(n.network.as_str())).then(|| n.words.clone())
    }

    /// What the sink says its address is. Another address than the stored
    /// one starts a move; the same one ends any. A downgrade from https,
    /// or a value that is not an address, is refused and logged.
    fn note_sink_url(&mut self, named: Option<&str>, now: f64) {
        let Some(named) = named else {
            return;
        };
        let here = self.identity.sink_url.clone().unwrap_or_default();
        let (Ok(to), Ok(here)) = (
            crate::config::validate_sink_url(named),
            crate::config::validate_sink_url(&here),
        ) else {
            log::warn!("sink: named its address as {named:?}, not an address; ignored");
            return;
        };
        if to.eq_ignore_ascii_case(&here) {
            self.sink_move = None;
            return;
        }
        if here.starts_with("https://") && !to.starts_with("https://") {
            log::warn!("sink: named {to} as its address, a step down from https; ignored");
            return;
        }
        if self.sink_move.as_ref().map(|m| m.url.as_str()) != Some(to.as_str()) {
            log::info!("sink: answers as {to}; moving there from {here} on the next upload");
            self.sink_move = Some(SinkMove {
                url: to,
                not_before: now,
            });
        }
    }

    /// The token minted for a new dashboard link and not yet taken.
    fn pending_dashboard_token(&self) -> Option<String> {
        self.store
            .meta_get(META_DASHBOARD_PENDING)
            .ok()
            .flatten()
            .filter(|t| t.len() == dashlink::TOKEN_LEN)
    }

    /// The sink's word on this machine's dashboard link (security review
    /// S11, `spec/protocol-v1.md`, "A replaced dashboard link"). Asked for
    /// a new one, the agent mints a token and keeps it, and its hash rides
    /// on the next upload. `registered`, to an upload that carried the
    /// hash, makes the new link the one the tray and the panel open; a
    /// lost answer costs nothing, because the hash goes again and is
    /// answered the same. A token sent and still asked for was not taken,
    /// and another is minted, so a refusal never sticks. A token the sink
    /// neither asks for nor holds is dropped, and the link stays.
    fn note_dashboard_link(&mut self, word: Option<&str>, sent: Option<&str>) {
        let pending = self.pending_dashboard_token();
        let sent_pending = sent.is_some() && sent == pending.as_deref();
        match word {
            Some(dashlink::RENEW) => {
                if pending.is_some() && !sent_pending {
                    return;
                }
                if let Err(e) = self
                    .store
                    .meta_set(META_DASHBOARD_PENDING, &dashlink::mint())
                {
                    log::error!("dashboard: could not keep a new link's token: {e}");
                    return;
                }
                log::info!(
                    "dashboard: the sink replaced this machine's link; a new one goes with the next upload"
                );
            }
            Some(dashlink::REGISTERED) if sent_pending => {
                let base = self
                    .store
                    .meta_get(META_DASHBOARD_URL)
                    .ok()
                    .flatten()
                    .and_then(|l| dashlink::base_of(&l).map(str::to_string))
                    .or_else(|| self.identity.sink_url.clone());
                if let Some(link) = weblaunch::accept(
                    Target::Dashboard,
                    base.zip(sent).map(|(b, t)| dashlink::link(&b, t)),
                    self.identity.sink_url.as_deref(),
                ) {
                    let _ = self.store.meta_set(META_DASHBOARD_URL, &link);
                    log::info!("dashboard: this machine's new link is registered");
                }
                let _ = self.store.meta_set(META_DASHBOARD_PENDING, "");
            }
            _ if sent_pending => {
                log::warn!(
                    "dashboard: the sink neither asks for a new link nor holds this one; keeping the link it has"
                );
                let _ = self.store.meta_set(META_DASHBOARD_PENDING, "");
            }
            _ => {}
        }
    }

    /// The named address took a batch and names itself: store it, send
    /// everything there from now on, and move the dashboard link with it.
    /// The device, its key and its history are unchanged; only where it
    /// sends them is.
    fn commit_move(&mut self, to: &str) {
        let old = self.identity.sink_url.clone().unwrap_or_default();
        let Some(device_id) = self.identity.device_id.clone() else {
            return;
        };
        if let Err(e) = self.identity.set_enrolment(&device_id, to) {
            log::error!("sink: could not store the move to {to}: {e}");
            return;
        }
        self.deps.sink = Some((self.deps.sink_for)(to));
        // The link is the sink's origin and a path under it; the token in
        // the path is the device's and does not change.
        let old_base = old.trim_end_matches('/');
        if let Ok(Some(link)) = self.store.meta_get(META_DASHBOARD_URL) {
            if let Some(rest) = link.strip_prefix(old_base).filter(|r| r.starts_with('/')) {
                let _ = self.store.meta_set(
                    META_DASHBOARD_URL,
                    &format!("{}{rest}", to.trim_end_matches('/')),
                );
            }
        }
        self.sink_move = None;
        log::info!("sink: moved from {old} to {to}");
    }

    fn finish_upload(
        &mut self,
        now: f64,
        ids: &[i64],
        result: Result<IngestResponse, WireError>,
        moving_to: Option<&str>,
        dashboard_token: Option<&str>,
    ) {
        match result {
            Ok(resp) => {
                // Sent to the named address and taken there: move only if
                // that sink names the same address as its own, so two names
                // that each point at the other cannot bounce a device.
                // Only the stored sink, or one just moved to, says where the
                // device belongs: an address on trial that names a third
                // one is not followed there.
                let mut heard = true;
                if let Some(to) = moving_to {
                    let named = resp
                        .sink_url
                        .as_deref()
                        .and_then(|u| crate::config::validate_sink_url(u).ok());
                    if named.as_deref().is_some_and(|n| n.eq_ignore_ascii_case(to)) {
                        self.commit_move(to);
                    } else {
                        self.move_failed(now, "it did not name itself");
                        heard = false;
                    }
                }
                log::info!(
                    "upload: {} accepted, {} duplicate, {} rejected ({} queued lines left)",
                    resp.accepted,
                    resp.duplicates,
                    resp.rejected.len(),
                    self.store.queue_len().unwrap_or(0) - ids.len() as i64
                );
                for r in &resp.rejected {
                    log::warn!("upload: line {} rejected: {}", r.line, r.error);
                }
                let _ = self.store.queue_ack(ids);
                let _ = self
                    .store
                    .meta_set(META_LAST_UPLOAD, &(now as i64).to_string());
                self.meta_keep(META_LAST_UPLOAD_ERROR, "");
                self.last_upload_error = None;
                self.note_upload_outcome(now, true);
                self.note_upload_reach(now, Reach::Answered);
                self.upload_backoff = UPLOAD_BACKOFF_MIN_S;
                // A batch halved by a `413` grows back once the sink takes
                // one again, never past what the sink said it allows.
                if self.upload_batch_lines < self.upload_limits.max_lines {
                    let n = usize::min(
                        self.upload_batch_lines.saturating_mul(2),
                        self.upload_limits.max_lines,
                    );
                    log::info!("upload: accepted; batch back up to {n} lines");
                    self.upload_batch_lines = n;
                }
                self.revoked = false;
                self.too_old = false;
                self.meta_keep(META_INCOMPATIBLE_VERSION, "");
                if let Some(a) = &resp.agent {
                    self.note_update(a, now);
                }
                self.note_install(resp.install.clone(), now);
                if heard {
                    self.note_sink_url(resp.sink_url.as_deref(), now);
                    self.note_dashboard_link(resp.dashboard_link.as_deref(), dashboard_token);
                    self.note_now_on(resp.now_on.clone(), resp.badge.as_deref());
                }
                if let Some(cfg) = resp.probe_config {
                    self.apply_probe_config(cfg);
                }
                // More waiting? Send again right away.
                if self.store.queue_len().unwrap_or(0) > 0 {
                    self.last_upload_try = 0.0;
                }
            }
            Err(e @ WireError::Removed { .. }) => self.removed_by_sink(e, now),
            Err(e) => {
                self.meta_keep(META_LAST_UPLOAD_ERROR, &e.to_string());
                self.last_upload_error = Some(e.to_string());
                // A sink that answered and asked for a pause, or for a
                // smaller batch, is reachable: counting those as failures
                // put "sink unreachable" on the screen of a device whose
                // sink was up and busy (2026-09-13). A 5xx with no
                // Retry-After is still a failure: that is what a proxy says
                // when the sink behind it is down.
                let reachable = matches!(
                    e,
                    WireError::RateLimited { .. }
                        | WireError::Unavailable {
                            retry_after_s: Some(_),
                            ..
                        }
                        | WireError::TooLarge
                        | WireError::TooManyDays
                );
                self.note_upload_outcome(now, reachable);
                self.note_upload_reach(now, partial::upload_reach(&e));
                match e {
                    WireError::Revoked => {
                        log::error!("upload: {e}; measuring locally, retrying in a day");
                        self.revoked = true;
                        self.upload_not_before = now + REVOKED_RETRY_S;
                    }
                    WireError::AgentTooOld { .. } | WireError::ProtocolRetired { .. } => {
                        self.require_update(&e, now)
                    }
                    WireError::TooLarge | WireError::TooManyDays => {
                        if self.upload_batch_lines > 1 {
                            let n = self.upload_batch_lines / 2;
                            log::warn!("upload: {e}; halving to {n} lines");
                            self.upload_batch_lines = n;
                            self.last_upload_try = 0.0;
                        } else {
                            // One line, within the protocol's per-line limit
                            // (longer ones are never sent), and still refused:
                            // the sink or a proxy in front of it is out of
                            // spec. Not the line's fault, so it is kept, and
                            // the agent backs off rather than hammer the sink.
                            self.back_off(now, "a single line was refused as too large");
                        }
                    }
                    WireError::RateLimited { retry_after_s } => {
                        let wait = f64::min(retry_after_s as f64, UPLOAD_RETRY_AFTER_MAX_S);
                        log::warn!("upload: {e}; retrying in {wait:.0} s");
                        self.upload_not_before = now + wait;
                    }
                    WireError::Unavailable {
                        retry_after_s: Some(s),
                        ..
                    } => {
                        let wait = f64::min(s as f64, UPLOAD_RETRY_AFTER_MAX_S);
                        log::warn!("upload: {e}; retrying in {wait:.0} s");
                        self.upload_not_before = now + wait;
                    }
                    WireError::SignatureInvalid => {
                        log::error!(
                            "upload: {e}; not retrying unchanged, will try again in an hour"
                        );
                        self.upload_not_before = now + 3600.0;
                    }
                    e if e.retryable() => {
                        let why = e.to_string();
                        self.back_off(now, &why);
                    }
                    e => {
                        log::error!("upload: {e}");
                        self.upload_not_before = now + 600.0;
                    }
                }
            }
        }
    }

    /// Count consecutive failures and remember when the run began, so the
    /// operator's windows can say "sink unreachable since …" instead of
    /// nothing while the queue quietly holds.
    fn note_upload_outcome(&mut self, now: f64, ok: bool) {
        if ok {
            if self.upload_failures > 0 {
                log::info!(
                    "upload: sink reachable again after {} failure(s)",
                    self.upload_failures
                );
            }
            self.upload_failures = 0;
            self.upload_failing_since = None;
        } else {
            self.upload_failures += 1;
            if self.upload_failing_since.is_none() {
                self.upload_failing_since = Some(now);
            }
            if self.upload_failures == UNREACHABLE_AFTER_FAILURES + 1 {
                log::warn!(
                    "upload: sink unreachable since {} ({} failed uploads)",
                    self.upload_failing_since.unwrap_or(now) as i64,
                    self.upload_failures
                );
            }
        }
        self.meta_keep(META_UPLOAD_FAILURES, &self.upload_failures.to_string());
        let since = self
            .upload_failing_since
            .map(|t| (t as i64).to_string())
            .unwrap_or_default();
        self.meta_keep(META_UPLOAD_FAILING_SINCE, &since);
    }

    /// Store an upload-health meta row unless this run already stored that
    /// value under it. The first write of a run always goes, whatever the
    /// last run left, so a restart reads what it always read; after it a
    /// healthy upload a minute rewrites nothing. Every writer of such a
    /// row goes through here, and leaving forgets what was stored.
    fn meta_keep(&mut self, key: &'static str, value: &str) {
        if self.meta_kept.get(key).is_some_and(|kept| kept == value) {
            return;
        }
        match self.store.meta_set(key, value) {
            Ok(()) => {
                self.meta_kept.insert(key, value.to_string());
            }
            Err(_) => {
                self.meta_kept.remove(key);
            }
        }
    }

    /// The state line's "sink unreachable" clause, once failures exceed the
    /// threshold; `None` otherwise.
    pub(crate) fn unreachable_note(&self) -> Option<String> {
        if self.upload_failures > UNREACHABLE_AFTER_FAILURES {
            Some(unreachable_text(
                self.upload_failing_since.unwrap_or(0.0) as i64,
                self.upload_failures,
            ))
        } else {
            None
        }
    }

    // ---------------------------------------------------------------- live

    pub(crate) fn state(&self) -> &'static str {
        if self.paused {
            return "paused";
        }
        // No route; or a route and no way out, with the Wi-Fi gone or off
        // Wi-Fi. With the Wi-Fi still associated, nothing getting out is the
        // router's outage, and the outage machinery says so instead
        // (`follow_no_network`, design/blocked-and-no-network.md). So too when
        // the default route goes with the Wi-Fi associated and the router's
        // outage already open: a MacBook Air, 2026-11-08, a mesh node being
        // reflashed, said "No network" while its events said "router
        // unreachable" (verdict.json 1.11.0's `local_outage`).
        if !self.route_present && self.wifi_associated() && self.local_events.real_outage() {
            return "local-down";
        }
        if self.route.is_none() || !self.route_present || (self.no_network() && !self.refusals_lost)
        {
            return "no-route";
        }
        // Outranks the leg verdicts because it explains them: on a portal
        // the gateway often refuses pings and something answers for the
        // anchor, so "router unreachable" and "internet fine" are both
        // artefacts of the same interception (the reference's order).
        if self.captive.confirmed() {
            return "captive";
        }
        if self.local_events.real_outage() {
            return "local-down";
        }
        if self.wan_events.real_outage() {
            // The internet side, down through a VPN: the tunnel's, never the
            // ISP's (`score::OUTAGE_STATES` withholds the index for both).
            return if self.wan_events.wording.leg == TUNNEL.leg {
                "tunnel-down"
            } else {
                "wan-down"
            };
        }
        "ok"
    }

    /// Every instrument whose sends this machine is refusing, gateway
    /// probe included. Reported separately from the instrument bench
    /// because a blocked instrument is not a bad instrument: it has no
    /// measurement to be judged on.
    fn blocked_instruments(&self) -> Vec<LiveBlocked> {
        let local = self.local_probe.iter();
        let rest = self
            .internet
            .iter()
            .chain(self.edge.iter())
            .filter_map(|i| i.probe.as_ref());
        local
            .chain(rest)
            .filter_map(|p| {
                // Refusals counted as lost are the router's outage, not
                // this machine refusing (`follow_no_network`).
                let b = p
                    .blocked()
                    .filter(|_| !p.control().refusals_count_as_lost())?;
                Some(LiveBlocked {
                    key: p.key.clone(),
                    target: p.target.clone(),
                    reason: b.reason,
                    since: b.since,
                })
            })
            .collect()
    }

    /// The refused probes as the wire carries them, by leg: the router
    /// probe, each edge and internet instrument. The panel's list above
    /// keeps the target; the wire never carries an address. A probe whose
    /// refusals count as lost is not on it: its minutes are the router's
    /// outage, stored as lost probes, and a `blocked` router would have the
    /// sink and the store call them unwatched (design/blocked-and-no-network.md).
    /// Nor is an observed instrument: it is in no leg, so its refusal is no
    /// leg's (2026-10-03, a blocked `dns-common` had the device page call an
    /// internet leg answering in 4 ms blocked); the panel's list names it.
    fn blocked_probes(&self) -> Vec<hopsense_core::wire::BlockedProbe> {
        let mut out = Vec::new();
        let mut push = |leg: &str, p: &ProbeHandle| {
            if let Some(b) = p
                .blocked()
                .filter(|_| !p.control().refusals_count_as_lost())
            {
                out.push(hopsense_core::wire::BlockedProbe {
                    leg: leg.into(),
                    instrument: p.key.clone(),
                    reason: hopsense_core::wire::blocked_reason(&b.reason),
                    since: b.since as i64,
                });
            }
        };
        if let Some(p) = &self.local_probe {
            push("local", p);
        }
        for i in self.edge.iter().filter(|i| !i.cfg.observed) {
            if let Some(p) = &i.probe {
                push("edge", p);
            }
        }
        for i in self.internet.iter().filter(|i| !i.cfg.observed) {
            if let Some(p) = &i.probe {
                push("internet", p);
            }
        }
        out
    }

    fn compose_live(&self, now: f64) -> Live {
        // The latency pair of the last check, only on the network it ran on.
        let here = self.network().map(|n| n.fingerprint);
        let pings_here = self
            .content
            .last_pings
            .as_ref()
            .filter(|(fp, _)| here.as_deref() == Some(fp.as_str()))
            .map(|(_, p)| p);
        let local = Series::stats(&since(&self.local, LIVE_STATS_WINDOW_S, now));
        let internet = merged_stats(&self.seated_lists(LIVE_STATS_WINDOW_S, now));
        let edge_lists = if !self.edge_is_the_isps() {
            Vec::new()
        } else {
            self.edge_lists(LIVE_STATS_WINDOW_S, now)
        };
        let edge = if edge_lists.is_empty() {
            None
        } else {
            Some(merged_stats(&edge_lists))
        };
        // The paired probe's differences when it runs, else subtracted
        // (`design/paired-legs.md`).
        let wan = if self.pair_probe.is_some() {
            score::paired_leg(
                &since(&self.pair, LIVE_STATS_WINDOW_S, now),
                score::PAIRED_MIN_WINDOW,
            )
        } else {
            score::wan_from(&internet, &local)
        };
        // An edge whose probes were all lost (no median) cannot split the leg
        // past the router; leave `edge_legs` empty so surfaces fall back to
        // the two-hop `wan` leg instead of withholding the far leg (DIAGS-5,
        // 2026-12-05).
        let edge_legs = edge
            .as_ref()
            .filter(|e| e.p50.is_some())
            .map(|e| score::edge_legs(&internet, e, &local));
        let lag = if internet.count > 0 {
            score::lag_ms(&internet)
        } else {
            None
        };
        let (scored_window_s, scored) = self.scored_internet(now, &internet);
        let scored_lag = if scored.count > 0 {
            score::lag_ms(scored)
        } else {
            None
        };
        let scored_from = scored_lag.map(|_| ScoredFrom {
            window_s: scored_window_s,
            internet: scored.clone(),
        });
        let icmp = Series::stats(&self.icmp_anchor_samples(LIVE_STATS_WINDOW_S, now));
        let bloat = load::bufferbloat(&self.seated_lists(load::BUFFERBLOAT_WINDOW_S, now));
        // What the connection is doing right now, for `pressure`: loaded
        // over the last minute, against the idle baseline of the longer
        // window, each only with enough samples to mean something. It used
        // to read both from the five-minute window with no floor, so one
        // loaded sample made the tray amber ("congested") and load that
        // ended four minutes ago still did (2026-09-23). The idle half keeps
        // the long window because under sustained load the last minute has
        // no idle samples at all.
        let recent = load::bufferbloat(&self.seated_lists(PRESSURE_LOADED_WINDOW_S, now));
        let pressure_now = match (
            (recent.loaded_samples >= load::MIN_LOAD_SPLIT_SAMPLES)
                .then_some(recent.loaded_p50)
                .flatten(),
            (bloat.idle_samples >= load::MIN_LOAD_SPLIT_SAMPLES)
                .then_some(bloat.idle_p50)
                .flatten(),
        ) {
            (Some(loaded), Some(idle)) => score::pressure(None, Some(loaded), Some(idle)),
            _ => score::Pressure::default(),
        };
        let network = self.network();
        let local_loss = self
            .loss_minutes
            .as_deref()
            .and_then(|m| score::local_loss(m, here.as_deref(), now));
        Live {
            local_loss,
            reliability: None,
            t: now,
            agent_version: AGENT_VERSION.into(),
            spec_version: hopsense_core::SPEC_VERSION.into(),
            state: self.state().into(),
            route: self.route.as_ref().map(|r| LiveRoute {
                iface: r.iface.clone(),
                kind: r.kind.as_str().into(),
                gateway: r.gateway.map(|g| g.to_string()),
                fingerprint: network.as_ref().map(|n| n.fingerprint.clone()),
                network_kind: network.as_ref().map(|n| n.kind.as_str().to_string()),
            }),
            vpn: self
                .vpn
                .as_ref()
                .filter(|v| v.event_id.is_some())
                .map(|v| LiveVpn {
                    vpn: v.sighting.wire(v.since as i64),
                    country: self.public.as_ref().and_then(|(_, a)| a.country.clone()),
                    exit: self.public.as_ref().and_then(|(_, a)| a.colo.clone()),
                }),
            local,
            edge,
            internet: internet.clone(),
            wan,
            edge_legs,
            lag,
            lag_band: score::lag_band(&internet),
            lag_icmp: if icmp.count > 0 {
                score::lag_ms(&icmp)
            } else {
                None
            },
            scored_lag,
            scored_from,
            responsiveness: scored_lag.map(|l| score::responsiveness(Some(l))),
            pressure: pressure_now,
            inflation: bloat.inflation,
            instruments: self.bench.snapshot(
                now,
                &self.instrument_stats(hopsense_core::bench::WINDOW_S, now),
            ),
            observed: self
                .observed_lists(LIVE_STATS_WINDOW_S, now)
                .into_iter()
                .map(|o| (o.key, Series::stats(&o.samples)))
                .collect(),
            blocked: self.blocked_instruments(),
            reach: self.captive.snapshot(),
            rates: self.rates,
            packet_rates: self.packet_rates,
            own_traffic: self.own,
            loaded: self.loaded.load(Ordering::Relaxed),
            link: self.link(),
            link_names: self.link_names(),
            public: network
                .as_ref()
                .and_then(|n| n.public.as_ref())
                .map(crate::live::LivePublic::of),
            load: Some(crate::live::LiveLoad::of(
                &bloat,
                load::BUFFERBLOAT_WINDOW_S,
            )),
            station: self.live_station(),
            settings: self.published_settings(),
            paused: self.paused,
            update: self.update.clone(),
            content: LiveContent {
                last_ts: self.content.last_result.as_ref().map(|r| r.started as i64),
                last_down_mbps: self.content.last_result.as_ref().and_then(|r| r.down_mbps),
                last_up_mbps: self.content.last_result.as_ref().and_then(|r| r.up_mbps),
                last_failure: self
                    .content
                    .last_result
                    .as_ref()
                    .filter(|r| !r.ok)
                    .and_then(|r| r.failure.clone()),
                running: self.content.running.is_some(),
                waiting_since: self.content.waiting_since,
                boost_at: self.content.boost_at,
                running_since: self.content.running_since,
                phase: self
                    .content
                    .running
                    .as_ref()
                    .map(|(ticket, _)| ticket.phase().word().to_string()),
                asked: self.content.asked,
                waiting_for: self.check_waiting_for(),
                outcome: self.content.outcome.clone(),
                last_ping_idle_ms: pings_here.and_then(|p| p.ping_idle),
                last_ping_loaded_ms: pings_here.and_then(|p| p.ping_loaded),
                // Filled by `tick` from the published snapshot, so the
                // pillar the panel draws is the pillar the index used.
                score: None,
                samples: 0,
                scored: false,
                score_at: None,
                baseline_down_mbps: None,
            },
            probe_config_version: self.probe_config.version,
            // Filled from the published snapshot by `tick`, so the two
            // surfaces are one source.
            tray: LiveTray::default(),
            notifications: self
                .notifications
                .iter()
                .rev()
                .take(5)
                .map(|n| n.summary.clone())
                .collect(),
            notices: self.notice_settings,
            tray_display: self.tray_display.published(),
            upload: LiveUpload {
                enrolled: self.identity.enrolled(),
                device_id: self.identity.device_id.clone(),
                sink: self.identity.sink_url.clone(),
                queue_len: self.queue_len_now(now),
                last_upload_ts: self.published_meta(now).last_upload_ts,
                last_error: self.last_upload_error.clone(),
                revoked: self.revoked,
                too_old: self.too_old,
                failures: self.upload_failures,
                failing_since: self.upload_failing_since.map(|t| t as i64),
                unreachable: self.unreachable_note(),
                dropped_lines: self.upload_dropped,
                removed: self.removal_shown(),
            },
            modules: crate::live::LiveModules {
                peak: self
                    .modules
                    .peak
                    .live(now, self.peak_waiting_for().map(str::to_string)),
                apps: self.modules.apps.apps_reading(),
                sockets: self.modules.apps.sockets_reading(),
            },
        }
    }

    /// The removal to explain, never beside an enrolment: it is forgotten
    /// when the loop finds one (`reload_identity`), and this says so again
    /// where it is published.
    fn removal_shown(&self) -> Option<hopsense_core::leave::Removal> {
        self.removed.clone().filter(|_| !self.identity.enrolled())
    }

    /// A notice for the desktop (`desktop.rs`), kept among the loop's
    /// notices in `live.json` as well.
    fn desktop_notice(&mut self, now: f64, title: &str, body: &str) {
        self.deps.notifier.show(title, body);
        self.notifications.push(Notification {
            at: now,
            summary: title.to_string(),
            body: body.to_string(),
            urgent: false,
        });
    }

    /// An outage on the desktop (2026-09-18): announced once it has lasted
    /// `OUTAGE_NOTICE_AFTER_S`, no more often than `OUTAGE_NOTICE_GAP_S`,
    /// in the arbiter's own words, and its end said only for an outage that
    /// was announced and seen to end. One withdrawn across a seam is not
    /// seen to end (`lose_sight` forgets it).
    fn announce_outage(&mut self, now: f64) {
        let active = if self.local_events.real_outage() {
            self.watch_local.down_since.map(|s| {
                (
                    s,
                    self.local_events.wording.alarm,
                    self.local_events.wording.recovered,
                )
            })
        } else if self.wan_events.real_outage() {
            let alarm = if self.wan_events.not_back {
                self.wan_events.wording.not_back_alarm
            } else {
                self.wan_events.wording.alarm
            };
            self.watch_wan
                .down_since
                .map(|s| (s, alarm, self.wan_events.wording.recovered))
        } else {
            None
        };
        // Switched off, nothing is said, and an outage announced before the
        // switch was turned off does not get its end said either.
        if !self.notice_settings.outages {
            self.desktop_outage = None;
            return;
        }
        match (active, self.desktop_outage.take()) {
            (Some((since, alarm, recovered)), None) => {
                if !self.paused
                    && now - since >= OUTAGE_NOTICE_AFTER_S
                    && now - self.last_outage_notice >= OUTAGE_NOTICE_GAP_S
                {
                    self.desktop_notice(now, alarm.0, alarm.1);
                    self.last_outage_notice = now;
                    self.desktop_outage = Some((since, recovered));
                }
            }
            (Some(_), told) => self.desktop_outage = told,
            (None, Some((since, recovered))) => {
                let minutes = ((now - since) / 60.0).round().max(1.0) as i64;
                let body = format!("{} It was down for {minutes} min.", recovered.1);
                self.desktop_notice(now, recovered.0, &body);
            }
            (None, None) => {}
        }
    }

    /// The network the loop last confirmed (`watch_network`), which an ARP
    /// reading that fails for a tick does not move.
    fn confirmed_network(&self) -> Option<String> {
        self.network_fp
            .clone()
            .or_else(|| self.network().map(|n| n.fingerprint))
    }

    /// The Wi-Fi, internet and websites alerts (`crate::notices`), from
    /// the snapshot the tray was just given, so the desktop never says
    /// something the tray's own case does not.
    fn announce_quality(&mut self, now: f64, snapshot: &Snapshot) {
        let network = self.confirmed_network();
        let store = &self.store;
        let notices = self.quality.observe(
            crate::notices::Look {
                now,
                snapshot,
                network: network.as_deref(),
                settings: self.notice_settings,
            },
            || {
                store
                    .reliability(now)
                    .is_ok_and(|r| r.watched_s >= hopsense_core::score::RELIABILITY_MIN_WATCHED_S)
            },
        );
        for n in notices {
            self.desktop_notice(now, n.title, n.body);
        }
    }

    /// This computer blocking the probes to its router or to the internet,
    /// said once on the desktop (`crate::blocked_notice`,
    /// design/blocked-and-no-network.md): from the snapshot the tray was just
    /// given, as the quality alerts are, so the desktop never says a block
    /// the tray does not. A few comparisons a look; the store is written
    /// only when something is said or a block that was said is lifted.
    fn announce_blocked(&mut self, now: f64, snapshot: &Snapshot) {
        let network = self.confirmed_network();
        let seen = self.blocks.observe(now, snapshot, network.as_deref());
        if seen.changed {
            if let Err(e) = self.blocks.save(&self.store) {
                log::warn!("blocked notices: {e}");
            }
        }
        for block in seen.show {
            let (title, body) = block.notice(cfg!(target_os = "macos"));
            self.desktop_notice(now, title, body);
        }
    }

    /// The panel's Settings changed a switch: saved, and published in
    /// `live.json` for the panel to show back.
    fn take_notice_request(&mut self, now: f64) {
        let Some(settings) = crate::notices::take_request(&self.state_dir, now) else {
            return;
        };
        if let Err(e) = settings.save(&self.store) {
            log::warn!("notices: {e}");
        }
        log::info!("notification switches from the panel: {settings:?}");
        self.notice_settings = settings;
    }

    /// The person's settings (`crate::settings`): the panel's request,
    /// taken, checked and saved; and a `settings set` from a terminal,
    /// which writes the store from its own connection, seen when the
    /// store's `data_version` moves, looked at every
    /// [`SETTINGS_LOOK_EVERY_S`].
    fn watch_settings(&mut self, now: f64) {
        if let Some(settings) = crate::settings::take_request(&self.state_dir, now, self.settings) {
            if let Err(e) = settings.save(&self.store) {
                log::warn!("settings: {e}");
            }
            log::info!("settings from the panel: {settings:?}");
            self.settings = settings;
            return;
        }
        let (looked_at, seen) = self.settings_seen;
        if now >= looked_at && now - looked_at < SETTINGS_LOOK_EVERY_S {
            return;
        }
        let version = self.store.data_version().ok();
        self.settings_seen = (now, version);
        if version != seen {
            let settings = crate::settings::LocalSettings::load(&self.store);
            if settings != self.settings {
                log::info!("settings from another process: {settings:?}");
                self.settings = settings;
            }
            // The notification switches too, which `settings set notify_*`
            // writes (2026-12-26); the panel's own request is taken by
            // `take_notice_request`.
            let notices = crate::notices::NoticeSettings::load(&self.store);
            if notices != self.notice_settings {
                log::info!("notification switches from another process: {notices:?}");
                self.notice_settings = notices;
            }
        }
    }

    /// Whether the Linux tray icon is to be out of the bar now
    /// (`design/bar-icon.md`, *Hiding the icon*): turned off by the person,
    /// or off in Nexthop's name while a reader streams `live` (the plugin's
    /// bar widget does, all the time it is on the bar) and for
    /// [`NEXTHOP_READER_GONE_S`] after the last, so a plugin taken off the
    /// bar never leaves a computer measuring with nothing on screen. Never
    /// off Linux.
    fn tray_hidden_now(&mut self, now: f64) -> bool {
        use crate::settings::IconChoice;
        if !crate::settings::TRAY_ICON_HERE {
            return false;
        }
        match self.settings.tray_icon {
            None | Some(IconChoice::On) => {
                self.nexthop_reader_at = None;
                false
            }
            Some(IconChoice::Off) => true,
            Some(IconChoice::Nexthop) => {
                // From the first look on: a start waits for the bar's widget
                // as long as it would for one that went away.
                let mut seen = *self.nexthop_reader_at.get_or_insert(now);
                if self.marked(now, Mark::ReaderLive) {
                    seen = now;
                    self.nexthop_reader_at = Some(now);
                }
                now - seen < NEXTHOP_READER_GONE_S
            }
        }
    }

    /// What `live.json` says of the settings.
    fn published_settings(&self) -> crate::settings::Published {
        let sizes = Sizes::for_install(self.server_mode);
        let down = sizes.streams as u64 * sizes.down_cap;
        let up = (sizes.up_runs * sizes.up_streams) as u64 * sizes.up_cap;
        crate::settings::Published {
            chosen: self.settings,
            tray_icon_offered: crate::settings::TRAY_ICON_HERE,
            check_every_min: self
                .settings
                .check_every_min(self.probe_config.content_check.interval_min),
            check_max_bytes: down + up,
        }
    }

    /// The panel's Settings chose what the Linux tray icon shows: saved,
    /// handed to the tray in the snapshot, and said back in `live.json`.
    fn take_tray_request(&mut self, now: f64) {
        let Some(display) = crate::tray::display::take_request(&self.state_dir, now) else {
            return;
        };
        if let Err(e) = display.save(&self.store) {
            log::warn!("tray display: {e}");
        }
        log::info!("tray display from the panel: {display:?}");
        self.tray_display = display;
    }

    /// The system's words while it refuses the probe to the router, and
    /// only while that is this machine's doing: said in a permission's
    /// words (a firewall, a sandbox), or with something past the router
    /// answering since the refusal began, which is how macOS's Local
    /// Network denial looks. With nothing getting out the machine has no
    /// network, and telling its owner to grant a permission, then to reopen
    /// the app during the outage, is advice about the wrong thing
    /// (design/blocked-and-no-network.md). A network going away does not
    /// refuse every probe at once: on a Windows laptop on a phone hotspot the
    /// router's was refused 14 s before the last internet instrument's, and
    /// for those seconds the panel said a firewall blocked the router
    /// ("Amended", same doc).
    fn router_refusal(&self) -> Option<String> {
        if self.no_network() {
            return None;
        }
        let b = self.local_probe.as_ref()?.blocked()?;
        (b.for_permission() || self.answered_past_router_since(b.since)).then_some(b.reason)
    }

    /// Whether this machine is refusing the probe to its router, for
    /// whatever reason. The router leg is unknown while it is, so nothing
    /// is scored, whether or not the refusal is this machine's doing.
    fn router_blocked(&self) -> bool {
        self.local_probe
            .as_ref()
            .is_some_and(|p| p.blocked().is_some())
    }

    /// Router leg unknown because this machine refuses the probe to it (and
    /// refusals are not being counted as lost by `follow_no_network`) while
    /// probes to the internet are sent and all lost for at least
    /// `leg::OUTAGE_AFTER_S` (DIAGS-6, 2026-12-05). Keeps `router_refusal()`'s
    /// window, opens no event, changes no minute state, charges nothing, and
    /// raises no alert; the tray and panel simply say "No internet".
    fn internet_silent_behind_refused_router(&self, now: f64) -> bool {
        if self.paused
            || !self.route_present
            || self.route.is_none()
            || self.no_network()
            || self.away.suppressed(now)
        {
            return false;
        }
        let router_refused = self
            .local_probe
            .as_ref()
            .is_some_and(|p| p.blocked().is_some() && !p.control().refusals_count_as_lost());
        if !router_refused || self.internet_refusal().is_some() {
            return false;
        }
        let floor = self.away.event_floor();
        let samples: Vec<Sample> = self
            .total_since(leg::LEG_STREAM_WINDOW_S, now)
            .into_iter()
            .filter(|s| s.t >= floor)
            .collect();
        let Some(st) = leg::leg_state(&samples, now) else {
            return false;
        };
        !st.ok
            && st.lost >= leg::MIN_LOST_SAMPLES
            && st
                .run_since
                .is_some_and(|since| now - since >= leg::OUTAGE_AFTER_S)
    }

    /// This machine refusing every probe of the internet leg: each
    /// instrument the bench has seated refused, from the same state the
    /// minute row's `blocked` list is written from (a refusal counted as
    /// lost is the router's outage, not this). A refused send records no
    /// sample, so the leg has none and there is no Response; one seated
    /// instrument answering leaves the leg measured. The reason is a
    /// permission's words where one gave them (they name the cause), and
    /// `since` is when the last of them began refusing: from then on the
    /// leg had nothing. A few locks on the probes' states, no system call.
    fn internet_blocked(&self) -> Option<hopsense_core::probe::Blocked> {
        let seated = self.bench.active_keys();
        let mut out: Option<hopsense_core::probe::Blocked> = None;
        for i in self.internet.iter().filter(|i| seated.contains(&i.cfg.key)) {
            let p = i.probe.as_ref()?;
            let b = p
                .blocked()
                .filter(|_| !p.control().refusals_count_as_lost())?;
            out = Some(match out {
                None => b,
                Some(o) => hopsense_core::probe::Blocked {
                    since: o.since.max(b.since),
                    reason: if o.for_permission() || !b.for_permission() {
                        o.reason
                    } else {
                        b.reason
                    },
                },
            });
        }
        out
    }

    /// The system's words while this machine refuses every probe to the
    /// internet and it is this machine's doing: the router is asked and
    /// not refused, there is a route, and the refusal is in a permission's
    /// words (a firewall that filters by app) or the router has answered a
    /// probe sent since it began. A network going away refuses its probes
    /// one at a time (design/blocked-and-no-network.md, "Amended"), and naming
    /// a firewall for that would be advice about the wrong thing, as
    /// `router_refusal` keeps it for the router.
    fn internet_refusal(&self) -> Option<String> {
        if self.router_blocked() || self.route.is_none() || !self.route_present {
            return None;
        }
        let b = self.internet_blocked()?;
        (b.for_permission() || self.answered_near_since(b.since)).then_some(b.reason)
    }

    /// Whether the router, or an ISP-edge instrument, has had a reply to a
    /// probe sent after `t`.
    fn answered_near_since(&self, t: f64) -> bool {
        self.local.lock().is_ok_and(|s| s.replied_after(t))
            || self
                .edge
                .iter()
                .any(|i| i.series.lock().is_ok_and(|s| s.replied_after(t)))
    }

    /// Whether an internet or edge instrument has had a reply to a probe
    /// sent after `t`.
    fn answered_past_router_since(&self, t: f64) -> bool {
        self.internet
            .iter()
            .chain(self.edge.iter())
            .any(|i| i.series.lock().is_ok_and(|s| s.replied_after(t)))
    }

    /// Nothing this machine sends gets out: the router probe and every
    /// internet and edge instrument that reads a leg refused at once, and
    /// none of them for a permission (2026-09-28,
    /// design/blocked-and-no-network.md).
    ///
    /// An observed instrument reads no leg, so it neither makes the state
    /// nor keeps a machine out of it, as it is kept off the wire's
    /// `blocked` list ([`Daemon::blocked_probes`]). Two of its kinds could
    /// never take part: a fresh-name lookup (`dns`) and a request (`http`)
    /// record a failed lookup or connect as a lost one and never report a
    /// refusal, and every home a sink enrols runs both, so until 2026-11-11
    /// the state could not hold on an enrolled machine.
    ///
    /// A Local Network denial on macOS refuses the router alone, with "No
    /// route to host", while the internet keeps working; an app firewall
    /// refuses with a permission's words. Everything refused as unreachable
    /// is neither: the kernel has no way out, because the router is down
    /// behind a mesh node that keeps the Wi-Fi up, or the Wi-Fi itself
    /// dropped. Three machines in one house were told to grant a permission
    /// while its mesh router rebooted.
    pub(crate) fn no_network(&self) -> bool {
        let refused = |p: &ProbeHandle| p.blocked().is_some_and(|b| !b.for_permission());
        if !self.local_probe.as_ref().is_some_and(refused) {
            return false;
        }
        let mut beyond = self
            .internet
            .iter()
            .chain(self.edge.iter())
            .filter(|i| !i.cfg.observed)
            .filter_map(|i| i.probe.as_ref())
            .peekable();
        beyond.peek().is_some() && beyond.all(refused)
    }

    /// Whether the machine is on Wi-Fi and still associated, by the last
    /// network the probes were built for: `route` outlives the default
    /// route, so a mesh node holding the Wi-Fi while the router behind it
    /// is gone still reads as associated here.
    fn wifi_associated(&self) -> bool {
        self.route
            .as_ref()
            .is_some_and(|r| r.kind == platform::IfaceKind::Wifi)
            && self.link_watch.associated()
    }

    /// Once a tick, before the legs are read: while nothing gets out and
    /// the Wi-Fi is still associated, a refused send is the router not
    /// answering, and every probe records it as a lost one, so the router's
    /// outage is watched, stored and charged to the home network as any
    /// other router outage is (design/blocked-and-no-network.md). With the
    /// Wi-Fi gone, or off Wi-Fi, where a cable pulled out and a router down
    /// read the same, a refusal stays a gap: nothing is charged, and the
    /// state says there is no network.
    fn follow_no_network(&mut self) {
        let lost = self.no_network() && self.wifi_associated();
        if lost != self.refusals_lost {
            if lost {
                log::info!(
                    "no network with the Wi-Fi associated: refused sends count as lost probes \
                     until something gets out"
                );
            } else {
                log::info!("refused sends are refusals again");
            }
            self.refusals_lost = lost;
        }
        let probes = self.local_probe.iter().chain(
            self.internet
                .iter()
                .chain(self.edge.iter())
                .filter_map(|i| i.probe.as_ref()),
        );
        for p in probes {
            p.control().count_refusals_as_lost(lost);
        }
    }

    /// The index the tray shows, from the same ported functions the sink
    /// scores with: Responsiveness from Lag, Reliability from the day's
    /// outages, Speed from the recent checks on this network when they are
    /// eligible. Withheld — `None` — while a leg is confirmed down, because
    /// every input describes a window that mostly predates the outage.
    fn score_now(&self, now: f64, live: &Live) -> (Option<i64>, Speed, Option<f64>) {
        self.score_with(
            now,
            live.scored_lag,
            live.internet.count > 0 || live.local.count > 0,
        )
    }

    /// [`Daemon::score_now`] from its two inputs off the live reading: the
    /// lag Responsiveness is scored from, and whether the live window holds
    /// any probe at all. One function, so the index a minute is stored with
    /// (`flush_minute`) is the one the loop publishes from that minute.
    fn score_with(
        &self,
        now: f64,
        scored_lag: Option<f64>,
        live_sampled: bool,
    ) -> (Option<i64>, Speed, Option<f64>) {
        let speed = self.speed_now(now);
        // From the minute the sink scores, not the live 30 s: six probes lost
        // in a minute's last half read 66 on the panel and 76 on the
        // dashboard (scoring-review 11, 2026-09-23).
        let responsiveness = scored_lag.map(|l| score::responsiveness(Some(l)));
        // Charged against a day watched on this network; withheld under an
        // hour watched (spec 1.2.0, design/reliability-per-network.md),
        // so a machine pays a real outage its share of the hours it was
        // awake, and never pays another network's.
        let reliability = self.reliability_now(now);
        // Eligibility decides whether Speed may set the index; the figure
        // itself is shown either way (`score::speed_scored`).
        let spd = if speed.scored { speed.score } else { None };
        // With the router probe refused no outage on either side of the
        // router can be judged, so Reliability, and the index built on it,
        // would be figures nobody measured (2026-09-18, the sink's rule).
        // A sign-in page answering for the internet the same way: its
        // figures are the page's, not the line's (2026-09-19).
        // Paused, or with nothing measured in the live window (no route),
        // an index would be built from Reliability and Speed alone: a
        // figure about a connection nobody is measuring. The tray already
        // hid it on the same two conditions; the panel drew it, under a
        // headline saying "Paused", and the sink had no rows to score at
        // all (2026-09-23). Withheld here, so every surface agrees.
        // No route is nothing measured whatever the window holds: a router
        // still on the link takes echoes it never answers, so the window
        // fills with lost ones (a MacBook Air, 2026-11-08, "No network" beside
        // 94 from Reliability and Speed while a mesh node was reflashed).
        // Nor is an internet leg this machine refuses to probe, whoever
        // answers on this side of it: a firewall that filters by app,
        // letting the router's probe through, had the tray say "Your
        // connection is fine · 94" with no Response at all.
        let state = self.state();
        let measuring = !self.paused
            && state != "no-route"
            && live_sampled
            && self.internet_blocked().is_none();
        let index = if measuring
            && score::scored_now(state)
            && !self.router_blocked()
            && !self.captive.confirmed()
        {
            score::index(responsiveness, reliability, spd)
        } else {
            None
        };
        (index, speed, reliability)
    }

    /// Speed as the model takes it from this network's own history: the
    /// median of its last few checks, judged against its own normal.
    ///
    /// The selection itself is `score::speed_from_history`, shared with the
    /// sink through golden vectors. The agent's job here is only to hand it
    /// the right rows: this network, through this tunnel, passed, newest
    /// first.
    fn speed_now(&self, now: f64) -> Speed {
        let Some(fingerprint) = self.network().map(|n| n.fingerprint) else {
            return Speed::default();
        };
        let key = self.speed_vpn();
        let history = match self.speed_history(&fingerprint, key.as_deref(), now) {
            Ok(h) => h,
            Err(e) => {
                log::debug!("store: speed_history: {e}");
                return Speed::default();
            }
        };
        // No saturating test of our own exists to contradict a figure, so
        // there is none to pass. The parameter is the sink's `peakDown`.
        // The band now is the link's, as the minute row carries it, which is
        // what the sink judges the same checks by.
        let pick = score::speed_from_history(
            &history,
            &history,
            now,
            None,
            self.link_since(now),
            self.link().band_mhz,
        );
        Speed {
            down_mbps: pick.down_mbps,
            up_mbps: pick.up_mbps,
            at: history.first().map(|c| c.ts),
            scored: pick.scored,
            samples: pick.samples,
            baseline_down: pick.baseline_down,
            score: pick.score,
        }
    }

    /// When the link last changed under the same network: the newest band
    /// change. A check that does not say its band and is from before it is
    /// not the link the machine is on (`score::speed_check_counts`); the
    /// sink reads the same events.
    fn link_since(&self, now: f64) -> Option<f64> {
        let generation = self.store.generation();
        if let Some((g, at, ts)) = self.reads.borrow().band_change {
            if StoreReads::fresh(g, at, generation, now) && ts.is_none_or(|t| t <= now) {
                return ts;
            }
        }
        let ts = self
            .store
            .last_event_ts("band-change", now)
            .unwrap_or_else(|e| {
                log::debug!("store: last band change: {e}");
                None
            });
        let mut reads = self.reads.borrow_mut();
        reads.band_change = Some((generation, now, ts));
        #[cfg(test)]
        {
            reads.recomputes.band_change += 1;
        }
        ts
    }

    /// Reliability on this network now (`Store::reliability`), read again
    /// only once the store has been written or a minute on (`StoreReads`).
    fn reliability_now(&self, now: f64) -> Option<f64> {
        let generation = self.store.generation();
        if let Some((g, at, score)) = self.reads.borrow().reliability {
            if StoreReads::fresh(g, at, generation, now) {
                return score;
            }
        }
        let score = self.store.reliability(now).ok().and_then(|r| r.score);
        let mut reads = self.reads.borrow_mut();
        reads.reliability = Some((generation, now, score));
        #[cfg(test)]
        {
            reads.recomputes.reliability += 1;
        }
        score
    }

    /// This network's passed checks through this tunnel, newest first
    /// (`Store::speed_history`), read again only once the store has been
    /// written or a minute on (`StoreReads`). The window is applied to the
    /// cached rows at every call, so a cached read answers exactly what a
    /// fresh one would.
    fn speed_history(
        &self,
        fingerprint: &str,
        vpn: Option<&str>,
        now: f64,
    ) -> Result<Vec<score::SpeedCheck>, hopsense_core::store::StoreError> {
        let generation = self.store.generation();
        let since = now - score::BASELINE_DAYS * 86_400.0;
        let window = |rows: &[score::SpeedCheck]| -> Vec<score::SpeedCheck> {
            rows.iter()
                .filter(|c| c.ts >= since.floor() && c.ts <= now.floor())
                .cloned()
                .collect()
        };
        if let Some(c) = &self.reads.borrow().speed {
            if StoreReads::fresh(c.generation, c.at, generation, now)
                && c.network == fingerprint
                && c.tunnel.as_deref() == vpn
            {
                return Ok(window(&c.checks));
            }
        }
        let checks = self.store.speed_history(fingerprint, vpn, now)?;
        let out = window(&checks);
        let mut reads = self.reads.borrow_mut();
        reads.speed = Some(CachedChecks {
            generation,
            at: now,
            network: fingerprint.to_string(),
            tunnel: vpn.map(str::to_string),
            checks,
        });
        #[cfg(test)]
        {
            reads.recomputes.speed += 1;
        }
        Ok(out)
    }

    /// The upload queue's length (`Store::queue_len`), counted again only
    /// once the store has been written or a minute on (`StoreReads`). The
    /// count walks the whole table: thousands of lines on a computer that
    /// is not enrolled or whose sink is away, every two seconds.
    fn queue_len_now(&self, now: f64) -> i64 {
        let generation = self.store.generation();
        if let Some((g, at, lines)) = self.reads.borrow().queue_len {
            if StoreReads::fresh(g, at, generation, now) {
                return lines;
            }
        }
        let Ok(lines) = self.store.queue_len() else {
            return 0;
        };
        let mut reads = self.reads.borrow_mut();
        reads.queue_len = Some((generation, now, lines));
        #[cfg(test)]
        {
            reads.recomputes.queue_len += 1;
        }
        lines
    }

    /// The meta rows the tray and `live.json` show (the last upload, the
    /// tenant, the badge, the dashboard link), read again only once the
    /// store has been written or a minute on (`StoreReads`): four
    /// statements a publication, one of them twice, for rows that change
    /// with an upload's answer at most.
    fn published_meta(&self, now: f64) -> PublishedMeta {
        let generation = self.store.generation();
        if let Some((g, at, rows)) = &self.reads.borrow().meta {
            if StoreReads::fresh(*g, *at, generation, now) {
                return rows.clone();
            }
        }
        let get = |key: &str| self.store.meta_get(key).ok().flatten();
        let rows = PublishedMeta {
            last_upload_ts: get(META_LAST_UPLOAD).and_then(|s| s.parse().ok()),
            tenant: get(META_TENANT),
            badge: get(META_BADGE),
            dashboard_url: get(META_DASHBOARD_URL),
        };
        let mut reads = self.reads.borrow_mut();
        reads.meta = Some((generation, now, rows.clone()));
        #[cfg(test)]
        {
            reads.recomputes.meta += 1;
        }
        rows
    }

    /// What the next check is sized from: this network's own best
    /// (`content::sizing_hint`), never another network's. Fresh or not,
    /// unlike Speed, which withholds a figure older than the link it is on:
    /// sizing a check from nothing would spend the caps every morning.
    fn sizing_hint(&self, now: f64) -> (Option<f64>, Option<f64>) {
        let Some(fingerprint) = self.network().map(|n| n.fingerprint) else {
            return (None, None);
        };
        let key = self.speed_vpn();
        let history = self
            .speed_history(&fingerprint, key.as_deref(), now)
            .unwrap_or_default();
        hopsense_core::content::sizing_hint(&history)
    }

    /// This line's capacity for "carrying traffic": the median download of
    /// this network's last few checks (`score::SPEED_MEDIAN_OF`, the lower
    /// middle as Speed takes it), fresh or not, since a traffic floor needs
    /// a capacity overnight too. The newest check alone set it until
    /// 2026-10-14, so one slow or fast reading moved the floor for an hour,
    /// against the decision that it is the median.
    fn line_capacity(&self, now: f64) -> Option<f64> {
        let fingerprint = self.network()?.fingerprint;
        let key = self.speed_vpn();
        let history = self
            .speed_history(&fingerprint, key.as_deref(), now)
            .unwrap_or_default();
        let mut recent: Vec<f64> = history
            .iter()
            .take(score::SPEED_MEDIAN_OF)
            .map(|c| c.down_mbps)
            .collect();
        if recent.is_empty() {
            return None;
        }
        recent.sort_by(f64::total_cmp);
        recent.get((recent.len() - 1) / 2).copied()
    }

    /// The last hour of minute rows as the tray's buckets, plus what the
    /// hour's events were. A bucket with no row is unmonitored, which is
    /// not the same as a good minute. Each bucket is its highest round
    /// trip, the minute's internet median: the figure on the line above it
    /// (since 2026-10-13; the minute's Lag before). Read again only once
    /// the store has been written (`Store::generation`), the wall-clock
    /// minute rolls over, or an event inside the hour ages out mid-minute.
    fn hour_of(&self, now: f64) -> HourSummary {
        let generation = self.store.generation();
        let end = (now as i64).div_euclid(60) * 60;
        if let Some(c) = &self.reads.borrow().hour {
            if c.generation == generation
                && c.end == end
                && now >= c.at
                && c.next_expiry.is_none_or(|exp| now < exp)
            {
                return c.value.clone();
            }
        }
        let (value, next_expiry, ok) = self.hour_of_uncached_with_expiry(now);
        if ok {
            let mut reads = self.reads.borrow_mut();
            reads.hour = Some(CachedHour {
                generation,
                end,
                at: now,
                next_expiry,
                value: value.clone(),
            });
            #[cfg(test)]
            {
                reads.recomputes.hour += 1;
            }
        }
        value
    }

    #[cfg(test)]
    fn hour_of_uncached(&self, now: f64) -> HourSummary {
        self.hour_of_uncached_with_expiry(now).0
    }

    fn hour_of_uncached_with_expiry(&self, now: f64) -> (HourSummary, Option<f64>, bool) {
        let sp = &crate::tray::verdict::spec().sparkline;
        let per = sp.minutes_per_bucket.max(1) * 60;
        let n = sp.buckets.max(1);
        let window = (n as i64) * per;
        let end = (now as i64).div_euclid(60) * 60;
        let start = end - window;
        let mut buckets = vec![Bucket { worst_ms: None }; n];
        let trips_res = self.store.round_trips_since(start);
        if let Ok(trips) = &trips_res {
            for &(ts, rt) in trips {
                let i = ((ts - start) / per) as usize;
                if i >= n {
                    continue;
                }
                if let Some(rt) = rt {
                    let slot = &mut buckets[i].worst_ms;
                    *slot = Some(slot.map_or(rt, |w: f64| w.max(rt)));
                }
            }
        }
        let (mut drops, mut outages) = (0usize, 0usize);
        let (mut first_drop, mut first_outage) = (None::<f64>, None::<f64>);
        let mut next_expiry: Option<f64> = None;
        let events_res = self.store.events(window as f64, 100, now);
        if let Ok(events) = &events_res {
            let at_limit = events.len() >= 100;
            let next_min = (end + 60) as f64;
            for e in events {
                let counts = match e.kind.as_str() {
                    "outage" => {
                        outages += 1;
                        let at = e.ts as f64;
                        if at >= start as f64 {
                            first_outage = Some(first_outage.map_or(at, |f: f64| f.min(at)));
                        }
                        true
                    }
                    "disruption" => {
                        drops += 1;
                        let at = e.ts as f64;
                        if at >= start as f64 {
                            first_drop = Some(first_drop.map_or(at, |f: f64| f.min(at)));
                        }
                        true
                    }
                    _ => false,
                };
                // Open events (`ended_ts.is_none()`) never age out until a
                // store write closes them. Closed events leave `Store::events`
                // once `(now - window) as i64 > max(ts, ended_ts)`.
                if counts || at_limit {
                    if let Some(ended) = e.ended_ts {
                        let last_ts = e.ts.max(ended);
                        let exp = if last_ts < 0 {
                            (last_ts + window) as f64
                        } else {
                            (last_ts + window + 1) as f64
                        };
                        if exp < next_min {
                            next_expiry = Some(next_expiry.map_or(exp, |cur| cur.min(exp)));
                        }
                    }
                }
            }
        }
        // The caption words the outages when there are any and the drops
        // otherwise, and its time is the first of the kind it words: a drop
        // at 07:12 before an outage at 07:40 is "one outage at 07:40".
        let first = if outages > 0 {
            first_outage
        } else {
            first_drop
        };
        let ok = trips_res.is_ok() && events_res.is_ok();
        ((buckets, drops, outages, first), next_expiry, ok)
    }

    fn publish_snapshot(&self, live: &Live) {
        let (index, speed, reliability) = self.score_now(live.t, live);
        let (hour, hour_drops, hour_outages, hour_first_event) = self.hour_of(live.t);
        let meta = self.published_meta(live.t);
        let tether = live
            .route
            .as_ref()
            .is_some_and(|r| r.network_kind.as_deref() == Some("tether"));
        // The tails the hop is chosen by, from the window the delay is
        // scored from (`scored_internet`): the last flushed minute's row
        // while it is fresh, the live window's before the first minute or
        // after a gap. A minute that made no row leaves none of its own.
        let [local_p95, isp_p95, internet_p95] = match (&self.minute_internet, &self.minute_tails) {
            (Some((at, _)), Some((tails_at, tails)))
                if tails_at == at && live.t - at <= SCORED_MINUTE_FRESH_S =>
            {
                *tails
            }
            _ => {
                let live_edge = live
                    .edge_legs
                    .as_ref()
                    .filter(|e| e.isp.p95.is_some() && e.beyond.p95.is_some());
                [
                    live.local.p95,
                    live_edge.and_then(|e| e.isp.p95),
                    match live_edge {
                        Some(e) => e.beyond.p95,
                        None => live.wan.p95,
                    },
                ]
            }
        };
        let edge_med = live
            .edge_legs
            .as_ref()
            .filter(|e| e.isp.p50.is_some() && e.beyond.p50.is_some());
        self.shared.publish(Snapshot {
            tray_display: self.tray_display,
            tray_hidden: self.tray_hidden,
            t: live.t,
            state: live.state.clone(),
            index,
            band: index.map(|i| score::band(Some(i as f64)).to_string()),
            has_data: live.internet.count > 0 || live.local.count > 0,
            legs: Legs {
                local_ms: live.local.p50,
                isp_ms: edge_med.and_then(|e| e.isp.p50),
                // With an edge instrument seated the far leg is the one past
                // the edge when both derived legs have a median; an edge with
                // no median falls back to `wan` instead of blanking out the
                // leg past the router (DIAGS-5, 2026-12-05). `wan` is
                // router→internet and already holds the ISP's share, so when
                // the split is present it must not be paired with `isp_ms`.
                internet_ms: match edge_med {
                    Some(e) => e.beyond.p50,
                    None => live.wan.p50,
                },
                total_ms: live.internet.p50,
                wireless: live.link.kind == "wifi",
                tether,
                vpn: live.vpn.is_some(),
                // Its address routes into a tunnel and no pinned echo runs:
                // nothing is asking the router (a refused pin, or the
                // internet in the tunnel too).
                router_unprobed: self.gateway_tunnelled && self.local_probe.is_none(),
                // The far leg is the paired probe's differences where it
                // ran and `internet - local` where it did not, as the
                // minute row's far leg is for the per-app verdicts.
                local_p95,
                isp_p95,
                internet_p95,
            },
            vpn: live.vpn.as_ref().map(|v| crate::control::VpnView {
                iface: v.vpn.iface.clone(),
                via: v.vpn.via.len(),
                probed: v.vpn.probed,
            }),
            checks_paused: (tether || self.content.metered_minute) && !self.settings.metered_checks,
            speed_failure: speed_failure(self.content.last_result.as_ref(), live.t),
            loss: live.internet.loss,
            local_loss: live.local_loss.clone(),
            lookups_failing_since: self.lookups_event.and_then(|_| self.lookups.since()),
            lookups_cause: self.lookups_event.and(self.lookup_cause.clone()),
            part_unreachable_since: self.part_event.and_then(|_| self.part.since()),
            captive_since: self.captive.since(),
            outage_since: self
                .local_events
                .real_outage()
                .then_some(self.watch_local.down_since)
                .or_else(|| {
                    self.wan_events
                        .real_outage()
                        .then_some(self.watch_wan.down_since)
                })
                .flatten(),
            tz_offset_s: self.deps.net.tz_offset_s().unwrap_or(0),
            router_blocked: self.router_refusal(),
            internet_blocked: self.internet_refusal(),
            internet_silent_unjudged: self.internet_silent_behind_refused_router(live.t),
            updated: self
                .updating
                .as_ref()
                .filter(|(_, at)| live.t - at < UPDATING_SHOWN_S)
                .map(|(version, _)| format!("Updating to {version}\u{2026}"))
                .or_else(|| {
                    self.updated
                        .as_ref()
                        .filter(|(_, at)| live.t - at < UPDATED_SHOWN_S)
                        .map(|(line, _)| line.clone())
                }),
            speed,
            hour,
            hour_drops,
            hour_outages,
            hour_first_event,
            responsiveness: live.responsiveness,
            scored_lag_parts: live
                .scored_from
                .as_ref()
                .and_then(|f| score::lag_parts(&f.internet)),
            reliability,
            checking: self.content.is_running(),
            wifi_band: self
                .link_watch
                .latest
                .as_ref()
                .filter(|_| live.link.kind == "wifi")
                .and_then(|l| l.freq_mhz)
                .map(|f| hopsense_core::wifi::band_of(f).to_string()),
            pressure: live.pressure.state.clone(),
            own: live.own_traffic,
            enrolled: self.identity.enrolled(),
            last_upload_ts: meta.last_upload_ts,
            tenant: meta.tenant,
            badge: meta.badge,
            network_words: self.network_words(),
            // Only an address the tray and the panel would open: a stored
            // one the policy refuses leaves "Open dashboard" greyed rather
            // than a live item that does nothing.
            dashboard_url: weblaunch::allowed(
                Target::Dashboard,
                meta.dashboard_url,
                self.identity.sink_url.as_deref(),
            ),
            device_id: self.identity.device_id.clone(),
            sink: self.identity.sink_url.clone(),
            update_origin: self.update_origin(),
            update: self.update.clone(),
            paused: self.paused,
            too_old: self.too_old,
            revoked: self.revoked,
            removed: self.removal_shown(),
            unreachable: self.unreachable_note(),
            leaving: self.leave_inflight.is_some(),
        });
    }

    // ---------------------------------------------------------------- loop

    /// Start the probes and arm the timers. The first minute row comes after
    /// a full window: a flush on the first tick would label an empty minute
    /// as measured.
    pub fn start(&mut self) {
        let now = self.deps.clock.now();
        self.start_probes();
        (self.last_minute_flush, self.skip_partial_minute) = arm_minute_flush(now);
        self.last_bench_eval = now;
        if let Some(url) = &self.identity.sink_url {
            if url.starts_with("http://") {
                log::warn!(
                    "sink {url} is plain http: uploads are signed but NOT encrypted (development only)"
                );
            }
        }
        log::info!(
            "{} agent {} started; enrolled: {}; probe config v{}",
            crate::config::brand().name,
            AGENT_VERSION,
            self.identity.enrolled(),
            self.probe_config.version
        );
        log::info!("state directory: {}", self.state_dir.display());
        let brand = crate::config::brand();
        match startup_notice(
            self.identity.enrolled(),
            &self.state_dir,
            &brand,
            &crate::config::command_name(),
        ) {
            Some((true, notice)) => log::warn!("{notice}"),
            Some((false, notice)) => log::info!("{notice}"),
            None => {}
        }
        self.check_version(now);
        if self.content.last_test == 0.0 {
            // First run on this machine: a prompt check once the link has
            // settled, then the regular cadence, which survives restarts.
            self.content.last_test = now;
            self.content.boost_at = Some(now + CONTENT_AFTER_NETWORK_CHANGE_S);
        }
    }

    /// Whether the details window is open, or a `hopsense-agent stream`
    /// reads `live.json`: each writes the time into its mark
    /// (`recent::PANEL_OPEN_FILE`, `recent::READER_LIVE_FILE`) while it
    /// runs, or a stream of `apps` (`recent::READER_APPS_FILE`) while a
    /// module of its is on. Looked at only while a watched write is due.
    fn live_watched(&mut self, now: f64) -> bool {
        self.marked(now, Mark::Panel)
            || self.marked(now, Mark::ReaderLive)
            || (self.modules.apps.on() && self.marked(now, Mark::ReaderApps))
    }

    /// Whether the window's Apps view is open, or a stream reads the `apps`
    /// key (`recent::READER_APPS_FILE`): the system's table is then read
    /// every 3 s (`modules::apps`).
    fn apps_watched(&mut self, now: f64) -> bool {
        self.marked(now, Mark::ReaderApps)
    }

    /// The same for `recent.json`: the window, or a stream that reads it
    /// (`recent::READER_RECENT_FILE`).
    fn recent_watched(&mut self, now: f64) -> bool {
        self.marked(now, Mark::Panel) || self.marked(now, Mark::ReaderRecent)
    }

    /// Whether `which` mark holds a time within `PANEL_OPEN_FRESH_S` of
    /// now. Each mark is read once a second at most, through the bounded
    /// door (64 bytes, never a link or a FIFO, which would hold the loop);
    /// a missing one is one failed open.
    fn marked(&mut self, now: f64, which: Mark) -> bool {
        let slot = &mut self.panel_checked[which as usize];
        if now - slot.0 < 1.0 && now >= slot.0 {
            return slot.1;
        }
        let name = match which {
            Mark::Panel => hopsense_core::recent::PANEL_OPEN_FILE,
            Mark::ReaderLive => hopsense_core::recent::READER_LIVE_FILE,
            Mark::ReaderRecent => hopsense_core::recent::READER_RECENT_FILE,
            Mark::ReaderApps => hopsense_core::recent::READER_APPS_FILE,
        };
        let marked = hopsense_core::support::read_state_file(&self.live_dir.join(name), 64)
            .ok()
            .flatten()
            .and_then(|bytes| String::from_utf8(bytes).ok()?.trim().parse::<f64>().ok());
        let open =
            marked.is_some_and(|t| (now - t).abs() <= hopsense_core::recent::PANEL_OPEN_FRESH_S);
        *slot = (now, open);
        open
    }

    /// `recent.json`: the last half hour in five-second points, for the
    /// panel's live chart (`hopsense_core::recent`). Written whole or not at
    /// all, like `live.json`, and never uploaded.
    fn write_recent(&mut self, now: f64) {
        use hopsense_core::recent::{self, RECENT_WINDOW_S};
        while self
            .vpn_spans
            .front()
            .is_some_and(|&(_, to)| to < now - RECENT_WINDOW_S)
        {
            self.vpn_spans.pop_front();
        }
        let mut spans: Vec<(f64, f64)> = self.vpn_spans.iter().copied().collect();
        if let Some(v) = self.vpn.as_ref().filter(|v| v.event_id.is_some()) {
            spans.push((v.since, now));
        }
        // The edge as `compose_live` takes it: none while a tunnel carries it.
        let edge = if !self.edge_is_the_isps() {
            Vec::new()
        } else {
            self.edge_lists(RECENT_WINDOW_S, now)
        };
        let pairs = self
            .pair_probe
            .is_some()
            .then(|| since(&self.pair, RECENT_WINDOW_S, now));
        let mut file = recent::fold_paired(
            now,
            &since(&self.local, RECENT_WINDOW_S, now),
            &self.seated_lists(RECENT_WINDOW_S, now),
            &edge,
            &spans,
            pairs.as_deref(),
        );
        let readings: Vec<(f64, i32)> = self.sig_readings.iter().copied().collect();
        recent::attach_signal(&mut file, &readings);
        recent::attach_traffic(&mut file, |from, width| {
            self.recent_traffic.rate(from, width)
        });
        if let Ok(json) = serde_json::to_vec(&file) {
            self.write_live_file(hopsense_core::statedir::RECENT_FILE, |path| {
                hopsense_core::atomic::write_snapshot(path, &json)
            });
        }
    }

    /// Where this agent's live files go: `statedir::live_dir`'s answer,
    /// made ready, or the state folder when it cannot be (said once, in the
    /// log).
    fn live_dir_for(state_dir: &Path) -> PathBuf {
        let live = hopsense_core::statedir::live_dir(state_dir);
        match hopsense_core::statedir::prepare_live_dir(&live, state_dir) {
            Ok(()) => live,
            Err(e) => {
                log::warn!(
                    "live files: {} cannot be used ({e}); writing them in {}",
                    live.display(),
                    state_dir.display()
                );
                state_dir.to_path_buf()
            }
        }
    }

    /// Write one of the live files (`statedir::LIVE_FILES`) with `write`,
    /// into `live_dir`. A runtime folder emptied under a running agent is
    /// made again and the write tried once more. After the first write
    /// there, the state folder's copies an older release left are taken
    /// away, so a reader of that release finds no agent rather than a
    /// reading that never changes. Whether it was written.
    fn write_live_file(
        &mut self,
        name: &str,
        write: impl Fn(&Path) -> std::io::Result<()>,
    ) -> bool {
        use hopsense_core::statedir;
        let path = self.live_dir.join(name);
        let mut written = write(&path);
        if let Err(e) = &written {
            if e.kind() == std::io::ErrorKind::NotFound
                && self.live_dir != self.state_dir
                && statedir::prepare_live_dir(&self.live_dir, &self.state_dir).is_ok()
            {
                written = write(&path);
            }
        }
        if let Err(e) = &written {
            log::debug!("{}: {e}", path.display());
            return false;
        }
        if !self.live_files_moved && self.live_dir != self.state_dir {
            self.live_files_moved = true;
            statedir::remove_live_files(&self.state_dir);
        }
        true
    }

    /// The tray's view of a snapshot, for `live.json`: the same functions
    /// the tray calls, on the same snapshot, so the operator's window and
    /// the menu cannot drift apart.
    fn tray_view(snapshot: &crate::control::Snapshot) -> LiveTray {
        LiveTray {
            enrolled: snapshot.enrolled,
            device_id: snapshot.device_id.clone(),
            tenant: snapshot.tenant.clone(),
            badge: snapshot.badge.clone(),
            network_words: snapshot.network_words.clone(),
            dashboard_url: snapshot.dashboard_url.clone(),
            index: snapshot.index,
            band: snapshot.band.clone(),
            verdict: crate::tray::experience_line(snapshot),
            verdict_long: crate::tray::experience_sentence(snapshot),
            // `Caps::NONE`: the tooltip is the same whatever this build
            // and this install can do, and `live.json` must not vary with
            // whether a panel binary happens to sit beside the agent.
            // Asserted by `the_tooltip_does_not_depend_on_what_the_build_can_do`.
            tooltip: crate::tray::model(
                snapshot,
                &crate::config::brand().name,
                AGENT_VERSION,
                crate::tray::Caps::NONE,
            )
            .tooltip,
            paused: snapshot.paused,
            sink_unreachable: snapshot.unreachable.clone(),
            outage_since: snapshot.outage_since,
            lookups_failing_since: snapshot.lookups_failing_since,
            lookups_cause: snapshot.lookups_cause.clone(),
            part_unreachable_since: snapshot.part_unreachable_since,
            captive_since: snapshot.captive_since,
            // The tray's lines as an assistant reads them (the MCP's
            // `status`), never drawn in a menu: the long forms.
            lines: crate::tray::info_lines(snapshot, true)
                .into_iter()
                .map(|(_, l)| l)
                .collect(),
            router_blocked: snapshot.router_blocked.clone(),
            internet_blocked: snapshot.internet_blocked.clone(),
            router_unprobed: snapshot.legs.router_unprobed,
            updated: snapshot.updated.clone(),
        }
    }

    /// Re-read the identity after something outside the loop enrolled
    /// this device (the tray's dialog). Returns true when the loop went
    /// from unenrolled to enrolled.
    ///
    /// Without this the loop keeps the identity it read when it started,
    /// so a subscriber who enrols from the tray keeps measuring into a
    /// local history nobody sees until the process is restarted — which
    /// on macOS means quitting a menu-bar app and finding it again in
    /// Applications. Nobody would, and the enrolment would look broken.
    ///
    /// The sink is only built when there is none: a test with a fake sink
    /// keeps its fake, and the real path only ever has `None` here,
    /// because a sink is built exactly when an identity is enrolled.
    pub(crate) fn reload_identity(&mut self) -> bool {
        // Asked because something outside the loop may have enrolled this
        // device, through a connection of its own.
        self.reads.borrow_mut().forget_others_rows();
        if self.identity.enrolled() {
            return false;
        }
        let fresh = match Identity::load_or_create(&self.state_dir) {
            Ok(i) => i,
            Err(e) => {
                log::warn!("identity reload: {e}");
                return false;
            }
        };
        if !fresh.enrolled() {
            return false;
        }
        let sink_url = fresh.sink_url.clone().unwrap_or_default();
        self.identity = fresh;
        if self.deps.sink.is_none() && !sink_url.is_empty() {
            self.deps.sink = Some(Arc::new(HttpSink(Client::new(
                &sink_url,
                AGENT_VERSION,
                platform::os_name(),
                platform::arch(),
            ))));
        }
        // The enrolment wrote the sink's probe config and upload limits
        // into the store; both are the sink's answer, not ours to guess.
        if let Some(cfg) = self
            .store
            .meta_get(META_PROBE_CONFIG)
            .ok()
            .flatten()
            .and_then(|j| serde_json::from_str::<ProbeConfig>(&j).ok())
        {
            self.apply_probe_config(cfg);
        }
        if let Some(limits) = self
            .store
            .meta_get(META_UPLOAD_LIMITS)
            .ok()
            .flatten()
            .and_then(|j| serde_json::from_str::<UploadLimits>(&j).ok())
            .filter(|l| l.validate().is_ok())
        {
            self.upload_batch_lines = limits.max_lines;
            self.upload_limits = limits;
        }
        // Consent covers what is measured from the enrolment on (S06): the
        // cutoff the enrolment recorded, or this moment for one that did
        // not record one (an older agent's `enrol`), which is later and so
        // never lets more through. The rows stay in the local history.
        let now = self.deps.clock.now();
        let from = self
            .store
            .meta_get(META_UPLOAD_FROM)
            .ok()
            .flatten()
            .and_then(|v| v.parse::<i64>().ok())
            .unwrap_or_else(|| {
                let at = now as i64;
                let _ = self.store.meta_set(META_UPLOAD_FROM, &at.to_string());
                at
            });
        self.upload_from = Some(from);
        self.cut_queue_before_enrolment();
        // Upload at the next opportunity rather than after whatever
        // backoff an unenrolled agent happened to be sitting on.
        self.upload_not_before = 0.0;
        self.upload_backoff = UPLOAD_BACKOFF_MIN_S;
        // And the dying gasp now has somewhere to go. The platform's
        // notification thread is already holding this object, so the
        // transport is swapped inside it rather than rebuilt: a subscriber
        // who enrols from the tray and then shuts the lid must not have the
        // gasp silently pointed at nowhere.
        if let Some(gasp) = &self.gasp {
            gasp.enrolled(&self.identity);
        }
        // Enrolled again: a removal has nothing left to explain.
        self.note_removal(None);
        // Composed and written on this tick: the panel reads
        // `connect-result.json` beside `live.json`, and the file is
        // written only when a snapshot is composed (2026-12-13).
        self.last_live = f64::NEG_INFINITY;
        self.last_live_file = f64::NEG_INFINITY;
        log::info!(
            "enrolled while running: device {} with {}; uploading from now on",
            self.identity.device_id.clone().unwrap_or_default(),
            sink_url
        );
        true
    }

    /// One pass of the loop at time `now`.
    pub fn tick(&mut self, now: f64) {
        self.started_at.get_or_insert(now);
        let control = self.shared.control();
        if control.quit {
            self.running.store(false, Ordering::Relaxed);
        }
        // Before anything reads the identity this tick, including the
        // snapshot the tray is about to be handed. The tray asks at once;
        // an enrolment from any other process is found within
        // IDENTITY_POLL_S while the loop is unenrolled.
        let asked = control.reload_identity && self.shared.take_identity_reload();
        let due = !self.identity.enrolled() && now - self.identity_checked_at >= IDENTITY_POLL_S;
        if asked || due {
            self.identity_checked_at = now;
            self.reload_identity();
        }
        // A leave asked for by the tray or by a request file; its sink call
        // runs off the loop and its answer is read on a later tick.
        self.watch_leave(now, control.leave);
        // The panel's Connect, the same way.
        self.watch_connect(now);
        // And a terminal's `update`.
        self.watch_update_ask(now);
        let want_paused = control.paused_until.is_some_and(|until| now < until);
        self.set_paused(want_paused);
        // Before anything reads a stream: a pass that finds the last one
        // more than a stream's staleness horizon ago, or the wall clock set
        // since, drops everything measured before the seam.
        self.watch_seams(now);

        // Before anything reads a probe stream or a counter, and whether or
        // not the agent is paused: a pause is the agent choosing not to
        // measure, an absence is the machine deciding for it, and the
        // heartbeat has to keep telling the two apart.
        self.note_absence(now);

        // Paused or not: a paused agent answers "paused" rather than
        // leaving the panel's button waiting.
        self.take_panel_request(now);
        self.take_notice_request(now);
        self.take_tray_request(now);
        self.watch_settings(now);
        self.take_modules_request(now);
        // Paused or not: a pause stops the listening too.
        self.follow_kicks(now);
        // Paused or not: a press waits through a pause.
        self.follow_peak(now);
        // Paused or not: a pause reads nothing and keeps the totals.
        self.follow_apps(now);

        if !self.paused {
            if !self.legacy() {
                self.follow_route(now);
                self.watch_no_route(now);
                self.watch_vpn(now);
                self.watch_tether(now);
            }
            // Once a tick, after the route is known, for everything below.
            self.read_gateway_mac();
            self.watch_outages(now);
            // After the legs' watches, which decide whether a failed lookup
            // is an outage's or names' own.
            self.watch_lookups(now);
            // After the lookups: a failed check is only a portal when names
            // do not explain it.
            self.watch_captive(now);
            // After every state that keeps its own words.
            self.watch_part(now);
            self.throughput(now);
            self.sample_link(now);
            self.watch_network(now);
            self.poll_content(now);
            self.maybe_content_test(now);
            self.poll_module_run(now);
            self.maybe_module_run(now);
            self.poll_trace_run(now);
            self.maybe_trace_run(now);
        }

        self.announce_outage(now);

        if self.notifications.len() > NOTIFICATIONS_KEPT {
            let over = self.notifications.len() - NOTIFICATIONS_KEPT;
            self.notifications.drain(..over);
        }

        // Composed every two seconds, and written to `live.json` only then:
        // every time while the details window is open or a stream reads it
        // (`live_watched`), every ten seconds otherwise, and at once when
        // what a reader acts on moved.
        if now - self.last_live >= LIVE_EVERY_S {
            self.last_live = now;
            self.update_own_traffic(now);
            self.tray_hidden = self.tray_hidden_now(now);
            let mut live = self.compose_live(now);
            self.publish_snapshot(&live);
            // From the snapshot the tray just received, not a second read.
            let snapshot = self.shared.snapshot();
            let key = LiveKey::of(&snapshot, &live);
            let since_live_file = now - self.last_live_file;
            let live_file_due = self.last_live_key.as_ref() != Some(&key)
                || since_live_file >= LIVE_UNWATCHED_EVERY_S
                || self.live_watched(now);
            if live_file_due {
                self.last_live_file = now;
                self.last_live_key = Some(key);
                live.tray = Self::tray_view(&snapshot);
                live.content.score = snapshot.speed.score;
                live.content.samples = snapshot.speed.samples;
                live.content.scored = snapshot.speed.scored;
                live.content.score_at = snapshot.speed.at;
                live.content.baseline_down_mbps = snapshot.speed.baseline_down;
                live.reliability = snapshot.reliability;
                self.write_live_file(hopsense_core::statedir::LIVE_FILE, |path| {
                    crate::live::write(path, &live)
                });
            }
            self.announce_quality(now, &snapshot);
            self.announce_blocked(now, &snapshot);
        }

        // Every five seconds while the details window is open, or a stream
        // reads it (`recent_watched`); every minute otherwise, for a report
        // file's half hour.
        let since_recent = now - self.last_recent;
        if since_recent >= hopsense_core::recent::RECENT_UNWATCHED_EVERY_S
            || (since_recent >= hopsense_core::recent::RECENT_EVERY_S && self.recent_watched(now))
        {
            self.last_recent = now;
            self.write_recent(now);
        }

        let bucket = minute_bucket(now);
        let minute = bucket > minute_bucket(self.last_minute_flush);
        if minute {
            let boundary = bucket * 60;
            let partial = std::mem::take(&mut self.skip_partial_minute);
            self.last_minute_flush = boundary as f64;
            if partial {
                // Drain the partial minute's byte accumulator so the first
                // whole wall-clock minute starts clean without losing the
                // counter baseline (DIAGR-3, 2026-12-05).
                let _ = self.traffic.take_minute();
            } else if !self.paused {
                self.flush_minute(boundary, now);
                if self.legacy() {
                    self.follow_route(now);
                }
            }
        }
        // With the minute's row, so the store takes one burst of writes a
        // minute rather than a heartbeat of its own every ten seconds
        // (2026-12-14).
        self.beat(now, minute);

        if now - self.last_version_check >= self.version_check_every() {
            self.check_version(now);
        } else {
            self.poll_version(now);
        }
        self.maybe_update(now);

        if now - self.last_prune >= 3600.0 {
            self.last_prune = now;
            let enrolled = self.identity.enrolled();
            let queue_days = self.queue_days();
            if let Err(e) = self.store.prune(self.cfg.history_days, queue_days, now) {
                log::error!("store: prune: {e}");
            }
            if !enrolled {
                match self.store.queue_trim(QUEUE_CAP_LINES_UNENROLLED) {
                    Ok(n) if n > 0 => log::info!("not enrolled: dropped {n} oldest queued line(s)"),
                    Ok(_) => {}
                    Err(e) => log::error!("store: queue_trim: {e}"),
                }
            }
        }

        if now - self.last_bench_eval >= BENCH_EVAL_EVERY_S {
            self.last_bench_eval = now;
            let stats = self.instrument_stats(hopsense_core::bench::WINDOW_S, now);
            let changes = self.bench.evaluate(now, &stats);
            if !changes.is_empty() {
                self.apply_seats(&changes);
            }
        }

        // The upload out on the wire first, then a new one if it is time.
        // A runner that answers at once (the loop tests' fake) is read in
        // the same tick, so an upload's effects are visible where the tests
        // have always looked for them; the real one is read on a later tick.
        self.poll_upload(now);
        if self.upload_due(now) {
            self.start_upload(now);
            self.poll_upload(now);
        }
    }

    /// Register for the platform's "I am about to take the machine away"
    /// notification, and build the gasp it fires.
    ///
    /// Called from `run` and nowhere else: a test that drives `tick` by
    /// hand must not register for a real machine's power events, and a
    /// suite of them must not each start a run loop.
    fn watch_power(&mut self) {
        let gasp = Arc::new(crate::gasp::Gasp::production(
            &self.state_dir,
            self.departures.clone(),
            &self.identity,
        ));
        self.gasp = Some(gasp.clone());
        log::info!("{}", crate::power::notice());
        if !crate::power::hooked() {
            return;
        }
        self.power = Some(crate::power::watch(move |why| {
            let started = std::time::Instant::now();
            let out = gasp.fire(why);
            log::info!("{}", out.line(why, started.elapsed().as_secs_f64()));
        }));
    }

    /// An engine's yield (`yielding::Gate`), asked before heavy work as
    /// well as by its watch.
    pub fn set_yield_gate(&mut self, gate: Option<Arc<crate::yielding::Gate>>) {
        self.yield_gate = gate;
    }

    /// Whether heavy work (a speed check, a peak test's part, a capacity
    /// run) may start: always, except in an engine that finds the agent it
    /// gives way to running, which stops the loop (design/engine.md).
    fn heavy_allowed(&self, what: &str) -> bool {
        self.yield_gate
            .as_ref()
            .is_none_or(|g| g.allows(Some(what)))
    }

    pub fn run(&mut self) {
        self.watch_power();
        self.start();
        while self.running.load(Ordering::Relaxed) {
            let tick_start = Instant::now();
            let now = self.deps.clock.now();
            self.tick(now);
            let elapsed = tick_start.elapsed().as_secs_f64();
            std::thread::sleep(Duration::from_secs_f64(f64::max(0.1, TICK_S - elapsed)));
        }
        self.shutdown();
    }

    pub fn shutdown(&mut self) {
        log::info!("stopping");
        // The plain case the platform hooks do not cover: a signal, a
        // service stop, the tray's Quit. It is a departure like any other
        // and it owes the sink the same record — but only if nothing more
        // specific has already been said, because "the machine is going to
        // sleep" is the better answer when both are true.
        // The loop takes an announcement off the slot within half a second,
        // so the watch's own is said too: a shutdown the platform announced
        // and then the signal that stops this process are one departure,
        // and a second gasp here would leave the first's row open on the
        // sink with only this one's file to close (found in review,
        // 2026-12-04).
        let announced = self.away.departed().is_some()
            || self
                .departures
                .lock()
                .map(|s| !s.is_empty())
                .unwrap_or(false);
        if let Some(gasp) = self.gasp.clone() {
            if !announced {
                let started = Instant::now();
                let out = gasp.fire(Departure::AgentStop);
                log::info!(
                    "{}",
                    out.line(Departure::AgentStop, started.elapsed().as_secs_f64())
                );
            }
        }
        // A press's parts already in are kept, with what their probes said.
        let now = self.deps.clock.now();
        self.store_peak_parts(now, true);
        self.stop_probes();
        self.modules.stop("stopping");
        let _ = std::fs::remove_file(self.live_dir.join(hopsense_core::statedir::LIVE_FILE));
    }
}

impl Daemon {
    /// Drop queued records from before this enrolment (S06). Nothing to do
    /// without a cutoff.
    fn cut_queue_before_enrolment(&mut self) {
        let Some(from) = self.upload_from else {
            return;
        };
        match self.store.queue_drop_before(from) {
            Ok(0) => {}
            Ok(n) => log::info!(
                "upload: {n} queued record(s) measured before this computer was enrolled \
                 are not sent; they stay in the local history"
            ),
            Err(e) => log::error!("store: queue_drop_before: {e}"),
        }
    }

    // ------------------------------------------------------------- connect

    /// Take the panel's Connect request and start enrolling, or read the
    /// answer to the one already out (2026-10-24).
    fn watch_connect(&mut self, now: f64) {
        self.poll_connect(now);
        self.poll_sign_in(now);
        if self.connect_inflight.is_some() || now - self.connect_checked_at < CONNECT_POLL_S {
            return;
        }
        self.connect_checked_at = now;
        match hopsense_core::connect::take(&self.state_dir, now as i64) {
            hopsense_core::connect::Taken::Nothing => {}
            hopsense_core::connect::Taken::Discarded(why) => log::warn!("connect: {why}"),
            hopsense_core::connect::Taken::Request(r) => self.start_connect(r, now),
        }
    }

    fn start_connect(&mut self, req: hopsense_core::connect::Request, now: f64) {
        // Never the entry: an enrolment link carries a capability.
        log::info!("connect: asked by {} (request {})", req.from, req.id);
        // One question at a time: a new request replaces a sign-in still
        // waiting, which the person has given up on by asking again.
        if let Some(old) = self.sign_in_inflight.take() {
            log::info!("connect: the sign-in of request {} replaced", old.id);
        }
        let refused = if self.identity.enrolled() {
            Some(crate::enrol::Failure::AlreadyEnrolled {
                device_id: self.identity.device_id.clone().unwrap_or_default(),
                sink: self.identity.sink_url.clone().unwrap_or_default(),
            })
        } else if self.leave_inflight.is_some() {
            Some(crate::enrol::Failure::Other(
                "this computer is leaving its service; try again in a minute".into(),
            ))
        } else {
            None
        };
        if req.sign_in && refused.is_none() {
            self.start_sign_in(req, now);
            return;
        }
        let destination = match refused {
            Some(why) => Err(why),
            None => crate::connect::destination(&req),
        };
        let (sink, code) = match destination {
            Ok(d) => d,
            Err(why) => {
                log::info!("connect: not sent ({why})");
                self.report_connect(crate::connect::failed(&req.id, now as i64, &why));
                return;
            }
        };
        self.report_connect(crate::connect::connecting(&req.id, now as i64));
        let ticket = self.deps.upload.enrol(self.state_dir.clone(), sink, code);
        self.connect_inflight = Some(InflightConnect {
            ticket,
            id: req.id,
            started: now,
        });
        self.poll_connect(now);
    }

    fn poll_connect(&mut self, now: f64) {
        let Some(inflight) = self.connect_inflight.take() else {
            return;
        };
        let result = match inflight.ticket.try_take() {
            Some(result) => result,
            None if now - inflight.started > CONNECT_WAIT_MAX_S => {
                Err(crate::enrol::Failure::Other(format!(
                    "no answer from the server in {:.0} s; try again",
                    now - inflight.started
                )))
            }
            None => {
                self.connect_inflight = Some(inflight);
                return;
            }
        };
        let outcome = match &result {
            Ok(done) => {
                log::info!("connect: enrolled as {} with {}", done.device_id, done.sink);
                crate::connect::connected(&inflight.id, now as i64, done)
            }
            Err(why) => {
                log::info!("connect: failed ({why})");
                crate::connect::failed(&inflight.id, now as i64, why)
            }
        };
        if result.is_ok() {
            // At once, not at the next identity poll: the panel is watching.
            self.identity_checked_at = now;
            self.reload_identity();
        }
        self.report_connect(outcome);
    }

    /// Open a sign-in: draw the secret, say which page to finish on, and
    /// start asking (`hopsense_core::pairing`).
    fn start_sign_in(&mut self, req: hopsense_core::connect::Request, now: f64) {
        let brand = crate::config::Brand {
            home_services: self.home_services.clone(),
            ..crate::config::brand()
        };
        let service = match crate::connect::sign_in_service(&req, &brand) {
            Ok(s) => s,
            Err(why) => {
                log::info!("connect: no sign-in ({why})");
                self.report_connect(crate::connect::failed(&req.id, now as i64, &why));
                return;
            }
        };
        let secret = hopsense_core::pairing::draw();
        let page = hopsense_core::pairing::id(&secret)
            .ok_or(hopsense_core::weburl::Refused::Empty)
            .and_then(|id| {
                hopsense_core::pairing::page(
                    &service.url,
                    &id,
                    &hopsense_core::platform::computer_name(),
                    std::env::consts::OS,
                )
            });
        let page = match page {
            Ok(p) => p.into_string(),
            Err(why) => {
                let why = crate::enrol::Failure::Other(format!("no sign-in page: {why}"));
                self.report_connect(crate::connect::failed(&req.id, now as i64, &why));
                return;
            }
        };
        let host = crate::enrol::host_of(&service.url);
        log::info!("connect: signing in to {host} (request {})", req.id);
        self.report_connect(crate::connect::signing_in(&req.id, now as i64, &page));
        self.sign_in_inflight = Some(InflightSignIn {
            id: req.id,
            service: service.url,
            host,
            secret,
            started: now,
            next_ask: now,
            ticket: None,
            cancel_checked_at: now,
            troubled: false,
        });
        self.poll_sign_in(now);
    }

    /// Follow a sign-in: a cancel from the panel, the answer to the last
    /// question, the next question, or the end of waiting.
    fn poll_sign_in(&mut self, now: f64) {
        use crate::connect::PairStop;
        use hopsense_core::wire::{PairAnswer, WireError};
        let Some(mut p) = self.sign_in_inflight.take() else {
            return;
        };
        if now - p.cancel_checked_at >= CONNECT_POLL_S {
            p.cancel_checked_at = now;
            if hopsense_core::connect::take_cancel(&self.state_dir).as_deref()
                == Some(p.id.as_str())
            {
                log::info!("connect: sign-in cancelled from the panel");
                self.report_connect(crate::connect::cancelled(&p.id, now as i64));
                return;
            }
        }
        if let Some((ticket, asked)) = p.ticket.take() {
            match ticket.try_take() {
                None if now - asked <= PAIR_ANSWER_MAX_S => {
                    p.ticket = Some((ticket, asked));
                    self.sign_in_inflight = Some(p);
                    return;
                }
                None => {
                    if !p.troubled {
                        log::info!("connect: {} did not answer; asking again", p.host);
                        p.troubled = true;
                    }
                    p.next_ask = now;
                }
                Some(Ok(PairAnswer::Waiting)) => {
                    p.next_ask = asked + hopsense_core::pairing::ASK_EVERY_S;
                }
                Some(Ok(PairAnswer::Approved { code, tenant })) => {
                    // Never the code.
                    log::info!("connect: {tenant} took this computer in; enrolling");
                    self.report_connect(crate::connect::connecting(&p.id, now as i64));
                    let ticket = self
                        .deps
                        .upload
                        .enrol(self.state_dir.clone(), p.service, code);
                    self.connect_inflight = Some(InflightConnect {
                        ticket,
                        id: p.id,
                        started: now,
                    });
                    self.poll_connect(now);
                    return;
                }
                Some(Ok(PairAnswer::Cancelled)) => {
                    log::info!("connect: the sign-in was cancelled on the home's page");
                    let stop = PairStop::CancelledThere;
                    self.report_connect(crate::connect::pair_failed(&p.id, now as i64, &stop));
                    return;
                }
                Some(Err(why)) if crate::connect::pair_retryable(&why) => {
                    if !p.troubled {
                        log::info!("connect: asking {} failed ({why}); asking again", p.host);
                        p.troubled = true;
                    }
                    let wait = match why {
                        WireError::RateLimited { retry_after_s } => {
                            (retry_after_s as f64).min(60.0)
                        }
                        _ => hopsense_core::pairing::ASK_EVERY_S * 3.0,
                    };
                    p.next_ask = now + wait;
                }
                Some(Err(why)) => {
                    log::info!("connect: {} refused the sign-in ({why})", p.host);
                    let stop = PairStop::Refused { host: p.host, why };
                    self.report_connect(crate::connect::pair_failed(&p.id, now as i64, &stop));
                    return;
                }
            }
        }
        if now - p.started > hopsense_core::pairing::WAIT_MAX_S {
            log::info!("connect: nobody added this computer; the sign-in ended");
            let minutes = (hopsense_core::pairing::WAIT_MAX_S / 60.0).round() as u32;
            let stop = PairStop::TimedOut { minutes };
            self.report_connect(crate::connect::pair_failed(&p.id, now as i64, &stop));
            return;
        }
        if now >= p.next_ask {
            let ticket = self.deps.upload.pair(p.service.clone(), p.secret.clone());
            p.ticket = Some((ticket, now));
        }
        self.sign_in_inflight = Some(p);
    }

    fn report_connect(&self, outcome: hopsense_core::connect::Outcome) {
        if let Err(e) = hopsense_core::connect::write_outcome(&self.state_dir, &outcome) {
            log::warn!("connect: the answer could not be written: {e}");
        }
    }

    // --------------------------------------------------------------- leave

    /// Take a leave request, from the tray (`asked`) or a request file, and
    /// start telling the sink; or read the answer to the one already out.
    fn watch_leave(&mut self, now: f64, asked: bool) {
        self.poll_leave(now);
        if self.leave_inflight.is_some() {
            return;
        }
        let mut origin = None;
        if now - self.leave_checked_at >= LEAVE_POLL_S {
            self.leave_checked_at = now;
            match hopsense_core::leave::take(&self.state_dir, now as i64) {
                hopsense_core::leave::Taken::Nothing => {}
                hopsense_core::leave::Taken::Discarded(why) => log::warn!("leave: {why}"),
                hopsense_core::leave::Taken::Request(r) => {
                    log::info!("leave: asked by {} (request {})", r.from, r.id);
                    origin = Some(LeaveOrigin::File(r));
                }
            }
        }
        if origin.is_none() && asked && self.shared.take_leave_request() {
            log::info!("leave: asked from the tray");
            origin = Some(LeaveOrigin::Tray);
        }
        if let Some(origin) = origin {
            self.start_leave(origin, now);
        }
    }

    pub(crate) fn start_leave(&mut self, origin: LeaveOrigin, now: f64) {
        if !self.identity.enrolled() {
            let failure = crate::leave::Failure::NotEnrolled;
            self.report_leave(
                &origin,
                crate::leave::failed_outcome(origin.id(), now as i64, &failure),
            );
            return;
        }
        let device_id = self.identity.device_id.clone().unwrap_or_default();
        let _ = hopsense_core::leave::write_outcome(
            &self.state_dir,
            &hopsense_core::leave::Outcome {
                id: origin.id().into(),
                at: now as i64,
                state: hopsense_core::leave::State::Leaving,
                sink: self.identity.sink_url.clone(),
                device_id: Some(device_id.clone()),
                answer: None,
                set_aside: None,
                message: String::new(),
            },
        );
        self.shared.set_leaving(true);
        let Some(sink) = self.deps.sink.clone() else {
            // Enrolled with nowhere to send: nothing to tell, and the leave
            // itself still stands.
            self.finish_leave(
                origin,
                Err(WireError::Network("no connection to the service".into())),
                now,
            );
            return;
        };
        let ticket = self
            .deps
            .upload
            .leave(sink, self.identity.clone(), device_id);
        self.leave_inflight = Some(InflightLeave {
            ticket,
            origin,
            started: now,
        });
        self.poll_leave(now);
    }

    fn poll_leave(&mut self, now: f64) {
        let Some(inflight) = self.leave_inflight.take() else {
            return;
        };
        match inflight.ticket.try_take() {
            Some(result) => self.finish_leave(inflight.origin, result, now),
            None if now - inflight.started > LEAVE_WAIT_MAX_S => self.finish_leave(
                inflight.origin,
                Err(WireError::Network(format!(
                    "no answer in {:.0} s",
                    now - inflight.started
                ))),
                now,
            ),
            None => self.leave_inflight = Some(inflight),
        }
    }

    fn finish_leave(
        &mut self,
        origin: LeaveOrigin,
        result: Result<hopsense_core::wire::LeaveResponse, WireError>,
        now: f64,
    ) {
        let (answer, why) = crate::leave::answer_of(result);
        let outcome = match crate::leave::leave_locally(
            &self.state_dir,
            &self.store,
            &self.identity,
            answer,
            why,
            now as i64,
        ) {
            Ok(left) => {
                self.become_unenrolled(now);
                let mut outcome = left.outcome(origin.id());
                // A removal nobody here asked for is the one that needs
                // explaining, until the computer is enrolled again. A
                // person who asked to leave is answered by the outcome.
                if let (LeaveOrigin::Sink, hopsense_core::leave::SinkAnswer::Removed(reason)) =
                    (&origin, left.answer)
                {
                    let removal = hopsense_core::leave::Removal {
                        at: now as i64,
                        reason,
                        service: left.service(),
                    };
                    outcome.message = removal.note();
                    self.note_removal(Some(removal));
                }
                outcome
            }
            Err(failure) => {
                log::error!("leave: {failure}");
                crate::leave::failed_outcome(origin.id(), now as i64, &failure)
            }
        };
        self.shared.set_leaving(false);
        self.report_leave(&origin, outcome);
    }

    /// `410 device_removed` on a signed call (2026-10-09): the sink deleted
    /// this computer. Retrying would be refused forever, so it ends the way
    /// a completed leave does, through the same local half: the queue
    /// emptied, the enrolment forgotten, the key set aside, a fresh
    /// identity, the unenrolled pool, the local history kept. A leave out
    /// on the wire at that moment takes this as its answer.
    fn removed_by_sink(&mut self, error: WireError, now: f64) {
        let said = error.to_string();
        log::warn!("{said}; leaving the way a completed leave does");
        let origin = match self.leave_inflight.take() {
            Some(inflight) => inflight.origin,
            None => LeaveOrigin::Sink,
        };
        self.finish_leave(origin, Err(error), now);
        if self.identity.enrolled() {
            // The local half failed and said why in the log; the sink will
            // answer the same until it works, so not before an hour, and
            // the upload's last error says what it answered meanwhile.
            self.meta_keep(META_LAST_UPLOAD_ERROR, &said);
            self.last_upload_error = Some(said);
            self.upload_not_before = now + 3600.0;
        }
    }

    /// Keep, or forget, the removal the panel and the tray explain.
    fn note_removal(&mut self, removal: Option<hopsense_core::leave::Removal>) {
        if self.removed == removal {
            return;
        }
        let kept = match &removal {
            Some(r) => serde_json::to_string(r)
                .map_err(|e| e.to_string())
                .and_then(|j| {
                    self.store
                        .meta_set(META_REMOVED, &j)
                        .map_err(|e| e.to_string())
                }),
            None => self
                .store
                .meta_delete(META_REMOVED)
                .map_err(|e| e.to_string()),
        };
        if let Err(e) = kept {
            log::warn!("store: {META_REMOVED}: {e}");
        }
        self.removed = removal;
    }

    /// Say how a leave went: in the result file always, which is where the
    /// CLI and the panel read it, and to the tray when the tray asked.
    fn report_leave(&mut self, origin: &LeaveOrigin, outcome: hopsense_core::leave::Outcome) {
        if let Err(e) = hopsense_core::leave::write_outcome(&self.state_dir, &outcome) {
            log::error!("leave: {}: {e}", hopsense_core::leave::RESULT_FILE);
        }
        if *origin == LeaveOrigin::Tray {
            self.shared.set_leave_notice(outcome);
        }
    }

    /// The loop's own half of leaving: from here on it is a computer that
    /// never enrolled. A fresh identity (the next load mints it), no sink,
    /// the unenrolled pool, no upload state and nothing on the wire, and a
    /// snapshot published on this tick so the tray and the panel say so.
    fn become_unenrolled(&mut self, now: f64) {
        // Answers to calls made for the old enrolment are dropped unread: a
        // late ingest answer would write its time, its probe config and its
        // version notice back into a store that has just forgotten them.
        self.upload_inflight = None;
        self.version_inflight = None;
        // A move the old service asked for was its own: the next
        // enrolment's batches go to the service it enrols with.
        self.sink_move = None;
        match Identity::load_or_create(&self.state_dir) {
            Ok(fresh) => self.identity = fresh,
            Err(e) => {
                log::error!(
                    "leave: a fresh identity could not be made yet ({e}); the next start will"
                );
                self.identity.device_id = None;
                self.identity.sink_url = None;
            }
        }
        self.deps.sink = None;
        if let Some(gasp) = &self.gasp {
            gasp.left();
        }
        self.upload_from = None;
        self.upload_limits = UploadLimits::default();
        self.upload_batch_lines = self.upload_limits.max_lines;
        self.upload_failures = 0;
        self.upload_failing_since = None;
        self.upload_dropped = 0;
        self.upload_backoff = UPLOAD_BACKOFF_MIN_S;
        self.upload_not_before = 0.0;
        self.last_upload_try = 0.0;
        self.last_upload_error = None;
        self.revoked = false;
        self.too_old = false;
        self.update = None;
        self.update_refused.clear();
        self.update_offer_said.clear();
        self.update_saved_ts = 0;
        // The leave deleted the rows: nothing this run stored is there.
        self.meta_kept.clear();
        self.identity_checked_at = now;
        // The salt is new, so every fingerprint is: the next reading is the
        // first network of a run, not a move to a different one, and an
        // address learnt under the old fingerprint is not this one's.
        self.network_fp = None;
        self.network_route = None;
        self.network_iface = None;
        self.mac_hold = None;
        self.same_network = Default::default();
        let _ = self.store.meta_delete(META_SAME_NETWORK);
        self.public = None;
        let unenrolled = unenrolled_probe_config(&self.cfg);
        if !self.probe_config.same_probes(&unenrolled) {
            log::info!(
                "leave: probe config v{} -> the unenrolled pool",
                self.probe_config.version
            );
            self.install_probe_config(unenrolled);
        } else {
            // The same probes: no rebuild, and no module of the sink's.
            self.probe_config = unenrolled;
            self.modules_reconfigured();
        }
        // The next sink's configuration is confirmed when it is served.
        self.probe_config_confirmed_for = None;
        self.refresh_busy_floor(now);
        self.last_live = f64::NEG_INFINITY;
        self.last_live_file = f64::NEG_INFINITY;
    }

    /// Re-read this line's capacity and set the floor that decides whether
    /// a minute was carrying traffic.
    ///
    /// The capacity is the median download of the recent content checks on
    /// THIS network (`line_capacity`), so nothing new is measured for it.
    /// No checks yet means no capacity, and the fixed floor stands.
    fn refresh_busy_floor(&mut self, now: f64) {
        let capacity = self.line_capacity(now);
        let floor = load::busy_floor_bps(capacity);
        if floor != self.busy_floor_bps {
            log::info!(
                "load floor: {:.0} B/s (capacity {:?} Mbps)",
                floor,
                capacity
            );
            self.busy_floor_bps = floor;
        }
    }

    /// Say so when the network underneath us changes.
    ///
    /// The first fingerprint of a run is not an event: an agent starting on
    /// a network has not moved to it, and reporting one every launch would
    /// bury the real ones. Only a change from a network we had already
    /// named counts.
    ///
    /// Losing the route entirely is not a change either — that is a
    /// disconnection, which `linkwatch` already reports, and calling it a
    /// network change as well would say one thing twice. The fingerprint is
    /// simply left standing until a route comes back, so returning to the
    /// SAME network after a gap is silent and returning to a different one
    /// is the event it should be.
    fn watch_network(&mut self, now: f64) {
        // A field we failed to read is not a different network.
        //
        // `network()` hashes an unknown gateway MAC as the empty string,
        // which is a fine key for the networks list and a terrible one for
        // "did this change": the ARP entry for the gateway is briefly gone
        // after a roam, so the fingerprint flips to the no-MAC one and back,
        // and on 2026-09-10 that announced "Joined a different network" four
        // times while this laptop moved between two access points of the
        // same one — the exact confusion the event was added to remove.
        //
        // Not knowing is not a change, and it is not a *lack* of change
        // either: the comparison is skipped and the last fingerprint we were
        // sure of stays standing, so a machine that really did move networks
        // while the MAC was unreadable is still caught on the next tick,
        // against the right predecessor.
        let Some(route) = self.route.as_ref() else {
            return;
        };
        // This tick's reading (`read_gateway_mac`), only when it was usable.
        let Some(Some(mac)) = self.tick_gateway_mac(route) else {
            return;
        };
        // Compare the same reading we validated. A second ARP lookup can
        // fail between the guard and hashing, inventing a move to an unknown
        // router and then a move back on the next tick.
        let Some(raw) = self.gateway_fingerprint(route, mac) else {
            return;
        };
        let fp = self.same_network.resolve(&raw).to_string();
        if self.network_fp.as_deref() == Some(fp.as_str()) {
            self.mac_hold = None;
            return;
        }
        let route = route.clone();
        // Only the MAC changed: judged, never believed at once.
        let mut proved = None;
        let mut checked = false;
        if self.network_on(&route).is_some() {
            let Some(addr) = self.judge_new_mac(now, &fp) else {
                return;
            };
            proved = addr;
            checked = self.mac_hold.as_ref().is_some_and(|hold| hold.asked());
        }
        self.mac_hold = None;
        let previous = self.network_fp.replace(fp.clone());
        self.network_route = Some((route.gateway, route.iface.clone()));
        if let Some(addr) = proved {
            self.public = Some((fp, addr));
        }
        let now_by = route.kind;
        let came_by = self.network_iface.replace(now_by);
        // A different network is a different line, so the capacity we were
        // scaling by belongs to the old one.
        self.refresh_busy_floor(now);
        let Some(_previous) = previous else {
            return; // the first network of the run: its check already started
        };
        // A new network is exactly where a sign-in page is likeliest: ask
        // the reachability check now, and drop any answer about the old one.
        // A held MAC's check has just asked it, on this network.
        if !checked {
            self.captive.request();
        }
        // Which way the machine moved, when it moved between the cable and
        // Wi-Fi, is the most useful thing the sentence can say: a laptop on
        // both prefers the cable, and a cable that drops hands its traffic
        // to the Wi-Fi without anyone choosing it (decided 2026-10-01: a move
        // between the cable and Wi-Fi is said plainly). A tether is said too,
        // because "you are on a tether" explains a great deal on its own;
        // "private", said until then, described nearly every network and
        // told a reader nothing. The network is never named.
        let moved = network_move(came_by, now_by);
        let kind = route
            .gateway
            .map(|gw| fingerprint::network_kind(&gw.to_string()));
        let detail = match kind {
            Some(hopsense_core::wire::NetworkKind::Tether) => format!("{moved} \u{b7} tethered"),
            _ => moved.to_string(),
        };
        // Instantaneous, like the other link events: opened and closed at
        // the same second, with the non-zero span the store guarantees.
        let ts = now as i64;
        match self
            .store
            .open_event(ts, "network-change", "ok", "local", &detail)
        {
            Ok(id) => {
                log::info!("link event: network-change: {detail}");
                let _ = self.store.close_event(id, ts);
            }
            Err(e) => log::error!("store: network-change: {e}"),
        }
    }

    /// A new MAC on the route the machine is on (`crate::samenetwork`).
    /// `None` while it is held or once it proved to be this network;
    /// otherwise the machine moved, with the address proved on the new
    /// network if the check got one.
    fn judge_new_mac(
        &mut self,
        now: f64,
        candidate: &str,
    ) -> Option<Option<hopsense_core::wire::PublicAddr>> {
        use crate::samenetwork::{Evidence, Hold, Step};
        let on = self.network_fp.clone()?;
        let before = self
            .public
            .as_ref()
            .filter(|(fp, _)| *fp == on)
            .map(|(_, addr)| addr);
        let evidence = Evidence {
            before,
            tunnelled: self.vpn.is_some() && self.content_tunnelled != Some(false),
            sign_in_page: self.captive.confirmed(),
        };
        let hold = match &mut self.mac_hold {
            Some(hold) if hold.candidate == candidate => hold,
            held => held.insert(Hold::new(candidate.to_string(), now)),
        };
        match hold.step(now, evidence) {
            Step::Wait => None,
            Step::Ask => {
                self.captive.request();
                None
            }
            Step::Same(addr) => {
                log::info!("the router answers from a new address: the same network");
                self.same_network.add(candidate, &on);
                let stored = self.same_network.to_stored();
                if let Err(e) = self.store.meta_set(META_SAME_NETWORK, &stored) {
                    log::error!("store: same network: {e}");
                }
                self.public = Some((on, addr));
                self.mac_hold = None;
                None
            }
            Step::Moved(addr) => Some(addr),
        }
    }
}

/// What a `network-change` says first (`spec/protocol-v1.md`, the event
/// table): the move between the cable and Wi-Fi when that is what changed,
/// otherwise that the network is a different one.
fn network_move(from: Option<platform::IfaceKind>, to: platform::IfaceKind) -> &'static str {
    use platform::IfaceKind::{Ethernet, Wifi};
    match (from, to) {
        (Some(Ethernet), Wifi) => "Moved from the cable to Wi-Fi",
        (Some(Wifi), Ethernet) => "Moved from Wi-Fi to the cable",
        _ => "Joined a different network",
    }
}

/// Queue a one-shot delayed disruption re-check when a leg receives an ok
/// sample with no immediate transition (`LegWatch` saw too few expired losses,
/// or none at all for drops shorter than `pending_grace_s`).
#[allow(clippy::too_many_arguments)]
fn maybe_queue_pending_disruption(
    queue: &mut Vec<PendingDisruption>,
    st: &leg::LegState,
    prev_run_since: Option<f64>,
    prev_resumed_at: Option<f64>,
    prev_settle_until: Option<f64>,
    prev_ok: Option<f64>,
    event_floor: f64,
    grace_s: f64,
    gateway_quiet: bool,
) {
    let zero_settle_resume = match (prev_resumed_at, prev_settle_until) {
        (Some(r), Some(s)) if s <= r => Some(r),
        _ => None,
    };
    let window = if let Some(began) = prev_run_since {
        let clamp = prev_settle_until.map_or(event_floor, |s| f64::max(event_floor, s));
        match prev_ok {
            Some(ok_t) if ok_t >= clamp && ok_t < began => Some((ok_t, false)),
            _ => Some((f64::max(clamp, began), true)),
        }
    } else if let Some(ok_t) = prev_ok {
        if st.ts - ok_t >= leg::DISRUPTION_AFTER_S {
            if ok_t >= event_floor {
                Some((ok_t, false))
            } else {
                Some((event_floor, true))
            }
        } else {
            None
        }
    } else if let Some(r) = zero_settle_resume {
        let clamp = f64::max(event_floor, r);
        if st.ts - clamp >= leg::DISRUPTION_AFTER_S {
            Some((clamp, true))
        } else {
            None
        }
    } else {
        None
    };
    if let Some((after, after_inclusive)) = window {
        if st.ts > after {
            queue.push(PendingDisruption {
                after,
                after_inclusive,
                up_to: st.ts,
                due: st.ts + grace_s + TICK_S,
                gateway_quiet,
            });
        }
    }
}

/// Closed runs of lost samples `(began, ended, lost)` inside `(after, up_to]`
/// (or `[after, up_to]` when `after_inclusive`). `samples` must be sorted in
/// ascending time order; same-timestamp samples are grouped so a reply breaks
/// a run regardless of pooled-stream tie order.
fn closed_loss_runs(
    samples: &[Sample],
    after: f64,
    after_inclusive: bool,
    up_to: f64,
) -> Vec<(f64, f64, usize)> {
    let mut out = Vec::new();
    let mut run: Option<(f64, usize)> = None;
    let mut i = 0;
    while i < samples.len() {
        let t = samples[i].t;
        let mut any_ok = false;
        let mut losses = 0usize;
        while i < samples.len() && samples[i].t == t {
            if samples[i].rtt.is_some() {
                any_ok = true;
            } else {
                losses += 1;
            }
            i += 1;
        }
        let in_start = if after_inclusive {
            t >= after
        } else {
            t > after
        };
        if !in_start || t > up_to {
            continue;
        }
        if any_ok {
            if let Some((began, lost)) = run.take() {
                out.push((began, t, lost));
            }
        } else if losses > 0 {
            match &mut run {
                Some((_, lost)) => *lost += losses,
                None => run = Some((t, losses)),
            }
        }
    }
    out
}

/// Port of `Daemon.record_disruption`'s store half: stored closed, with its
/// duration, and a guaranteed non-zero span.
fn record_disruption(store: &Store, wording: Wording, began: f64, ended: f64) {
    let began_i = began as i64;
    let ended_i = i64::max(ended as i64, began_i + 1);
    let leg = wording.leg;
    match store.open_event(
        began_i,
        "disruption",
        "warn",
        leg,
        wording.disruption_detail,
    ) {
        Ok(id) => {
            log::info!("disruption on {leg}: {:.1} s", ended - began);
            let _ = store.close_event(id, ended_i);
        }
        Err(e) => log::error!("store: disruption: {e}"),
    }
}

/// What an unenrolled start says, naming the state directory in use so a
/// mistyped `--state-dir` (a fresh directory, a fresh key, no enrolment)
/// is obvious from the first line of the log, with the command as it was
/// started (`command`). A brand with no service to connect to (no home
/// services and no default sink: an engine) only says it measures here,
/// as information, since nothing was missed. `None` when enrolled; the
/// flag is whether it is a warning.
pub fn startup_notice(
    enrolled: bool,
    state_dir: &Path,
    brand: &crate::config::Brand,
    command: &str,
) -> Option<(bool, String)> {
    if enrolled {
        return None;
    }
    if brand.home_services().is_empty() && brand.default_sink.trim().is_empty() {
        return Some((false, "not enrolled: measuring locally only".to_string()));
    }
    Some((
        true,
        format!(
            "not enrolled: measuring locally only; enrol with \"{command} --state-dir {} enrol --code XXXX-XXXX --sink <url>\"",
            state_dir.display()
        ),
    ))
}

/// `sink unreachable since HH:MM (N failed uploads)`, the clock in UTC so
/// it reads the same in a log and a screenshot.
pub fn unreachable_text(since_ts: i64, failures: u32) -> String {
    let secs = since_ts.rem_euclid(86400);
    format!(
        "sink unreachable since {:02}:{:02} UTC ({failures} failed uploads)",
        secs / 3600,
        (secs % 3600) / 60
    )
}

/// The pool an agent measures with before a sink hands it one: the
/// reference's, at this configuration's cadence and anchor.
fn unenrolled_probe_config(cfg: &AgentConfig) -> ProbeConfig {
    let mut c = ProbeConfig {
        probe_interval_ms: cfg.probe_interval_ms.clamp(200, 2000),
        ..ProbeConfig::default()
    };
    for inst in &mut c.internet {
        if inst.target == "1.1.1.1" {
            inst.target = cfg.anchor.clone();
        }
    }
    c
}

/// The bench's pool: every internet instrument that competes for a seat.
/// An observed instrument (measured, never scored) runs
/// beside the pool and is never in it, so nothing about which two are
/// seated changes when one is configured.
fn pool_of(cfg: &ProbeConfig) -> Vec<(String, Kind, String)> {
    cfg.internet
        .iter()
        .filter(|i| !i.observed)
        .map(|i| {
            let target = match i.kind {
                Kind::Tcp | Kind::Quic | Kind::Http => format!("{}:{}", i.target, i.port()),
                Kind::Icmp | Kind::Dns | Kind::DnsCommon => i.target.clone(),
            };
            (i.key.clone(), i.kind, target)
        })
        .collect()
}

#[cfg(test)]
mod tests;
