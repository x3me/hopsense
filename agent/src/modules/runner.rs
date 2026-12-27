//! The module runner's state on the loop and the rules it runs by.
//! The loop (`Daemon::maybe_module_run`, `Daemon::poll_module_run`) decides
//! when a run may start and when one must stop; this file keeps what it
//! needs between ticks and says what a run is made of and what each of its
//! parts records. In part 1 the only module is `capacity` to Cloudflare, on
//! a machine in server mode.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use hopsense_core::capacity::CapacityPlan;
use hopsense_core::store::Store;
use hopsense_core::wire::{
    CapacityCfg, CapacityOnce, Direction, ModuleRecord, Modules, Network, window_minutes,
};
use serde::{Deserialize, Serialize};

use super::budget::{Budget, MB};
use crate::deps::{CapacityPart, CapacityTicket};

/// The store's meta key for when the last capacity run started (or was
/// skipped), so a restart does not run again before `every_min`.
pub(crate) const META_LAST_RUN: &str = "modules.capacity.last_run";
/// The only capacity target in part 1 (`CAPACITY_TARGETS`).
pub(crate) const TARGET: &str = "cloudflare";
/// The least of the day's allowance a run starts on.
pub(crate) const MIN_LEFT: u64 = 10 * MB;
/// How long before a content check is due no run starts: a run and the
/// content check never overlap, and the check is not kept waiting.
pub(crate) const CONTENT_CLEAR_S: f64 = 120.0;

/// The store's meta key for the one-shots this agent has run or given up
/// (`capacity@3`), as `[{"id":…,"until":…},…]`: a restart never runs one
/// again, whether or not the sink was reached in between.
pub(crate) const META_ONCE: &str = "modules.capacity.once";
/// The one-shots kept, the latest `until`s: a sink asks for three a day at
/// most. One evicted could only run again if this clock went back to within
/// an hour of its `until` (`CapacityOnce::live`), days after sixteen later
/// ones ran.
pub(crate) const ONCE_KEPT: usize = 16;

/// One one-shot this agent acted on.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct OnceKept {
    pub id: String,
    pub until: i64,
}

/// The one-shots this agent has run or given up (`capacity@3`,
/// design/modules.md): read from the store's meta the first time a live one
/// is asked about, then held in memory, so a tick asks nothing of the store.
/// Every id is held in memory the moment it is acted on, whether or not the
/// store kept it, so this process never runs one twice; the store's copy is
/// what a restart reads.
#[derive(Default)]
pub(crate) struct Onces {
    /// The store's list, once read.
    kept: Option<Vec<OnceKept>>,
    /// Ids refused because the store could not be read: never run, and the
    /// store not asked again for them.
    unread: Vec<String>,
}

impl Onces {
    /// Whether `once` was run or given up already. A store that cannot be
    /// read answers yes, as an allowance that cannot be read runs nothing: no
    /// run rather than a run twice. A list that cannot be read as one is
    /// begun afresh with `once` given up in it, so it blocks no later one.
    pub(crate) fn done(&mut self, store: &Store, once: &CapacityOnce) -> bool {
        if self.unread.contains(&once.id) {
            return true;
        }
        if let Some(kept) = self.load(store) {
            return kept.iter().any(|k| k.id == once.id);
        }
        if self.kept.is_some() {
            // Read, but not as a list: given up, and written afresh.
            self.mark(store, once);
        } else {
            self.refuse(&once.id);
        }
        true
    }

    /// Keep `once` as acted on, before its run starts or when a guard gives
    /// it up: in memory at once, then in the store; whether the store kept
    /// it. A run starts only on a kept mark, as a part starts only on a kept
    /// allowance.
    pub(crate) fn mark(&mut self, store: &Store, once: &CapacityOnce) -> bool {
        if self.kept.is_none() {
            // Never written over a list not read: that would forget its ids.
            let _ = self.load(store);
            if self.kept.is_none() {
                self.refuse(&once.id);
                return false;
            }
        }
        let kept = self.kept.get_or_insert_with(Vec::new);
        if !kept.iter().any(|k| k.id == once.id) {
            kept.push(OnceKept {
                id: once.id.clone(),
                until: once.until,
            });
        }
        while kept.len() > ONCE_KEPT {
            let oldest = (0..kept.len())
                .min_by_key(|&i| kept[i].until)
                .expect("not empty");
            kept.remove(oldest);
        }
        let text = match serde_json::to_string(kept) {
            Ok(text) => text,
            Err(e) => {
                log::warn!("modules: the one-shot was not kept: {e}");
                return false;
            }
        };
        if !once_writable() {
            log::warn!("modules: the one-shot was not kept: refused");
            return false;
        }
        if let Err(e) = store.meta_set(META_ONCE, &text) {
            log::warn!("modules: the one-shot was not kept: {e}");
            return false;
        }
        true
    }

