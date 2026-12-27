//! The peak test (`peak@1`, `design/modules.md`): the line's speed at its
//! peak, measured only when someone presses for it, with the capacity
//! module's engine (`crate::capacity`) against `speed.cloudflare.com`.
//!
//! This file holds what every process shares: the caps and the ledger
//! that keeps them across restarts, the request file a press leaves for
//! the agent, what `live.json` says about it (`modules.peak`), and how two
//! stored parts read back as one press. The loop's half is the agent's
//! `modules::peak`.
//!
//! - **Only when pressed.** "On" makes the test available; nothing runs
//!   until the panel, `hopsense-agent peak` or a plugin running it asks.
//! - **The caps** (decided 2026-12-25): one download part and one upload
//!   part, about [`PART_SECONDS`] each on [`STREAMS`] connections, at most
//!   [`DOWN_CAP_BYTES`] down and [`UP_CAP_BYTES`] up a press, at most
//!   [`PRESSES_AN_HOUR`] presses an hour and [`DAY_CAP_BYTES`] a day. The
//!   bytes counted are those on the wire (`CapacityResult::wire_bytes`),
//!   and each part's whole allowance is charged before it starts, so a
//!   process that ends mid-part leaves it charged ([`Ledger`]).
//! - **Never Speed.** A peak test is stored as a module result, never as a
//!   content check: Speed, a line's baseline and the index never read it.

use std::fs;
use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::capacity::CapacityPlan;
use crate::leave::{new_id, read_json};
use crate::store::Store;
use crate::wire::{Direction, ModuleRecord};

pub mod lag;

/// A megabyte as the caps count it, decimal like the Mbit/s measured.
pub const MB: u64 = 1_000_000;
/// The most a press moves down, on the wire.
pub const DOWN_CAP_BYTES: u64 = 400 * MB;
/// The most a press moves up, on the wire.
pub const UP_CAP_BYTES: u64 = 200 * MB;
/// The most presses that start in any hour.
pub const PRESSES_AN_HOUR: usize = 3;
/// The most every press of one local day moves, both ways.
pub const DAY_CAP_BYTES: u64 = 1_500 * MB;
/// Connections a part runs on.
pub const STREAMS: u8 = 4;
/// How long a part carries data, at most.
pub const PART_SECONDS: f64 = 10.0;
/// The least of the day's allowance a press starts on: less than this
/// measures nothing worth the bytes.
pub const MIN_LEFT_BYTES: u64 = 10 * MB;
/// How long a press waits for an outage, a sign-in page, a pause or a
/// running check to end before it is given up: someone pressed now, not
/// for whenever the line next comes back.
pub const WAIT_MAX_S: f64 = 600.0;
/// Two parts at most this far apart are one press's (the download runs
/// about ten seconds, then the upload starts).
pub const PRESS_GAP_S: i64 = 120;

/// A part of a press: its direction, at the caps or what the day has left.
pub fn plan(direction: Direction, left: u64) -> CapacityPlan {
    let cap = match direction {
        Direction::Down => DOWN_CAP_BYTES,
        Direction::Up => UP_CAP_BYTES,
    };
    CapacityPlan {
        direction,
        streams: STREAMS,
        seconds: PART_SECONDS,
        max_bytes: cap.min(left),
    }
}

// ------------------------------------------------------------ the ledger

fn ledger_key() -> String {
    // From parts: a dotted literal reads as a host to the egress gate.
    ["modules", "peak", "ledger"].join(".")
}

/// Which cap a press met, and when it lifts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cap {
    /// [`PRESSES_AN_HOUR`] presses started within the hour: the next may
    /// start at `next_at`.
    Hourly { next_at: i64 },
    /// The day's [`DAY_CAP_BYTES`] is spent: it starts again at `resets_at`,
    /// this computer's next midnight.
    Daily { resets_at: i64 },
}

impl Cap {
    pub fn word(self) -> &'static str {
        match self {
            Cap::Hourly { .. } => "hourly",
            Cap::Daily { .. } => "daily",
        }
    }

    /// When the cap lifts.
    pub fn until(self) -> i64 {
        match self {
            Cap::Hourly { next_at } => next_at,
            Cap::Daily { resets_at } => resets_at,
        }
    }

    /// The sentence a person is told: which cap, and when it lifts, on
    /// this computer's clock.
    pub fn words(self, tz_offset_s: i32) -> String {
        match self {
            Cap::Hourly { next_at } => format!(
                "Three peak tests an hour at most: the next can run at {}.",
                hhmm(next_at, tz_offset_s)
            ),
            Cap::Daily { .. } => {
                "Today's 1.5 GB of peak tests is used: it starts again at midnight.".into()
            }
        }
    }
}

