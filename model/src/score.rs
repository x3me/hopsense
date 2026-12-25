//! Port of `nexthopd/score.py` (0.2.26): turning measurements into the three
//! component scores and the index. Every threshold is an anchor table rather
//! than a formula, so that a disagreement is about one number.

use serde::{Deserialize, Serialize};

use crate::round::{naive_mean, round_half_even, round_to_int};
use crate::series::{Sample, Series, Stats};

/// Lag in ms -> Responsiveness score, interpolated linearly between anchors.
pub const LAG_ANCHORS: [(f64, f64); 9] = [
    (10.0, 100.0),
    (20.0, 95.0),
    (35.0, 88.0),
    (60.0, 78.0),
    (100.0, 68.0),
    (200.0, 50.0),
    (400.0, 30.0),
    (800.0, 10.0),
    (1500.0, 0.0),
];

/// Fraction of the plan achieved -> Speed score (plan configured only).
pub const SPEED_ANCHORS: [(f64, f64); 8] = [
    (0.0, 0.0),
    (0.1, 15.0),
    (0.25, 35.0),
    (0.5, 60.0),
    (0.7, 75.0),
    (0.85, 88.0),
    (1.0, 96.0),
    (1.15, 100.0),
];

/// Mbps -> score, anchored to what applications need.
pub const SPEED_ABS_DOWN: [(f64, f64); 9] = [
    (0.0, 0.0),
    (5.0, 25.0),
    (25.0, 55.0),
    (50.0, 70.0),
    (100.0, 82.0),
    (200.0, 90.0),
    (300.0, 94.0),
    (500.0, 98.0),
    (750.0, 100.0),
];
pub const SPEED_ABS_UP: [(f64, f64); 7] = [
    (0.0, 0.0),
    (2.0, 30.0),
    (5.0, 55.0),
    (10.0, 70.0),
    (20.0, 82.0),
    (50.0, 92.0),
    (100.0, 100.0),
];

pub const BANDS: [(f64, &str); 5] = [
    (90.0, "excellent"),
    (80.0, "good"),
    (70.0, "okay"),
    (50.0, "fair"),
    (0.0, "poor"),
];

/// Port of `score._interp`. Returns `None` for empty anchors or non-finite `x`
/// (`NaN`, `±Inf`) rather than falling through to the last anchor (2026-12-05).
pub fn interp(anchors: &[(f64, f64)], x: f64) -> Option<f64> {
    if anchors.is_empty() || !x.is_finite() {
        return None;
    }
    if x <= anchors[0].0 {
        return Some(anchors[0].1);
    }
    if x >= anchors[anchors.len() - 1].0 {
        return Some(anchors[anchors.len() - 1].1);
    }
    for i in 1..anchors.len() {
        let (x0, y0) = anchors[i - 1];
        let (x1, y1) = anchors[i];
        if x <= x1 {
            let span = x1 - x0;
            return Some(y0 + (y1 - y0) * (if span != 0.0 { (x - x0) / span } else { 0.0 }));
        }
    }
    Some(anchors[anchors.len() - 1].1)
}

pub const LOSS_RTO_FLOOR_MS: f64 = 200.0;
pub const LOSS_RTT_MULTIPLIER: f64 = 3.0;
pub const LOSS_STALL_FACTOR: f64 = 5.0;
/// Jitter's weight in the Lag fold.
pub const JITTER_WEIGHT: f64 = 1.5;
/// The scoring sentinel for a window in which everything was lost. Never a
/// measurement; never displayed.
pub const ALL_LOST_LAG_MS: f64 = 1500.0;

/// Port of `score.loss_cost_ms`: milliseconds of felt lag per unit of loss,
/// for a link this fast.
pub fn loss_cost_ms(p75_ms: f64) -> f64 {
    LOSS_STALL_FACTOR
        * f64::max(
            LOSS_RTO_FLOOR_MS,
            LOSS_RTT_MULTIPLIER * f64::max(0.0, p75_ms),
        )
}

/// Port of `score.lag_ms`: one number for how the connection feels, in ms.
/// Leans on p75, adds perceived jitter, charges loss at this link's RTO.
pub fn lag_ms(stats: &Stats) -> Option<f64> {
    if stats.count == 0 {
        return None;
    }
    let loss = stats.loss.unwrap_or(0.0);
    let Some(base) = stats.p75 else {
        // Everything was lost. There is no latency to report, only a verdict.
        return if loss < 1.0 {
            None
        } else {
            Some(ALL_LOST_LAG_MS)
        };
    };
    let jitter = stats.jitter.unwrap_or(0.0);
    Some(round_half_even(
        base + JITTER_WEIGHT * jitter + loss * loss_cost_ms(base),
        1,
    ))
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LagBand {
    pub best: Option<f64>,
    pub typical: Option<f64>,
    pub worst: Option<f64>,
}

/// Port of `score.measured_lag` (spec 1.2.1, from Nexthop 0.2.54): `lag_ms`
/// for anything shown, stored or compared, never the scoring anchor. When
/// every sample was lost, `lag_ms` answers 1500 so Responsiveness lands on
/// zero; that is an anchor, not a round trip, and published as one it became
/// a 187x "inflation" and a congested verdict. With no reply there is no
/// latency, so this reports none; otherwise exactly `lag_ms`.
pub fn measured_lag(stats: &Stats) -> Option<f64> {
    stats.p75?;
    lag_ms(stats)
}

/// What a Lag adds up, for a reader who asks why it is what it is
/// (2026-10-12): the typical round trip, the charge for jitter and the
/// charge for loss, each to a tenth as the figure is.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LagParts {
    pub lag: f64,
    /// The p75 round trip, taking the rounding so the parts sum to `lag`.
    pub typical: f64,
    /// The window's jitter, and what it adds (`JITTER_WEIGHT` times it).
    pub jitter: f64,
    pub jitter_charge: f64,
    /// The window's loss as a fraction, and what it adds.
    pub loss: f64,
    pub loss_charge: f64,
}

/// `lag_ms`'s fold taken apart. `None` whenever `measured_lag` is: a window
/// with no reply has a scoring anchor, not a make-up.
pub fn lag_parts(stats: &Stats) -> Option<LagParts> {
    let lag = measured_lag(stats)?;
    let p75 = stats.p75?;
    let jitter = stats.jitter.unwrap_or(0.0);
    let loss = stats.loss.unwrap_or(0.0);
    let jitter_charge = round_half_even(JITTER_WEIGHT * jitter, 1);
    let loss_charge = round_half_even(loss * loss_cost_ms(p75), 1);
    Some(LagParts {
        lag,
        typical: round_half_even(lag - jitter_charge - loss_charge, 1),
        jitter,
        jitter_charge,
        loss,
        loss_charge,
    })
}

/// Port of `score.lag_band`: Lag at three latency percentiles through the
/// same fold, ordered by construction; all `None` when the window is fully
/// lost, because each goes through `measured_lag`.
pub fn lag_band(stats: &Stats) -> LagBand {
    let mut out = LagBand::default();
    let mut prev: Option<f64> = None;
    for (name, key) in [
        ("best", stats.p50),
        ("typical", stats.p75),
        ("worst", stats.p95),
    ] {
        let mut v = measured_lag(&Stats {
            p75: key,
            ..stats.clone()
        });
        if let (Some(cur), Some(p)) = (v, prev) {
            v = Some(f64::max(cur, p));
        }
        match name {
            "best" => out.best = v,
            "typical" => out.typical = v,
            _ => out.worst = v,
        }
        if v.is_some() {
            prev = v;
        }
    }
    out
}

/// Port of `score.responsiveness`.
pub fn responsiveness(lag: Option<f64>) -> f64 {
    match lag.and_then(|l| interp(&LAG_ANCHORS, l)) {
        None => 0.0,
        Some(v) => round_half_even(v, 1),
    }
}