    /// The store's list, read the first time. `None` when the store could
    /// not be read (nothing cached, so a later one-shot reads again) or
    /// when it holds something that is not a list (cached empty, so the
    /// next mark writes a list over it).
    fn load(&mut self, store: &Store) -> Option<&Vec<OnceKept>> {
        if self.kept.is_none() {
            match store.meta_get(META_ONCE) {
                Ok(None) => self.kept = Some(Vec::new()),
                Ok(Some(text)) => match serde_json::from_str::<Vec<OnceKept>>(&text) {
                    Ok(list) => self.kept = Some(list),
                    Err(e) => {
                        log::warn!(
                            "modules: the one-shots kept were unreadable, begun afresh: {e}"
                        );
                        self.kept = Some(Vec::new());
                        return None;
                    }
                },
                Err(e) => {
                    log::warn!("modules: the one-shots kept could not be read: {e}");
                    return None;
                }
            }
        }
        self.kept.as_ref()
    }

    fn refuse(&mut self, id: &str) {
        if !self.unread.iter().any(|u| u == id) {
            self.unread.push(id.to_string());
        }
        if self.unread.len() > ONCE_KEPT {
            self.unread.remove(0);
        }
    }
}

#[cfg(test)]
thread_local! {
    /// A test's store that refuses a one-shot's mark (a full disk).
    pub(crate) static REFUSE_ONCE_WRITES: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(not(test))]
fn once_writable() -> bool {
    true
}

#[cfg(test)]
fn once_writable() -> bool {
    !REFUSE_ONCE_WRITES.with(std::cell::Cell::get)
}

/// The capacity module's settings when the sink switched it on to a
/// target this agent runs it to. Whether this machine may run it at all
/// (server mode) is the loop's question.
pub(crate) fn capacity_wanted(modules: &Modules) -> Option<&CapacityCfg> {
    modules
        .capacity
        .as_ref()
        .filter(|c| c.enabled && c.targets.iter().any(|t| t == TARGET))
}

/// The run's parts in order: every `direction` as configured, each at
/// every `streams` count. `run_mb` bounds the whole run, and the day's
/// allowance left bounds it too: each part may move an equal share.
pub(crate) fn plans(cfg: &CapacityCfg, left: u64) -> Vec<CapacityPlan> {
    let parts = (cfg.direction.len() * cfg.streams.len()) as u64;
    if parts == 0 {
        return Vec::new();
    }
    let each = (u64::from(cfg.run_mb) * MB).min(left) / parts;
    cfg.direction
        .iter()
        .flat_map(|&direction| {
            cfg.streams.iter().map(move |&streams| CapacityPlan {
                direction,
                streams,
                seconds: cfg.seconds,
                max_bytes: each,
            })
        })
        .collect()
}

/// Whether `now` falls inside `window` (`"HH:MM-HH:MM"`, local time, may
/// wrap midnight). No window is any time; a window with no local time to
/// read it by is no time.
pub(crate) fn inside_window(window: Option<&str>, now: f64, tz_offset_s: Option<i32>) -> bool {
    let Some(window) = window else {
        return true;
    };
    let (Some((start, end)), Some(tz)) = (window_minutes(window), tz_offset_s) else {
        return false;
    };
    let minute = ((now as i64 + i64::from(tz)).rem_euclid(86_400) / 60) as u16;
    if start <= end {
        (start..end).contains(&minute)
    } else {
        minute >= start || minute < end
    }
}

/// The direction as the wire writes it.
pub(crate) fn direction_word(d: Direction) -> &'static str {
    match d {
        Direction::Up => "up",
        Direction::Down => "down",
    }
}

