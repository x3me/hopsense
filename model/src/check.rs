//! The web check's rules for one session (`design/web-check.md`):
//! a browser's round trips to the agent's latency targets and one peak
//! speed test, turned into the agent's figures, its index, its per-app
//! verdicts and its sentences. The page only times things; everything a
//! reader sees about the connection is decided here, by the functions the
//! agent and the sink already score with, and worded from the spec's files.
//!
//! What differs from the agent is the evidence, not the arithmetic:
//!
//! * **One session, not a window of minutes.** A basis needs
//!   `coverage.min_basis_samples` (10) samples, the reference's
//!   `MIN_LOAD_SPLIT_SAMPLES`, the rule the per-app verdicts' ten-minute
//!   floor was carried over from, back in its original unit. A profile reads
//!   the p95 and the loss of its basis's samples; the device page reads
//!   means of per-minute figures.
//! * **One speed run, scored on its own.** Speed is the absolute curve over
//!   the run's download and upload, with no history behind it; Reliability
//!   is withheld, and what the check watched is said in the app's
//!   first-hour words instead ([`score::watched_words`]).
//! * **No router reading, by design.** The path is measured end to end, so
//!   no sentence names a hop (`verdict.json`'s `check` block).
//!
//! Timers are not measurements here either. An answer later than the
//! lost-after bound (the behaviour spec's pending grace) is lost. An idle
//! answer later than its target's idle median plus the retransmit margin is
//! lost too, as the agent's TCP instrument counts a retransmitted
//! handshake; before the target has a baseline, an idle answer at or past
//! the margin is neither latency nor loss but unclassified, as the agent
//! records an unknown handshake. A loaded answer is not judged by that
//! margin: the peak test can build seconds of queue on a bloated line,
//! those answers are the queue, and counting them lost would understate the
//! worst lines' bufferbloat. A refusal (the browser would not send) is
//! never a sample, so never loss. A gap in the stream longer than
//! [`leg::UNWATCHED_AFTER_S`] is a seam nobody watched: no run is carried
//! across it and its time is not counted as watched.

use std::collections::BTreeMap;
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::apps::{self, AppsSpec, Basis, BasisFigures, BasisUnit, Level, Measured, Metric};
use crate::figures::{self, StreamResult};
use crate::round::{median, round_half_even};
use crate::series::{self, Sample, Series, Stats};
use crate::{leg, load, merged, score};

/// `check.json`: what a browser times, and the peak speed test.
pub const CHECK_JSON: &str = include_str!("../../spec/check.json");
/// The sentences: the `check` block, the route line and the blame floor.
const VERDICT_JSON: &str = include_str!("../../spec/verdict.json");

// ------------------------------------------------------------ check.json

/// `check.json`, as the model reads it. [`plan`] hands the page the whole
/// file; these are the parts a rule here depends on.
#[derive(Clone, Debug, Deserialize)]
pub struct Plan {
    pub version: String,
    pub sampler: Sampler,
    pub peak: Peak,
    pub coverage: Coverage,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Sampler {
    pub interval_s: f64,
    pub retransmit_margin_s: f64,
    pub slot_slip_max_s: f64,
    pub idle_window_s: f64,
    pub targets: Vec<Target>,
}

/// One of the agent's latency targets, as a browser reaches it.
#[derive(Clone, Debug, Deserialize)]
pub struct Target {
    pub id: String,
    /// The agent's instrument it stands in for.
    pub agent: String,
    pub url: String,
    pub accept: String,
}

/// The spec's `peak` kind, as a browser runs it.
#[derive(Clone, Debug, Deserialize)]
pub struct Peak {
    pub host: String,
    pub first_bytes: u64,
    pub estimate_down_bytes: u64,
    pub estimate_up_bytes: u64,
    pub streams_down: u32,
    pub streams_up: u32,
    pub up_rounds: u32,
    pub target_s: f64,
    pub floor_bytes: u64,
    pub budget_down_bytes: u64,
    pub budget_up_bytes: u64,
    pub transfer_timeout_s: f64,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Coverage {
    /// The fewest samples a basis, a half of the idle/loaded split or a
    /// headline is read from.
    pub min_basis_samples: usize,
}

/// The compiled-in `check.json`.
pub fn spec() -> &'static Plan {
    static PLAN: OnceLock<Plan> = OnceLock::new();
    PLAN.get_or_init(|| serde_json::from_str(CHECK_JSON).expect("spec/check.json is valid"))
}

/// What the page needs to run a check: `check.json` whole, with the
/// behaviour spec's version beside it.
pub fn plan() -> Value {
    let mut plan: Value = serde_json::from_str(CHECK_JSON).expect("spec/check.json is valid");
    if let Value::Object(map) = &mut plan {
        let version = crate::json::spec_version()
            .map(Value::String)
            .unwrap_or(Value::Null);
        map.insert("spec_version".into(), version);
    }
    plan
}

// ---------------------------------------------------------- the words

/// `verdict.json`'s `check` block: the headline, measured end to end, one
/// short clause a case, and `details`, the one explanation a headline keeps,
/// keyed by [`Case::as_str`] (1.14.0).
#[derive(Clone, Debug, Deserialize)]
pub struct CheckWords {
    pub measuring: String,
    pub unreachable: String,
    pub blocked: String,
    pub degraded: String,
    pub speed_low: String,
    pub speed_low_upload: String,
    pub healthy: String,
    #[serde(default)]
    pub details: BTreeMap<String, String>,
}

#[derive(Deserialize)]
struct Words {
    dominance: Dominance,
    route: Route,
    check: CheckWords,
}

#[derive(Deserialize)]
struct Dominance {
    blame_below_index: i64,
}

#[derive(Deserialize)]
struct Route {
    round_trip: String,
}

fn words() -> &'static Words {
    static WORDS: OnceLock<Words> = OnceLock::new();
    WORDS.get_or_init(|| serde_json::from_str(VERDICT_JSON).expect("spec/verdict.json is valid"))
}

/// The check's headline words, from `verdict.json`.
pub fn check_words() -> &'static CheckWords {
    &words().check
}

// ---------------------------------------------------------- the sizes

/// Which way a peak transfer runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Down,
    Up,
}

/// How a peak run is sized: `streams` in parallel, `rounds` one after
/// another, each stream `stream_bytes`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct PeakSizes {
    pub streams: u32,
    pub rounds: u32,
    pub stream_bytes: u64,
}

/// Each stream sized to hold the estimated rate for `peak.target_s` (the
/// upload's rounds a third of it each), never under the content check's
/// floor, and the whole run never over its budget. Whole bytes, rounded
/// down. An estimate that is not a rate (below zero, or none) asks for the
/// floor.
pub fn peak_sizes(direction: Direction, estimate_mbps: f64) -> PeakSizes {
    let p = &spec().peak;
    let rate_bytes_s = f64::max(0.0, estimate_mbps) * 1e6 / 8.0;
    let (streams, rounds, budget, want) = match direction {
        Direction::Down => (
            p.streams_down,
            1,
            p.budget_down_bytes,
            rate_bytes_s * p.target_s / f64::from(p.streams_down),
        ),
        Direction::Up => (
            p.streams_up,
            p.up_rounds,
            p.budget_up_bytes,
            rate_bytes_s * (p.target_s / f64::from(p.up_rounds)) / f64::from(p.streams_up),
        ),
    };
    let ceiling = budget as f64 / (f64::from(streams) * f64::from(rounds));
    // `max` then `min` rather than `clamp`, which panics on a floor above
    // the ceiling; the spec test holds the file's own pair in order.
    let bytes = f64::min(f64::max(want, p.floor_bytes as f64), ceiling);
    PeakSizes {
        streams,
        rounds,
        stream_bytes: bytes.floor() as u64,
    }
}

// ------------------------------------------------------- the failures

/// What a person reads for a failed transfer (`down:http-429`): the
/// agent's own words for it ([`figures::failure_words`]). `None` for a
/// string that is not a failure.
pub fn failure_words(failure: &str) -> Option<String> {
    figures::failure_words(failure)
}

// ------------------------------------------------------- the session

/// One transfer of the peak test, as the page timed it: its bytes, its
/// start and end on the page's monotonic clock in seconds, and whether it
/// finished. Anything else the page records about it is not read.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Stream {
    pub bytes: u64,
    pub start_s: f64,
    pub end_s: f64,
    pub ok: bool,
}

impl Stream {
    /// The stream as the figures read it, when it crossed: finished, and
    /// carried something (the agent's `Ok(r) if r.bytes > 0`).
    fn crossed(&self) -> Option<StreamResult> {
        (self.ok && self.bytes > 0).then_some(StreamResult {
            bytes: self.bytes,
            started_at: self.start_s,
            ended_at: self.end_s,
        })
    }
}

/// The download: its streams, started together.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
pub struct Download {
    pub streams: Vec<Stream>,
}

/// The upload: its rounds, in the order they ran, each its uploads.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
pub struct Upload {
    pub rounds: Vec<Vec<Stream>>,
}