pub const RELIABILITY_WINDOW_S: f64 = 24.0 * 3600.0;
/// Reliability is charged against the time actually watched (spec 1.2.0,
/// Nexthop 0.2.43): a laptop asleep for seventeen hours has no evidence
/// about them either way, and counting them as uptime flatters every real
/// outage by the same factor. Dividing by what was watched makes a thin
/// window amplify, so below an hour the component is withheld rather than
/// scored: at that floor a 36 s outage costs one point.
pub const RELIABILITY_MIN_WATCHED_S: f64 = 3600.0;
pub const DISRUPTION_TIME_WEIGHT: f64 = 0.5;
pub const DISRUPTION_RECOVERY_S: f64 = 300.0;
pub const DISRUPTION_MAX_PENALTY: f64 = 25.0;

/// Port of `score.reliability`: uptime, everything charged in one currency —
/// time.
///
/// `window_s` is the time actually watched, and both fractions must be
/// shares of it (`Store::unwatched`, `Store::outage_stats`); `None` is the
/// whole day. Under [`RELIABILITY_MIN_WATCHED_S`] the component is `None`.
/// It used to take a `covered` flag that answered 100 when false: a window
/// nobody watched scored as a perfect one, the flattering answer for the
/// case with the least evidence.
pub fn reliability(
    outage_fraction: f64,
    disruptions: i64,
    disruption_fraction: f64,
    window_s: Option<f64>,
) -> Option<f64> {
    let window = window_s.unwrap_or(RELIABILITY_WINDOW_S);
    if window < RELIABILITY_MIN_WATCHED_S {
        return None;
    }
    let down = outage_fraction.clamp(0.0, 1.0);
    let disrupted_s = disruption_fraction.clamp(0.0, 1.0) * window
        + (disruptions.max(0) as f64) * DISRUPTION_RECOVERY_S;
    let penalty = f64::min(
        DISRUPTION_MAX_PENALTY,
        100.0 * DISRUPTION_TIME_WEIGHT * f64::min(1.0, disrupted_s / window),
    );
    let score = 100.0 - 100.0 * down - penalty;
    Some(round_half_even(score.clamp(0.0, 100.0), 1))
}

/// What Reliability was charged against, in words, when that is not the
/// whole window — the reference's caption (Nexthop 0.2.43 OverviewTab):
/// short of the window by more than half an hour, "watched 14 of 24 h";
/// `None` when the window was watched, so a full day says nothing extra.
///
/// Under the floor the figure is withheld, and the caption says what was
/// seen in its place (design/reliability-per-network.md): "no
/// dropouts so far · 12 min", "1 dropout · 12 min". The reference said
/// "watched 12 of 60 min", which read as a countdown to nothing on every
/// network a laptop joined. `dropouts` is the outages and disruptions
/// charged in the window. The words are `spec/watched-words.json`'s.
pub fn watched_words(watched_s: f64, window_s: f64, dropouts: i64) -> Option<String> {
    let w = watched_words_spec();
    if watched_s < RELIABILITY_MIN_WATCHED_S {
        let minutes = (watched_s.max(0.0) / 60.0).floor() as i64;
        let template = match dropouts {
            ..=0 => &w.none,
            1 => &w.one,
            _ => &w.many,
        };
        return Some(
            template
                .replace("{dropouts}", &dropouts.to_string())
                .replace("{minutes}", &minutes.to_string()),
        );
    }
    if watched_s < window_s - 1800.0 {
        return Some(
            w.short
                .replace(
                    "{watched}",
                    &(round_half_even(watched_s / 3600.0, 0) as i64).to_string(),
                )
                .replace(
                    "{window}",
                    &(round_half_even(window_s / 3600.0, 0) as i64).to_string(),
                ),
        );
    }
    None
}

/// `spec/watched-words.json`: Reliability's caption, under the floor and
/// short of the window.
pub const WATCHED_WORDS_JSON: &str = include_str!("../../spec/watched-words.json");

/// The four templates of [`WATCHED_WORDS_JSON`].
#[derive(Clone, Debug, Deserialize)]
pub struct WatchedWords {
    pub none: String,
    pub one: String,
    pub many: String,
    pub short: String,
}

pub fn watched_words_spec() -> &'static WatchedWords {
    #[derive(Deserialize)]
    struct Spec {
        words: WatchedWords,
    }
    static WORDS: std::sync::OnceLock<WatchedWords> = std::sync::OnceLock::new();
    WORDS.get_or_init(|| {
        serde_json::from_str::<Spec>(WATCHED_WORDS_JSON)
            .expect("spec/watched-words.json")
            .words
    })
}

/// Download is weighted 3:1 over upload: most lines are asymmetric by design.
pub const SPEED_DOWN_WEIGHT: f64 = 3.0;
pub const SPEED_UP_WEIGHT: f64 = 1.0;

/// Port of `score.speed_absolute`: download weighted 3:1 over upload.
pub fn speed_absolute(down_mbps: Option<f64>, up_mbps: Option<f64>) -> Option<f64> {
    let down = interp(&SPEED_ABS_DOWN, down_mbps?)?;
    let mut parts = vec![(down, SPEED_DOWN_WEIGHT)];
    if let Some(up) = up_mbps.and_then(|u| interp(&SPEED_ABS_UP, u)) {
        parts.push((up, SPEED_UP_WEIGHT));
    }
    let weighted: f64 = parts.iter().map(|(v, w)| v * w).sum();
    let wsum: f64 = parts.iter().map(|(_, w)| w).sum();
    Some(round_half_even(weighted / wsum, 1))
}

pub const MIN_SPEED_SAMPLES: i64 = 2;
pub const PEAK_CONTRADICTION_RATIO: f64 = 2.0;

/// Port of `score.speed_scored`: may this Speed figure set the index, or only
/// be displayed? Eligibility, not weight.
pub fn speed_scored(down_mbps: Option<f64>, samples: i64, peak_down: Option<f64>) -> bool {
    let Some(down) = down_mbps else { return false };
    if samples < MIN_SPEED_SAMPLES {
        return false;
    }
    // Python: `if peak_down and …` — 0.0 is falsy.
    if let Some(peak) = peak_down {
        if peak != 0.0 && peak >= down * PEAK_CONTRADICTION_RATIO {
            return false;
        }
    }
    true
}

pub const DEGRADATION_THRESHOLD_RATIO: f64 = 0.6;
pub const DEGRADATION_MAX_PENALTY: f64 = 35.0;

/// What the degradation penalty measures against: this connection's own
/// normal, as the behaviour spec's `content_check` block defines it
/// (`BASELINE_DAYS`, `BASELINE_PERCENTILE`, `BASELINE_MIN_SAMPLES`,
/// `BASELINE_SCOPE`). The sink's model holds the same three numbers
/// (`sink/internal/model/speedpick.go`), and the two must agree or one
/// surface flatters a line the other penalises.
///
/// p90 rather than the best ever seen, so one lucky quiet-hour run does not
/// set a bar the line can never reach again. Scoped to the network the
/// check ran on and to the tunnel it ran through, with no cross-network
/// fallback: the office's normal is not the home's, and a VPN's normal is
/// not the line's (`design/vpn.md`).
pub const BASELINE_DAYS: f64 = 30.0;
pub const BASELINE_PERCENTILE: f64 = 0.9;
/// Below this many checks there is no normal yet, and a penalty measured
/// against a guess is worse than no penalty at all. A fresh install, or a
/// network seen for the first time, is therefore never charged one.
pub const BASELINE_MIN_SAMPLES: usize = 5;

/// Port of `score.degradation_penalty`: a penalty for big drops against the
/// network's own recent p90 only.
pub fn degradation_penalty(down_mbps: Option<f64>, baseline_down: Option<f64>) -> f64 {
    let (Some(down), Some(base)) = (down_mbps, baseline_down) else {
        return 0.0;
    };
    if !down.is_finite() || !base.is_finite() || base <= 0.0 {
        return 0.0;
    }
    let ratio = down / base;
    if !ratio.is_finite() || ratio >= DEGRADATION_THRESHOLD_RATIO {
        return 0.0;
    }
    round_half_even(
        (DEGRADATION_THRESHOLD_RATIO - ratio) / DEGRADATION_THRESHOLD_RATIO
            * DEGRADATION_MAX_PENALTY,
        1,
    )
}

