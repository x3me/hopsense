//! The round trip under load during a peak test (2026-12-26,
//! `design/modules.md`): what the agent's own probes measured in the
//! seconds before a press, and in the seconds each of its parts held the
//! line, per leg, in milliseconds. No new destination and no byte more
//! than the probes already send: the router probe, the paired probe and
//! the pool's seated instruments, read back from their series once a
//! part's last answers have landed.
//!
//! - **Idle** is the [`IDLE_S`] seconds before the press's first part
//!   started, without the samples taken while this computer moved more
//!   than the busy floor (each sample's load tag, `load::busy_floor_bps`,
//!   the floor `design/own-traffic.md` reads too).
//! - **Loaded** is the seconds a part held the line: a reading of the
//!   interface's counters (one each tick of the loop, half a second) whose
//!   bytes in the part's direction came to at least [`HELD_FRACTION`] of the
//!   part's settled rate, the median of its readings. A part's connections
//!   opening, its ramp, its tail and the gap before the next part are
//!   below that and are not loaded. Counted on the interface, not as the
//!   engine writes: an upload's bytes run ahead of the wire by its
//!   connections' send buffers, which on a slow uplink are seconds of the
//!   line, so its ramp would read as held.
//! - **Lost** is a probe sent in a side's seconds that its own probe
//!   charged as lost (the series' `None`: no answer within its grace,
//!   stamped when it was sent), counted beside the answered ones on each
//!   side and leg (`idle_lost`, `loaded_lost`), because a full queue drops
//!   probes and a median over the survivors alone would read low without
//!   saying what it left out. A send this computer refused records no
//!   sample and is no loss (`ProbeControl::refused`); a probe still in
//!   flight has no sample yet and is neither answered nor lost. A part is
//!   read once its last probes have landed (the daemon's settle, the
//!   slowest seated instrument's grace and a tick), so a probe sent in its
//!   last seconds is counted as what became of it. A loss withholds
//!   nothing.
//! - **A figure wrong in direction is not hidden**: a loaded median below
//!   the idle one is reported as measured, its rise below zero.
//! - **No grade.** Milliseconds only, until the figures have been checked
//!   on real connections.

use crate::merged::merged_stats;
use crate::platform::Counters;
use crate::round::round_half_even;
use crate::score;
use crate::series::{Sample, Series, Stats};
use crate::wire::{Direction, LegLag, PeakLag};

/// The idle window, seconds before the press: the panel's own live window
/// (its round trip in the header), so the idle figure is what the person
/// saw just before pressing; at the probes' two a second, sixty samples on
/// the router and on the pairs and ninety on the pool. The nearer the
/// baseline is to the load, the less the Wi-Fi has moved in between, so it
/// is half the speed check's sixty seconds.
pub const IDLE_S: f64 = 30.0;
/// The share of a part's settled rate a reading must carry to count as
/// holding the line (`design/modules.md`, *The round trip under load*). On
/// a press measured on 5 GHz Wi-Fi (154 Mbit/s down, 43 up), every half
/// second wholly inside a part carried at least 0.77 of its part's median,
/// the line's own dips included, while a half second the data started or
/// stopped in carried anywhere from 0.06 to 1.07 of it by where the edge
/// fell. Three quarters keeps every whole one and an edge only when three
/// quarters of it carried data: a probe in the rest may have gone out
/// before the data started, and would flatter the figure.
pub const HELD_FRACTION: f64 = 0.75;
/// The least a part must carry data for, by the engine's own window, and
/// the least it must hold the line for: ten readings, and at the probes'
/// two a second the ten samples a side `load::MIN_LOAD_SPLIT_SAMPLES` asks
/// for on the router and the pairs.
pub const MIN_PART_S: f64 = 5.0;
pub const MIN_LOADED_S: f64 = 5.0;
/// Answered probes a side needs for a median, and for a 95th percentile:
/// with fewer than twenty the 95th is the slowest sample.
pub const MIN_SAMPLES: usize = crate::load::MIN_LOAD_SPLIT_SAMPLES;
pub const MIN_P95_SAMPLES: usize = 20;
/// Half the idle window's samples or more taken while this computer moved
/// traffic: the window is this computer's load, not the line at rest.
pub const IDLE_BUSY_SHARE: f64 = 0.5;
/// Two readings further apart than this are no reading of a second: the
/// loop stalled, or the counters were gone.
pub const MAX_READING_GAP_S: f64 = 1.5;
/// The most counter readings a press keeps: past five minutes at two a
/// second, longer than any press runs.
pub const READINGS_KEPT: usize = 600;