/// One part's record: stamped at its start and at least a second after
/// the part before it (`after`), on the network the run started on. A part
/// that failed says which way and why (`up:http-429`); one a guard stopped
/// names the guard (`up:network-changed`). Only a part that completed has
/// a rate, a window and the kernel's figures.
pub(crate) fn record(
    part: &CapacityPart,
    network: &Network,
    after: Option<i64>,
    stopped_by: Option<&str>,
) -> ModuleRecord {
    let r = &part.result;
    let ts = (part.started as i64).max(after.map_or(i64::MIN, |t| t + 1));
    let failure = r.failure.map(|f| {
        let why = stopped_by.map_or_else(|| f.word(), str::to_string);
        format!("{}:{why}", direction_word(r.direction))
    });
    let ok = failure.is_none();
    ModuleRecord {
        kind_tag: "module".into(),
        kind: "capacity".into(),
        ts,
        ok,
        target: TARGET.into(),
        network: network.clone(),
        direction: Some(r.direction),
        streams: Some(r.streams),
        seconds: ok.then_some(r.seconds),
        mbps: if ok { r.mbps } else { None },
        bytes: Some(r.bytes),
        retrans_pct: if ok { r.retrans_pct } else { None },
        rtt_ms: if ok { r.rtt_ms } else { None },
        ooo_pct: if ok { r.ooo_pct } else { None },
        dest: None,
        reached: None,
        hops: None,
        changed: None,
        changed_ttl: None,
        changed_from: None,
        failure,
        vpn: None,
        band_mhz: None,
        once: None,
        lag: None,
    }
}

/// A run in flight.
pub(crate) struct Running {
    pub ticket: CapacityTicket,
    pub stop: Arc<AtomicBool>,
    /// When it started, on the wall clock: its span in the minutes' load
    /// tag, and what a hole in the awake clock is measured against.
    pub started: f64,
    /// The network it started on: its parts are that network's, and a
    /// different one stops it.
    pub fingerprint: String,
    pub network: Network,
    /// The day's spend: each part's allowance charged before it starts,
    /// settled to its bytes on the wire when it ends.
    pub budget: Budget,
    /// The run's parts, the next one to let go, and the reservation of
    /// the one in flight (`None` between parts).
    pub plans: Vec<CapacityPlan>,
    pub next: usize,
    pub in_flight: Option<u64>,
    /// The last part's record `ts`.
    pub last_ts: Option<i64>,
    /// The one-shot it runs for (`capacity@3`), whose id each of its parts
    /// carries; `None` for a scheduled run.
    pub once: Option<String>,
    /// The guard that stopped it, the first one.
    pub stopped_by: Option<&'static str>,
    /// Whether a record of this run names that guard.
    pub named: bool,
    /// The day's allowance the run started under, for its last log line
    /// when the module has since been switched off.
    pub daily_mb: u32,
    /// Each finished part as the run's last log line says it, and the
    /// bytes the parts settled to.
    pub said: Vec<String>,
    pub used: u64,
}

/// The line a run starts with: what it will do, never where.
pub(crate) fn start_line(cfg: &CapacityCfg, plans: &[CapacityPlan]) -> String {
    let words = |v: Vec<String>| v.join(",");
    format!(
        "capacity run starting: {}; streams {}; run_mb {}; {} part(s) of at most {} bytes each",
        words(
            cfg.direction
                .iter()
                .map(|&d| direction_word(d).to_string())
                .collect()
        ),
        words(cfg.streams.iter().map(u8::to_string).collect()),
        cfg.run_mb,
        plans.len(),
        plans.first().map_or(0, |p| p.max_bytes)
    )
}

/// One part as the run's last line says it: its rate and the share of
/// its bytes resent (an upload) or of its segments out of order (a
/// download), or why it has none. No address, no network.
pub(crate) fn said(rec: &ModuleRecord) -> String {
    let way = format!(
        "{} on {}",
        rec.direction.map_or("?", direction_word),
        rec.streams.unwrap_or(0)
    );
    match (&rec.failure, rec.mbps, rec.retrans_pct, rec.ooo_pct) {
        (Some(f), ..) => format!("{way} failed ({f})"),
        (None, Some(m), Some(r), _) => format!("{way} {m:.1} Mbit/s ({r:.2} % resent)"),
        (None, Some(m), None, Some(o)) => format!("{way} {m:.1} Mbit/s ({o:.2} % out of order)"),
        (None, Some(m), None, None) => format!("{way} {m:.1} Mbit/s"),
        (None, None, ..) => format!("{way} no figure"),
    }
}