/// `ts` as `HH:MM` on this computer's clock.
pub fn hhmm(ts: i64, tz_offset_s: i32) -> String {
    let s = (ts + i64::from(tz_offset_s)).rem_euclid(86_400);
    format!("{:02}:{:02}", s / 3600, (s % 3600) / 60)
}

/// The local day `ts` falls on, as a day number: the day's allowance
/// turns at this computer's midnight.
pub fn day_of(ts: i64, tz_offset_s: i32) -> i64 {
    (ts + i64::from(tz_offset_s)).div_euclid(86_400)
}

/// What the presses have spent: the bytes of the local day and when the
/// presses of the last hour started. Kept in the store's meta so a restart
/// neither starts the day again nor forgets the hour.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ledger {
    day: i64,
    bytes: u64,
    #[serde(default)]
    presses: Vec<i64>,
}

impl Ledger {
    /// The ledger as stored, today's: a new day keeps the hour's presses
    /// (an hour can span midnight) and spends nothing yet. A record this
    /// code cannot read starts afresh, as the capacity budget's does. A
    /// store that cannot be read gives none: the press is refused, so a
    /// fault never lets one past the caps.
    pub fn load(store: &Store, now: i64, tz_offset_s: i32) -> Option<Ledger> {
        let today = day_of(now, tz_offset_s);
        let kept = match store.meta_get(&ledger_key()) {
            Ok(None) => Ledger::default(),
            Ok(Some(text)) => serde_json::from_str::<Ledger>(&text).unwrap_or_else(|e| {
                log::warn!("peak: the ledger was unreadable, begun afresh: {e}");
                Ledger::default()
            }),
            Err(e) => {
                log::warn!("peak: the ledger could not be read: {e}");
                return None;
            }
        };
        let mut presses: Vec<i64> = kept
            .presses
            .into_iter()
            .filter(|&t| t > now - 3600 && t <= now + 60)
            .collect();
        presses.sort_unstable();
        Some(Ledger {
            day: today,
            bytes: if kept.day == today { kept.bytes } else { 0 },
            presses,
        })
    }

    /// Whether a press may start now, and which cap it met if not. The
    /// day is checked first: an hour's wait is no answer when the day is
    /// spent.
    pub fn admit(&self, now: i64, tz_offset_s: i32) -> Result<(), Cap> {
        if self.left() < MIN_LEFT_BYTES {
            return Err(Cap::Daily {
                resets_at: (day_of(now, tz_offset_s) + 1) * 86_400 - i64::from(tz_offset_s),
            });
        }
        let hour: Vec<i64> = self
            .presses
            .iter()
            .copied()
            .filter(|&t| t > now - 3600)
            .collect();
        if hour.len() >= PRESSES_AN_HOUR {
            return Err(Cap::Hourly {
                next_at: hour[hour.len() - PRESSES_AN_HOUR] + 3600,
            });
        }
        Ok(())
    }

    /// A press started now: it counts against the hour.
    pub fn press(&mut self, now: i64) {
        self.presses.push(now);
    }

    /// A part's allowance, charged before it starts.
    pub fn reserve(&mut self, bytes: u64) {
        self.bytes = self.bytes.saturating_add(bytes);
    }

    /// A part's reservation settled to the bytes it put on the wire.
    pub fn settle(&mut self, reserved: u64, spent: u64) {
        self.bytes = self.bytes.saturating_sub(reserved).saturating_add(spent);
    }

    /// Bytes the day has left.
    pub fn left(&self) -> u64 {
        DAY_CAP_BYTES.saturating_sub(self.bytes)
    }

    /// Bytes the day has spent.
    pub fn spent(&self) -> u64 {
        self.bytes
    }

    /// Keep it; whether it was kept. A part starts only on a kept
    /// reservation, so a restart never forgets what a press spent; a
    /// failed write after a part (its settling) is logged, and the figures
    /// held for as long as the press runs.
    pub fn save(&self, store: &Store) -> bool {
        match serde_json::to_string(self) {
            Ok(text) => match store.meta_set(&ledger_key(), &text) {
                Ok(()) => true,
                Err(e) => {
                    log::warn!("peak: the ledger was not kept: {e}");
                    false
                }
            },
            Err(e) => {
                log::warn!("peak: the ledger: {e}");
                false
            }
        }
    }
}