/// One part of a press as the loop ran it: which way, when its ticket
/// started (its connections opening) and when its result was taken.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Span {
    pub direction: Direction,
    pub start: f64,
    pub end: f64,
}

/// The probes' samples over the idle window and the press, per leg.
#[derive(Clone, Debug, Default)]
pub struct Probes {
    /// The router probe's round trips.
    pub local: Vec<Sample>,
    /// The paired probe's differences, internet minus router.
    pub wan: Vec<Sample>,
    /// Each seated internet instrument's round trips.
    pub internet: Vec<Vec<Sample>>,
}

/// The readings in which `span`'s part held the line, each `[from, to)`,
/// oldest first, and their seconds in all.
pub fn held(readings: &[(f64, Counters)], span: &Span) -> (Vec<(f64, f64)>, f64) {
    let rates: Vec<(f64, f64, f64)> = readings
        .windows(2)
        .filter_map(|w| {
            let ((t0, a), (t1, b)) = (w[0], w[1]);
            let dt = t1 - t0;
            if t0 < span.start || t1 > span.end || !(dt > 0.0 && dt <= MAX_READING_GAP_S) {
                return None;
            }
            let (now, before) = match span.direction {
                Direction::Down => (b.rx_bytes, a.rx_bytes),
                Direction::Up => (b.tx_bytes, a.tx_bytes),
            };
            // A counter that went backwards (the interface bounced) says
            // nothing about that reading.
            let moved = now.checked_sub(before)?;
            Some((t0, t1, moved as f64 / dt))
        })
        .collect();
    if rates.is_empty() {
        return (Vec::new(), 0.0);
    }
    let all: Vec<f64> = rates.iter().map(|r| r.2).collect();
    let settled = crate::figures::median_of(&all).unwrap_or(0.0);
    if settled.is_nan() || settled <= 0.0 {
        return (Vec::new(), 0.0);
    }
    let floor = settled * HELD_FRACTION;
    let held: Vec<(f64, f64)> = rates
        .iter()
        .filter(|r| r.2 >= floor)
        .map(|r| (r.0, r.1))
        .collect();
    let seconds = held.iter().map(|(a, b)| b - a).sum();
    (held, seconds)
}

fn within(samples: &[Sample], spans: &[(f64, f64)]) -> Vec<Sample> {
    samples
        .iter()
        .filter(|s| spans.iter().any(|&(a, b)| s.t >= a && s.t < b))
        .copied()
        .collect()
}

fn answered(samples: &[Sample]) -> u32 {
    samples
        .iter()
        .filter(|s| s.rtt.is_some_and(f64::is_finite))
        .count() as u32
}

/// The answered probes among `samples`, and those their probe charged as
/// lost: every sample with no round trip, as `Series::stats` counts its
/// loss. A probe with no sample (refused, or still in flight) is neither.
fn counts(samples: &[Sample]) -> (u32, u32) {
    let n = answered(samples);
    (n, samples.len() as u32 - n)
}

/// One side of a leg: its answered and lost counts, and its median and
/// 95th from enough answered ones.
#[derive(Clone, Copy)]
struct Side {
    n: u32,
    lost: u32,
    p50: Option<f64>,
    p95: Option<f64>,
}