/// One session, as the page hands it over.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SessionInput {
    /// Each target's samples, `[t, rtt_ms_or_null, loaded]` on the page's
    /// monotonic clock: `null` is a probe that was lost.
    pub samples: BTreeMap<String, Vec<Sample>>,
    /// Probes the browser refused to send, per target: never samples.
    pub refused: BTreeMap<String, u64>,
    /// How long the session has run, in seconds on the same clock: the most
    /// the reliability line may say was watched.
    pub watched_s: f64,
    pub down: Option<Download>,
    pub up: Option<Upload>,
    /// The first transfer that failed, in the agent's codes.
    pub failure: Option<String>,
}

impl SessionInput {
    /// Why this is not a session the rules can read, if it is not one: a
    /// round trip below zero, a stream that ended before it began, or a
    /// watched time below zero would each be a figure invented in the
    /// flattering direction. JSON already rules out every non-finite
    /// number.
    pub fn invalid(&self) -> Option<String> {
        for (target, list) in &self.samples {
            if list.iter().any(|s| s.rtt.is_some_and(|r| r < 0.0)) {
                return Some(format!("samples: {target}: a round trip below zero"));
            }
        }
        if self.watched_s < 0.0 {
            return Some("watched_s: expected a number at or above zero".into());
        }
        let streams = self
            .down
            .iter()
            .flat_map(|d| &d.streams)
            .chain(self.up.iter().flat_map(|u| u.rounds.iter().flatten()));
        for s in streams {
            if s.end_s < s.start_s {
                return Some("a stream that ended before it started".into());
            }
        }
        None
    }
}

/// One profile's answer for the session, or why it has none: exactly one
/// of `because` (with a `level`) and `withheld_text`.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct CheckVerdict {
    pub profile: String,
    pub name: String,
    pub level: Option<Level>,
    /// The profile's own sentence for `level` (`apps.json`'s table, the one
    /// the device page already reads through `Sentences::get`), word for
    /// word; `None` exactly when `level` is, so a page never has to invent
    /// its own words for a verdict it has.
    pub sentence: Option<String>,
    /// The dimension that decided it, or the first that could not be read.
    pub metric: Metric,
    pub measured: Option<f64>,
    pub ok: f64,
    pub fail: f64,
    pub basis: Basis,
    /// The samples in that dimension's basis.
    pub samples: usize,
    pub because: Option<String>,
    pub withheld_text: Option<String>,
}

/// Which headline a session has, for a page to draw by rather than to
/// match sentences: the cases in the order they outrank each other.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Case {
    /// Under ten answers: nothing to judge yet. No score is published.
    #[default]
    Measuring,
    /// Ten probes made, none answered, no transfer crossed. No score.
    Unreachable,
    /// Ten probes made, none answered, but a transfer crossed: something on
    /// the network or in the browser stops the round trip while the speed
    /// test still gets through. No score.
    Blocked,
    /// The index at the blame floor or above.
    Healthy,
    /// Speed strictly the lowest pillar, the download the reason.
    SpeedLow,
    /// Speed strictly the lowest pillar, the upload the reason.
    SpeedLowUpload,
    /// Below the floor otherwise: slow, with no hop named.
    Degraded,
}

impl Case {
    /// The case as the session serialises it, and as `verdict.json`'s
    /// `check.details` is keyed.
    pub fn as_str(self) -> &'static str {
        match self {
            Case::Measuring => "measuring",
            Case::Unreachable => "unreachable",
            Case::Blocked => "blocked",
            Case::Healthy => "healthy",
            Case::SpeedLow => "speed_low",
            Case::SpeedLowUpload => "speed_low_upload",
            Case::Degraded => "degraded",
        }
    }
}

/// Everything the page shows about one session.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Session {
    /// The internet leg: every target's samples, each target counting once.
    pub internet: Stats,
    /// The samples taken outside the transfers and during them, each
    /// `None` under the floor.
    pub idle: Option<Stats>,
    pub loaded: Option<Stats>,
    /// The Lag shown ([`score::measured_lag`]): none without a reply. The
    /// all-lost anchor only scores `responsiveness`.
    pub lag_ms: Option<f64>,
    pub responsiveness: Option<f64>,
    pub speed: Option<f64>,
    /// `None` while the case is measuring, unreachable or blocked: no
    /// score under the measuring floor, and none from speed alone while
    /// the round trip went unmeasured.
    pub index: Option<i64>,
    pub band: &'static str,
    /// How much the round trip rose under load, never below zero.
    pub bufferbloat_ms: Option<f64>,
    pub verdicts: Vec<CheckVerdict>,
    pub down_mbps: Option<f64>,
    pub up_mbps: Option<f64>,
    pub failure_words: Option<String>,
    pub route_line: Option<String>,
    pub case: Case,
    /// One short clause (`verdict.json`'s `check`, 1.14.0).
    pub headline: String,
    /// The one explanation the headline keeps, for the page to show behind
    /// an (i) beside it: `verdict.json`'s `check.details` for `case`, absent
    /// from the output when the case has none (only `blocked` has one).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub headline_detail: Option<String>,
    /// What the check watched, in the app's first-hour words: the time
    /// its samples cover, capped at `watched_s`, rounded up to a whole
    /// minute when some time was covered but under a minute (so a short
    /// check reads "1 min", never "0 min"), and to the nearest whole
    /// minute, half to even, from a minute on ([`reliability_minute_s`]).
    /// `None` with nothing sampled, when what is covered is capped to
    /// nothing (`watched_s` at or under zero), and once a whole day was
    /// watched, when the app says nothing extra.
    pub reliability_words: Option<String>,
    pub dropouts: u32,
}

/// One session's figures, score, verdicts and sentences, or an error when
/// the spec's profile table leaves a profile with no answer and no reason
/// ([`verdicts`]): a fault in the spec, never in the input.
pub fn session(input: &SessionInput) -> Result<Session, String> {
    let plan = spec();
    let min = plan.coverage.min_basis_samples;
    let (lists, unclassified) = timed(input, plan);

    let internet = merged::merged_stats(&lists);
    let (idle, loaded) = halves(&lists, min);
    // As the agent: Responsiveness is scored from the Lag whose all-lost
    // anchor (1500 ms) puts it at zero, and no Lag is no Responsiveness,
    // rather than the score of a line nobody measured. What is shown is the
    // measured Lag, none without a reply: the anchor is never a latency
    // (spec 1.2.1; the daemon publishes `measured_lag` the same way).
    let responsiveness = score::lag_ms(&internet).map(|l| score::responsiveness(Some(l)));
    let lag_ms = score::measured_lag(&internet);

    let down_mbps = input.down.as_ref().and_then(download_mbps);
    let up_mbps = input.up.as_ref().and_then(upload_mbps);
    let speed = score::speed_absolute(down_mbps, up_mbps);
    // Reliability withheld; and, as the agent, no index while nothing is
    // measured on the round trip, whatever the speed test did.
    let scored = if internet.count > 0 {
        score::index(responsiveness, None, speed)
    } else {
        None
    };

    // What was watched is what the samples cover, never more than the page
    // ran, and nothing at all when nothing was sampled: refusals watch
    // nothing, and "no dropouts so far" over them would be a claim.
    let watched = leg::watch(&lists, plan.sampler.interval_s);
    let reliability_words = watched.covered_s.and_then(|covered| {
        let seconds = f64::min(covered, f64::max(0.0, input.watched_s));
        // Capped to nothing (the page says it has watched for no time at
        // all) is nothing watched, the same as no samples: never "0 min".
        if seconds <= 0.0 {
            return None;
        }
        score::watched_words(
            reliability_minute_s(seconds),
            score::RELIABILITY_WINDOW_S,
            i64::from(watched.dropouts),
        )
    });

    // Every sample the page sent was a probe made, an unclassified one too,
    // as the agent counts its handshake transmitted.
    let sent = input.samples.values().map(Vec::len).sum::<usize>() as u64;
    let probes = Probes {
        made: input
            .refused
            .values()
            .fold(sent, |n, r| n.saturating_add(*r)),
        answered: lists.iter().flatten().filter(|s| s.rtt.is_some()).count(),
        unclassified,
    };
    let (case, headline) = headline(probes, scored, responsiveness, speed, down_mbps, up_mbps);
    let headline_detail = words().check.details.get(case.as_str()).cloned();
    // No score under the measuring floor: a page must not draw 99
    // "excellent" beside "Checking your connection".
    let index =
        scored.filter(|_| !matches!(case, Case::Measuring | Case::Unreachable | Case::Blocked));

    Ok(Session {
        idle,
        loaded,
        lag_ms,
        responsiveness,
        speed,
        index,
        band: score::band(index.map(|i| i as f64)),
        bufferbloat_ms: bufferbloat(&lists),
        verdicts: verdicts(apps_spec(), &lists, down_mbps, up_mbps)?,
        down_mbps,
        up_mbps,
        failure_words: input.failure.as_deref().and_then(failure_words),
        route_line: internet
            .p50
            .map(|p| words().route.round_trip.replace("{ms}", &figures::quote(p))),
        case,
        headline,
        headline_detail,
        reliability_words,
        dropouts: watched.dropouts,
        internet,
    })
}

