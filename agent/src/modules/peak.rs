//! The peak test on the loop (`peak@1`, design/modules.md): what the loop
//! keeps between ticks for a press, and the rules a press runs by. The
//! loop's methods are `Daemon::follow_peak` and its helpers; the caps, the
//! ledger, the request file and `live.json`'s shape are
//! `hopsense_core::peak`.
//!
//! A press is taken from `peak-request.json` while the module is on, waits
//! as an asked-for speed check waits (an outage, a sign-in page, a pause, a
//! check or another module running, no network), and is refused at once on
//! a metered link, a phone's hotspot or past a cap. It then runs one
//! download part and one upload part with the capacity module's engine,
//! each its own ticket, so the upload's allowance is what the day has left
//! once the download has settled. Each part is a `module` record of kind
//! `peak`, kept in the history and queued for the sink only past the upload
//! gate.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use hopsense_core::peak::lag::{self, Span};
use hopsense_core::peak::{self as p, Ledger, Outcome};
use hopsense_core::platform::Counters;
use hopsense_core::wire::{Direction, ModuleRecord, Network};

use crate::deps::CapacityTicket;

/// The least time between two looks at the rule and the request file while
/// no press is under way: one `stat` and a cached choice a second.
pub(crate) const LOOK_EVERY_S: f64 = 1.0;

/// A press the loop has taken and not yet started.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Asked {
    pub id: String,
    /// When it was pressed, as the request says.
    pub at: i64,
    /// When the loop took it, on the wall clock: the wait is counted from
    /// here.
    pub taken: f64,
    pub from: String,
}

/// A press in flight.
pub(crate) struct Run {
    pub asked: Asked,
    pub ticket: CapacityTicket,
    pub stop: Arc<AtomicBool>,
    /// When it started, on the wall clock: its span in the minutes' load
    /// tag, and what a hole in the awake clock is measured against.
    pub started: f64,
    /// The network it started on, and the tunnel its host went through
    /// then (the interface, and the identity it is recorded with): a
    /// different one stops it.
    pub fingerprint: String,
    pub network: Network,
    pub vpn_iface: Option<String>,
    pub vpn: Option<String>,
    /// The Wi-Fi band it started on.
    pub band: Option<u32>,
    pub ledger: Ledger,
    /// The part in flight and its reservation; `None` between parts.
    pub part: Option<(Direction, u64)>,
    pub last_ts: Option<i64>,
    /// The guard that stopped it, the first one.
    pub stopped_by: Option<&'static str>,
    pub down: Option<ModuleRecord>,
    pub up: Option<ModuleRecord>,
    /// When the part in flight started, on the wall clock.
    pub part_started: f64,
    /// Each part as it ran: its direction, start and end.
    pub spans: Vec<Span>,
    /// The interface's counters at each tick of the press, oldest first,
    /// at most `lag::READINGS_KEPT`: which seconds a part held the line.
    pub readings: Vec<(f64, Counters)>,
    /// Parts in and not yet stored: each waits until its probes' last
    /// answers have landed (`Daemon::peak_settle_s`), then its round trips
    /// are read and it is kept (`lag`).
    pub unstored: Vec<(f64, Direction)>,
}

impl Run {
    /// The phase `live.json` says.
    /// While its last part's probes land, the part it last ran.
    pub fn phase(&self) -> Option<&'static str> {
        let direction = self
            .part
            .map(|(d, _)| d)
            .or_else(|| self.spans.last().map(|s| s.direction))?;
        Some(match direction {
            Direction::Down => "download",
            Direction::Up => "upload",
        })
    }

    /// One reading of the interface's counters, at a tick of the press.
    pub fn note_reading(&mut self, now: f64, c: Counters) {
        if self.readings.len() >= lag::READINGS_KEPT {
            self.readings.remove(0);
        }
        self.readings.push((now, c));
    }

    /// The record of the part that ran `direction`, once in.
    pub fn record_mut(&mut self, direction: Direction) -> Option<&mut ModuleRecord> {
        match direction {
            Direction::Down => self.down.as_mut(),
            Direction::Up => self.up.as_mut(),
        }
    }

    /// Across a step of the wall clock: every time it keeps.
    pub fn carry_across_step(&mut self, step_s: f64) {
        self.started += step_s;
        self.part_started += step_s;
        for s in &mut self.spans {
            s.start += step_s;
            s.end += step_s;
        }
        for r in &mut self.readings {
            r.0 += step_s;
        }
        for u in &mut self.unstored {
            u.0 += step_s;
        }
    }
}

/// The newest press stored, as `live.json`'s `last_*` say it.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Last {
    pub ts: Option<i64>,
    pub down_mbps: Option<f64>,
    pub up_mbps: Option<f64>,
    pub failure: Option<String>,
    pub lag: Option<lag::PressLag>,
}

impl Last {
    pub fn of(press: &p::Press<'_>) -> Last {
        Last {
            ts: Some(press.ts()),
            down_mbps: press.down_mbps(),
            up_mbps: press.up_mbps(),
            failure: press.failure().map(str::to_string),
            lag: press.lag(),
        }
    }
}