/// The line a run ends with: each part, the bytes it used and what the
/// day has left.
pub(crate) fn finish_line(run: &Running) -> String {
    format!(
        "capacity run finished: {}; {} bytes used, {} left today",
        if run.said.is_empty() {
            "no part".to_string()
        } else {
            run.said.join(", ")
        },
        run.used,
        run.budget.left(run.daily_mb)
    )
}

/// A part a guard kept from starting, between two parts: no bytes and a
/// failure, which [`record`] names after the guard, so the page says why
/// the run ended there.
pub(crate) fn skipped(plan: &CapacityPlan, now: f64) -> CapacityPart {
    CapacityPart {
        started: now,
        result: hopsense_core::capacity::CapacityResult {
            direction: plan.direction,
            streams: plan.streams,
            seconds: 0.0,
            mbps: None,
            bytes: 0,
            wire_bytes: 0,
            retrans_pct: None,
            rtt_ms: None,
            ooo_pct: None,
            failure: Some(hopsense_core::content::Failure::Other),
        },
    }
}

/// What the loop keeps for the modules between ticks.
#[derive(Default)]
pub(crate) struct State {
    /// When the last capacity run started or was skipped, on the wall
    /// clock; 0 for never.
    pub last_run: f64,
    pub running: Option<Running>,
    /// The one-shots run or given up (`capacity@3`).
    pub onces: Onces,
    /// The trace module's schedule and the trace in flight
    /// (`modules::trace`). One module runs at a time: a trace and a
    /// capacity run never overlap.
    pub trace: super::trace::State,
    /// The person's choices and the panel's request (`modules::switch`).
    pub switch: super::switch::Switch,
    /// The `kicks` module's listener (`modules::kicks`).
    pub kicks: super::kicks::Kicks,
    /// The peak test a person presses for (`modules::peak`).
    pub peak: super::peak::Peak,
    /// The `apps` and `sockets` modules' reader (`modules::apps`).
    pub apps: super::apps::Apps,
}

impl State {
    /// Whether any module runs: a capacity run, a trace or a peak test.
    pub fn is_running(&self) -> bool {
        self.running.is_some() || self.trace.running.is_some() || self.peak.is_running()
    }

    /// Stop every module in flight for `guard` (a pause, the agent
    /// stopping).
    pub fn stop(&mut self, guard: &'static str) {
        self.stop_capacity(guard);
        self.trace.stop(guard);
        self.peak.stop(guard);
    }

    /// Stop the capacity run in flight, if any, for `guard`: the part
    /// running ends at once and the parts after it open nothing.
    pub fn stop_capacity(&mut self, guard: &'static str) {
        if let Some(run) = self.running.as_mut() {
            if run.stopped_by.is_none() {
                log::info!("capacity run stopped: {guard}");
                run.stopped_by = Some(guard);
            }
            run.stop.store(true, Ordering::Relaxed);
        }
    }