/// Port of `score.speed`: against a plan when one is configured (`plan_down
/// > 0`), else the absolute curve minus the degradation penalty.
pub fn speed(
    down_mbps: Option<f64>,
    up_mbps: Option<f64>,
    plan_down: f64,
    plan_up: f64,
    baseline_down: Option<f64>,
) -> Option<f64> {
    let down = down_mbps?;
    if plan_down > 0.0 {
        let down_score = interp(&SPEED_ANCHORS, down / plan_down)?;
        let mut weighted = down_score * SPEED_DOWN_WEIGHT;
        let mut wsum = SPEED_DOWN_WEIGHT;
        if plan_up > 0.0 {
            if let Some(up_score) = up_mbps.and_then(|up| interp(&SPEED_ANCHORS, up / plan_up)) {
                weighted += up_score * SPEED_UP_WEIGHT;
                wsum += SPEED_UP_WEIGHT;
            }
        }
        return Some(round_half_even(weighted / wsum, 1));
    }
    let base = speed_absolute(down_mbps, up_mbps)?;
    Some(round_half_even(
        f64::max(0.0, base - degradation_penalty(down_mbps, baseline_down)),
        1,
    ))
}

/// One passed content check, as both runtimes select from them.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpeedCheck {
    pub ts: f64,
    pub down_mbps: f64,
    pub up_mbps: Option<f64>,
    /// The Wi-Fi centre frequency the link was on while the check ran (the
    /// test record's `band_mhz`, 2026-11-15). `None` off Wi-Fi, where the
    /// platform gives none, and on every record made before the field.
    pub band_mhz: Option<u32>,
}

/// What a line's history says its Speed is, and every figure that decided
/// it. Carried whole so a surface can show the pillar the index used
/// rather than deriving its own from one check.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SpeedPick {
    pub down_mbps: Option<f64>,
    pub up_mbps: Option<f64>,
    pub baseline_down: Option<f64>,
    pub samples: i64,
    /// Eligible to set the index (`speed_scored`). Eligibility, not
    /// weight: a figure that may not set the index is still shown, which
    /// is what the reference does and what the sink stores.
    pub scored: bool,
    /// The figure itself, whether or not it may set the index. A surface
    /// shows this; the index takes it only when `scored`.
    pub score: Option<f64>,
}

/// Speed from a line's own history: the median of its last few checks,
/// judged against its own normal.
///
/// `recent` are the passed content checks the median is taken from and
/// `window` those the normal is taken from, both for ONE network through
/// ONE tunnel and newest first. They are separate arguments because the
/// two callers scope them differently: the sink reaches back a fixed
/// number of checks for the median and thirty days for the normal, and the
/// agent reads both from the same window. The caller does the filtering,
/// because only it knows the fingerprint. `peak_down` is a fresh
/// saturating test if one exists, which can withdraw a figure it
/// contradicts but never set one.
///
/// Only checks that describe the link as it is now are taken for the
/// median ([`speed_check_counts`]): none older than [`SPEED_FRESH_S`], none
/// made on another Wi-Fi band than `band_now`, the link's now, and of a
/// check that does not say its band, none from before `link_since`, the
/// newest band change. A MacBook Air slept on 2.4 GHz, woke to a 196 Mbps line on
/// 5 GHz and was scored 27 for another hour from checks the 2.4 GHz link
/// had run in the night (2026-09-23). With no check left the figure is
/// withheld, not carried: the index then stands on the pillars it has.
/// The normal is the line's whole history and is not cut.
///
/// This exists as one function because it did not use to. The agent and
/// the sink each carried their own copy of the selection, the agent's
/// passed no baseline, and the two published scores 27 points apart for
/// the same minute and the same checks (2026-09-22). Golden vectors pin a
/// shared function; they cannot pin two implementations of the same rule.
pub fn speed_from_history(
    recent: &[SpeedCheck],
    window: &[SpeedCheck],
    now: f64,
    peak_down: Option<f64>,
    link_since: Option<f64>,
    band_now: Option<u32>,
) -> SpeedPick {
    let baseline_down = speed_baseline(window, now);
    // The median of the last few, so one check that ran mid-roam or during
    // someone's upload cannot pin the score until the next hourly run.
    let recent: Vec<SpeedCheck> = recent
        .iter()
        .filter(|c| speed_check_counts(c, now, link_since, band_now))
        .take(SPEED_MEDIAN_OF)
        .copied()
        .collect();
    if recent.is_empty() {
        return SpeedPick {
            baseline_down,
            ..SpeedPick::default()
        };
    }
    // The lower middle: of an even count, the lower of the two central
    // checks. Two checks are enough to score, and since checks count only
    // while they describe the link now (2026-09-23) two is common — after a
    // wake, a band change, a return home. `v[len/2]` of two is the maximum,
    // so 20 and 300 Mbps scored as 300 (scoring-review 29): Speed must not
    // flatter a line on the better of two readings. Odd counts are
    // unchanged.
    let median = |mut v: Vec<f64>| -> Option<f64> {
        v.retain(|x| x.is_finite());
        if v.is_empty() {
            return None;
        }
        v.sort_by(f64::total_cmp);
        v.get((v.len() - 1) / 2).copied()
    };
    let down = median(recent.iter().map(|c| c.down_mbps).collect());
    let up = median(recent.iter().filter_map(|c| c.up_mbps).collect());

    SpeedPick {
        down_mbps: down,
        up_mbps: up,
        baseline_down,
        samples: recent.len() as i64,
        scored: speed_scored(down, recent.len() as i64, peak_down),
        score: speed(down, up, 0.0, 0.0, baseline_down),
    }
}

/// Whether one passed check speaks for the link as it is now, the rule
/// [`speed_from_history`] takes its median by and every surface that says
/// which checks counted repeats.
///
/// It is at most [`SPEED_FRESH_S`] old and not after `now`, and then:
/// - when the check carries the band it ran on and the link has one now,
///   it is the same band ([`wifi_band`]), whatever happened in between;
/// - otherwise (a record from before the field, a cable, a platform that
///   gives no band) it is not older than `link_since`, the last time the
///   link changed under the same network: the newest Wi-Fi band change.
///
/// The first branch is from 2026-11-15 (decided that day: the same band's
/// checks count again). A home's mesh moved a laptop from 5 GHz to 2.4 GHz
/// and back within two minutes eight times in a week; cut at the newest band
/// change, the 5 GHz checks of minutes before were dropped although they
/// describe the link it was back on, Speed was withheld for 15 to 70 minutes
/// and the index rose by about ten points straight after each Wi-Fi failure.
/// Twice the way back was a disconnection, which is no band change at all,
/// and the newest one still named 2.4 GHz.
pub fn speed_check_counts(
    check: &SpeedCheck,
    now: f64,
    link_since: Option<f64>,
    band_now: Option<u32>,
) -> bool {
    check.ts >= now - SPEED_FRESH_S
        && check.ts <= now
        && speed_check_on_link(check, link_since, band_now)
}

/// The link's half of [`speed_check_counts`], without the three hours:
/// whether a check was made on the link as it is now. The own-traffic rule
/// asks it alone, because it keeps a line past its three hours while a
/// transfer lasts (`own_traffic::line_of`) and must still not take one
/// from another band.
pub fn speed_check_on_link(
    check: &SpeedCheck,
    link_since: Option<f64>,
    band_now: Option<u32>,
) -> bool {
    match (check.band_mhz, band_now) {
        (Some(was), Some(is)) => wifi_band(was) == wifi_band(is),
        // Not before the change, said so that a `link_since` that is not a
        // number cuts nothing, as `f64::max` ignored it in the rule this
        // was taken out of.
        _ => link_since.is_none_or(|since| since.is_nan() || check.ts >= since),
    }
}