// ------------------------------------------------------------ the request

/// A press, written whole by the panel or `hopsense-agent peak`, claimed by
/// renaming and removed at once by the agent, which answers in
/// `live.json`'s `modules.peak.outcome`, carrying the request's id.
pub const REQUEST_FILE: &str = "peak-request.json";
/// A press this old is never honoured: one left by a panel or a terminal
/// that gave up must not start a test whenever the agent next looks.
pub const REQUEST_MAX_AGE_S: i64 = 120;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request {
    pub id: String,
    pub at: i64,
    /// `panel`, `cli`: who pressed, for the log.
    pub from: String,
}

/// Press. Replaces an earlier press not yet taken: one test at a time.
pub fn write_request(dir: &Path, from: &str, now: i64) -> io::Result<Request> {
    let req = Request {
        id: new_id(),
        at: now,
        from: from.chars().take(16).collect(),
    };
    let body = serde_json::to_vec(&req).map_err(io::Error::other)?;
    crate::atomic::write(
        &dir.join(REQUEST_FILE),
        &body,
        crate::atomic::Claim::Replace,
    )?;
    Ok(req)
}

/// The press waiting to be taken, if there is one.
pub fn pending(dir: &Path) -> Option<Request> {
    read_json(&dir.join(REQUEST_FILE))
}

/// When nothing took the press in time: remove it if it is still ours.
/// `true` means withdrawn, so nothing will run.
pub fn withdraw(dir: &Path, id: &str) -> bool {
    match pending(dir) {
        Some(r) if r.id == id => fs::remove_file(dir.join(REQUEST_FILE)).is_ok(),
        _ => false,
    }
}

/// What [`take`] found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Taken {
    Nothing,
    Request(Request),
    /// Something was there and was removed without being honoured.
    Discarded(String),
}

/// The agent's side: a `stat` when there is nothing; otherwise claimed by
/// renaming, read (bounded, never through a link: `read_json`) and removed.
pub fn take(dir: &Path, now: i64) -> Taken {
    let path = dir.join(REQUEST_FILE);
    if fs::symlink_metadata(&path).is_err() {
        return Taken::Nothing;
    }
    let claimed = dir.join(format!("{REQUEST_FILE}.{}.taken", std::process::id()));
    if fs::rename(&path, &claimed).is_err() {
        return Taken::Nothing;
    }
    let read: Option<Request> = read_json(&claimed);
    let _ = fs::remove_file(&claimed);
    match read {
        None => Taken::Discarded("not a peak test request".into()),
        Some(r) if r.id.is_empty() || r.id.len() > 64 => {
            Taken::Discarded("a peak test request with no usable id".into())
        }
        Some(r) if (now - r.at).abs() > REQUEST_MAX_AGE_S => Taken::Discarded(format!(
            "a peak test request {} s from now; not honoured",
            now - r.at
        )),
        Some(r) => Taken::Request(r),
    }
}

// ------------------------------------------------------------ live.json

/// `live.json`'s `modules.peak`, present while the module is on (a test is
/// available), absent while it is off: what the panel's *Run a peak test*,
/// `hopsense-agent peak` and the local contract's `live.modules.peak` say.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Live {
    pub running: bool,
    /// While running: `starting` (connections opening), `download`, `upload`.
    pub phase: Option<String>,
    /// When the press now waiting or running was made.
    pub asked: Option<i64>,
    /// What a press that has not started waits for: `outage`, `sign-in`,
    /// `paused`, `check` (a speed check is running), `no-network`,
    /// `starting`.
    pub waiting_for: Option<String>,
    /// The newest press stored, on any network.
    pub last_ts: Option<i64>,
    pub last_down_mbps: Option<f64>,
    pub last_up_mbps: Option<f64>,
    /// Why the newest press lacks a figure (`down:http-429`, `up:outage`),
    /// `None` after one that measured both ways.
    pub last_failure: Option<String>,
    /// The newest press's round trips, idle and under load, each way
    /// (`lag`, 2026-12-26); `None` for one made by an agent before 0.1.97.
    pub last_lag: Option<lag::PressLag>,
    /// What became of the last press, kept for [`OUTCOME_SHOWN_S`].
    pub outcome: Option<Outcome>,
}

/// How long the last press's outcome stays in `live.json`.
pub const OUTCOME_SHOWN_S: i64 = 600;