/// Each target's samples in time order, with the two rules that make a
/// late answer a loss applied: past the lost-after bound, any answer; past
/// the target's idle median plus the retransmit margin, an idle one. Under
/// the baseline's floor an idle answer at or past the margin cannot be
/// judged: it is unclassified, taken out of the samples (neither latency
/// nor loss) and only counted, as the agent's TCP instrument records a
/// `Verdict::Unknown`. Returns the lists and that count.
fn timed(input: &SessionInput, plan: &Plan) -> (Vec<Vec<Sample>>, usize) {
    let lost_after_ms = series::pending_grace_s(plan.sampler.interval_s) * 1000.0;
    let margin_ms = plan.sampler.retransmit_margin_s * 1000.0;
    let min = plan.coverage.min_basis_samples;
    let mut unclassified = 0;
    let lists = input
        .samples
        .values()
        .map(|samples| {
            let mut list = samples.clone();
            // A lost probe is recorded when its time runs out and stamped
            // with its slot, so it can arrive behind later answers.
            list.sort_by(|a, b| a.t.total_cmp(&b.t));
            for s in &mut list {
                if s.rtt.is_some_and(|r| r > lost_after_ms) {
                    s.rtt = None;
                }
            }
            let mut idle: Vec<f64> = list
                .iter()
                .filter(|s| !s.loaded)
                .filter_map(|s| s.rtt)
                .collect();
            if idle.len() >= min {
                idle.sort_by(f64::total_cmp);
                // `>=`, as `tcp::Retransmits::classify` counts one.
                let retransmit = median(&idle) + margin_ms;
                for s in list.iter_mut().filter(|s| !s.loaded) {
                    if s.rtt.is_some_and(|r| r >= retransmit) {
                        s.rtt = None;
                    }
                }
            } else {
                // No baseline yet: a slow idle answer could be the path or a
                // retransmit, and publishing it as either is a claim. The
                // margin is the agent's floor too: under it an answer is a
                // reply without consulting any baseline.
                let before = list.len();
                list.retain(|s| s.loaded || s.rtt.is_none_or(|r| r < margin_ms));
                unclassified += before - list.len();
            }
            list
        })
        .collect();
    (lists, unclassified)
}

/// The idle and the loaded halves of the internet leg, each target
/// counting once (the agent's own split, [`load::split`]), each withheld
/// under the floor.
fn halves(lists: &[Vec<Sample>], min: usize) -> (Option<Stats>, Option<Stats>) {
    let load::Split { idle, loaded, .. } = load::split(lists);
    (
        (idle.count >= min).then_some(idle),
        (loaded.count >= min).then_some(loaded),
    )
}

/// The rise of the median under load, over the agent's own split
/// ([`load::bufferbloat`]): only where that split yields an inflation
/// (both halves at the floor, and loaded no faster than idle by more than
/// its plausibility margin), and never below zero, because queueing can
/// only add delay.
fn bufferbloat(lists: &[Vec<Sample>]) -> Option<f64> {
    let b = load::bufferbloat(lists);
    b.inflation?;
    let (loaded, idle) = (b.loaded_p50?, b.idle_p50?);
    Some(round_half_even(f64::max(0.0, loaded - idle), 2))
}

/// The download figure: every stream that crossed, all bytes over the
/// window they ran, as the agent's content check reads its streams; none
/// crossed is no figure.
fn download_mbps(down: &Download) -> Option<f64> {
    let crossed: Vec<StreamResult> = down.streams.iter().filter_map(Stream::crossed).collect();
    figures::aggregate_mbps(&crossed).map(figures::published)
}

/// The upload figure: the median of the rounds' rates, the run read up to
/// the first round in which an upload did not cross, as the agent stops
/// there.
fn upload_mbps(up: &Upload) -> Option<f64> {
    let rates: Vec<f64> = up
        .rounds
        .iter()
        .map_while(|round| {
            let crossed: Vec<StreamResult> = round.iter().filter_map(Stream::crossed).collect();
            let every = !round.is_empty() && crossed.len() == round.len();
            figures::round_mbps(&crossed, every)
        })
        .collect();
    figures::upload_mbps(&rates).map(figures::published)
}

/// The profile table the session reads: `apps.json`, with the coverage
/// floor in samples.
fn apps_spec() -> &'static AppsSpec {
    static SPEC: OnceLock<AppsSpec> = OnceLock::new();
    SPEC.get_or_init(|| {
        let mut s = apps::spec().clone();
        s.coverage.min_basis_minutes = spec().coverage.min_basis_samples;
        s
    })
}

/// A basis's figures from its samples, every target pooled: its count, the
/// p95 of its answers and its loss in percent. No hop split: the check has
/// none, so no verdict names a hop.
fn basis(lists: &[Vec<Sample>], keep: fn(&Sample) -> bool) -> BasisFigures {
    let pooled: Vec<Sample> = lists
        .iter()
        .flatten()
        .filter(|s| keep(s))
        .copied()
        .collect();
    let st = Series::stats(&pooled);
    BasisFigures {
        minutes: st.count,
        latency_p95_ms: st.p95,
        loss_pct: st.loss.map(|l| l * 100.0),
        ..BasisFigures::default()
    }
}

/// Every profile in the spec's order, answered by the function the device
/// page's verdicts come from, or withheld with the reason in the check's
/// own words. A profile that is neither, or withheld on a dimension it does
/// not have, is an error naming it: a page must never be short of a
/// profile with nothing to say why.
fn verdicts(
    spec: &AppsSpec,
    lists: &[Vec<Sample>],
    down_mbps: Option<f64>,
    up_mbps: Option<f64>,
) -> Result<Vec<CheckVerdict>, String> {
    let measured = Measured {
        quiet: basis(lists, |s| !s.loaded),
        busy: basis(lists, |s| s.loaded),
        any: basis(lists, |_| true),
        down_mbps,
        up_mbps,
        // The run's own download sets Speed, so it may set a verdict.
        speed_scored: down_mbps.is_some(),
    };
    let answered = apps::verdicts_with(spec, &measured);
    let blank = apps::withheld_with(spec, &measured);
    let min = spec.coverage.min_basis_minutes;
    spec.profiles
        .iter()
        .map(|p| {
            if let Some(v) = answered.iter().find(|v| v.profile == p.id) {
                return Ok(CheckVerdict {
                    profile: v.profile.clone(),
                    name: v.name.clone(),
                    level: Some(v.level),
                    sentence: Some(v.sentence.clone()),
                    metric: v.metric,
                    measured: Some(v.measured),
                    ok: v.ok,
                    fail: v.fail,
                    basis: v.basis,
                    samples: v.minutes,
                    because: Some(apps::because(v)),
                    withheld_text: None,
                });
            }
            let w = blank
                .iter()
                .find(|w| w.profile == p.id)
                .ok_or_else(|| format!("verdicts: {} neither answered nor withheld", p.id))?;
            let d = p
                .dimensions
                .iter()
                .find(|d| d.metric == w.metric && d.basis == w.basis)
                .ok_or_else(|| {
                    format!(
                        "verdicts: {} withheld on a dimension it does not have ({:?}, {:?})",
                        p.id, w.metric, w.basis
                    )
                })?;
            Ok(CheckVerdict {
                profile: w.profile.clone(),
                name: w.name.clone(),
                level: None,
                sentence: None,
                metric: w.metric,
                measured: None,
                ok: d.ok,
                fail: d.fail,
                basis: w.basis,
                samples: w.minutes,
                because: None,
                withheld_text: Some(apps::withheld_text(w, min, BasisUnit::Samples)),
            })
        })
        .collect()
}

/// The reliability line's covered seconds, rounded to a whole minute: up to
/// one minute when some time was covered but under a minute, so a check of
/// 1-59 s never reads "0 min" (the spec's own example is "no dropouts so
/// far · 1 min"); from a minute on, the nearest whole minute, half to even,
/// as every other minute figure in this model already rounds.
fn reliability_minute_s(covered_s: f64) -> f64 {
    if covered_s > 0.0 && covered_s < 60.0 {
        60.0
    } else {
        round_half_even(covered_s / 60.0, 0) * 60.0
    }
}

/// What became of a session's probes, for the headline's floors.
#[derive(Clone, Copy, Debug)]
struct Probes {
    /// Sent (whatever came back) or refused by the browser.
    made: u64,
    /// Answers the rules read: timed, and neither lost nor unclassified.
    answered: usize,
    /// Answers too slow to judge without a baseline ([`timed`]): no round
    /// trip, but proof the target answered.
    unclassified: usize,
}