/// The Wi-Fi band a centre frequency in MHz belongs to: 2 (2.4 GHz), 5 or
/// 6. The thresholds are the agent's `wifi::band_of`, which decides a band
/// change, so a check counts on exactly the bands a band change separates
/// (a test in the core holds the two equal at every frequency).
pub fn wifi_band(freq_mhz: u32) -> u8 {
    if freq_mhz >= 5955 {
        6
    } else if freq_mhz >= 4900 {
        5
    } else {
        2
    }
}

/// This line's own normal over the baseline window, withheld until there
/// is enough of it to mean anything.
fn speed_baseline(window: &[SpeedCheck], now: f64) -> Option<f64> {
    let since = now - BASELINE_DAYS * 86_400.0;
    let mut window: Vec<f64> = window
        .iter()
        .filter(|c| c.ts >= since && c.ts <= now && c.down_mbps.is_finite())
        .map(|c| c.down_mbps)
        .collect();
    if window.len() < BASELINE_MIN_SAMPLES {
        return None;
    }
    window.sort_by(f64::total_cmp);
    Some(crate::series::nearest_rank(&window, BASELINE_PERCENTILE))
}

/// How many of the most recent checks the median is taken over. The sink's
/// `SpeedMedianOf`; they must not differ.
pub const SPEED_MEDIAN_OF: usize = 3;
/// How old a check may be and still speak for the line now: three hourly
/// checks' worth. The sink's `SpeedFreshS`; they must not differ.
pub const SPEED_FRESH_S: f64 = 3.0 * 3600.0;

/// How much of the index the worst component owns.
pub const INDEX_WORST_WEIGHT: f64 = 0.92;

/// Port of `score.index`: weakest-link, skipping any component we genuinely
/// cannot measure.
pub fn index(resp: Option<f64>, rel: Option<f64>, spd: Option<f64>) -> Option<i64> {
    let parts: Vec<f64> = [resp, rel, spd].into_iter().flatten().collect();
    if parts.is_empty() {
        return None;
    }
    // Python `min` over floats: the first minimal value.
    let mut worst = parts[0];
    for &p in &parts[1..] {
        if p < worst {
            worst = p;
        }
    }
    let mut others = parts.clone();
    if let Some(pos) = others.iter().position(|&p| p == worst) {
        others.remove(pos);
    }
    if others.is_empty() {
        return Some(round_to_int(worst));
    }
    let rest = naive_mean(&others);
    Some(round_to_int(
        INDEX_WORST_WEIGHT * worst + (1.0 - INDEX_WORST_WEIGHT) * rest,
    ))
}

pub const OUTAGE_STATES: [&str; 3] = ["local-down", "wan-down", "tunnel-down"];

/// Port of `score.scored_now`: whether an index may stand as the headline in
/// this state — not while a leg is confirmed down.
pub fn scored_now(state: &str) -> bool {
    !OUTAGE_STATES.contains(&state)
}

/// Port of `score.band`.
pub fn band(score: Option<f64>) -> &'static str {
    let Some(s) = score else { return "unknown" };
    for (floor, name) in BANDS {
        if s >= floor {
            return name;
        }
    }
    "poor"
}

/// Below this the two legs are indistinguishable at our resolution. Above
/// it, the router answering slower than the internet behind it means the
/// subtraction is void.
pub const WAN_INVERSION_TOLERANCE_MS: f64 = 1.0;

/// The leg past the router for ONE pair of readings, or `None` when the pair
/// says nothing: the rule [`wan_from`] applies to each statistic, for a
/// single point of a time series (the reference's `score.wan_point_ms`,
/// added after the pinned commit, so held to `wan_from` by test rather than
/// by vectors). A router answering slower than the internet behind it is
/// withheld, never clamped to a perfect zero.
pub fn wan_point_ms(total_ms: Option<f64>, local_ms: Option<f64>) -> Option<f64> {
    match (total_ms, local_ms) {
        (Some(t), Some(l)) if l > t + WAN_INVERSION_TOLERANCE_MS => None,
        (Some(t), Some(l)) => Some(round_half_even(f64::max(0.0, t - l), 2)),
        _ => None,
    }
}

/// Port of `score.wan_from`: the ISP leg, what is left of the round trip
/// once the router's share is gone. Distributions are subtracted, never
/// packets; unknown stays unknown; an inversion is withheld, not clamped.
pub fn wan_from(total: &Stats, local: &Stats) -> Stats {
    let mut out = Stats {
        count: total.count,
        ..Stats::default()
    };
    let mut prev = 0.0;
    let keys: [(&str, Option<f64>, Option<f64>); 4] = [
        ("p50", total.p50, local.p50),
        ("p75", total.p75, local.p75),
        ("p95", total.p95, local.p95),
        ("max", total.max, local.max),
    ];
    for (key, t, l) in keys {
        let v = match (t, l) {
            (Some(t), Some(l)) if l > t + WAN_INVERSION_TOLERANCE_MS => None,
            (Some(t), Some(l)) => {
                // Each statistic is floored at the one before it so the
                // derived leg reads like a distribution.
                let v = f64::max(prev, f64::max(0.0, t - l));
                prev = v;
                Some(round_half_even(v, 2))
            }
            _ => None,
        };
        match key {
            "p50" => out.p50 = v,
            "p75" => out.p75 = v,
            "p95" => out.p95 = v,
            _ => out.max = v,
        }
    }
    // The same rule for the rest of the leg as for its percentiles: without
    // the router's reading, unknown, not zero (spec 1.3.1,
    // wan-from-unknown-v1). Substituting 0 put the whole round trip's
    // `last`, jitter or loss under the leg past the router, so a gateway
    // that refuses pings showed the Wi-Fi's loss as the ISP's (2026-09-23).
    out.last = match (total.last, local.last) {
        (Some(t), Some(l)) if l <= t + WAN_INVERSION_TOLERANCE_MS => {
            Some(round_half_even(f64::max(0.0, t - l), 2))
        }
        _ => None,
    };
    out.jitter = match (total.jitter, local.jitter) {
        (Some(tj), Some(lj)) => Some(round_half_even(f64::max(0.0, tj - lj), 2)),
        _ => None,
    };
    // A router probed and answering nothing (loss 1.0: pings refused or
    // dropped) has no reading either: subtracting its 1.0 turned any
    // internet loss into a perfect 0 on the leg past it (spec 1.3.2,
    // wan-from-refused-v1, from Nexthop 0.2.66).
    out.loss = match (total.loss, local.loss) {
        (Some(tl), Some(ll)) if ll < 1.0 => Some(f64::max(0.0, tl - ll)),
        _ => None,
    };
    out
}

/// The fewest pairs a window needs before the paired leg says anything:
/// the thirty-second live window and a minute (about 60 and 120 pairs at
/// the default interval) against a noisy Wi-Fi's tail.
pub const PAIRED_MIN_WINDOW: usize = 10;
/// The fewest pairs a five-second point needs (about 10 at the default).
pub const PAIRED_MIN_POINT: usize = 5;

/// The leg past the router from the paired probe (`probe::pair`,
/// `design/paired-legs.md`): the distribution of per-pair
/// differences, internet minus router, each pair's two echoes sent back to
/// back so the Wi-Fi's delay they share cancels. HopSense's own; the
/// reference subtracts distributions (`wan_from`).
///
/// The rules are `wan_from`'s, moved from the two distributions to the
/// differences:
/// - `count` is the pairs whose router answered; `loss` the share of those
///   whose internet did not. A pair whose router did not answer was never
///   written (`probe::pair`), so it cannot pass as a clean far leg.
/// - Fewer than `min_pairs` pairs: unknown, every figure `None`. Never a
///   fall back to subtracting the distributions, which is exactly the
///   figure this replaces.
/// - A median difference more than [`WAN_INVERSION_TOLERANCE_MS`] below
///   zero is a router answering pings slower than it forwards traffic, not
///   a far leg: the latency figures are withheld, loss stands. One negative
///   pair decides nothing.
/// - Each percentile is floored at zero and at the one before it, so the
///   leg reads like a distribution; `last` is floored at zero.
pub fn paired_leg(diffs: &[Sample], min_pairs: usize) -> Stats {
    let raw = Series::stats(diffs);
    let answered = diffs.iter().filter(|s| s.rtt.is_some()).count();
    if raw.count < min_pairs {
        return Stats {
            count: raw.count,
            ..Stats::default()
        };
    }
    let mut out = Stats {
        count: raw.count,
        loss: raw.loss,
        ..Stats::default()
    };
    if answered < min_pairs {
        return out;
    }
    let Some(p50) = raw.p50 else { return out };
    if p50 < -WAN_INVERSION_TOLERANCE_MS {
        return out;
    }
    let mut prev = 0.0;
    let mut floor = |v: Option<f64>| {
        v.map(|v| {
            let v = f64::max(prev, f64::max(0.0, v));
            prev = v;
            round_half_even(v, 2)
        })
    };
    out.p50 = floor(raw.p50);
    out.p75 = floor(raw.p75);
    out.p95 = floor(raw.p95);
    out.max = floor(raw.max);
    out.last = raw.last.map(|v| round_half_even(f64::max(0.0, v), 2));
    out.jitter = raw.jitter;
    out
}