fn side(stats: Stats, (n, lost): (u32, u32)) -> Side {
    let n_ = n as usize;
    Side {
        n,
        lost,
        p50: stats.p50.filter(|_| n_ >= MIN_SAMPLES),
        p95: stats.p95.filter(|_| n_ >= MIN_P95_SAMPLES),
    }
}

/// Which leg, for its statistics: the pairs are floored at zero and
/// withheld when inverted, as the far leg always is (`score::paired_leg`).
#[derive(Clone, Copy)]
enum Leg {
    Plain,
    Pairs,
}

fn stats_of(leg: Leg, samples: &[Sample]) -> Stats {
    match leg {
        Leg::Plain => Series::stats(samples),
        Leg::Pairs => score::paired_leg(samples, MIN_SAMPLES),
    }
}

/// A leg's two sides: `idle` and `loaded` are its sides, figures `None`
/// for a side with no figure (withheld), counted all the same.
fn leg_lag(idle: Side, loaded: Side, idle_ok: bool, loaded_ok: bool) -> LegLag {
    let (idle_p50, idle_p95) = if idle_ok {
        (idle.p50, idle.p95)
    } else {
        (None, None)
    };
    let (loaded_p50, loaded_p95) = if loaded_ok {
        (loaded.p50, loaded.p95)
    } else {
        (None, None)
    };
    LegLag {
        idle_n: idle.n,
        idle_lost: idle.lost,
        idle_p50_ms: idle_p50,
        idle_p95_ms: idle_p95,
        loaded_n: loaded.n,
        loaded_lost: loaded.lost,
        loaded_p50_ms: loaded_p50,
        loaded_p95_ms: loaded_p95,
        rise_ms: match (idle_p50, loaded_p50) {
            (Some(i), Some(l)) => Some(round_half_even(l - i, 2)),
            _ => None,
        },
    }
}

/// The round trips beside one part of a press that started at
/// `press_start`: `span` is the part as the loop ran it (`None` for a part
/// that never started), `ok` and `seconds` its record's.
pub fn part_lag(
    press_start: f64,
    span: Option<&Span>,
    ok: bool,
    seconds: Option<f64>,
    readings: &[(f64, Counters)],
    probes: &Probes,
) -> PeakLag {
    let from = press_start - IDLE_S;
    let in_idle = |s: &&Sample| s.t >= from && s.t < press_start;
    let idle_of = |l: &[Sample]| -> Vec<Sample> {
        l.iter()
            .filter(in_idle)
            .filter(|s| !s.loaded)
            .copied()
            .collect()
    };
    // Whether the idle window was this computer's load: judged on the
    // internet leg's samples, every instrument's.
    let (taken, tagged) = probes
        .internet
        .iter()
        .flatten()
        .filter(in_idle)
        .fold((0usize, 0usize), |(n, t), s| {
            (n + 1, t + usize::from(s.loaded))
        });
    let idle_busy = taken > 0 && tagged as f64 >= IDLE_BUSY_SHARE * taken as f64;
    let idle_internet: Vec<Vec<Sample>> = probes.internet.iter().map(|l| idle_of(l)).collect();
    let idle_internet_n: u32 = idle_internet.iter().map(|l| answered(l)).sum();
    let idle_missing = (idle_internet_n as usize) < MIN_SAMPLES;

    let (spans, loaded_s) = match span {
        Some(s) if ok => held(readings, s),
        _ => (Vec::new(), 0.0),
    };
    let withheld = if !ok || span.is_none() {
        Some("failed")
    } else if seconds.is_none_or(|s| s < MIN_PART_S) {
        Some("short")
    } else if idle_busy {
        Some("idle-busy")
    } else if idle_missing {
        Some("idle-missing")
    } else if loaded_s < MIN_LOADED_S {
        Some("few-seconds")
    } else {
        None
    };
    let idle_ok = !idle_busy && !idle_missing;
    let loaded_ok = withheld.is_none();

    let one = |leg: Leg, samples: &[Sample]| {
        let idle = idle_of(samples);
        let loaded = within(samples, &spans);
        leg_lag(
            side(stats_of(leg, &idle), counts(&idle)),
            side(stats_of(leg, &loaded), counts(&loaded)),
            idle_ok,
            loaded_ok,
        )
    };
    // Each instrument's answered and lost probes, summed.
    let counts_of = |lists: &[Vec<Sample>]| {
        lists
            .iter()
            .map(|l| counts(l))
            .fold((0, 0), |(n, lost), (a, b)| (n + a, lost + b))
    };
    let loaded_internet: Vec<Vec<Sample>> =
        probes.internet.iter().map(|l| within(l, &spans)).collect();
    let internet = leg_lag(
        side(merged_stats(&idle_internet), counts_of(&idle_internet)),
        side(merged_stats(&loaded_internet), counts_of(&loaded_internet)),
        idle_ok,
        loaded_ok,
    );
    PeakLag {
        idle_s: IDLE_S,
        loaded_s: round_half_even(loaded_s, 1),
        withheld: withheld.map(str::to_string),
        local: one(Leg::Plain, &probes.local),
        wan: one(Leg::Pairs, &probes.wan),
        internet,
    }
}