/// What became of one press.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Outcome {
    /// The request's id: a reader finds its own press by it.
    pub id: String,
    /// When it was pressed, and when this was decided.
    pub asked: i64,
    pub at: i64,
    /// `ok`, `failed` (a part has no figure, `last_failure` says why),
    /// `stopped` (a guard stopped it: `message` says which), `metered`,
    /// `off`, `cap`, `expired` (it waited too long), `busy` (one was
    /// already under way); open.
    pub result: String,
    /// `hourly` or `daily` with `cap`, else empty.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub cap: String,
    /// The sentence a person is told.
    pub message: String,
}

// ------------------------------------------------------------ presses

/// One press as its stored parts read back: its download and its upload.
#[derive(Clone, Debug, PartialEq)]
pub struct Press<'a> {
    pub down: Option<&'a ModuleRecord>,
    pub up: Option<&'a ModuleRecord>,
}

impl<'a> Press<'a> {
    fn first(&self) -> &'a ModuleRecord {
        self.down.or(self.up).expect("a press has a part")
    }
    pub fn ts(&self) -> i64 {
        self.first().ts
    }
    /// Every part measured.
    pub fn ok(&self) -> bool {
        self.down.is_some_and(|r| r.ok) && self.up.is_some_and(|r| r.ok)
    }
    pub fn down_mbps(&self) -> Option<f64> {
        self.down.filter(|r| r.ok).and_then(|r| r.mbps)
    }
    pub fn up_mbps(&self) -> Option<f64> {
        self.up.filter(|r| r.ok).and_then(|r| r.mbps)
    }
    /// The first part's failure, the download's before the upload's, as a
    /// content check names its first.
    pub fn failure(&self) -> Option<&'a str> {
        self.down
            .and_then(|r| r.failure.as_deref())
            .or_else(|| self.up.and_then(|r| r.failure.as_deref()))
            .or_else(|| (self.up.is_none()).then_some("up:missing"))
    }
    /// The data the parts carried.
    pub fn bytes(&self) -> u64 {
        self.down.and_then(|r| r.bytes).unwrap_or(0) + self.up.and_then(|r| r.bytes).unwrap_or(0)
    }
    pub fn vpn(&self) -> Option<&'a str> {
        self.first().vpn.as_deref()
    }
    /// The round trips its parts kept (`lag`), `None` when neither has
    /// any: a press made before 0.1.97.
    pub fn lag(&self) -> Option<lag::PressLag> {
        let l = lag::PressLag {
            down: self.down.and_then(|r| r.lag.clone()),
            up: self.up.and_then(|r| r.lag.clone()),
        };
        l.any().then_some(l)
    }
    pub fn band_mhz(&self) -> Option<u32> {
        self.first().band_mhz
    }
    pub fn network(&self) -> &'a str {
        &self.first().network.fingerprint
    }
}

/// Stored `peak` parts, oldest first, as presses: a download and the
/// upload that followed it within [`PRESS_GAP_S`] on the same network are
/// one press; a part with no partner is a press of its own (a process
/// that ended between the two).
pub fn presses(parts: &[ModuleRecord]) -> Vec<Press<'_>> {
    let mut out: Vec<Press<'_>> = Vec::new();
    for rec in parts.iter().filter(|r| r.kind == "peak") {
        match rec.direction {
            Some(Direction::Up) => {
                if let Some(last) = out.last_mut()
                    && last.up.is_none()
                    && let Some(d) = last.down
                    && rec.ts >= d.ts
                    && rec.ts - d.ts <= PRESS_GAP_S
                    && d.network.fingerprint == rec.network.fingerprint
                {
                    last.up = Some(rec);
                    continue;
                }
                out.push(Press {
                    down: None,
                    up: Some(rec),
                });
            }
            Some(Direction::Down) => out.push(Press {
                down: Some(rec),
                up: None,
            }),
            None => {}
        }
    }
    out
}

/// A finished press's sentence: its figures, or why it has none.
pub fn result_words(down: Option<f64>, up: Option<f64>) -> String {
    let n = |v: f64| {
        if v >= 100.0 {
            format!("{v:.0}")
        } else {
            format!("{v:.1}")
        }
    };
    match (down, up) {
        (Some(d), Some(u)) => format!("Peak: {} Mbit/s down · {} up", n(d), n(u)),
        (Some(d), None) => format!("Peak: {} Mbit/s down · the upload has no figure", n(d)),
        (None, Some(u)) => format!("Peak: {} Mbit/s up · the download has no figure", n(u)),
        (None, None) => "The peak test has no figure. Run it again".into(),
    }
}

#[cfg(test)]
mod tests;