/// One chart point's far leg from the paired probe: the median of the
/// point's per-pair differences, with [`paired_leg`]'s rules (too few
/// pairs or an inverted median: `None`).
pub fn paired_point_ms(diffs: &[f64], min_pairs: usize) -> Option<f64> {
    if diffs.len() < min_pairs {
        return None;
    }
    let mut v = diffs.to_vec();
    v.sort_by(f64::total_cmp);
    let m = crate::round::median(&v);
    (m >= -WAN_INVERSION_TOLERANCE_MS).then(|| round_half_even(f64::max(0.0, m), 2))
}

/// The three-leg split when an ISP-edge instrument exists: the ISP's share
/// is `edge − local` and everything beyond the edge is `total − edge`, each
/// derived with `wan_from`'s rules — unknown stays unknown, an inversion is
/// withheld, never clamped to zero.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct EdgeLegs {
    /// Gateway → ISP edge.
    pub isp: Stats,
    /// ISP edge → internet.
    pub beyond: Stats,
}

/// Derive the ISP leg and the beyond-edge leg from the three raw legs.
pub fn edge_legs(total: &Stats, edge: &Stats, local: &Stats) -> EdgeLegs {
    EdgeLegs {
        isp: wan_from(edge, local),
        beyond: wan_from(total, edge),
    }
}

pub const DRAIN_TOLERANCE: f64 = 1.25;
pub const DRAIN_MAX_S: f64 = 30.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Drain {
    pub ms: Option<f64>,
    pub settled: Option<bool>,
    /// Recovery occurred before an elevated post-load reply was observed.
    /// No duration may be published in this case.
    #[serde(default)]
    pub unresolved: bool,
    /// Position in the seated sample lists; the publisher resolves the key.
    #[serde(default)]
    pub source: Option<usize>,
}

/// Port of `score.drain_after_load`: how long latency took to fall back to
/// baseline after load stopped. `{ms: None}` when there is nothing to say.
pub fn drain_after_load(samples: &[Sample], baseline_ms: Option<f64>) -> Drain {
    let out = Drain::default();
    let Some(baseline) = baseline_ms else {
        return out;
    };
    if samples.is_empty() || baseline <= 0.0 {
        return out;
    }
    let last_loaded = samples.iter().rposition(|s| s.loaded);
    let Some(last_loaded) = last_loaded else {
        return out;
    };
    if last_loaded == samples.len() - 1 {
        return out; // still under load
    }
    let ended_t = samples[last_loaded].t;
    let target = baseline * DRAIN_TOLERANCE;
    let mut last_above = None;
    for sm in &samples[last_loaded + 1..] {
        let Some(rtt) = sm.rtt else { continue };
        if rtt <= target {
            let span = sm.t - ended_t;
            if span > DRAIN_MAX_S {
                return out;
            }
            if last_above.is_none() {
                return Drain {
                    unresolved: true,
                    ..out
                };
            }
            return Drain {
                ms: Some((f64::max(0.0, span) * 1000.0).ceil()),
                settled: Some(true),
                ..out
            };
        }
        last_above = Some(sm.t);
    }
    // Lost probes cannot extend a lower bound on observed queueing.
    let Some(last_above) = last_above else {
        return out;
    };
    if last_above - ended_t > DRAIN_MAX_S {
        return out;
    }
    // The actual load end lies between the last busy and first idle
    // samples. Only the latter is a conservative start for a lower bound.
    let span = last_above - samples[last_loaded + 1].t;
    if span > 0.0 && span <= DRAIN_MAX_S {
        return Drain {
            ms: Some((span * 1000.0).floor()),
            settled: Some(false),
            ..out
        };
    }
    out
}

pub const PRESSURE_BUSY_MS: f64 = 10.0;
pub const PRESSURE_CONGESTED_MS: f64 = 30.0;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Pressure {
    pub state: Option<String>,
    pub queue_ms: Option<f64>,
    pub source: Option<String>,
}

/// Port of `score.pressure`: what the connection is doing RIGHT NOW —
/// queueing delay in absolute bands, preferring the kernel's own socket
/// timing over the probes' loaded-minus-idle difference.
pub fn pressure(
    socket_queue_ms: Option<f64>,
    loaded_ms: Option<f64>,
    idle_ms: Option<f64>,
) -> Pressure {
    let (src, q) = match (socket_queue_ms, loaded_ms, idle_ms) {
        (Some(s), _, _) if s >= 0.0 => ("sockets", s),
        (_, Some(l), Some(i)) if l >= i => ("probes", l - i),
        _ => return Pressure::default(),
    };
    let state = if q >= PRESSURE_CONGESTED_MS {
        "congested"
    } else if q >= PRESSURE_BUSY_MS {
        "busy"
    } else {
        "clear"
    };
    Pressure {
        state: Some(state.into()),
        queue_ms: Some(round_half_even(q, 1)),
        source: Some(src.into()),
    }
}

/// How far back the near leg's loss looks (`design/wifi-loss.md`,
/// verdict.json `local_loss.window_minutes`): long enough that one lost
/// echo in 1,200 cannot cross a threshold, as the Wi-Fi alert's ten
/// minutes.
pub const LOCAL_LOSS_WINDOW_S: f64 = 600.0;
/// Fewer minutes with both readings than this and nothing is said.
pub const LOCAL_LOSS_MIN_MINUTES: usize = 8;
/// Amber from here: the video-call profile's `ok` anchor (`apps.json`).
pub const LOCAL_LOSS_WARN: f64 = 0.005;
/// Red from here: the same profile's `fail` anchor, ITU-T G.1010's limit
/// for conversational voice.
pub const LOCAL_LOSS_BAD: f64 = 0.03;

/// One minute's evidence for [`local_loss`], as the minute row carries it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LossMinute {
    pub ts: i64,
    /// The network's fingerprint; `None` for a minute with no gateway.
    pub network: Option<String>,
    /// The paired probe's pairs (`pairs`): how many, how many lost the
    /// router's echo, how many lost the anchor's. `None` from an agent that
    /// does not send them, or a minute the probe did not run.
    pub pairs: Option<(usize, usize, usize)>,
}

/// The near leg's loss over the window, and its band.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LocalLoss {
    /// The smaller of `router` and `anchor`, a share, four places.
    pub loss: f64,
    /// `ok`, `warn` or `bad`, decided on the unrounded share.
    pub band: String,
    /// Minutes in the window holding both readings.
    pub minutes: usize,
    pub router: f64,
    pub anchor: f64,
}