// ------------------------------------------------------------ words

/// A press's round trips, its download's and its upload's: what
/// `live.json`'s `modules.peak.last_lag` and the local contract's `tests`
/// carry, `null` for a part an agent before 0.1.97 measured.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct PressLag {
    pub down: Option<PeakLag>,
    pub up: Option<PeakLag>,
}

impl PressLag {
    /// Whether either part carries round trips at all.
    pub fn any(&self) -> bool {
        self.down.is_some() || self.up.is_some()
    }
}

/// `v` milliseconds as a person reads them: whole from ten, one decimal
/// under.
pub fn ms_words(v: f64) -> String {
    if v.abs() >= 10.0 {
        format!("{v:.0}")
    } else {
        format!("{v:.1}")
    }
}

/// A rise with its sign: `+18`, `−0.4` (a minus sign, as measured).
pub fn rise_words(v: f64) -> String {
    if v < 0.0 {
        format!("\u{2212}{}", ms_words(-v))
    } else {
        format!("+{}", ms_words(v))
    }
}

/// The clause for a withheld side.
pub fn withheld_words(why: &str) -> &'static str {
    match why {
        "failed" => "the part did not finish",
        "short" => "the part was too short",
        "idle-busy" => "this computer was busy before it",
        "idle-missing" => "no round trips before it",
        "few-seconds" => "it did not fill the line long enough",
        _ => "not measured",
    }
}

/// A share of probes as a person reads it, in percent: whole from one in
/// a hundred, one decimal under, so a loss is never "0 %".
pub fn share_words(share: f64) -> String {
    let v = share * 100.0;
    if v >= 1.0 {
        format!("{v:.0}")
    } else {
        format!("{:.1}", v.max(0.1))
    }
}

/// The share of the internet's probes lost while the parts with a loaded
/// side held the line, `None` when none was: the probes the line's own
/// figure, the internet's rise, is from.
pub fn lost_under_load(l: &PressLag) -> Option<f64> {
    let (lost, sent) = [&l.down, &l.up]
        .into_iter()
        .flatten()
        .filter(|p| p.withheld.is_none())
        .fold((0u64, 0u64), |(lost, sent), p| {
            let g = &p.internet;
            (
                lost + u64::from(g.loaded_lost),
                sent + u64::from(g.loaded_lost) + u64::from(g.loaded_n),
            )
        });
    (lost > 0).then_some(lost as f64 / sent as f64)
}