/// The headline and its case, in the order the cases outrank each other:
/// nothing answered (once ten probes were made, and no transfer crossed
/// either); blocked (ten probes made, none answered, but a transfer
/// crossed: something on the network or in the browser stops the round
/// trip while the speed test still gets through); still measuring (under
/// ten answers the rules read); fine (the index at the blame floor or
/// above); the speed (Speed strictly the lowest pillar; a tie is
/// Responsiveness's, as the tray's `pillar_case` breaks one); otherwise
/// slow, with no hop named. An unclassified answer is an answer for
/// "nothing answered", and not one the measuring floor counts.
///
/// The speed sentence names the direction that pulled Speed down: the
/// upload when its curve scores below the download's (the curves
/// `score::speed_absolute` blends), the download otherwise and on a tie.
/// "Your speed is low: 200 Mbps" on a 200/2 line quotes the fast direction.
fn headline(
    probes: Probes,
    index: Option<i64>,
    responsiveness: Option<f64>,
    speed: Option<f64>,
    down_mbps: Option<f64>,
    up_mbps: Option<f64>,
) -> (Case, String) {
    let w = &words().check;
    let min = spec().coverage.min_basis_samples;
    let Probes {
        made,
        answered,
        unclassified,
    } = probes;
    if answered == 0 && unclassified == 0 && made >= min as u64 {
        return if down_mbps.is_none() && up_mbps.is_none() {
            (Case::Unreachable, w.unreachable.clone())
        } else {
            (Case::Blocked, w.blocked.clone())
        };
    }
    let Some(index) = index.filter(|_| answered >= min) else {
        return (Case::Measuring, w.measuring.clone());
    };
    if index >= words().dominance.blame_below_index {
        return (Case::Healthy, w.healthy.clone());
    }
    let speed_lowest = matches!((speed, responsiveness), (Some(s), Some(r)) if s < r);
    match (down_mbps, up_mbps) {
        (Some(down), Some(up))
            if speed_lowest
                && matches!(
                    (
                        score::interp(&score::SPEED_ABS_UP, up),
                        score::interp(&score::SPEED_ABS_DOWN, down),
                    ),
                    (Some(u), Some(d)) if u < d
                ) =>
        {
            (
                Case::SpeedLowUpload,
                w.speed_low_upload.replace("{up}", &figures::quote(up)),
            )
        }
        (Some(down), _) if speed_lowest => (
            Case::SpeedLow,
            w.speed_low.replace("{down}", &figures::quote(down)),
        ),
        _ => (Case::Degraded, w.degraded.clone()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The session, which every profile table in the spec answers in full.
    fn session(input: &SessionInput) -> Session {
        super::session(input).expect("every profile answered or withheld")
    }

    const A: &str = "cloudflare-1111";
    const B: &str = "cloudflare-1001";
    const C: &str = "google-dns";

    /// `n` samples on one target from `t0`, every half second, each
    /// answered in `rtt` (or lost) and tagged `loaded`.
    fn run(t0: f64, n: usize, rtt: Option<f64>, loaded: bool) -> Vec<Sample> {
        (0..n)
            .map(|i| Sample::new(t0 + i as f64 * 0.5, rtt, loaded))
            .collect()
    }

    fn with(samples: &[(&str, Vec<Sample>)]) -> SessionInput {
        let mut input = SessionInput {
            watched_s: 40.0,
            ..SessionInput::default()
        };
        for (target, list) in samples {
            input
                .samples
                .entry(target.to_string())
                .or_default()
                .extend(list.iter().copied());
        }
        input
    }

    fn stream(bytes: u64, start_s: f64, end_s: f64, ok: bool) -> Stream {
        Stream {
            bytes,
            start_s,
            end_s,
            ok,
        }
    }

    /// Four streams of `bytes` each over `secs`, the first `dead` of them
    /// failed.
    fn download(bytes: u64, secs: f64, dead: usize) -> Download {
        Download {
            streams: (0..4)
                .map(|i| stream(bytes, 20.0, 20.0 + secs, i >= dead))
                .collect(),
        }
    }

    /// One upload round per rate: two 2 MB uploads over the window that
    /// gives it.
    fn upload(rates: &[f64]) -> Upload {
        Upload {
            rounds: rates
                .iter()
                .enumerate()
                .map(|(i, r)| {
                    let t0 = 30.0 + i as f64 * 2.0;
                    let secs = 4_000_000.0 * 8.0 / 1e6 / r;
                    vec![
                        stream(2_000_000, t0, t0 + secs, true),
                        stream(2_000_000, t0, t0 + secs, true),
                    ]
                })
                .collect(),
        }
    }

    /// A clean line: twenty idle samples on each of three targets.
    fn clean() -> SessionInput {
        with(&[
            (A, run(0.0, 20, Some(12.0), false)),
            (B, run(0.1, 20, Some(14.0), false)),
            (C, run(0.2, 20, Some(18.0), false)),
        ])
    }

    fn verdict<'a>(s: &'a Session, profile: &str) -> &'a CheckVerdict {
        s.verdicts
            .iter()
            .find(|v| v.profile == profile)
            .unwrap_or_else(|| panic!("no entry for {profile}: {:?}", s.verdicts))
    }

    // -------------------------------------------------------- check.json

    #[test]
    fn the_values_check_json_shares_with_the_behaviour_spec_are_equal() {
        let check: Value = serde_json::from_str(CHECK_JSON).unwrap();
        let spec: Value =
            serde_json::from_str(include_str!("../../spec/behavior-spec.json")).unwrap();
        let cc = &spec["content_check"];
        for (ours, theirs) in [
            (&check["peak"]["streams_down"], &cc["PEAK_STREAMS"]),
            (&check["peak"]["target_s"], &cc["PEAK_TARGET_S"]),
            (&check["peak"]["floor_bytes"], &cc["CONTENT_STREAM_FLOOR"]),
            (
                &check["peak"]["estimate_down_bytes"],
                &cc["CONTENT_DOWN_STREAM_CAP"],
            ),
            (
                &check["peak"]["estimate_up_bytes"],
                &cc["CONTENT_UP_STREAM_CAP"],
            ),
            (
                &check["coverage"]["min_basis_samples"],
                &spec["load"]["MIN_LOAD_SPLIT_SAMPLES"],
            ),
        ] {
            assert!(ours.is_number() && theirs.is_number(), "{ours} / {theirs}");
            assert_eq!(ours.as_f64(), theirs.as_f64(), "{ours} / {theirs}");
        }
        // The floor the session judges a basis by is the reference's split
        // floor, and the one `load::bufferbloat` applies.
        assert_eq!(
            check["coverage"]["min_basis_samples"].as_u64(),
            Some(crate::load::MIN_LOAD_SPLIT_SAMPLES as u64)
        );
    }

    #[test]
    fn the_plan_is_check_json_with_the_spec_version() {
        let p = plan();
        assert_eq!(p["sampler"]["targets"].as_array().map(Vec::len), Some(4));
        assert_eq!(p["peak"]["target_s"], 10);
        assert_eq!(
            p["spec_version"],
            serde_json::from_str::<Value>(include_str!("../../spec/behavior-spec.json")).unwrap()["spec_version"]
        );
    }

    #[test]
    fn the_checks_headline_borrows_the_apps_own_sentences_word_for_word() {
        let v: Value = serde_json::from_str(include_str!("../../spec/verdict.json")).unwrap();
        assert_eq!(v["check"]["speed_low"], v["sentences"]["speed_low"]);
        assert_eq!(v["check"]["healthy"], v["sentences"]["healthy"]);
    }

    // ---------------------------------------------------------- the sizes

    #[test]
    fn a_peak_stream_holds_the_estimated_rate_for_the_target() {
        // 100 Mbps is 12.5 MB/s: ten seconds over four streams.
        assert_eq!(
            peak_sizes(Direction::Down, 100.0),
            PeakSizes {
                streams: 4,
                rounds: 1,
                stream_bytes: 31_250_000
            }
        );
        // Up: a third of the target per round, over two uploads.
        assert_eq!(
            peak_sizes(Direction::Up, 30.0),
            PeakSizes {
                streams: 2,
                rounds: 3,
                stream_bytes: 6_250_000
            }
        );
    }

    #[test]
    fn a_peak_stream_never_falls_under_the_floor_or_over_the_budget() {
        for dir in [Direction::Down, Direction::Up] {
            assert_eq!(peak_sizes(dir, 0.0).stream_bytes, 500_000);
            assert_eq!(peak_sizes(dir, 0.1).stream_bytes, 500_000);
        }
        // The whole run at most 1 000 MB down and 400 MB up.
        assert_eq!(
            peak_sizes(Direction::Down, 10_000.0).stream_bytes,
            250_000_000
        );
        assert_eq!(peak_sizes(Direction::Up, 10_000.0).stream_bytes, 66_666_666);
        assert_eq!(
            peak_sizes(Direction::Down, f64::MAX).stream_bytes,
            250_000_000
        );
    }

    // ------------------------------------------------------ the failures

    #[test]
    fn a_failure_is_worded_by_its_code_or_by_its_kind() {
        assert_eq!(
            failure_words("down:http-429").as_deref(),
            Some("last check refused by the test server: too many checks from this address")
        );
        assert_eq!(
            failure_words("up:http-418").as_deref(),
            Some("last check refused by the test server"),
            "a status without its own words"
        );
        assert_eq!(
            failure_words("down:other").as_deref(),
            Some("last check failed")
        );
        assert_eq!(failure_words("timeout"), None, "not a failure");
    }

    // ---------------------------------------------------- the round trip

    #[test]
    fn a_clean_line_is_fine_and_says_its_round_trip() {
        let s = session(&clean());
        assert_eq!(s.internet.count, 60);
        assert_eq!(s.internet.loss, Some(0.0));
        assert_eq!(s.internet.p50, Some(14.0));
        assert!(s.idle.is_some());
        assert_eq!(s.loaded, None, "no busy samples");
        assert_eq!(s.headline, "Your connection is fine");
        assert_eq!(s.route_line.as_deref(), Some("Round trip 14 ms"));
        assert_eq!(s.band, "excellent");
        assert_eq!(s.dropouts, 0);
    }

    #[test]
    fn a_refusal_is_never_loss() {
        let mut input = clean();
        input.refused.insert(A.into(), 40);
        input.refused.insert("cloudflare-trace".into(), 40);
        let s = session(&input);
        assert_eq!(s.internet.count, 60);
        assert_eq!(s.internet.loss, Some(0.0));
        assert_eq!(s.headline, "Your connection is fine");
    }

    #[test]
    fn a_target_refused_entirely_leaves_the_internet_leg_to_the_rest() {
        let mut input = with(&[
            (B, run(0.1, 20, Some(14.0), false)),
            (C, run(0.2, 20, Some(18.0), false)),
        ]);
        input.refused.insert(A.into(), 20);
        let s = session(&input);
        assert_eq!(s.internet.count, 40);
        assert_eq!(s.internet.loss, Some(0.0));
        assert!(s.internet.p50.is_some());
        assert!(s.index.is_some());
    }

    #[test]
    fn with_no_speed_the_index_is_the_responsiveness_rounded() {
        let s = session(&clean());
        assert_eq!(s.speed, None);
        let r = s.responsiveness.expect("a responsiveness");
        assert_eq!(s.index, Some(crate::round::round_to_int(r)));
        assert_eq!(s.case, Case::Healthy);
        assert_eq!(
            s.lag_ms,
            crate::score::measured_lag(&s.internet),
            "the agent's own Lag over the internet leg, as it shows it"
        );
    }

    #[test]
    fn an_all_lost_leg_shows_no_lag_and_its_anchor_only_scores() {
        // The 1500 ms anchor sets Responsiveness to zero and is never a
        // latency anyone is shown (spec 1.2.1).
        let s = session(&with(&[(A, run(0.0, 12, None, false))]));
        assert_eq!(s.internet.p50, None);
        assert_eq!(s.lag_ms, None);
        assert_eq!(s.responsiveness, Some(0.0));
    }

    #[test]
    fn nothing_sampled_is_no_score_not_a_poor_one() {
        let s = session(&SessionInput::default());
        assert_eq!(s.internet.count, 0);
        assert_eq!((s.lag_ms, s.responsiveness, s.index), (None, None, None));
        assert_eq!(s.band, "unknown");
        assert_eq!(s.headline, "Checking your connection");
        assert_eq!(s.case, Case::Measuring);
        assert_eq!(s.route_line, None);
        assert_eq!(s.reliability_words, None, "nothing watched, nothing said");
        // A speed test that crossed is still no index without a round trip:
        // ten or more probes made and none answered is its own case,
        // blocked, once a transfer proves the browser could still reach the
        // network.
        let mut input = SessionInput {
            down: Some(download(25_000_000, 2.0, 0)),
            ..SessionInput::default()
        };
        input.refused.insert(A.into(), 30);
        let s = session(&input);
        assert_eq!(s.down_mbps, Some(400.0));
        assert_eq!(s.index, None);
        assert_eq!(s.case, Case::Blocked);
        assert_eq!(
            s.headline, "Round-trip test blocked",
            "refused probes and a working download: blocked, not measuring"
        );
        assert_eq!(s.reliability_words, None, "a refusal watches nothing");
    }

    // ---------------------------------------------- answers that are not

    #[test]
    fn an_idle_answer_a_retransmit_late_is_lost_and_a_loaded_one_is_delay() {
        let mut idle = run(0.0, 20, Some(20.0), false);
        idle.push(Sample::new(10.5, Some(1220.0), false));
        let mut input = with(&[(A, idle)]);
        input
            .samples
            .get_mut(A)
            .unwrap()
            .push(Sample::new(11.0, Some(1220.0), true));
        let s = session(&input);
        assert_eq!(s.internet.count, 22);
        // The idle one is lost; the loaded one is the queue, still timed.
        assert_eq!(s.internet.loss, Some(1.0 / 22.0));
        assert_eq!(s.internet.max, Some(1220.0));
        // Just under the margin stands.
        let mut idle = run(0.0, 20, Some(20.0), false);
        idle.push(Sample::new(10.5, Some(919.0), false));
        let s = session(&with(&[(A, idle)]));
        assert_eq!(s.internet.loss, Some(0.0));
        // At the margin exactly is a retransmit, as the agent's TCP counts one.
        let mut idle = run(0.0, 20, Some(20.0), false);
        idle.push(Sample::new(10.5, Some(920.0), false));
        let s = session(&with(&[(A, idle)]));
        assert_eq!(s.internet.loss, Some(1.0 / 21.0));
    }

    #[test]
    fn the_retransmit_rule_waits_for_a_baseline() {
        // Nine idle answers, the slow one among them, are no baseline: it
        // cannot be judged, so it is neither latency nor loss, as the
        // agent's TCP instrument records an unknown handshake.
        let mut idle = run(0.0, 8, Some(20.0), false);
        idle.push(Sample::new(4.0, Some(1500.0), false));
        let s = session(&with(&[(A, idle)]));
        assert_eq!(s.internet.count, 8);
        assert_eq!(s.internet.loss, Some(0.0));
        assert_eq!(s.internet.max, Some(20.0));
        // Under the margin an answer is a reply with or without a baseline;
        // a loaded one is never judged by the margin.
        let mut list = run(0.0, 8, Some(20.0), false);
        list.push(Sample::new(4.0, Some(899.0), false));
        list.push(Sample::new(4.5, Some(1500.0), true));
        let s = session(&with(&[(A, list)]));
        assert_eq!(s.internet.count, 10);
        assert_eq!(s.internet.max, Some(1500.0));
    }

    #[test]
    fn an_unclassified_answer_is_an_answer_but_not_a_reading() {
        // Ten probes made: nine lost and one slow answer with no baseline.
        // Something answered, so not "Nothing answered"; but nothing the
        // rules can read, so still measuring, with no score.
        let mut list = run(0.0, 9, None, false);
        list.push(Sample::new(4.5, Some(1500.0), false));
        let s = session(&with(&[(A, list)]));
        assert_eq!(s.case, Case::Measuring);
        assert_eq!(s.internet.count, 9);
        assert_eq!(s.internet.loss, Some(1.0));
        assert_eq!((s.index, s.lag_ms), (None, None));
    }

    #[test]
    fn ten_idle_answers_are_a_baseline() {
        // Nine at 20 ms and the slow one make ten: the rule judges it, and
        // it is the retransmit it looks like.
        let mut idle = run(0.0, 9, Some(20.0), false);
        idle.push(Sample::new(4.5, Some(1500.0), false));
        let s = session(&with(&[(A, idle)]));
        assert_eq!(s.internet.count, 10);
        assert_eq!(s.internet.loss, Some(0.1));
        assert_eq!(s.internet.max, Some(20.0));
    }

    #[test]
    fn an_answer_past_the_lost_after_bound_is_lost_loaded_or_not() {
        // interval 0.5 s × 2.5 + 1 s: 2250 ms.
        let mut loaded = run(0.0, 10, Some(300.0), true);
        loaded.push(Sample::new(5.0, Some(2251.0), true));
        loaded.push(Sample::new(5.5, Some(2250.0), true));
        let s = session(&with(&[(A, loaded)]));
        assert_eq!(s.internet.loss, Some(1.0 / 12.0));
        assert_eq!(s.internet.max, Some(2250.0));
    }

    // ------------------------------------------------------- the loaded

    #[test]
    fn a_busy_line_shows_its_bufferbloat() {
        let input = with(&[
            (A, run(0.0, 20, Some(12.0), false)),
            (A, run(10.0, 20, Some(112.0), true)),
        ]);
        let s = session(&input);
        assert_eq!(s.idle.as_ref().and_then(|i| i.p50), Some(12.0));
        assert_eq!(s.loaded.as_ref().and_then(|l| l.p50), Some(112.0));
        assert_eq!(s.bufferbloat_ms, Some(100.0));
    }

    #[test]
    fn a_loaded_median_under_the_idle_one_is_never_negative_bufferbloat() {
        // Noise: the loaded half a hair faster. No queue, never a gain.
        let input = with(&[
            (A, run(0.0, 20, Some(12.0), false)),
            (A, run(10.0, 20, Some(11.9), true)),
        ]);
        assert_eq!(session(&input).bufferbloat_ms, Some(0.0));
        // Much faster under load: the split is not one, withheld.
        let input = with(&[
            (A, run(0.0, 20, Some(40.0), false)),
            (A, run(10.0, 20, Some(10.0), true)),
        ]);
        assert_eq!(session(&input).bufferbloat_ms, None);
    }

    #[test]
    fn a_half_under_ten_samples_is_not_shown() {
        let input = with(&[
            (A, run(0.0, 20, Some(12.0), false)),
            (A, run(10.0, 9, Some(112.0), true)),
        ]);
        let s = session(&input);
        assert_eq!(s.loaded, None);
        assert_eq!(s.bufferbloat_ms, None);
    }

    // ---------------------------------------------------------- the speed

    #[test]
    fn any_stream_that_crossed_gives_the_download_and_none_gives_none() {
        let speed = |dead: usize| {
            let input = SessionInput {
                down: Some(download(25_000_000, 2.0, dead)),
                ..clean()
            };
            session(&input).down_mbps
        };
        // Four streams of 25 MB over 2 s: all bytes over the window.
        assert_eq!(speed(0), Some(400.0));
        // A dead stream does not void it, as in the agent (three, then two).
        assert_eq!(speed(1), Some(300.0));
        assert_eq!(speed(2), Some(200.0));
        assert_eq!(speed(4), None);
        // A stream that answered with nothing did not cross.
        let mut empty = download(25_000_000, 2.0, 0);
        for s in &mut empty.streams {
            s.bytes = 0;
        }
        let input = SessionInput {
            down: Some(empty),
            ..clean()
        };
        assert_eq!(session(&input).down_mbps, None);
    }

    #[test]
    fn three_upload_rounds_make_the_figure_and_two_do_not() {
        let up = |rates: &[f64]| {
            let input = SessionInput {
                up: Some(upload(rates)),
                ..clean()
            };
            session(&input).up_mbps
        };
        assert_eq!(up(&[100.0, 2.0, 150.0]), Some(100.0));
        assert_eq!(up(&[100.0, 150.0]), None);
        // A round with a failed upload stops the run: what came after it
        // is not read, and two rounds before it are not a median.
        let mut rounds = upload(&[100.0, 150.0, 120.0, 130.0]);
        rounds.rounds[2][1].ok = false;
        let input = SessionInput {
            up: Some(rounds),
            ..clean()
        };
        assert_eq!(session(&input).up_mbps, None);
    }

    #[test]
    fn the_speed_is_the_absolute_curve_over_both_directions() {
        let input = SessionInput {
            down: Some(download(25_000_000, 2.0, 0)),
            up: Some(upload(&[40.0, 40.0, 40.0])),
            ..clean()
        };
        let s = session(&input);
        assert_eq!(s.down_mbps, Some(400.0));
        assert_eq!(s.up_mbps, Some(40.0));
        assert_eq!(
            s.speed,
            crate::score::speed_absolute(Some(400.0), Some(40.0))
        );
        assert_eq!(
            s.index,
            crate::score::index(s.responsiveness, None, s.speed),
            "Reliability withheld"
        );
        assert_eq!(s.band, crate::score::band(s.index.map(|i| i as f64)));
    }

    #[test]
    fn a_slow_download_says_the_speed_is_low() {
        // 3.2 Mbps on a fast round trip: Speed is the lowest pillar.
        let input = SessionInput {
            down: Some(download(200_000, 2.0, 0)),
            ..clean()
        };
        let s = session(&input);
        assert_eq!(s.down_mbps, Some(3.2));
        assert!(s.index.is_some_and(|i| i < 80));
        assert_eq!(s.case, Case::SpeedLow);
        assert_eq!(s.headline, "Your speed is low: 3.2 Mbps");
        // The same sentence the tray says a whole figure in.
        let input = SessionInput {
            down: Some(download(1_500_000, 2.0, 0)),
            ..clean()
        };
        let s = session(&input);
        assert_eq!(s.down_mbps, Some(24.0));
        assert_eq!(s.headline, "Your speed is low: 24 Mbps");
    }

    /// The headline of a check whose Speed is the lowest pillar, with the
    /// round trip of `clean()`, a download of `down` Mbps and an upload of
    /// `up` Mbps.
    fn speed_headline(down: f64, up: f64) -> Session {
        let per_stream = (down * 1e6 / 8.0 * 2.0 / 4.0) as u64;
        let s = session(&SessionInput {
            down: Some(download(per_stream, 2.0, 0)),
            up: Some(upload(&[up; 3])),
            ..clean()
        });
        assert_eq!((s.down_mbps, s.up_mbps), (Some(down), Some(up)));
        assert!(s.speed < s.responsiveness, "Speed is the lowest pillar");
        assert!(s.index.is_some_and(|i| i < 80), "{:?}", s.index);
        s
    }

    #[test]
    fn a_line_slow_only_upstream_names_its_upload() {
        // 200 down scores 90 on its curve, 2 up scores 30: the upload is
        // what pulled Speed down, so "Your speed is low: 200 Mbps" would
        // be a sentence wrong in direction.
        let s = speed_headline(200.0, 2.0);
        assert_eq!(s.case, Case::SpeedLowUpload);
        assert_eq!(s.headline, "Your upload is low: 2.0 Mbps");
    }

    #[test]
    fn a_line_slow_downstream_names_its_download() {
        let s = speed_headline(5.0, 50.0);
        assert_eq!(s.case, Case::SpeedLow);
        assert_eq!(s.headline, "Your speed is low: 5.0 Mbps");
    }

    #[test]
    fn equal_curve_scores_name_the_download() {
        // 25 down and 5 up both score 55 on their curves.
        let s = speed_headline(25.0, 5.0);
        assert_eq!(s.case, Case::SpeedLow);
        assert_eq!(s.headline, "Your speed is low: 25 Mbps");
    }

    #[test]
    fn a_failed_check_is_worded() {
        let input = SessionInput {
            failure: Some("down:http-429".into()),
            ..clean()
        };
        assert_eq!(
            session(&input).failure_words.as_deref(),
            Some("last check refused by the test server: too many checks from this address")
        );
        assert_eq!(session(&clean()).failure_words, None);
    }

    // -------------------------------------------------------- the verdicts

    #[test]
    fn nine_busy_samples_withhold_calls_and_gaming_and_ten_decide_them() {
        let busy = |n: usize| {
            let input = with(&[
                (A, run(0.0, 20, Some(12.0), false)),
                (A, run(10.0, n, Some(30.0), true)),
            ]);
            session(&input)
        };
        let s = busy(9);
        for p in ["video-calls", "competitive-gaming"] {
            let v = verdict(&s, p);
            assert_eq!(v.level, None, "{p}");
            assert_eq!(v.samples, 9);
            assert_eq!(
                v.withheld_text.as_deref(),
                Some("only 9 busy samples in this check, 10 needed")
            );
            assert_eq!(v.because, None);
            assert_eq!(v.sentence, None, "{p}: withheld, no level to word");
        }
        let s = busy(10);
        for p in ["video-calls", "competitive-gaming"] {
            let v = verdict(&s, p);
            assert_eq!(v.level, Some(Level::Good), "{p}");
            assert_eq!(v.samples, 10);
            assert!(v.because.is_some() && v.withheld_text.is_none());
            assert!(v.sentence.is_some(), "{p}: a level without its sentence");
        }
    }

    #[test]
    fn a_verdicts_sentence_is_the_profiles_own_for_its_level_or_none_when_withheld() {
        // Good, from a clean line: the dashboards' own words for it.
        let s = session(&clean());
        assert_eq!(
            verdict(&s, "web-browsing").sentence.as_deref(),
            Some("Pages should open quickly")
        );
        // Withheld: no level, so no sentence either.
        assert_eq!(verdict(&s, "video-calls").sentence, None);

        // Bad: 5 % loss is past the 3 % where a call fails.
        let mut busy = run(10.0, 18, Some(50.0), true);
        busy.push(Sample::new(19.0, Some(80.0), true));
        busy.push(Sample::new(19.5, None, true));
        let input = with(&[(A, run(0.0, 20, Some(12.0), false)), (A, busy)]);
        let s = session(&input);
        let calls = verdict(&s, "video-calls");
        assert_eq!(calls.level, Some(Level::Bad));
        assert_eq!(calls.sentence.as_deref(), Some("Video calls will not hold"));

        // At-risk: 2 % loss sits strictly between the 0.5 % and 3 % anchors
        // (headroom 0.40), while the busy latency (100 ms) still scores
        // 0.88 — loss is the worse dimension and decides the level.
        let mut busy = run(10.0, 49, Some(100.0), true);
        busy.push(Sample::new(34.5, None, true));
        let input = with(&[(A, run(0.0, 20, Some(12.0), false)), (A, busy)]);
        let s = session(&input);
        let calls = verdict(&s, "video-calls");
        assert_eq!(calls.metric, Metric::LossPct);
        assert_eq!(calls.level, Some(Level::AtRisk));
        assert_eq!(calls.sentence.as_deref(), Some("Video calls will wobble"));

        // Every verdict the model answers carries the profile's own
        // sentence for its level, word for word; every withheld one has
        // none, over a session that reaches several profiles and levels.
        let spec = crate::apps::spec();
        for v in &s.verdicts {
            let p = spec.profiles.iter().find(|p| p.id == v.profile).unwrap();
            match v.level {
                Some(level) => assert_eq!(
                    v.sentence.as_deref(),
                    Some(p.sentences.get(level)),
                    "{}",
                    v.profile
                ),
                None => assert_eq!(v.sentence, None, "{}", v.profile),
            }
        }
    }

    #[test]
    fn a_profile_neither_answered_nor_withheld_is_an_error_not_a_gap() {
        // A profile with no dimensions can be neither: it used to vanish
        // from the list through `?`, leaving the page one short.
        let mut spec = apps_spec().clone();
        let id = spec.profiles[0].id.clone();
        spec.profiles[0].dimensions.clear();
        let lists: Vec<Vec<Sample>> = clean().samples.into_values().collect();
        let err = verdicts(&spec, &lists, None, None).unwrap_err();
        assert!(err.contains(&id), "{err}");
        assert!(verdicts(apps_spec(), &lists, None, None).is_ok());
    }

    #[test]
    fn every_profile_has_one_entry_in_the_specs_order() {
        let s = session(&clean());
        let ids: Vec<&str> = s.verdicts.iter().map(|v| v.profile.as_str()).collect();
        let want: Vec<&str> = crate::apps::spec()
            .profiles
            .iter()
            .map(|p| p.id.as_str())
            .collect();
        assert_eq!(ids, want);
        for v in &s.verdicts {
            assert!(
                v.because.is_some() != v.withheld_text.is_some(),
                "{}: one sentence, never both or neither",
                v.profile
            );
            assert_eq!(v.level.is_some(), v.because.is_some());
        }
        let browsing = verdict(&s, "web-browsing");
        assert_eq!(browsing.level, Some(Level::Good));
        assert_eq!(
            browsing.because.as_deref(),
            Some("0.00% packet loss, within the 1.00% this needs")
        );
        assert_eq!(
            verdict(&s, "video-calls").withheld_text.as_deref(),
            Some("no busy samples in this check yet")
        );
        assert_eq!(
            verdict(&s, "video-streaming").withheld_text.as_deref(),
            Some("no download figure from this check yet")
        );
    }

    #[test]
    fn a_profile_reads_the_p95_and_the_loss_of_its_basis() {
        // Twenty busy samples: eighteen at 50 ms, one at 80, one lost.
        let mut busy = run(10.0, 18, Some(50.0), true);
        busy.push(Sample::new(19.0, Some(80.0), true));
        busy.push(Sample::new(19.5, None, true));
        let input = SessionInput {
            down: Some(download(25_000_000, 2.0, 0)),
            ..with(&[(A, run(0.0, 20, Some(12.0), false)), (A, busy)])
        };
        let s = session(&input);
        let calls = verdict(&s, "video-calls");
        // Loss decides: 5 % is past the 3 % where a call fails.
        assert_eq!(calls.metric, Metric::LossPct);
        assert_eq!(calls.measured, Some(5.0));
        assert_eq!(calls.level, Some(Level::Bad));
        assert_eq!(calls.basis, Basis::Busy);
        assert_eq!(calls.samples, 20);
        let streaming = verdict(&s, "video-streaming");
        assert!(streaming.level.is_some(), "the peak download decides it");
    }

    #[test]
    fn a_busy_basis_where_nothing_came_back_has_no_delay_to_judge() {
        let input = with(&[
            (A, run(0.0, 20, Some(12.0), false)),
            (A, run(10.0, 12, None, true)),
        ]);
        let s = session(&input);
        let gaming = verdict(&s, "competitive-gaming");
        assert_eq!(gaming.level, None);
        assert_eq!(
            gaming.withheld_text.as_deref(),
            Some(
                "nothing came back on the busy samples in this check, so there is no delay to judge"
            )
        );
    }

    // ------------------------------------------------------- the headline

    #[test]
    fn every_probe_lost_is_unreachable_once_there_are_ten() {
        let s = session(&with(&[(A, run(0.0, 9, None, false))]));
        assert_eq!(s.headline, "Checking your connection", "nine is too few");
        let s = session(&with(&[(A, run(0.0, 12, None, false))]));
        assert_eq!(s.headline, "Can't reach the internet");
        assert_eq!(s.case, Case::Unreachable);
        assert_eq!(s.headline_detail, None, "only blocked keeps a detail");
        assert_eq!((s.index, s.band), (None, "unknown"), "no score");
        assert_eq!(s.route_line, None);
        // Every probe refused: unreachable, and nothing was watched, so no
        // "no dropouts so far" beside it.
        let mut input = SessionInput::default();
        input.refused.insert(A.into(), 12);
        let s = session(&input);
        assert_eq!(s.case, Case::Unreachable);
        assert_eq!(s.reliability_words, None);
        // Refusals count as probes made: lost and refused, nothing answered.
        let mut input = with(&[(A, run(0.0, 5, None, false))]);
        input.refused.insert(B.into(), 5);
        assert_eq!(session(&input).headline, "Can't reach the internet");
        // A speed test that crossed while every probe was lost: blocked,
        // not the measuring floor nor unreachable.
        let input = SessionInput {
            down: Some(download(25_000_000, 2.0, 0)),
            ..with(&[(A, run(0.0, 12, None, false))])
        };
        let s = session(&input);
        assert_eq!(s.case, Case::Blocked);
        assert_eq!(s.headline, "Round-trip test blocked");
    }

    #[test]
    fn ten_probes_none_answered_but_a_transfer_crossed_is_blocked() {
        // Refused-only: the browser never sent a probe, but the speed test
        // still ran and crossed.
        let mut input = SessionInput {
            down: Some(download(25_000_000, 2.0, 0)),
            ..SessionInput::default()
        };
        input.refused.insert(A.into(), 12);
        let s = session(&input);
        assert_eq!(s.case, Case::Blocked);
        assert_eq!(s.headline, "Round-trip test blocked");
        // The one explanation it keeps, for the page's (i).
        assert_eq!(
            s.headline_detail.as_deref(),
            Some(
                "Something on this network or in this browser stops it. Speed was still measured."
            )
        );
        assert_eq!((s.index, s.band), (None, "unknown"), "no score");

        // Lost-only: every probe was sent and none came back; the upload
        // crossed instead of the download.
        let input = SessionInput {
            up: Some(upload(&[40.0, 42.0, 41.0])),
            ..with(&[(A, run(0.0, 12, None, false))])
        };
        let s = session(&input);
        assert_eq!(s.case, Case::Blocked);
        assert_eq!(s.up_mbps, Some(41.0));
        assert_eq!((s.index, s.band), (None, "unknown"));

        // Nine refused is under the floor: still measuring, even with a
        // transfer that crossed.
        let mut input = SessionInput {
            down: Some(download(25_000_000, 2.0, 0)),
            ..SessionInput::default()
        };
        input.refused.insert(A.into(), 9);
        let s = session(&input);
        assert_eq!(s.case, Case::Measuring);
        assert_eq!(s.headline, "Checking your connection");

        // Refused-only with no transfer figure at all: unreachable, not
        // blocked.
        let mut input = SessionInput::default();
        input.refused.insert(A.into(), 12);
        let s = session(&input);
        assert_eq!(s.case, Case::Unreachable);
    }

    #[test]
    fn under_ten_answers_the_check_is_still_measuring() {
        let s = session(&with(&[(A, run(0.0, 9, Some(12.0), false))]));
        assert_eq!(s.headline, "Checking your connection");
        assert_eq!(s.case, Case::Measuring);
        // No score under the floor: never 99 "excellent" beside "Checking".
        assert_eq!((s.index, s.band), (None, "unknown"));
        assert!(s.responsiveness.is_some(), "the pillar is still shown");
        let s = session(&with(&[(A, run(0.0, 10, Some(12.0), false))]));
        assert_eq!(s.headline, "Your connection is fine");
        assert_eq!(s.case, Case::Healthy);
        assert_eq!(s.index, Some(99));
    }

    /// Twenty probes made, all answered and read.
    const TWENTY: Probes = Probes {
        made: 20,
        answered: 20,
        unclassified: 0,
    };

    #[test]
    fn an_index_of_exactly_the_blame_floor_is_fine() {
        assert_eq!(words().dominance.blame_below_index, 80);
        let case = |index| {
            headline(
                TWENTY,
                Some(index),
                Some(90.0),
                Some(60.0),
                Some(25.0),
                None,
            )
            .0
        };
        assert_eq!(case(80), Case::Healthy);
        assert_eq!(case(79), Case::SpeedLow);
    }

    #[test]
    fn a_speed_and_responsiveness_tie_is_degraded_not_the_speed() {
        // The tie is Responsiveness's, as the tray's `pillar_case` breaks
        // one, and no hop is named; a hair lower and Speed is the reason.
        let case = |speed| headline(TWENTY, Some(60), Some(60.0), Some(speed), Some(25.0), None).0;
        assert_eq!(case(60.0), Case::Degraded);
        assert_eq!(case(59.9), Case::SpeedLow);
    }

    #[test]
    fn exactly_ten_probes_made_decide_unreachable_and_blocked() {
        let lost = |n| with(&[(A, run(0.0, n, None, false))]);
        assert_eq!(session(&lost(10)).case, Case::Unreachable);
        assert_eq!(session(&lost(9)).case, Case::Measuring);
        let crossed = |n| SessionInput {
            down: Some(download(25_000_000, 2.0, 0)),
            ..lost(n)
        };
        assert_eq!(session(&crossed(10)).case, Case::Blocked);
        assert_eq!(session(&crossed(9)).case, Case::Measuring);
        // Five lost and five refused are ten made.
        let mut input = crossed(5);
        input.refused.insert(B.into(), 5);
        assert_eq!(session(&input).case, Case::Blocked);
    }

    #[test]
    fn a_detail_is_keyed_by_a_case_the_session_names() {
        let all = [
            Case::Measuring,
            Case::Unreachable,
            Case::Blocked,
            Case::Healthy,
            Case::SpeedLow,
            Case::SpeedLowUpload,
            Case::Degraded,
        ];
        for case in all {
            assert_eq!(
                serde_json::to_value(case).expect("serialises"),
                Value::String(case.as_str().into()),
            );
        }
        for key in check_words().details.keys() {
            assert!(
                all.iter().any(|c| c.as_str() == key),
                "a detail in verdict.json's check block names {key}, which is no case"
            );
        }
    }

    #[test]
    fn a_slow_round_trip_is_degraded_without_naming_a_hop() {
        let s = session(&with(&[(A, run(0.0, 20, Some(400.0), false))]));
        assert!(s.index.is_some_and(|i| i < 80));
        assert_eq!(s.case, Case::Degraded);
        assert_eq!(s.headline, "Your connection is slow");
        assert_eq!(s.headline_detail, None);
        assert_eq!(s.route_line.as_deref(), Some("Round trip 400 ms"));
    }

    #[test]
    fn a_round_trip_under_ten_ms_is_said_to_a_tenth() {
        let s = session(&with(&[(A, run(0.0, 20, Some(8.44), false))]));
        assert_eq!(s.route_line.as_deref(), Some("Round trip 8.4 ms"));
    }

    // ------------------------------------------------------- the dropouts

    #[test]
    fn a_dropout_is_two_lost_over_a_second_and_a_half_as_the_app_counts_one() {
        // Lost from 10.0 to 11.0, answered at 11.5: 1.5 s, three lost, in
        // forty seconds of samples.
        let mut list = run(0.0, 80, Some(12.0), false);
        for s in &mut list[20..23] {
            s.rtt = None;
        }
        let s = session(&with(&[(A, list)]));
        assert_eq!(s.dropouts, 1);
        assert_eq!(s.reliability_words.as_deref(), Some("1 dropout · 1 min"));
        // Lost at 10.0 and 10.5, answered at 11.0: 1 s is noise.
        let mut list = run(0.0, 40, Some(12.0), false);
        for s in &mut list[20..22] {
            s.rtt = None;
        }
        assert_eq!(session(&with(&[(A, list)])).dropouts, 0);
        // One lost probe is never an event.
        let mut list = run(0.0, 40, Some(12.0), false);
        list[20].rtt = None;
        assert_eq!(session(&with(&[(A, list)])).dropouts, 0);
    }

    #[test]
    fn a_run_ends_when_any_target_answers() {
        // Target A loses 10.0..12.0 while B answers at 11.1: two short runs.
        let mut a = run(0.0, 40, Some(12.0), false);
        for s in &mut a[20..25] {
            s.rtt = None;
        }
        let b = vec![Sample::new(11.1, Some(14.0), false)];
        let s = session(&with(&[(A, a), (B, b)]));
        assert_eq!(s.dropouts, 0);
    }

    #[test]
    fn an_outage_is_one_dropout() {
        let mut list = run(0.0, 60, Some(12.0), false);
        for s in &mut list[20..40] {
            s.rtt = None;
        }
        let s = session(&with(&[(A, list)]));
        assert_eq!(s.dropouts, 1);
    }

    #[test]
    fn a_seam_is_not_watched_and_does_not_join_two_runs() {
        // Lost at 10.0, then nothing for 60 s (a frozen page), lost at
        // 70.0, answered at 70.5: neither side alone is a dropout, and the
        // sixty seconds are not watched.
        let mut list = run(0.0, 21, Some(12.0), false);
        list[20].rtt = None;
        list.push(Sample::new(70.0, None, false));
        list.extend(run(70.5, 60, Some(12.0), false));
        let mut input = with(&[(A, list)]);
        input.watched_s = 120.0;
        let s = session(&input);
        assert_eq!(s.dropouts, 0);
        assert_eq!(
            s.reliability_words.as_deref(),
            Some("no dropouts so far · 1 min"),
            "100.5 s of samples less the 60 s seam is 40.5 s: a minute, not two"
        );
        // A run that already reached the threshold before the seam counts.
        let mut list = run(0.0, 20, Some(12.0), false);
        list.extend(run(10.0, 4, None, false));
        list.extend(run(31.5, 20, Some(12.0), false));
        assert_eq!(session(&with(&[(A, list)])).dropouts, 1);
    }

    #[test]
    fn a_run_still_open_when_the_check_ends_counts_once_it_reached_the_threshold() {
        let mut list = run(0.0, 20, Some(12.0), false);
        list.extend(run(10.0, 4, None, false));
        assert_eq!(session(&with(&[(A, list)])).dropouts, 1);
        let mut list = run(0.0, 20, Some(12.0), false);
        list.extend(run(10.0, 3, None, false));
        assert_eq!(session(&with(&[(A, list)])).dropouts, 0, "1 s is noise");
    }

    #[test]
    fn what_the_check_watched_is_said_in_the_apps_first_hour_words() {
        let words = |samples: usize, watched_s: f64| {
            let mut input = with(&[(A, run(0.0, samples, Some(12.0), false))]);
            input.watched_s = watched_s;
            session(&input).reliability_words
        };
        // Forty seconds of samples: to the nearest minute, so a minute.
        assert_eq!(
            words(80, 45.0).as_deref(),
            Some("no dropouts so far · 1 min")
        );
        // 150 s is two and a half minutes: half to even.
        assert_eq!(
            words(300, 150.0).as_deref(),
            Some("no dropouts so far · 2 min")
        );
        // Never more than the page watched.
        assert_eq!(
            words(300, 40.0).as_deref(),
            Some("no dropouts so far · 1 min")
        );
    }

    #[test]
    fn what_the_check_watched_is_what_its_samples_cover() {
        // A 90 s session whose samples are its last forty seconds: one
        // minute was watched, not the page's one and a half.
        let mut input = with(&[(A, run(50.0, 80, Some(12.0), false))]);
        input.watched_s = 90.0;
        assert_eq!(
            session(&input).reliability_words.as_deref(),
            Some("no dropouts so far · 1 min")
        );
        // With nothing sampled there is no line at all.
        let mut input = SessionInput {
            watched_s: 90.0,
            ..SessionInput::default()
        };
        assert_eq!(session(&input).reliability_words, None);
        input.refused.insert(A.into(), 180);
        assert_eq!(session(&input).reliability_words, None);
    }

    #[test]
    fn a_short_checks_covered_time_rounds_up_to_a_minute_not_down_to_zero() {
        // The spec's own example: a short check reads "1 min", never
        // "0 min" — above zero and under a minute rounds up; a minute on,
        // the nearest whole minute, half to even, as every other minute
        // figure in this model already rounds.
        let words = |seconds: f64| score::watched_words(reliability_minute_s(seconds), 86400.0, 0);
        assert_eq!(words(1.0).as_deref(), Some("no dropouts so far · 1 min"));
        // The motivating case: a half-minute check used to read "0 min"
        // (0.5 min half to even is 0, the even neighbour).
        assert_eq!(words(30.0).as_deref(), Some("no dropouts so far · 1 min"));
        assert_eq!(words(59.0).as_deref(), Some("no dropouts so far · 1 min"));
        assert_eq!(words(60.0).as_deref(), Some("no dropouts so far · 1 min"));
        // From a minute on, unchanged: half to even.
        assert_eq!(words(90.0).as_deref(), Some("no dropouts so far · 2 min"));
        assert_eq!(words(150.0).as_deref(), Some("no dropouts so far · 2 min"));
        // Exactly zero is deliberately excluded from the round-up ("above
        // zero"); `session` never calls this function with it, because it
        // reads capped-to-nothing coverage (samples present, `watched_s`
        // at or under zero) as nothing watched before reaching here — see
        // `a_watched_time_capped_to_nothing_is_nothing_watched_not_zero_minutes`.
        // Pinned on the pure rule anyway, since a value of exactly zero
        // would otherwise be the one place "above zero" bites.
        assert_eq!(reliability_minute_s(0.0), 0.0);
    }

    #[test]
    fn a_short_check_reads_one_minute_end_to_end() {
        // One sample pair, half a second apart: 1 s covered, never "0 min".
        let s = session(&with(&[(A, run(0.0, 2, Some(12.0), false))]));
        assert_eq!(
            s.reliability_words.as_deref(),
            Some("no dropouts so far · 1 min")
        );
        // Nothing sampled at all is still null, not "0 min".
        assert_eq!(session(&SessionInput::default()).reliability_words, None);
    }

    #[test]
    fn a_watched_time_capped_to_nothing_is_nothing_watched_not_zero_minutes() {
        // Real samples (1 s covered), but the page says it has watched
        // nothing: capped to zero, this is nothing watched, the same as no
        // samples at all, never "no dropouts so far · 0 min".
        let mut input = with(&[(A, run(0.0, 2, Some(12.0), false))]);
        input.watched_s = 0.0;
        assert_eq!(session(&input).reliability_words, None);
    }
}