/// The near leg's loss over the last ten minutes on `here`
/// (`design/wifi-loss.md`, HopSense's own), from the paired
/// probe's pairs: the smaller of the share whose router echo was lost and
/// the share whose anchor echo was, each summed over the window. The two
/// echoes of a pair cross the link in the same instant, so a packet lost on
/// the link is lost to the anchor too and the anchor's loss bounds the
/// link's; a router that drops only echoes to itself while forwarding is
/// not called a lossy link. Both shares count every pair, so a burst that
/// takes both echoes counts against both.
///
/// A minute counts when it closed within the window, on `here` (another
/// network's minutes are not this one's, 2026-09-24), with pairs whose
/// router echoes were not all lost (a silent router has no reading:
/// `wan-from-refused-v1`'s rule). Fewer than [`LOCAL_LOSS_MIN_MINUTES`]
/// such minutes: `None`, nothing said.
pub fn local_loss(minutes: &[LossMinute], here: Option<&str>, now: f64) -> Option<LocalLoss> {
    let (mut pairs, mut router_lost, mut anchor_lost) = (0usize, 0usize, 0usize);
    let mut counted = 0usize;
    for m in minutes {
        let age = now - m.ts as f64;
        if !(0.0..LOCAL_LOSS_WINDOW_S + 60.0).contains(&age) || m.network.as_deref() != here {
            continue;
        }
        let Some((n, rl, al)) = m.pairs.filter(|&(n, rl, _)| n > 0 && rl < n) else {
            continue;
        };
        pairs += n;
        router_lost += rl;
        anchor_lost += al.min(n);
        counted += 1;
    }
    if counted < LOCAL_LOSS_MIN_MINUTES {
        return None;
    }
    let router = router_lost as f64 / pairs as f64;
    let anchor = anchor_lost as f64 / pairs as f64;
    let loss = router.min(anchor);
    let band = if loss >= LOCAL_LOSS_BAD {
        "bad"
    } else if loss >= LOCAL_LOSS_WARN {
        "warn"
    } else {
        "ok"
    };
    Some(LocalLoss {
        loss: round_half_even(loss, 4),
        band: band.into(),
        minutes: counted,
        router: round_half_even(router, 4),
        anchor: round_half_even(anchor, 4),
    })
}

/// How much of a Lag the near leg's own loss must account for, more than
/// this, for a degraded line to be the near leg's before any hop is chosen
/// by its share of the delay (decided 2026-11-15: Wi-Fi loss that lowers
/// the score names the Wi-Fi). A lost packet is in no percentile, so the
/// split by the tails handed a lossy Wi-Fi's Lag to the leg past it.
pub const LOCAL_LOSS_LAG_SHARE: f64 = 0.5;

/// The share of a Lag that the near leg's own loss ([`local_loss`]'s
/// figure) accounts for: that loss, never more than the window's own,
/// priced as the Lag priced the window's loss (`loss_charge`). The rest is
/// the round trip, the jitter and whatever loss is beyond the near leg.
/// Zero with no loss on either; NaN or a negative figure counts as none.
/// The sink's `model.LocalLossShareOfLag` is held to the same figures.
pub fn local_loss_share_of_lag(parts: &LagParts, local_loss: f64) -> f64 {
    let positive = |v: f64| v.is_finite() && v > 0.0;
    if !positive(parts.lag) || !positive(parts.loss) || !positive(local_loss) {
        return 0.0;
    }
    parts.loss_charge * f64::min(local_loss, parts.loss) / parts.loss / parts.lag
}

/// Whether the near leg's own loss accounts for more than
/// [`LOCAL_LOSS_LAG_SHARE`] of this Lag.
pub fn local_loss_owns_lag(parts: &LagParts, local_loss: f64) -> bool {
    local_loss_share_of_lag(parts, local_loss) > LOCAL_LOSS_LAG_SHARE
}

#[cfg(test)]
mod tests {
    use super::*;

    fn st(p50: f64, p75: f64, p95: f64, jitter: f64, loss: f64) -> Stats {
        Stats {
            count: 60,
            loss: Some(loss),
            p50: Some(p50),
            p75: Some(p75),
            p95: Some(p95),
            jitter: Some(jitter),
            last: Some(p50),
            max: Some(p95),
        }
    }

    #[test]
    fn lag_and_responsiveness() {
        assert_eq!(lag_ms(&st(9.7, 10.4, 14.9, 0.9, 0.0)), Some(11.8));
        // 1 % loss on a 10 ms line costs 10 ms (the old flat 1000 ms/unit).
        assert_eq!(lag_ms(&st(10.0, 10.0, 10.0, 0.0, 0.01)), Some(20.0));
        assert_eq!(responsiveness(Some(10.0)), 100.0);
        assert_eq!(responsiveness(Some(15.0)), 97.5);
        assert_eq!(responsiveness(None), 0.0);
        let dead = Stats {
            count: 10,
            loss: Some(1.0),
            ..Stats::default()
        };
        assert_eq!(lag_ms(&dead), Some(1500.0));
        assert_eq!(lag_band(&dead), LagBand::default());
        // The anchor scores; it is never shown, stored or compared.
        assert_eq!(measured_lag(&dead), None);
        let live = st(9.7, 10.4, 14.9, 0.9, 0.0);
        assert_eq!(measured_lag(&live), lag_ms(&live));
    }

    /// The parts a panel shows sum to the Lag it shows, none is negative,
    /// and a window with no reply has none (2026-10-12).
    #[test]
    fn a_lags_parts_add_up_to_it() {
        // The panel of 2026-10-12: p75 9.6 and jitter 10.0 made 24.6.
        let p = lag_parts(&st(8.0, 9.6, 33.0, 10.0, 0.0)).unwrap();
        assert_eq!(
            (p.lag, p.typical, p.jitter_charge, p.loss_charge),
            (24.6, 9.6, 15.0, 0.0)
        );
        for p75 in [1.0, 3.33, 9.56, 18.05, 47.5, 212.0] {
            for jitter in [0.0, 0.04, 2.19, 10.0, 33.3] {
                for loss in [0.0, 0.004, 0.01, 0.2] {
                    let s = st(p75, p75, p75 * 2.0, jitter, loss);
                    let p = lag_parts(&s).unwrap();
                    assert_eq!(Some(p.lag), measured_lag(&s));
                    let sum = round_half_even(p.typical + p.jitter_charge + p.loss_charge, 1);
                    assert_eq!(sum, p.lag, "{s:?}");
                    assert!(p.typical >= 0.0 && p.jitter_charge >= 0.0 && p.loss_charge >= 0.0);
                    assert!((p.typical - p75).abs() <= 0.15, "{s:?} {p:?}");
                }
            }
        }
        let dead = Stats {
            count: 10,
            loss: Some(1.0),
            ..Stats::default()
        };
        assert_eq!(lag_parts(&dead), None);
        assert_eq!(lag_parts(&Stats::default()), None);
    }

    #[test]
    fn index_is_weakest_link() {
        assert_eq!(index(Some(40.0), Some(100.0), Some(95.0)), Some(45));
        assert_eq!(index(Some(90.0), None, None), Some(90));
        assert_eq!(index(None, None, None), None);
    }

    #[test]
    fn wan_from_withholds_inversion_and_unknown() {
        let total = st(10.0, 12.0, 20.0, 1.0, 0.02);
        let local = st(15.0, 16.0, 30.0, 0.5, 0.01);
        let w = wan_from(&total, &local);
        assert_eq!(w.p50, None);
        assert_eq!(w.loss, Some(0.01));
        let unknown = Stats {
            count: 0,
            ..Stats::default()
        };
        assert_eq!(wan_from(&total, &unknown).p50, None);
        let fine = st(2.0, 2.5, 4.0, 0.2, 0.0);
        let w = wan_from(&total, &fine);
        assert_eq!(w.p50, Some(8.0));
        assert_eq!(w.p95, Some(16.0));
        assert_eq!(w.jitter, Some(0.8));
    }

    #[test]
    fn reliability_time_currency() {
        assert_eq!(reliability(0.0, 0, 0.0, None), Some(100.0));
        // Three blips: 3 × 300 s over 86400 s → 0.5 × 100 × 0.0104 = 0.5
        assert_eq!(reliability(0.0, 3, 0.0, None), Some(99.5));
        assert_eq!(reliability(0.5, 0, 0.0, None), Some(50.0));
    }