/// The one clause a surface shows: the internet's rise each way, "Round
/// trip under load: +18 ms down · +42 ms up", with the share of its probes
/// lost under load when any was ("· 4 % of probes lost"), or why neither
/// way has a figure. `None` for a press with no round trips kept at all.
pub fn lag_line(l: &PressLag) -> Option<String> {
    if !l.any() {
        return None;
    }
    let rise = |p: &Option<PeakLag>| p.as_ref().and_then(|p| p.internet.rise_ms);
    let (down, up) = (rise(&l.down), rise(&l.up));
    let lost = lost_under_load(l).map(|s| format!("{} % of probes lost", share_words(s)));
    if down.is_none() && up.is_none() {
        let withheld = l
            .down
            .as_ref()
            .or(l.up.as_ref())
            .and_then(|p| p.withheld.as_deref());
        let why = match (withheld, lost) {
            (Some(w), _) => withheld_words(w).to_string(),
            // Not withheld and no figure: too few answered, and the loss
            // is why when there was one.
            (None, Some(lost)) => lost,
            (None, None) => "too few round trips answered".to_string(),
        };
        return Some(format!("Round trip under load not measured: {why}"));
    }
    let part = |v: Option<f64>, way: &str| match v {
        Some(v) => format!("{} ms {way}", rise_words(v)),
        None => format!("{way} not measured"),
    };
    let mut line = format!(
        "Round trip under load: {} \u{b7} {}",
        part(down, "down"),
        part(up, "up")
    );
    if let Some(lost) = lost {
        line.push_str(" \u{b7} ");
        line.push_str(&lost);
    }
    Some(line)
}

/// A leg of a part, as the words name it.
type LegOf = fn(&PeakLag) -> &LegLag;

const LEGS: [(&str, LegOf); 3] = [
    ("internet", |p| &p.internet),
    ("router", |p| &p.local),
    ("past the router", |p| &p.wan),
];

/// The legs of `p` that lost a probe on one side, "internet 3 of 33",
/// `count` giving that side's (lost, answered).
fn lost_legs(p: &PeakLag, count: fn(&LegLag) -> (u32, u32)) -> Vec<String> {
    LEGS.iter()
        .filter_map(|(leg, of)| {
            let (lost, n) = count(of(p));
            (lost > 0).then(|| format!("{leg} {lost} of {}", u64::from(lost) + u64::from(n)))
        })
        .collect()
}

/// Each part's legs, idle to loaded, for the (i) and the terminal:
/// "Download, 9.5 s under load: internet 9.1 → 27 ms · router 3.0 → 3.4 ms
/// · past the router 6.1 → 24 ms", a leg with no figure left out, and a
/// part withheld with its reason; then, where any was, the probes each
/// part lost under load ("Download, lost under load: internet 3 of 33")
/// and those lost before the press.
pub fn lag_details(l: &PressLag) -> Vec<String> {
    let mut out = Vec::new();
    for (name, p) in [("Download", &l.down), ("Upload", &l.up)] {
        let Some(p) = p else { continue };
        if let Some(why) = &p.withheld {
            out.push(format!("{name}: not measured, {}", withheld_words(why)));
        } else {
            let legs: Vec<String> = LEGS
                .iter()
                .filter_map(|(leg, of)| {
                    let g = of(p);
                    let (i, l) = (g.idle_p50_ms?, g.loaded_p50_ms?);
                    Some(format!("{leg} {} \u{2192} {} ms", ms_words(i), ms_words(l)))
                })
                .collect();
            if legs.is_empty() {
                out.push(format!("{name}: too few round trips answered"));
            } else {
                out.push(format!(
                    "{name}, {:.1} s under load: {}",
                    p.loaded_s,
                    legs.join(" \u{b7} ")
                ));
            }
        }
        let lost = lost_legs(p, |g| (g.loaded_lost, g.loaded_n));
        if !lost.is_empty() {
            out.push(format!(
                "{name}, lost under load: {}",
                lost.join(" \u{b7} ")
            ));
        }
    }
    // Both parts read the same seconds before the press.
    if let Some(p) = l.down.as_ref().or(l.up.as_ref()) {
        let lost = lost_legs(p, |g| (g.idle_lost, g.idle_n));
        if !lost.is_empty() {
            out.push(format!("Before the press, lost: {}", lost.join(" \u{b7} ")));
        }
    }
    out
}

#[cfg(test)]
mod tests;