/// What the loop keeps for the peak test.
#[derive(Default)]
pub(crate) struct Peak {
    /// The rule said it runs, at the last look: `live.json` carries
    /// `modules.peak` only then.
    pub on: bool,
    /// Its results may leave, at the last look (the upload gate).
    pub uploads: bool,
    pub looked_at: f64,
    pub asked: Option<Asked>,
    pub running: Option<Run>,
    pub outcome: Option<Outcome>,
    /// The newest press, read from the history the first time the module
    /// is on and kept up to date by every press since.
    pub last: Option<Last>,
}

impl Peak {
    pub fn is_running(&self) -> bool {
        self.running.is_some()
    }

    /// Stop the press in flight, if any, for `guard`. A press whose parts
    /// are all in, waiting for its probes' last answers, has nothing left
    /// to stop.
    pub fn stop(&mut self, guard: &'static str) {
        if let Some(run) = self.running.as_mut().filter(|r| r.part.is_some()) {
            if run.stopped_by.is_none() {
                log::info!("peak test stopped: {guard}");
                run.stopped_by = Some(guard);
            }
            run.stop.store(true, Ordering::Relaxed);
        }
    }

    /// Whether the rule and the request file are due a look.
    pub fn due(&self, now: f64) -> bool {
        self.running.is_some()
            || self.asked.is_some()
            || !(0.0..LOOK_EVERY_S).contains(&(now - self.looked_at))
    }

    /// The schedule across a step of the wall clock.
    pub fn carry_across_step(&mut self, step_s: f64) {
        if let Some(a) = self.asked.as_mut() {
            a.taken += step_s;
        }
        if let Some(run) = self.running.as_mut() {
            run.carry_across_step(step_s);
        }
        self.looked_at += step_s;
    }

    /// The outcome of a press, kept for `live.json` and logged.
    pub fn settle(&mut self, asked: &Asked, now: f64, result: &str, cap: &str, message: String) {
        log::info!("peak test ({}): {result}: {message}", asked.from);
        self.outcome = Some(Outcome {
            id: asked.id.clone(),
            asked: asked.at,
            at: now as i64,
            result: result.into(),
            cap: cap.into(),
            message,
        });
    }

    /// `live.json`'s `modules.peak`, while the module is on.
    pub fn live(&self, now: f64, waiting_for: Option<String>) -> Option<p::Live> {
        if !self.on {
            return None;
        }
        let last = self.last.clone().unwrap_or_default();
        let running = self.running.as_ref();
        Some(p::Live {
            running: running.is_some(),
            phase: running.and_then(Run::phase).map(str::to_string),
            asked: running
                .map(|r| r.asked.at)
                .or(self.asked.as_ref().map(|a| a.at)),
            waiting_for: match (running, &self.asked) {
                (None, Some(_)) => waiting_for.or(Some("starting".into())),
                _ => None,
            },
            last_ts: last.ts,
            last_down_mbps: last.down_mbps,
            last_up_mbps: last.up_mbps,
            last_failure: last.failure,
            last_lag: last.lag,
            outcome: self
                .outcome
                .clone()
                .filter(|o| now as i64 - o.at <= p::OUTCOME_SHOWN_S),
        })
    }
}

/// The words for a press that has not run, by the reason it did not.
pub(crate) fn not_run_words(result: &str) -> &'static str {
    match result {
        "off" => "The peak test is off: turn it on in Settings.",
        "metered" => "Not run: this connection is metered.",
        "tether" => "Not run: this computer is on a phone's hotspot.",
        "busy" => "A peak test is already under way.",
        "expired" => "Not run: the connection was not ready within ten minutes.",
        "unreadable" => "Not run: the day's allowance could not be read.",
        "unkept" => "Not run: the day's allowance could not be kept.",
        _ => "Not run.",
    }
}

/// The words for a press a guard stopped, the agent named by `name`
/// (the brand's: an engine's press is not HopSense's).
pub(crate) fn stopped_words(guard: &str, name: &str) -> String {
    let fixed = match guard {
        "paused" => "Stopped: measuring was paused.",
        "outage" => "Stopped: the connection dropped.",
        "no-network" => "Stopped: the network went away.",
        "network-changed" => "Stopped: the network changed.",
        "vpn-changed" => "Stopped: the VPN changed.",
        "asleep" => "Stopped: the computer slept.",
        "off" => "Stopped: the peak test was turned off.",
        "stopping" => return format!("Stopped: {name} was closing."),
        _ => "Stopped.",
    };
    fixed.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_reason_has_words_of_its_own() {
        for r in [
            "off",
            "metered",
            "tether",
            "busy",
            "expired",
            "unreadable",
            "unkept",
        ] {
            assert_ne!(not_run_words(r), "Not run.", "{r}");
        }
        for g in [
            "paused",
            "outage",
            "no-network",
            "network-changed",
            "vpn-changed",
            "asleep",
            "off",
            "stopping",
        ] {
            assert_ne!(stopped_words(g, "Acme"), "Stopped.", "{g}");
            assert!(!stopped_words(g, "Acme").contains("HopSense"), "{g}");
        }
        assert_eq!(
            stopped_words("stopping", "Nexthop"),
            "Stopped: Nexthop was closing.",
            "the agent closing is named by its brand (design/engine.md)"
        );
    }
}