    #[test]
    fn the_watched_words_carry_exactly_their_figures() {
        // A template that lost a placeholder would print a sentence with
        // no number in it, or one that gained one would print the brace.
        let w = watched_words_spec();
        for (template, keys) in [
            (&w.none, &["{minutes}"][..]),
            (&w.one, &["{minutes}"]),
            (&w.many, &["{dropouts}", "{minutes}"]),
            (&w.short, &["{watched}", "{window}"]),
        ] {
            let mut rest = template.clone();
            for key in keys {
                assert_eq!(rest.matches(key).count(), 1, "{template}: {key}");
                rest = rest.replace(key, "");
            }
            assert!(!rest.contains('{') && !rest.contains('}'), "{template}");
        }
    }

    #[test]
    fn what_reliability_was_charged_against_is_said_only_when_short() {
        let day = RELIABILITY_WINDOW_S;
        assert_eq!(watched_words(day, day, 0), None);
        assert_eq!(
            watched_words(day - 1800.0, day, 0),
            None,
            "within half an hour is the day"
        );
        assert_eq!(
            watched_words(14.0 * 3600.0 + 600.0, day, 3).as_deref(),
            Some("watched 14 of 24 h")
        );
        assert_eq!(
            watched_words(3600.0, day, 0).as_deref(),
            Some("watched 1 of 24 h")
        );
        assert_eq!(
            watched_words(3599.0, day, 0).as_deref(),
            Some("no dropouts so far \u{b7} 59 min")
        );
        assert_eq!(
            watched_words(0.0, day, 0).as_deref(),
            Some("no dropouts so far \u{b7} 0 min")
        );
        assert_eq!(
            watched_words(720.0, day, 1).as_deref(),
            Some("1 dropout \u{b7} 12 min")
        );
        assert_eq!(
            watched_words(720.0, day, 3).as_deref(),
            Some("3 dropouts \u{b7} 12 min")
        );
        assert_eq!(
            watched_words(3600.0, 3600.0, 0),
            None,
            "an hour's report watched for its hour"
        );
    }

    #[test]
    fn a_window_too_thin_to_judge_is_withheld_never_perfect() {
        assert_eq!(
            reliability(0.0, 0, 0.0, Some(RELIABILITY_MIN_WATCHED_S - 1.0)),
            None
        );
        assert_eq!(reliability(0.0, 5, 0.0, Some(0.0)), None);
        assert_eq!(
            reliability(0.0, 0, 0.0, Some(RELIABILITY_MIN_WATCHED_S)),
            Some(100.0)
        );
        // The floor's own argument: 36 s down in an hour watched is a point.
        assert_eq!(reliability(36.0 / 3600.0, 0, 0.0, Some(3600.0)), Some(99.0));
    }

    /// The invariant the change rests on: with nothing unwatched the figure
    /// is the day's, and the same outage over less watched time never
    /// scores better than over the whole day.
    #[test]
    fn less_watched_time_never_flatters_an_outage() {
        for outage_s in [0.0, 36.0, 600.0, 1800.0, 7200.0] {
            let day = reliability(outage_s / RELIABILITY_WINDOW_S, 0, 0.0, None).unwrap();
            assert_eq!(
                reliability(
                    outage_s / RELIABILITY_WINDOW_S,
                    0,
                    0.0,
                    Some(RELIABILITY_WINDOW_S)
                ),
                Some(day)
            );
            for watched in [3600.0, 7200.0, 6.0 * 3600.0, 23.0 * 3600.0] {
                if outage_s > watched {
                    continue;
                }
                let w = reliability(outage_s / watched, 0, 0.0, Some(watched)).unwrap();
                assert!(
                    w <= day,
                    "{outage_s} s over {watched} s watched scored {w} above the day's {day}"
                );
            }
        }
    }

    #[test]
    fn speed_paths() {
        assert_eq!(speed_absolute(Some(100.0), None), Some(82.0));
        assert_eq!(speed_absolute(Some(100.0), Some(20.0)), Some(82.0));
        assert_eq!(speed(Some(100.0), None, 0.0, 0.0, Some(300.0)), Some(66.4));
        assert_eq!(speed(Some(80.0), None, 100.0, 0.0, None), Some(83.7));
        assert!(!speed_scored(Some(100.0), 1, None));
        assert!(!speed_scored(Some(100.0), 3, Some(250.0)));
        assert!(speed_scored(Some(100.0), 3, Some(0.0)));
    }

    fn on(ts: f64, down: f64, band_mhz: Option<u32>) -> SpeedCheck {
        SpeedCheck {
            ts,
            down_mbps: down,
            up_mbps: Some(down / 4.0),
            band_mhz,
        }
    }

    /// A home's mesh moved a laptop from 5 GHz to 2.4 GHz and back
    /// within two minutes, and no check ran on 2.4 GHz. The newest band
    /// change cut the checks made minutes before on 5 GHz, which describe
    /// the link it is back on, and Speed was withheld for 15 to 70 minutes
    /// while the index rose by about ten points.
    #[test]
    fn back_on_the_same_band_its_checks_count_again() {
        let now = 100_000.0;
        let history = [
            on(now - 900.0, 240.0, Some(5180)),
            on(now - 4500.0, 250.0, Some(5180)),
        ];
        // To 2.4 GHz 400 s ago, back on 5 GHz 300 s ago.
        let pick = speed_from_history(&history, &history, now, None, Some(now - 300.0), Some(5180));
        assert_eq!(pick.samples, 2, "both 5 GHz checks describe the link now");
        assert!(pick.scored);
        assert_eq!(pick.down_mbps, Some(240.0));
    }

    /// What the band does not give back: a link that moved to 2.4 GHz and
    /// stayed counts none of its 5 GHz checks, and a check made on 2.4 GHz
    /// during an excursion does not count once the link is back on 5 GHz.
    #[test]
    fn a_check_from_another_band_never_counts() {
        let now = 100_000.0;
        let history = [
            on(now - 600.0, 40.0, Some(2437)),
            on(now - 1800.0, 240.0, Some(5180)),
            on(now - 5400.0, 250.0, Some(5745)),
        ];
        let stayed = speed_from_history(
            &history,
            &history,
            now,
            None,
            Some(now - 2000.0),
            Some(2412),
        );
        assert_eq!((stayed.samples, stayed.down_mbps), (1, Some(40.0)));
        assert!(!stayed.scored, "one check on 2.4 GHz is shown, not counted");
        let back = speed_from_history(&history, &history, now, None, Some(now - 300.0), Some(5180));
        assert_eq!((back.samples, back.down_mbps), (2, Some(240.0)));
        // 6 GHz is its own band: neither 5 GHz check speaks for it.
        let six = speed_from_history(&history, &history, now, None, None, Some(5955));
        assert_eq!(six.samples, 0);
        assert_eq!(six.down_mbps, None);
    }

    /// Where either side has no band (an older record, a cable now, a
    /// platform that gives none) a check counts exactly as before the
    /// band was carried: inside the three hours and not before the newest
    /// band change. Every stored check predates the field, so no stored
    /// score can move.
    #[test]
    fn without_a_band_on_either_side_the_rule_is_the_old_one() {
        let now = 100_000.0;
        let old_rule = |ts: f64, link_since: Option<f64>| {
            let from = f64::max(now - SPEED_FRESH_S, link_since.unwrap_or(f64::NEG_INFINITY));
            ts >= from && ts <= now
        };
        let sinces = [
            None,
            Some(now - 20_000.0),
            Some(now - 3_000.0),
            Some(now),
            Some(f64::NAN),
        ];
        for step in 0..=240 {
            let ts = now - 12_000.0 + step as f64 * 60.0;
            for since in sinces {
                for (was, is) in [(None, None), (None, Some(5180)), (Some(5180), None)] {
                    assert_eq!(
                        speed_check_counts(&on(ts, 100.0, was), now, since, is),
                        old_rule(ts, since),
                        "ts {ts} since {since:?} was {was:?} now {is:?}"
                    );
                }
            }
        }
    }