    /// The schedule across a step of the wall clock
    /// (`Daemon::carry_across_step`).
    pub fn carry_across_step(&mut self, step_s: f64) {
        if self.last_run != 0.0 && self.last_run.is_finite() {
            self.last_run += step_s;
        }
        if let Some(run) = self.running.as_mut() {
            run.started += step_s;
        }
        self.trace.carry_across_step(step_s);
        self.peak.carry_across_step(step_s);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hopsense_core::capacity::CapacityResult;
    use hopsense_core::content::Failure;

    fn cfg(direction: Vec<Direction>, streams: Vec<u8>, run_mb: u32) -> CapacityCfg {
        CapacityCfg {
            enabled: true,
            every_min: 60,
            window: None,
            direction,
            streams,
            seconds: 10.0,
            run_mb,
            daily_mb: 1000,
            targets: vec![TARGET.into()],
            once: None,
        }
    }

    /// Ruling 1: `run_mb` bounds the whole run, so each of four parts gets
    /// a quarter; and a day nearly spent bounds it tighter.
    #[test]
    fn a_run_is_every_direction_at_every_stream_count_sharing_run_mb() {
        let c = cfg(vec![Direction::Up, Direction::Down], vec![1, 4], 100);
        let p = plans(&c, 1000 * MB);
        let shape: Vec<(Direction, u8)> = p.iter().map(|p| (p.direction, p.streams)).collect();
        assert_eq!(
            shape,
            vec![
                (Direction::Up, 1),
                (Direction::Up, 4),
                (Direction::Down, 1),
                (Direction::Down, 4)
            ]
        );
        assert!(
            p.iter()
                .all(|p| p.max_bytes == 25 * MB && p.seconds == 10.0)
        );
        assert_eq!(p.iter().map(|p| p.max_bytes).sum::<u64>(), 100 * MB);
        let tight = plans(&c, 20 * MB);
        assert!(tight.iter().all(|p| p.max_bytes == 5 * MB));
    }

    #[test]
    fn a_window_may_wrap_midnight_and_needs_a_local_time() {
        // 1_796_841_000 is 00:00 in India (UTC+05:30).
        let midnight = 1_796_841_000.0;
        let ist = Some(19_800);
        let at = |h: f64| midnight + h * 3600.0;
        assert!(inside_window(None, at(13.0), None));
        assert!(inside_window(Some("02:00-06:00"), at(2.0), ist));
        assert!(inside_window(Some("02:00-06:00"), at(5.99), ist));
        assert!(!inside_window(Some("02:00-06:00"), at(6.0), ist));
        assert!(!inside_window(Some("02:00-06:00"), at(1.99), ist));
        assert!(inside_window(Some("22:00-06:00"), at(23.0), ist));
        assert!(inside_window(Some("22:00-06:00"), at(1.0), ist));
        assert!(!inside_window(Some("22:00-06:00"), at(12.0), ist));
        assert!(
            !inside_window(Some("02:00-06:00"), at(3.0), None),
            "no local time"
        );
        assert!(!inside_window(Some("2-6"), at(3.0), ist), "no window");
    }

    fn part(started: f64, failure: Option<Failure>) -> CapacityPart {
        CapacityPart {
            started,
            result: CapacityResult {
                direction: Direction::Up,
                streams: 4,
                seconds: 9.8,
                mbps: failure.is_none().then_some(280.0),
                bytes: 30_000_000,
                wire_bytes: 31_000_000,
                retrans_pct: failure.is_none().then_some(0.2),
                rtt_ms: failure.is_none().then_some(5.0),
                ooo_pct: None,
                failure,
            },
        }
    }

    fn network() -> Network {
        serde_json::from_str(r#"{"fingerprint":"3f9a1c0e7b2d4a61","kind":"private"}"#).unwrap()
    }

    #[test]
    fn each_part_is_stamped_at_its_start_a_second_after_the_last() {
        let n = network();
        let first = record(&part(1000.4, None), &n, None, None);
        assert_eq!(first.ts, 1000);
        assert!(first.ok);
        assert_eq!(
            (first.mbps, first.seconds, first.bytes),
            (Some(280.0), Some(9.8), Some(30_000_000))
        );
        assert_eq!(first.target, "cloudflare");
        assert_eq!(first.network, n);
        assert_eq!(record(&part(1000.9, None), &n, Some(1000), None).ts, 1001);
        assert_eq!(record(&part(1012.0, None), &n, Some(1000), None).ts, 1012);
    }

    /// Ruling 6: a failure says which way and the reason's word; a stop
    /// names the guard instead; neither carries a figure it did not
    /// measure.
    #[test]
    fn a_failed_part_says_which_way_and_why() {
        let n = network();
        let refused = record(&part(1000.0, Some(Failure::Status(429))), &n, None, None);
        assert!(!refused.ok);
        assert_eq!(refused.failure.as_deref(), Some("up:http-429"));
        assert_eq!(
            (
                refused.mbps,
                refused.seconds,
                refused.rtt_ms,
                refused.retrans_pct
            ),
            (None, None, None, None)
        );
        assert_eq!(refused.bytes, Some(30_000_000));
        let stopped = record(
            &part(1000.0, Some(Failure::Other)),
            &n,
            None,
            Some("network-changed"),
        );
        assert_eq!(stopped.failure.as_deref(), Some("up:network-changed"));
        // A part that finished before the stop landed keeps its figure.
        let done = record(&part(1000.0, None), &n, None, Some("vpn"));
        assert!(done.ok && done.failure.is_none());
    }

    /// A download part carries its out-of-order share (2026-12-11) when it
    /// completed, and none when it failed; its line says it as such, never
    /// as resent or lost.
    #[test]
    fn a_download_part_carries_its_out_of_order_share_only_when_it_completed() {
        let n = network();
        let down = |failure: Option<Failure>| {
            let mut p = part(1000.0, failure);
            p.result.direction = Direction::Down;
            p.result.streams = 1;
            p.result.retrans_pct = None;
            p.result.rtt_ms = None;
            p.result.ooo_pct = Some(0.42);
            p
        };
        let ok = record(&down(None), &n, None, None);
        assert_eq!(ok.ooo_pct, Some(0.42));
        assert_eq!((ok.retrans_pct, ok.rtt_ms), (None, None));
        assert_eq!(said(&ok), "down on 1 280.0 Mbit/s (0.42 % out of order)");
        let line = serde_json::to_string(&ok).unwrap();
        assert!(line.contains(r#""ooo_pct":0.42"#), "{line}");

        let refused = record(&down(Some(Failure::Status(429))), &n, None, None);
        assert_eq!(refused.ooo_pct, None);
        let line = serde_json::to_string(&refused).unwrap();
        assert!(!line.contains("ooo_pct"), "absent, not null: {line}");

        // An upload never has one: absent from its line.
        let up = record(&part(1000.0, None), &n, None, None);
        assert!(!serde_json::to_string(&up).unwrap().contains("ooo_pct"));
    }

    /// 2026-12-10: the runner said only when it skipped or stopped. A run
    /// now starts and ends with a line: what it does, each part's rate and
    /// resent share or why it has none, the bytes used and the day's
    /// remainder; never the network it ran on or any address.
    #[test]
    fn a_run_starts_and_ends_with_a_line_that_names_no_address() {
        let c = cfg(vec![Direction::Up, Direction::Down], vec![1, 4], 1000);
        let p = plans(&c, 10_000 * MB);
        assert_eq!(
            start_line(&c, &p),
            "capacity run starting: up,down; streams 1,4; run_mb 1000; 4 part(s) of at most 250000000 bytes each"
        );
        let n: Network = serde_json::from_str(
            r#"{"fingerprint":"3f9a1c0e7b2d4a61","kind":"private","gateway":"192.168.1.1","public":{"ip":"203.0.113.57","country":"IN","colo":"JAI"}}"#,
        )
        .unwrap();
        let ok = record(&part(1000.0, None), &n, None, None);
        let refused = record(&part(1002.0, Some(Failure::Status(429))), &n, None, None);
        let stopped = record(
            &part(1004.0, Some(Failure::Other)),
            &n,
            None,
            Some("budget"),
        );
        assert_eq!(said(&ok), "up on 4 280.0 Mbit/s (0.20 % resent)");
        assert_eq!(said(&refused), "up on 4 failed (up:http-429)");
        assert_eq!(said(&stopped), "up on 4 failed (up:budget)");
        let (ticket_tx, _, ticket) = CapacityTicket::pending();
        drop(ticket_tx);
        let store = hopsense_core::store::Store::open_in_memory().unwrap();
        let mut budget = Budget::load(&store, "2026-12-10").unwrap();
        budget.add(62_000_000);
        let run = Running {
            ticket,
            stop: Arc::new(AtomicBool::new(false)),
            started: 1000.0,
            fingerprint: n.fingerprint.clone(),
            network: n.clone(),
            budget,
            plans: p,
            next: 4,
            in_flight: None,
            last_ts: None,
            once: None,
            stopped_by: None,
            named: false,
            daily_mb: 1000,
            said: vec![said(&ok), said(&refused)],
            used: 62_000_000,
        };
        let line = finish_line(&run);
        assert_eq!(
            line,
            "capacity run finished: up on 4 280.0 Mbit/s (0.20 % resent), up on 4 failed (up:http-429); 62000000 bytes used, 938000000 left today"
        );
        for l in [start_line(&c, &run.plans), line] {
            for secret in ["203.0.113", "192.168", "3f9a1c0e", "JAI"] {
                assert!(!l.contains(secret), "{l}");
            }
        }
    }

    /// A part a guard kept from starting has no bytes and names the
    /// guard, on its own direction and stream count.
    #[test]
    fn a_skipped_part_names_its_guard_and_carries_nothing() {
        let c = cfg(vec![Direction::Down], vec![1, 8], 100);
        let p = plans(&c, 1000 * MB);
        let rec = record(
            &skipped(&p[1], 1003.0),
            &network(),
            Some(1003),
            Some("asleep"),
        );
        assert!(!rec.ok);
        assert_eq!(rec.ts, 1004);
        assert_eq!(rec.failure.as_deref(), Some("down:asleep"));
        assert_eq!((rec.streams, rec.bytes), (Some(8), Some(0)));
        assert_eq!((rec.mbps, rec.seconds, rec.rtt_ms), (None, None, None));
    }

    fn once(id: &str, until: i64) -> CapacityOnce {
        CapacityOnce {
            id: id.into(),
            until,
        }
    }

    /// What one process marked, the next one reads: the store's list is
    /// what a restart goes by.
    #[test]
    fn a_marked_one_shot_is_done_for_the_next_process_too() {
        let store = Store::open_in_memory().unwrap();
        let mut first = Onces::default();
        assert!(!first.done(&store, &once("a", 100)));
        assert!(first.mark(&store, &once("a", 100)));
        assert!(first.done(&store, &once("a", 100)));
        assert!(
            first.done(&store, &once("a", 999)),
            "the id, whatever its until"
        );
        assert!(!first.done(&store, &once("b", 100)));
        let mut next = Onces::default();
        assert!(next.done(&store, &once("a", 100)));
        assert!(!next.done(&store, &once("b", 100)));
        // Marked twice, kept once.
        assert!(next.mark(&store, &once("a", 100)));
        let text = store.meta_get(META_ONCE).unwrap().unwrap();
        assert_eq!(text, r#"[{"id":"a","until":100}]"#);
    }

    /// The list is bounded: past [`ONCE_KEPT`] the earliest `until` goes,
    /// never the newest.
    #[test]
    fn the_one_shots_kept_are_bounded_by_their_latest_until() {
        let store = Store::open_in_memory().unwrap();
        let mut o = Onces::default();
        // Marked out of order: the earliest until is the 10th.
        for i in 0..=ONCE_KEPT as i64 {
            let until = if i == 10 { 1 } else { 1000 + i };
            assert!(o.mark(&store, &once(&format!("p{i}"), until)));
        }
        let kept: Vec<OnceKept> =
            serde_json::from_str(&store.meta_get(META_ONCE).unwrap().unwrap()).unwrap();
        assert_eq!(kept.len(), ONCE_KEPT);
        assert!(
            !kept.iter().any(|k| k.id == "p10"),
            "the earliest until went"
        );
        assert!(kept.iter().any(|k| k.id == "p0") && kept.iter().any(|k| k.id == "p16"));
    }

    /// A list that cannot be read as one: the one-shot asked about is
    /// given up (it may have run), and a list is written over it, so no
    /// later one-shot is blocked by it.
    #[test]
    fn an_unreadable_list_gives_up_the_one_shot_and_is_written_afresh() {
        let store = Store::open_in_memory().unwrap();
        store.meta_set(META_ONCE, "not a list").unwrap();
        let mut o = Onces::default();
        assert!(o.done(&store, &once("a", 100)), "given up, not run");
        assert_eq!(
            store.meta_get(META_ONCE).unwrap().unwrap(),
            r#"[{"id":"a","until":100}]"#
        );
        let mut next = Onces::default();
        assert!(next.done(&store, &once("a", 100)));
        assert!(!next.done(&store, &once("b", 200)), "a later press runs");
    }

    /// A mark the store refused is still held in this process: the id is
    /// done here, and the store, which a restart reads, has none of it.
    #[test]
    fn a_refused_mark_is_held_in_memory_only() {
        let store = Store::open_in_memory().unwrap();
        let mut o = Onces::default();
        REFUSE_ONCE_WRITES.with(|r| r.set(true));
        let kept = o.mark(&store, &once("a", 100));
        REFUSE_ONCE_WRITES.with(|r| r.set(false));
        assert!(!kept);
        assert!(o.done(&store, &once("a", 100)));
        assert_eq!(store.meta_get(META_ONCE).unwrap(), None);
    }

    #[test]
    fn only_an_enabled_section_to_cloudflare_is_wanted() {
        let mut m = Modules::default();
        assert!(capacity_wanted(&m).is_none());
        m.capacity = Some(cfg(vec![Direction::Up], vec![1], 100));
        assert!(capacity_wanted(&m).is_some());
        m.capacity.as_mut().unwrap().enabled = false;
        assert!(capacity_wanted(&m).is_none());
    }
}