    /// With a band on both sides only the band and the three hours decide:
    /// never a check older than three hours or from after `now`, however
    /// the bands agree, and a band change in between takes nothing away.
    #[test]
    fn on_the_same_band_only_the_three_hours_decide() {
        let now = 100_000.0;
        for step in 0..=240 {
            let ts = now - 12_000.0 + step as f64 * 60.0;
            let fresh = ts >= now - SPEED_FRESH_S && ts <= now;
            for since in [None, Some(now - 60.0), Some(now)] {
                assert_eq!(
                    speed_check_counts(&on(ts, 1.0, Some(5180)), now, since, Some(5745)),
                    fresh
                );
                assert!(!speed_check_counts(
                    &on(ts, 1.0, Some(2437)),
                    now,
                    since,
                    Some(5745)
                ));
            }
        }
    }

    #[test]
    fn drain_and_pressure() {
        let samples = vec![
            Sample::new(0.0, Some(50.0), true),
            Sample::new(1.0, Some(40.0), false),
            Sample::new(2.0, None, false),
            Sample::new(3.0, Some(11.0), false),
        ];
        assert_eq!(
            drain_after_load(&samples, Some(10.0)),
            Drain {
                ms: Some(3000.0),
                settled: Some(true),
                ..Drain::default()
            }
        );
        assert_eq!(
            pressure(Some(5.0), None, None).state.as_deref(),
            Some("clear")
        );
        assert_eq!(
            pressure(None, Some(50.0), Some(10.0)).state.as_deref(),
            Some("congested")
        );
        assert_eq!(pressure(None, Some(5.0), Some(10.0)).state, None);
    }

    #[test]
    fn a_point_of_the_leg_past_the_router_follows_the_rule_of_the_statistic() {
        use crate::series::Stats;
        let one = |v: f64| Stats {
            count: 1,
            p50: Some(v),
            p75: Some(v),
            p95: Some(v),
            max: Some(v),
            last: Some(v),
            ..Stats::default()
        };
        for (total, local) in [
            (12.0, 3.0),
            (3.0, 3.9),
            (3.0, 4.0),
            (3.0, 4.01),
            (7.125, 0.0),
            (0.0, 0.0),
            (25.5, 2.25),
        ] {
            assert_eq!(
                wan_point_ms(Some(total), Some(local)),
                wan_from(&one(total), &one(local)).p50,
                "{total} over {local}"
            );
        }
        assert_eq!(
            wan_point_ms(Some(3.0), Some(5.0)),
            None,
            "inverted is withheld"
        );
        assert_eq!(wan_point_ms(None, Some(2.0)), None);
        assert_eq!(wan_point_ms(Some(9.0), None), None);
    }

    /// The figures `sink/internal/model/localloss_lag_test.go` holds the
    /// sink's rule to, the same rows in the same order: p75, jitter, the
    /// window's loss, the near leg's own loss, the share to four places and
    /// whether it is more than half.
    #[test]
    fn local_loss_share_of_lag_figures() {
        let cases: [(&str, f64, f64, f64, f64, f64, bool); 9] = [
            (
                "wifi loses 4 % of a fast line",
                20.0,
                3.0,
                0.04,
                0.04,
                0.6202,
                true,
            ),
            (
                "slow past the router, wifi 0.6 %",
                65.0,
                3.0,
                0.006,
                0.006,
                0.0795,
                false,
            ),
            (
                "internet 4 %, wifi 0.6 %",
                20.0,
                3.0,
                0.04,
                0.006,
                0.0930,
                false,
            ),
            (
                "wifi above the internet's own loss is capped at it",
                20.0,
                3.0,
                0.02,
                0.04,
                0.4494,
                false,
            ),
            (
                "no loss on the internet leg",
                20.0,
                3.0,
                0.0,
                0.04,
                0.0,
                false,
            ),
            (
                "a slow line prices loss higher, and its delay is most",
                150.0,
                10.0,
                0.04,
                0.04,
                0.3529,
                false,
            ),
            (
                "wifi 3 % on a 10 ms line",
                10.0,
                1.0,
                0.03,
                0.03,
                0.7229,
                true,
            ),
            (
                "exactly half is not more than half",
                20.0,
                0.0,
                0.02,
                0.02,
                0.5,
                false,
            ),
            ("no near loss", 20.0, 3.0, 0.04, 0.0, 0.0, false),
        ];
        for (name, p75, jitter, loss, near, share, owns) in cases {
            let parts = lag_parts(&st(p75 - 2.0, p75, p75 + 10.0, jitter, loss)).expect(name);
            let got = local_loss_share_of_lag(&parts, near);
            assert_eq!(round_half_even(got, 4), share, "{name}: {got}");
            assert_eq!(local_loss_owns_lag(&parts, near), owns, "{name}");
        }
    }

    /// The share is a part of the Lag: never below zero, never above the
    /// Lag's own loss charge, never NaN, and it never falls as the near leg
    /// loses more.
    #[test]
    fn local_loss_share_of_lag_is_a_part_of_the_lag() {
        for p75 in [1.0, 10.0, 40.0, 66.0, 67.0, 120.0, 400.0] {
            for jitter in [0.0, 2.0, 30.0] {
                for loss in [0.0, 0.001, 0.01, 0.04, 0.2, 0.9] {
                    let parts = lag_parts(&st(p75, p75, p75, jitter, loss)).unwrap();
                    let mut prev = -1.0;
                    for near in [0.0, 0.0005, 0.005, 0.03, 0.1, 1.0] {
                        let s = local_loss_share_of_lag(&parts, near);
                        assert!(
                            (0.0..=parts.loss_charge / parts.lag + 1e-12).contains(&s),
                            "p75 {p75} jitter {jitter} loss {loss} near {near}: {s}"
                        );
                        assert!(s >= prev, "fell at {near}");
                        prev = s;
                    }
                    for odd in [f64::NAN, -0.5, f64::INFINITY] {
                        assert_eq!(local_loss_share_of_lag(&parts, odd), 0.0);
                    }
                }
            }
        }
    }

    #[test]
    fn non_finite_speed_and_lag_inputs_never_panic_or_clamp_to_end_anchor() {
        assert_eq!(interp(&SPEED_ABS_DOWN, f64::NAN), None);
        assert_eq!(interp(&SPEED_ABS_DOWN, f64::INFINITY), None);
        assert_eq!(interp(&SPEED_ABS_DOWN, f64::NEG_INFINITY), None);
        assert_eq!(interp(&[], 10.0), None);
        assert_eq!(speed_absolute(Some(f64::NAN), None), None);
        assert_eq!(speed_absolute(Some(f64::INFINITY), None), None);
        assert_eq!(
            speed_absolute(Some(100.0), Some(f64::NAN)),
            speed_absolute(Some(100.0), None)
        );
        assert_eq!(speed(Some(f64::NAN), None, 100.0, 20.0, None), None);
        assert_eq!(responsiveness(Some(f64::NAN)), 0.0);
        assert_eq!(degradation_penalty(Some(50.0), Some(f64::NAN)), 0.0);

        let now = 10_000.0;
        let checks = vec![
            SpeedCheck {
                ts: now - 10.0,
                down_mbps: f64::NAN,
                up_mbps: Some(f64::NAN),
                band_mhz: None,
            },
            SpeedCheck {
                ts: now - 20.0,
                down_mbps: 100.0,
                up_mbps: Some(20.0),
                band_mhz: None,
            },
            SpeedCheck {
                ts: now - 30.0,
                down_mbps: 200.0,
                up_mbps: Some(40.0),
                band_mhz: None,
            },
            SpeedCheck {
                ts: now - 40.0,
                down_mbps: 150.0,
                up_mbps: None,
                band_mhz: None,
            },
            SpeedCheck {
                ts: now - 50.0,
                down_mbps: 180.0,
                up_mbps: None,
                band_mhz: None,
            },
            SpeedCheck {
                ts: now - 60.0,
                down_mbps: 120.0,
                up_mbps: None,
                band_mhz: None,
            },
        ];
        let pick = speed_from_history(&checks, &checks, now, None, None, None);
        assert_eq!(pick.down_mbps, Some(100.0));
        assert_eq!(pick.up_mbps, Some(20.0));
        assert!(pick.baseline_down.is_some_and(f64::is_finite));
    }
}
