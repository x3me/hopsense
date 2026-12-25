//! Per-app verdicts: "will my video call hold" answered directly, beside the
//! index rather than instead of it.
//!
//! Not a port of the reference implementation — the reference has no such
//! thing. The reasoning, the profile set and the provenance of every anchor
//! are in the decision record; the anchors themselves and their one-line
//! sources are in `spec/apps.json`, which this module reads rather than
//! copies, so the Rust core cannot drift from the file the sink is asserted
//! against.
//!
//! The model's honesty rules are the ones already in force here:
//!
//! * A profile whose declared dimensions are not all measured yields **no
//!   verdict**. Not a verdict from the dimensions that happen to be present,
//!   and not a renormalised weighting: that is the invented number the model
//!   refuses everywhere else.
//! * Minutes in a confirmed outage feed nothing, by the same rule that
//!   withholds the index there ([`crate::score::scored_now`]).
//! * A profile's verdict is its **worst** dimension, never a weighted mean,
//!   so an ample dimension can never pay for a failing one.
//! * Loss is averaged over every measured minute including the ones in which
//!   everything was lost; latency is averaged only over the minutes that had
//!   a latency. Loss is therefore never flattered by a minute with no reply
//!   in it, and latency is never invented for one.

use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

use crate::round::round_half_even;

/// The hand-written profile table. Not `behavior-spec.json`: that one is
/// generated from the reference implementation, and what an application
/// needs from a network is a product decision, not a measured constant.
pub const SPEC_JSON: &str = include_str!("../../spec/apps.json");

// ---------------------------------------------------------------- the spec

/// Which measured figure a dimension reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Metric {
    LatencyP95Ms,
    LossPct,
    DownMbps,
    UpMbps,
}

impl Metric {
    pub fn as_str(self) -> &'static str {
        match self {
            Metric::LatencyP95Ms => "latency_p95_ms",
            Metric::LossPct => "loss_pct",
            Metric::DownMbps => "down_mbps",
            Metric::UpMbps => "up_mbps",
        }
    }
}

/// Which minutes a dimension is measured over. See `spec/apps.json`:
/// `busy` means the link was carrying traffic, **not** that it was saturated.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Basis {
    Quiet,
    Busy,
    Any,
}

impl Basis {
    pub fn as_str(self) -> &'static str {
        match self {
            Basis::Quiet => "quiet",
            Basis::Busy => "busy",
            Basis::Any => "any",
        }
    }
}

/// The answer, in three levels. There is no per-profile 0-100 number on
/// purpose: the index is the summary, this is the answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Level {
    #[serde(rename = "good")]
    Good,
    #[serde(rename = "at-risk")]
    AtRisk,
    #[serde(rename = "bad")]
    Bad,
}

impl Level {
    pub fn as_str(self) -> &'static str {
        match self {
            Level::Good => "good",
            Level::AtRisk => "at-risk",
            Level::Bad => "bad",
        }
    }
}

/// Which hop a verdict names, when it may name one at all.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Leg {
    Local,
    Isp,
    Beyond,
}

impl Leg {
    pub fn as_str(self) -> &'static str {
        match self {
            Leg::Local => "local",
            Leg::Isp => "isp",
            Leg::Beyond => "beyond",
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
pub struct Dimension {
    pub metric: Metric,
    pub basis: Basis,
    /// The point at or past which the network is not what limits the
    /// application. Below `fail` for latency and loss, above it for
    /// throughput: the pair carries the direction, the code never does.
    pub ok: f64,
    /// The point at or past which the application does not work.
    pub fail: f64,
    pub source: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Sentences {
    pub good: String,
    #[serde(rename = "at-risk")]
    pub at_risk: String,
    pub bad: String,
}

impl Sentences {
    pub fn get(&self, level: Level) -> &str {
        match level {
            Level::Good => &self.good,
            Level::AtRisk => &self.at_risk,
            Level::Bad => &self.bad,
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
pub struct Profile {
    pub id: String,
    pub name: String,
    pub question: String,
    pub rationale: String,
    pub sentences: Sentences,
    pub dimensions: Vec<Dimension>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Coverage {
    pub min_basis_minutes: usize,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Headroom {
    pub decimals: usize,
    pub good_at_or_above: f64,
    pub bad_at_or_below: f64,
}

#[derive(Clone, Debug, Deserialize)]
pub struct BlameRule {
    pub min_share_of_total: f64,
    pub metric: Metric,
}

/// The `what` a dimension's metric names, in `because`'s evidence line.
/// `metric_quiet_latency` (on [`Words`]) is the one override: latency read
/// on a quiet line names itself differently from latency read on a busy
/// one, and nothing else in the table needs a second name.
#[derive(Clone, Debug, Deserialize)]
pub struct MetricWords {
    pub latency_p95_ms: String,
    pub loss_pct: String,
    pub down_mbps: String,
    pub up_mbps: String,
}

impl MetricWords {
    fn get(&self, m: Metric) -> &str {
        match m {
            Metric::LatencyP95Ms => &self.latency_p95_ms,
            Metric::LossPct => &self.loss_pct,
            Metric::DownMbps => &self.down_mbps,
            Metric::UpMbps => &self.up_mbps,
        }
    }
}

/// The six sentences `because` chooses between, keyed by level and by
/// whether less is better — read off the dimension's own `ok`/`fail` pair,
/// never a second table of which metric runs which way. Each already
/// carries `{measured}` and `{what}`, so the evidence line is one lookup
/// and one substitution, not a template with a template inside it.
#[derive(Clone, Debug, Deserialize)]
pub struct AnchorWords {
    pub good_less_is_better: String,
    pub good_more_is_better: String,
    pub at_risk_less_is_better: String,
    pub at_risk_more_is_better: String,
    pub bad_less_is_better: String,
    pub bad_more_is_better: String,
}

/// How a figure is quoted: `decimals` places, then `suffix`. What the
/// sink's printf verbs (`%.0f ms`, `%.2f%%`, `%.0f Mbps`) encode.
#[derive(Clone, Debug, Deserialize)]
pub struct UnitFormat {
    pub decimals: usize,
    pub suffix: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct UnitWords {
    pub latency_p95_ms: UnitFormat,
    pub loss_pct: UnitFormat,
    pub default: UnitFormat,
}

impl UnitWords {
    fn get(&self, m: Metric) -> &UnitFormat {
        match m {
            Metric::LatencyP95Ms => &self.latency_p95_ms,
            Metric::LossPct => &self.loss_pct,
            Metric::DownMbps | Metric::UpMbps => &self.default,
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
pub struct WithheldBasisWords {
    pub quiet: String,
    pub busy: String,
    pub any: String,
}

impl WithheldBasisWords {
    fn get(&self, b: Basis) -> &str {
        match b {
            Basis::Quiet => &self.quiet,
            Basis::Busy => &self.busy,
            Basis::Any => &self.any,
        }
    }
}

/// Why a profile is blank, worded. `thin_none`/`thin_some`,
/// `no_content_check` and `no_measurement_latency` are for a basis counted
/// in minutes (the device page); the `_samples` form beside each is the
/// same sentence for a browser check's one session, whose basis is counted
/// in samples and whose download is its own speed test. That is why
/// [`withheld_text`] reads its `unit` argument. `speed_not_scored` and
/// `no_measurement_default` have one form: a check cannot reach them.
#[derive(Clone, Debug, Deserialize)]
pub struct WithheldWords {
    pub basis: WithheldBasisWords,
    pub thin_none: String,
    pub thin_none_samples: String,
    pub thin_some: String,
    pub thin_some_samples: String,
    pub no_content_check: String,
    pub no_content_check_samples: String,
    pub speed_not_scored: String,
    pub no_measurement_latency: String,
    pub no_measurement_latency_samples: String,
    pub no_measurement_default: String,
}

/// Every sentence [`because`] and [`withheld_text`] read, ported verbatim
/// from the sink's Go (`api/apps.go`: `appBecause`, `appWithheldText`,
/// `appUnit`) so the device page and the browser check say the same words
/// from one place (`design/web-check.md`). The branching that
/// picks a template stays in code on both sides, exactly as the verdict's
/// own arithmetic does; `probe/spec/apps-vectors.json`'s `sentences` holds
/// the sink's copy of these words equal to this one.
#[derive(Clone, Debug, Deserialize)]
pub struct Words {
    pub metric: MetricWords,
    pub metric_quiet_latency: String,
    pub anchor: AnchorWords,
    pub withheld: WithheldWords,
    pub unit: UnitWords,
}

#[derive(Clone, Debug, Deserialize)]
pub struct AppsSpec {
    pub version: String,
    pub headroom: Headroom,
    pub coverage: Coverage,
    pub blame: BlameRule,
    pub words: Words,
    pub profiles: Vec<Profile>,
}

static SPEC: OnceLock<AppsSpec> = OnceLock::new();

/// The compiled-in profile table.
pub fn spec() -> &'static AppsSpec {
    SPEC.get_or_init(|| serde_json::from_str(SPEC_JSON).expect("spec/apps.json is valid"))
}

// -------------------------------------------------------------- the inputs

/// What one load basis offers a verdict over a window.
///
/// `latency_p95_ms` and `loss_pct` are means of the basis minutes' own
/// per-minute figures — a mean of p95s is not the window's p95, and every
/// consumer says so, the way the plain-text report and the hourly rollups
/// already do.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct BasisFigures {
    /// Minutes that had at least one internet-leg sample and were not in a
    /// confirmed outage. In a browser check's one session, the basis's
    /// samples instead (`check.rs`), judged against its own floor.
    #[serde(default)]
    pub minutes: usize,
    #[serde(default)]
    pub latency_p95_ms: Option<f64>,
    #[serde(default)]
    pub loss_pct: Option<f64>,
    /// The hop split over the same minutes, for blame only: means of the
    /// per-minute derived legs at p95, the same statistic a latency verdict
    /// is decided by. A verdict about the tail must be blamed on the tail —
    /// a p50 split says nothing about where a p95 went.
    #[serde(default)]
    pub near_p95: Option<f64>,
    #[serde(default)]
    pub isp_p95: Option<f64>,
    #[serde(default)]
    pub beyond_p95: Option<f64>,
}

/// Everything the profiles read.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Measured {
    #[serde(default)]
    pub quiet: BasisFigures,
    #[serde(default)]
    pub busy: BasisFigures,
    #[serde(default)]
    pub any: BasisFigures,
    #[serde(default)]
    pub down_mbps: Option<f64>,
    #[serde(default)]
    pub up_mbps: Option<f64>,
    /// The index's own eligibility gate (`score::speed_scored`). A speed
    /// figure that may not set the index may not set a verdict either.
    #[serde(default)]
    pub speed_scored: bool,
}

impl Measured {
    fn basis(&self, b: Basis) -> &BasisFigures {
        match b {
            Basis::Quiet => &self.quiet,
            Basis::Busy => &self.busy,
            Basis::Any => &self.any,
        }
    }
}

/// One stored minute, as a basis reads it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct MinuteFigures {
    /// `idle` | `loaded` | `mixed`, the reference's load tag.
    #[serde(default)]
    pub load: String,
    /// `ok` | `wan-down` | `local-down`.
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub internet_p95: Option<f64>,
    /// A fraction in 0..1, as the model stores it; the basis reports percent.
    #[serde(default)]
    pub internet_loss: Option<f64>,
    /// The derived legs at p95, for blame. Three hops when an ISP-edge
    /// instrument is seated (`isp_p95` + `beyond_p95`), two when it is not
    /// (`wan_p95` is everything past the router).
    #[serde(default)]
    pub local_p95: Option<f64>,
    #[serde(default)]
    pub isp_p95: Option<f64>,
    #[serde(default)]
    pub beyond_p95: Option<f64>,
    #[serde(default)]
    pub wan_p95: Option<f64>,
}

impl MinuteFigures {
    /// `check`, a minute this agent's own speed check ran in, is in neither
    /// quiet nor busy (`minute::LOAD_CHECK` in the core).
    fn in_basis(&self, b: Basis) -> bool {
        match b {
            Basis::Quiet => self.load == "idle",
            Basis::Busy => self.load == "loaded" || self.load == "mixed",
            Basis::Any => true,
        }
    }
}

// ------------------------------------------------------------ the verdicts

/// One profile's answer. Absent from the output entirely when withheld.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Verdict {
    pub profile: String,
    pub name: String,
    pub level: Level,
    pub sentence: String,
    /// The dimension that decided it, and what that dimension saw.
    pub metric: Metric,
    pub basis: Basis,
    pub measured: f64,
    pub ok: f64,
    pub fail: f64,
    /// The deciding dimension's [`headroom`], rounded to `headroom.decimals`
    /// for the page; the level was decided on the unrounded value.
    pub headroom: f64,
    /// Measured minutes in the deciding dimension's basis; samples, in a
    /// browser check's one session (`check.rs`).
    pub minutes: usize,
    /// The hop this names, when the blame rule allows one at all.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blame: Option<Leg>,
}

/// Headroom against an anchor pair: 1.0 at `ok`, 0.0 at `fail`, linear
/// between and beyond. One expression for every metric — the pair carries
/// the direction, so nothing in this file branches on "higher is better"
/// and the wrong-direction bug has nowhere to live.
///
/// Unrounded: the level is decided on this value ([`level_of`]) and a
/// verdict reports it rounded to `headroom.decimals` ([`Verdict::headroom`]).
/// Until apps.json 1.2.0 it was rounded first, so every value within half a
/// hundredth of an anchor landed on it: a call at 61 ms read good against
/// its 60 ms anchor (2026-10-03). Two IEEE
/// operations on the same inputs, so the Go sink computes the same bits.
///
/// `None` when the anchors are equal (an unusable pair) or anything is not
/// finite.
pub fn headroom(ok: f64, fail: f64, measured: f64) -> Option<f64> {
    if !ok.is_finite() || !fail.is_finite() || !measured.is_finite() || ok == fail {
        return None;
    }
    Some((fail - measured) / (fail - ok))
}

/// The level an unrounded headroom ([`headroom`]) lands in.
pub fn level_of(spec: &AppsSpec, headroom: f64) -> Level {
    if headroom >= spec.headroom.good_at_or_above {
        Level::Good
    } else if headroom <= spec.headroom.bad_at_or_below {
        Level::Bad
    } else {
        Level::AtRisk
    }
}

/// Why a dimension could not be read. A page shows the reason where the
/// verdict would have been: a blank with an explanation is honest, a blank
/// with nothing beside it looks like a bug.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Missing {
    /// The basis has fewer measured minutes than the coverage floor.
    ThinBasis,
    /// The basis was measured but this figure is not in it.
    NoMeasurement,
    /// No content check has produced a throughput figure yet.
    NoContentCheck,
    /// A throughput figure exists but may not set the index, so it may not
    /// set a verdict either.
    SpeedNotScored,
}

impl Missing {
    pub fn as_str(self) -> &'static str {
        match self {
            Missing::ThinBasis => "thin-basis",
            Missing::NoMeasurement => "no-measurement",
            Missing::NoContentCheck => "no-content-check",
            Missing::SpeedNotScored => "speed-not-scored",
        }
    }
}

/// The measured value of one dimension, or why it could not be read.
fn value_of(spec: &AppsSpec, m: &Measured, d: &Dimension) -> Result<(f64, usize), Missing> {
    let basis = m.basis(d.basis);
    if basis.minutes < spec.coverage.min_basis_minutes {
        return Err(Missing::ThinBasis);
    }
    let (v, absent) = match d.metric {
        Metric::LatencyP95Ms => (basis.latency_p95_ms, Missing::NoMeasurement),
        Metric::LossPct => (basis.loss_pct, Missing::NoMeasurement),
        Metric::DownMbps | Metric::UpMbps => {
            let raw = if d.metric == Metric::DownMbps {
                m.down_mbps
            } else {
                m.up_mbps
            };
            if raw.is_none() {
                return Err(Missing::NoContentCheck);
            }
            // A speed figure that may not set the index may not set a
            // verdict either: the same gate, not a second one.
            if !m.speed_scored {
                return Err(Missing::SpeedNotScored);
            }
            (raw, Missing::NoContentCheck)
        }
    };
    let v = v.ok_or(absent)?;
    if !v.is_finite() {
        return Err(absent);
    }
    Ok((v, basis.minutes))
}

/// Which hop a bad latency belongs to, or `None` when the split does not
/// single one out.
///
/// The threshold is the device page's existing dominance rule
/// (`verdict.json`'s `min_share_of_total`), not a second one — but it is
/// applied to the derived legs at **p95**, the statistic a latency verdict
/// is decided by. A hop can own most of a 12 ms median and none of a 400 ms
/// tail, and blaming it for the tail would be a verdict wrong in direction.
pub fn blame(spec: &AppsSpec, f: &BasisFigures) -> Option<Leg> {
    let near = f.near_p95?;
    let beyond = f.beyond_p95?;
    let isp = f.isp_p95.unwrap_or(0.0);
    if !near.is_finite() || !beyond.is_finite() || !isp.is_finite() {
        return None;
    }
    let total = near + isp + beyond;
    if !total.is_finite() || total <= 0.0 {
        return None;
    }
    let share = spec.blame.min_share_of_total;
    let mut hit: Option<Leg> = None;
    for (leg, v) in [(Leg::Local, near), (Leg::Isp, isp), (Leg::Beyond, beyond)] {
        if v / total >= share {
            // Two hops over the threshold is not a split that singles one
            // out; a verdict wrong about which hop is worse than none.
            if hit.is_some() {
                return None;
            }
            hit = Some(leg);
        }
    }
    hit
}

/// A profile that could not be answered, and why. The page shows the reason
/// where the verdict would have been: a blank with an explanation is honest,
/// a blank with nothing beside it looks like a fault.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Withheld {
    pub profile: String,
    pub name: String,
    /// The first dimension, in declaration order, that could not be read.
    pub metric: Metric,
    pub basis: Basis,
    pub reason: Missing,
    /// What the basis did have, so "not enough yet" can say how much:
    /// minutes on the device page, samples in a browser check's one session
    /// (`check.rs` counts its bases in samples; [`BasisUnit`] words it).
    pub minutes: usize,
}

/// Every profile that can be answered, in the spec's declaration order.
/// A profile with an unmeasured dimension is simply absent.
pub fn verdicts(m: &Measured) -> Vec<Verdict> {
    verdicts_with(spec(), m)
}

/// Every profile that could NOT be answered, with the reason. The two lists
/// partition the profile table: a profile is in exactly one of them.
pub fn withheld(m: &Measured) -> Vec<Withheld> {
    withheld_with(spec(), m)
}

pub fn withheld_with(spec: &AppsSpec, m: &Measured) -> Vec<Withheld> {
    let mut out = Vec::new();
    for p in &spec.profiles {
        for d in &p.dimensions {
            match value_of(spec, m, d) {
                Ok(_) => continue,
                Err(reason) => {
                    out.push(Withheld {
                        profile: p.id.clone(),
                        name: p.name.clone(),
                        metric: d.metric,
                        basis: d.basis,
                        reason,
                        minutes: m.basis(d.basis).minutes,
                    });
                    break;
                }
            }
        }
    }
    out
}

pub fn verdicts_with(spec: &AppsSpec, m: &Measured) -> Vec<Verdict> {
    let mut out = Vec::new();
    for p in &spec.profiles {
        if let Some(v) = verdict_for(spec, m, p) {
            out.push(v);
        }
    }
    out
}

fn verdict_for(spec: &AppsSpec, m: &Measured, p: &Profile) -> Option<Verdict> {
    if p.dimensions.is_empty() {
        return None;
    }
    // Every declared dimension must be measured, or there is no verdict.
    // The weakest is chosen on the unrounded headroom, as the level is.
    let mut worst: Option<(&Dimension, f64, f64, usize)> = None;
    for d in &p.dimensions {
        let (value, minutes) = value_of(spec, m, d).ok()?;
        let h = headroom(d.ok, d.fail, value)?;
        // Strictly less keeps the first minimum, so a tie is broken by the
        // order the spec declares the dimensions in.
        if worst.is_none_or(|(_, _, prev, _)| h < prev) {
            worst = Some((d, value, h, minutes));
        }
    }
    let (d, value, h, minutes) = worst?;
    let level = level_of(spec, h);
    // Nothing to blame for an application that works, and only latency can
    // be apportioned to a hop at all.
    let blamed = if level != Level::Good && d.metric == spec.blame.metric {
        blame(spec, m.basis(d.basis))
    } else {
        None
    };
    Some(Verdict {
        profile: p.id.clone(),
        name: p.name.clone(),
        level,
        sentence: p.sentences.get(level).to_string(),
        metric: d.metric,
        basis: d.basis,
        measured: value,
        ok: d.ok,
        fail: d.fail,
        headroom: round_half_even(h, spec.headroom.decimals),
        minutes,
        blame: blamed,
    })
}

// -------------------------------------------------------------- the words

/// Which unit a withheld basis was counted in, so [`withheld_text`] can
/// name it: minutes on the device page, samples in a browser check's one
/// session. It changes the thin-basis wording, the unit a latency found
/// nothing in, and what a missing download waits for (the hourly content
/// check, or the check's own speed test); the speed gate and an unmeasured
/// loss read the same either way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BasisUnit {
    Minutes,
    Samples,
}

/// A figure quoted the way `words.unit` wants it: `decimals` places, then
/// `suffix` — the sink's printf verb's equivalent.
fn quote(u: &UnitFormat, v: f64) -> String {
    format!("{:.*}{}", u.decimals, v, u.suffix)
}

/// The measured figure as the evidence line quotes it, never reading equal
/// to an anchor the verdict says it is past or short of.
///
/// Only an at-risk verdict can: its template says the figure is strictly
/// past `ok` and strictly short of `fail`, and 60.4 ms quoted at whole
/// milliseconds reads "60 ms … past the 60 ms it wants". There the figure
/// takes one more decimal ([`quote_away`]).
/// A good figure is at or within `ok` and a bad one at or past `fail`, and
/// rounding to the unit keeps that order (every anchor is a whole number of
/// the unit's places), so their templates read true as quoted.
fn quote_measured(v: &Verdict, u: &UnitFormat) -> String {
    let shown = quote(u, v.measured);
    if v.level != Level::AtRisk {
        return shown;
    }
    for anchor in [v.ok, v.fail] {
        if shown == quote(u, anchor) {
            return quote_away(u, v.measured, anchor);
        }
    }
    shown
}

/// `v` with one more decimal than its unit; if it still reads equal to
/// `anchor` there (60.04 ms against 60), one step of that precision past
/// the anchor on the side `v` is on, so it is never more than a step from
/// the figure and never reads equal to the anchor. The sink's
/// `appQuoteAway` is the same rule.
fn quote_away(u: &UnitFormat, v: f64, anchor: f64) -> String {
    let places = u.decimals + 1;
    let finer = format!("{:.*}", places, v);
    if finer != format!("{:.*}", places, anchor) {
        return format!("{finer}{}", u.suffix);
    }
    let step = 10f64.powi(-(places as i32));
    let past = if v > anchor {
        anchor + step
    } else {
        anchor - step
    };
    format!("{:.*}{}", places, past, u.suffix)
}

/// The evidence line: the figure, the anchor it is judged against, and how
/// much was measured. Never a bare adjective — a person arguing with a
/// verdict has to be able to see the number behind it.
///
/// The wording reads the direction off the anchor pair, the same way the
/// model's own arithmetic does: `ok` below `fail` means less is better.
/// Nothing here carries a second table of which metric runs which way.
/// Ported from the sink's `appBecause`; `apps-vectors.json`'s `sentences`
/// holds the two to the same words.
pub fn because(v: &Verdict) -> String {
    let words = &spec().words;
    let what = if v.metric == Metric::LatencyP95Ms && v.basis == Basis::Quiet {
        words.metric_quiet_latency.as_str()
    } else {
        words.metric.get(v.metric)
    };
    let unit = words.unit.get(v.metric);
    let less_is_better = v.ok < v.fail;
    let template = match (v.level, less_is_better) {
        (Level::Good, true) => &words.anchor.good_less_is_better,
        (Level::Good, false) => &words.anchor.good_more_is_better,
        (Level::AtRisk, true) => &words.anchor.at_risk_less_is_better,
        (Level::AtRisk, false) => &words.anchor.at_risk_more_is_better,
        (Level::Bad, true) => &words.anchor.bad_less_is_better,
        (Level::Bad, false) => &words.anchor.bad_more_is_better,
    };
    template
        .replace("{measured}", &quote_measured(v, unit))
        .replace("{what}", what)
        .replace("{ok}", &quote(unit, v.ok))
        .replace("{fail}", &quote(unit, v.fail))
}

/// Why a profile is blank, worded. The reasons are the model's, not this
/// function's; the sentences are the product's. `min_basis` is the
/// coverage floor the caller judged `w` against (`spec().coverage
/// .min_basis_minutes` on the device page); `unit` says whether `w.minutes`
/// counted minutes or samples. `withheld_text(w, min_basis,
/// BasisUnit::Minutes)` is the sink's `appWithheldText` for every vector
/// case; the `Samples` forms are new, for a browser check's one session.
pub fn withheld_text(w: &Withheld, min_basis: usize, unit: BasisUnit) -> String {
    let words = &spec().words.withheld;
    let basis = words.basis.get(w.basis);
    let samples = unit == BasisUnit::Samples;
    match w.reason {
        Missing::ThinBasis if w.minutes == 0 => {
            let template = match unit {
                BasisUnit::Minutes => &words.thin_none,
                BasisUnit::Samples => &words.thin_none_samples,
            };
            template.replace("{basis}", basis)
        }
        Missing::ThinBasis => {
            let (template, count_key) = match unit {
                BasisUnit::Minutes => (&words.thin_some, "{minutes}"),
                BasisUnit::Samples => (&words.thin_some_samples, "{samples}"),
            };
            template
                .replace(count_key, &w.minutes.to_string())
                .replace("{basis}", basis)
                .replace("{needed}", &min_basis.to_string())
        }
        Missing::NoContentCheck if samples => words.no_content_check_samples.clone(),
        Missing::NoContentCheck => words.no_content_check.clone(),
        Missing::SpeedNotScored => words.speed_not_scored.clone(),
        Missing::NoMeasurement if w.metric == Metric::LatencyP95Ms => {
            let template = if samples {
                &words.no_measurement_latency_samples
            } else {
                &words.no_measurement_latency
            };
            template.replace("{basis}", basis)
        }
        Missing::NoMeasurement => words.no_measurement_default.clone(),
    }
}

// ---------------------------------------------------------- the aggregation

/// One accumulator per basis.
#[derive(Default)]
struct Acc {
    minutes: usize,
    p95_sum: f64,
    p95_n: usize,
    loss_sum: f64,
    loss_n: usize,
    // The three-hop split and the two-hop one are accumulated apart so a
    // window that changed shape never averages a two-hop minute into a
    // three-hop mean.
    near3: f64,
    isp3: f64,
    beyond3: f64,
    n3: usize,
    near2: f64,
    wan2: f64,
    n2: usize,
}

impl Acc {
    fn add(&mut self, r: &MinuteFigures) {
        self.minutes += 1;
        if let Some(p) = r.internet_p95.filter(|v| v.is_finite()) {
            self.p95_sum += p;
            self.p95_n += 1;
        }
        if let Some(l) = r.internet_loss.filter(|v| v.is_finite()) {
            self.loss_sum += l;
            self.loss_n += 1;
        }
        let near = r.local_p95.filter(|v| v.is_finite());
        match (near, r.isp_p95, r.beyond_p95, r.wan_p95) {
            (Some(n), Some(i), Some(b), _) if i.is_finite() && b.is_finite() => {
                self.near3 += n;
                self.isp3 += i;
                self.beyond3 += b;
                self.n3 += 1;
            }
            (Some(n), _, _, Some(w)) if w.is_finite() => {
                self.near2 += n;
                self.wan2 += w;
                self.n2 += 1;
            }
            _ => {}
        }
    }

    fn finish(self) -> BasisFigures {
        let mean = |sum: f64, n: usize| {
            if n == 0 { None } else { Some(sum / n as f64) }
        };
        let mut out = BasisFigures {
            minutes: self.minutes,
            latency_p95_ms: mean(self.p95_sum, self.p95_n),
            loss_pct: mean(self.loss_sum, self.loss_n).map(|f| f * 100.0),
            ..BasisFigures::default()
        };
        // When a window contains both shapes, take the split with more minutes
        // (ties keep the three-hop split) rather than letting a handful of
        // three-hop minutes override a mostly two-hop window (apps.json 1.4.0,
        // 2026-12-05).
        if self.n3 > 0 && self.n3 >= self.n2 {
            out.near_p95 = mean(self.near3, self.n3);
            out.isp_p95 = mean(self.isp3, self.n3);
            out.beyond_p95 = mean(self.beyond3, self.n3);
        } else if self.n2 > 0 {
            out.near_p95 = mean(self.near2, self.n2);
            out.beyond_p95 = mean(self.wan2, self.n2);
        }
        out
    }
}

/// Fold a window of minutes into the three bases.
///
/// A minute counts when the internet leg had at least one sample (`loss` is
/// present) and the minute was not in a confirmed outage. Loss is meaned
/// over every such minute — including the ones in which everything was lost,
/// so a silent minute can never flatter the figure — and latency only over
/// the ones that had a latency, so none is ever invented.
pub fn measure(
    rows: &[MinuteFigures],
    down_mbps: Option<f64>,
    up_mbps: Option<f64>,
    speed_scored: bool,
) -> Measured {
    let (mut quiet, mut busy, mut any) = (Acc::default(), Acc::default(), Acc::default());
    for r in rows {
        if !crate::score::scored_now(&r.state) {
            continue;
        }
        // No sample on the internet leg at all: the minute says nothing.
        if r.internet_loss.is_none() {
            continue;
        }
        if r.in_basis(Basis::Quiet) {
            quiet.add(r);
        }
        if r.in_basis(Basis::Busy) {
            busy.add(r);
        }
        any.add(r);
    }
    Measured {
        quiet: quiet.finish(),
        busy: busy.finish(),
        any: any.finish(),
        down_mbps,
        up_mbps,
        speed_scored,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn minute(load: &str, p95: f64, loss: f64) -> MinuteFigures {
        MinuteFigures {
            load: load.into(),
            state: "ok".into(),
            internet_p95: Some(p95),
            internet_loss: Some(loss),
            local_p95: Some(3.0),
            isp_p95: Some(5.0),
            beyond_p95: Some(4.0),
            wan_p95: Some(9.0),
        }
    }

    fn window(load: &str, n: usize, p95: f64, loss: f64) -> Vec<MinuteFigures> {
        (0..n).map(|_| minute(load, p95, loss)).collect()
    }

    #[test]
    fn the_spec_file_parses_and_every_anchor_pair_is_usable() {
        let s = spec();
        assert_eq!(s.version, "1.4.0");
        assert!(!s.profiles.is_empty());
        for p in &s.profiles {
            assert!(!p.dimensions.is_empty(), "{} has no dimensions", p.id);
            for d in &p.dimensions {
                assert!(d.ok != d.fail, "{} {:?}: equal anchors", p.id, d.metric);
                assert!(
                    !d.source.trim().is_empty(),
                    "{} has an unsourced anchor",
                    p.id
                );
            }
        }
    }

    #[test]
    fn headroom_reads_the_same_way_in_both_directions() {
        // Lower is better.
        assert_eq!(headroom(100.0, 300.0, 100.0), Some(1.0));
        assert_eq!(headroom(100.0, 300.0, 300.0), Some(0.0));
        assert_eq!(headroom(100.0, 300.0, 200.0), Some(0.5));
        // Higher is better: the same expression, the pair flipped.
        assert_eq!(headroom(25.0, 5.0, 25.0), Some(1.0));
        assert_eq!(headroom(25.0, 5.0, 5.0), Some(0.0));
        assert_eq!(headroom(25.0, 5.0, 15.0), Some(0.5));
        assert_eq!(headroom(25.0, 5.0, 1.0), Some(-0.2));
        assert_eq!(headroom(1.0, 1.0, 1.0), None);
    }

    #[test]
    fn the_level_is_decided_on_the_unrounded_headroom() {
        // A call's anchors, ok 60 and fail 400. Rounded to two places before
        // it was classified, every busy p95 up to about 61.7 ms read good,
        // and the web check said "61 ms … comfortably under the 60 ms"
        // (2026-10-03).
        let call = |ms: f64| level_of(spec(), headroom(60.0, 400.0, ms).expect("anchored"));
        assert_eq!(call(59.6), Level::Good);
        assert_eq!(call(60.0), Level::Good);
        assert_eq!(call(60.4), Level::AtRisk);
        assert_eq!(call(61.7), Level::AtRisk);
        assert_eq!(call(399.6), Level::AtRisk);
        assert_eq!(call(400.0), Level::Bad);
        // More is better: streaming's 25 Mbps ok, 5 Mbps fail.
        let stream = |mbps: f64| level_of(spec(), headroom(25.0, 5.0, mbps).expect("anchored"));
        assert_eq!(stream(25.0), Level::Good);
        assert_eq!(stream(24.95), Level::AtRisk);
        assert_eq!(stream(5.0), Level::Bad);
    }

    #[test]
    fn a_verdict_reports_its_headroom_rounded_after_the_level_is_decided() {
        let m = Measured {
            busy: BasisFigures {
                minutes: 12,
                latency_p95_ms: Some(60.4),
                loss_pct: Some(0.0),
                ..BasisFigures::default()
            },
            ..Measured::default()
        };
        let call = verdicts(&m)
            .into_iter()
            .find(|v| v.profile == "video-calls")
            .expect("a call verdict");
        assert_eq!(call.level, Level::AtRisk);
        // (400 - 60.4) / 340 = 0.9988…, reported to two places.
        assert_eq!(call.headroom, 1.0);
    }

    #[test]
    fn a_quiet_fast_line_answers_every_profile_it_can() {
        let rows = window("idle", 30, 12.0, 0.0);
        let m = measure(&rows, Some(200.0), Some(50.0), true);
        let v = verdicts(&m);
        // Browsing reads quiet minutes and is fine.
        let browsing = v.iter().find(|x| x.profile == "web-browsing").unwrap();
        assert_eq!(browsing.level, Level::Good);
        assert_eq!(browsing.blame, None, "nothing to blame for a good verdict");
        // Calls and gaming read busy minutes, of which there are none.
        assert!(!v.iter().any(|x| x.profile == "video-calls"));
        assert!(!v.iter().any(|x| x.profile == "competitive-gaming"));
    }

    #[test]
    fn a_missing_dimension_yields_nothing_rather_than_a_partial_verdict() {
        let rows = window("loaded", 30, 12.0, 0.0);
        // No content check: streaming's throughput dimension is unmeasured.
        let m = measure(&rows, None, None, false);
        let v = verdicts(&m);
        assert!(!v.iter().any(|x| x.profile == "video-streaming"));
        assert!(v.iter().any(|x| x.profile == "video-calls"));
        // A speed figure that may not set the index may not set a verdict.
        let m = measure(&rows, Some(500.0), Some(500.0), false);
        assert!(!verdicts(&m).iter().any(|x| x.profile == "video-streaming"));
        let m = measure(&rows, Some(500.0), Some(500.0), true);
        assert!(verdicts(&m).iter().any(|x| x.profile == "video-streaming"));
    }

    #[test]
    fn a_thin_basis_yields_nothing() {
        let rows = window("loaded", 9, 900.0, 0.5);
        let m = measure(&rows, Some(200.0), None, true);
        assert!(verdicts(&m).iter().all(|v| v.profile != "video-calls"));
        let rows = window("loaded", 10, 900.0, 0.5);
        let m = measure(&rows, Some(200.0), None, true);
        assert_eq!(
            verdicts(&m)
                .iter()
                .find(|v| v.profile == "video-calls")
                .map(|v| v.level),
            Some(Level::Bad)
        );
    }

    #[test]
    fn the_worst_dimension_decides_and_names_itself() {
        // Latency fine, loss dreadful: loss must decide, not an average.
        let rows = window("loaded", 30, 20.0, 0.06);
        let m = measure(&rows, Some(200.0), None, true);
        let calls = verdicts(&m)
            .into_iter()
            .find(|v| v.profile == "video-calls")
            .unwrap();
        assert_eq!(calls.level, Level::Bad);
        assert_eq!(calls.metric, Metric::LossPct);
        assert!((calls.measured - 6.0).abs() < 1e-9);
        assert_eq!(calls.blame, None, "loss is never apportioned to a hop");
    }

    #[test]
    fn outage_minutes_feed_nothing() {
        let mut rows = window("loaded", 30, 12.0, 0.0);
        for r in &mut rows {
            r.state = "wan-down".into();
        }
        let m = measure(&rows, Some(200.0), None, true);
        assert_eq!(m.busy.minutes, 0);
        assert!(verdicts(&m).is_empty());
    }

    #[test]
    fn a_silent_minute_cannot_flatter_the_loss_or_invent_a_latency() {
        let mut rows = window("loaded", 20, 10.0, 0.0);
        // Ten minutes in which nothing came back: loss 1.0, no percentile.
        for _ in 0..20 {
            rows.push(MinuteFigures {
                load: "loaded".into(),
                state: "ok".into(),
                internet_p95: None,
                internet_loss: Some(1.0),
                ..MinuteFigures::default()
            });
        }
        let m = measure(&rows, None, None, false);
        assert_eq!(m.busy.minutes, 40);
        // Loss counts all forty minutes; latency only the twenty that had one.
        assert_eq!(m.busy.loss_pct, Some(50.0));
        assert_eq!(m.busy.latency_p95_ms, Some(10.0));
    }

    #[test]
    fn blame_names_one_hop_or_none() {
        let s = spec();
        // The local leg holds 80 % of the round trip.
        let f = BasisFigures {
            minutes: 30,
            near_p95: Some(40.0),
            isp_p95: Some(5.0),
            beyond_p95: Some(5.0),
            ..BasisFigures::default()
        };
        assert_eq!(blame(s, &f), Some(Leg::Local));
        // An even split singles nothing out.
        let f = BasisFigures {
            minutes: 30,
            near_p95: Some(10.0),
            isp_p95: Some(10.0),
            beyond_p95: Some(10.0),
            ..BasisFigures::default()
        };
        assert_eq!(blame(s, &f), None);
        // A missing split blames nothing.
        assert_eq!(blame(s, &BasisFigures::default()), None);
    }

    #[test]
    fn a_bad_wifi_leg_is_named_by_the_verdict_it_caused() {
        let rows: Vec<MinuteFigures> = (0..30)
            .map(|_| MinuteFigures {
                load: "loaded".into(),
                state: "ok".into(),
                internet_p95: Some(400.0),
                internet_loss: Some(0.0),
                local_p95: Some(350.0),
                isp_p95: Some(5.0),
                beyond_p95: Some(45.0),
                wan_p95: Some(50.0),
            })
            .collect();
        let m = measure(&rows, None, None, false);
        let calls = verdicts(&m)
            .into_iter()
            .find(|v| v.profile == "video-calls")
            .unwrap();
        assert_eq!(calls.level, Level::Bad);
        assert_eq!(calls.metric, Metric::LatencyP95Ms);
        assert_eq!(calls.blame, Some(Leg::Local));
    }

    #[test]
    fn mixed_minutes_are_busy_and_never_quiet() {
        let mut rows = window("mixed", 15, 12.0, 0.0);
        rows.extend(window("idle", 15, 12.0, 0.0));
        let m = measure(&rows, None, None, false);
        assert_eq!(m.busy.minutes, 15);
        assert_eq!(m.quiet.minutes, 15);
        assert_eq!(m.any.minutes, 30);
    }

    /// A minute our own speed check ran in (`check`) is neither basis: its
    /// load is ours, and its tail our own queue (decided 2026-10-14). It is
    /// still a measured minute.
    #[test]
    fn our_own_check_minutes_are_neither_busy_nor_quiet() {
        let mut rows = window("check", 12, 380.0, 0.0);
        rows.extend(window("mixed", 4, 30.0, 0.0));
        rows.extend(window("idle", 12, 10.0, 0.0));
        let m = measure(&rows, None, None, false);
        assert_eq!(m.busy.minutes, 4);
        assert_eq!(m.quiet.minutes, 12);
        assert_eq!(m.any.minutes, 28);
    }

    // ------------------------------------------------------------- the words

    fn verdict(
        level: Level,
        metric: Metric,
        basis: Basis,
        measured: f64,
        ok: f64,
        fail: f64,
    ) -> Verdict {
        Verdict {
            profile: "test".into(),
            name: "Test".into(),
            level,
            sentence: String::new(),
            metric,
            basis,
            measured,
            ok,
            fail,
            headroom: 0.0,
            minutes: 30,
            blame: None,
        }
    }

    #[test]
    fn because_reads_the_six_anchor_branches_off_the_ok_fail_pair() {
        // Less is better (latency): good, at-risk, bad.
        assert_eq!(
            because(&verdict(
                Level::Good,
                Metric::LatencyP95Ms,
                Basis::Busy,
                12.0,
                60.0,
                400.0
            )),
            "12 ms delay when the line was busy, within the 60 ms this needs"
        );
        assert_eq!(
            because(&verdict(
                Level::AtRisk,
                Metric::LatencyP95Ms,
                Basis::Busy,
                120.0,
                60.0,
                400.0
            )),
            "120 ms delay when the line was busy, past the 60 ms it wants, short of the 400 ms where it fails"
        );
        assert_eq!(
            because(&verdict(
                Level::Bad,
                Metric::LatencyP95Ms,
                Basis::Busy,
                500.0,
                60.0,
                400.0
            )),
            "500 ms delay when the line was busy, at or past the 400 ms where this stops working"
        );
        // More is better (throughput): good, at-risk, bad — the pair flipped,
        // never a second branch on "higher is better".
        assert_eq!(
            because(&verdict(
                Level::Good,
                Metric::DownMbps,
                Basis::Any,
                28.0,
                25.0,
                5.0
            )),
            "28 Mbps download, at least the 25 Mbps this needs"
        );
        assert_eq!(
            because(&verdict(
                Level::AtRisk,
                Metric::DownMbps,
                Basis::Any,
                15.0,
                25.0,
                5.0
            )),
            "15 Mbps download, under the 25 Mbps it wants, above the 5 Mbps where it fails"
        );
        assert_eq!(
            because(&verdict(
                Level::Bad,
                Metric::DownMbps,
                Basis::Any,
                3.0,
                25.0,
                5.0
            )),
            "3 Mbps download, at or below the 5 Mbps where this stops working"
        );
    }

    #[test]
    fn because_names_latency_on_a_quiet_line_differently_from_a_busy_one() {
        assert_eq!(
            because(&verdict(
                Level::Good,
                Metric::LatencyP95Ms,
                Basis::Quiet,
                12.0,
                100.0,
                400.0
            )),
            "12 ms delay on a quiet line, within the 100 ms this needs"
        );
    }

    #[test]
    fn a_good_figure_on_its_anchor_reads_within_it() {
        // 59.6 ms quotes as "60 ms": within the 60 ms, true as it reads.
        assert_eq!(
            because(&verdict(
                Level::Good,
                Metric::LatencyP95Ms,
                Basis::Busy,
                59.6,
                60.0,
                400.0
            )),
            "60 ms delay when the line was busy, within the 60 ms this needs"
        );
        assert_eq!(
            because(&verdict(
                Level::Good,
                Metric::DownMbps,
                Basis::Any,
                25.0,
                25.0,
                5.0
            )),
            "25 Mbps download, at least the 25 Mbps this needs"
        );
    }

    #[test]
    fn an_at_risk_figure_never_reads_equal_to_an_anchor_it_passed() {
        let call = |ms: f64| {
            because(&verdict(
                Level::AtRisk,
                Metric::LatencyP95Ms,
                Basis::Busy,
                ms,
                60.0,
                400.0,
            ))
        };
        let tail = "delay when the line was busy, past the 60 ms it wants, short of the 400 ms where it fails";
        assert_eq!(call(60.4), format!("60.4 ms {tail}"));
        // Still "60.0" one decimal finer, so one step past the 60: never equal.
        assert_eq!(call(60.04), format!("60.1 ms {tail}"));
        assert_eq!(call(60.6), format!("61 ms {tail}"));
        assert_eq!(call(399.6), format!("399.6 ms {tail}"));
        assert_eq!(call(399.96), format!("399.9 ms {tail}"));
        let stream = |mbps: f64| {
            because(&verdict(
                Level::AtRisk,
                Metric::DownMbps,
                Basis::Any,
                mbps,
                25.0,
                5.0,
            ))
        };
        let tail = "download, under the 25 Mbps it wants, above the 5 Mbps where it fails";
        assert_eq!(stream(24.6), format!("24.6 Mbps {tail}"));
        assert_eq!(stream(24.96), format!("24.9 Mbps {tail}"));
        assert_eq!(stream(5.04), format!("5.1 Mbps {tail}"));
        // Loss is quoted to two places, so a tie takes three.
        assert_eq!(
            because(&verdict(
                Level::AtRisk,
                Metric::LossPct,
                Basis::Busy,
                0.503,
                0.5,
                3.0
            )),
            "0.503% packet loss, past the 0.50% it wants, short of the 3.00% where it fails"
        );
    }

    #[test]
    fn because_quotes_loss_to_two_places_and_names_upload_by_itself() {
        assert_eq!(
            because(&verdict(
                Level::Bad,
                Metric::LossPct,
                Basis::Busy,
                6.0,
                0.5,
                3.0
            )),
            "6.00% packet loss, at or past the 3.00% where this stops working"
        );
        assert_eq!(
            because(&verdict(
                Level::Good,
                Metric::UpMbps,
                Basis::Any,
                50.0,
                10.0,
                2.0
            )),
            "50 Mbps upload, at least the 10 Mbps this needs"
        );
    }

    fn withheld_of(reason: Missing, metric: Metric, basis: Basis, minutes: usize) -> Withheld {
        Withheld {
            profile: "test".into(),
            name: "Test".into(),
            metric,
            basis,
            reason,
            minutes,
        }
    }

    #[test]
    fn withheld_text_names_zero_minutes_by_the_basis_and_the_unit() {
        let w = withheld_of(Missing::ThinBasis, Metric::LatencyP95Ms, Basis::Busy, 0);
        assert_eq!(
            withheld_text(&w, 10, BasisUnit::Minutes),
            "no busy minutes in this period yet"
        );
        // New in 1.1.0, for a check whose basis is samples rather than
        // minutes: the same sentence, in the check's own voice.
        assert_eq!(
            withheld_text(&w, 10, BasisUnit::Samples),
            "no busy samples in this check yet"
        );
    }

    #[test]
    fn withheld_text_counts_what_it_has_and_what_it_needs() {
        let w = withheld_of(Missing::ThinBasis, Metric::LossPct, Basis::Quiet, 4);
        assert_eq!(
            withheld_text(&w, 10, BasisUnit::Minutes),
            "only 4 quiet minutes so far, 10 needed"
        );
        assert_eq!(
            withheld_text(&w, 10, BasisUnit::Samples),
            "only 4 quiet samples in this check, 10 needed"
        );
    }

    #[test]
    fn a_missing_download_in_a_check_is_the_checks_own_not_a_content_checks() {
        // The device page waits for the hourly content check; a browser
        // check's download is its own speed test, still running or failed.
        let no_check = withheld_of(Missing::NoContentCheck, Metric::DownMbps, Basis::Any, 20);
        assert_eq!(
            withheld_text(&no_check, 10, BasisUnit::Minutes),
            "no content check on this network yet"
        );
        assert_eq!(
            withheld_text(&no_check, 10, BasisUnit::Samples),
            "no download figure from this check yet"
        );
    }

    #[test]
    fn the_speed_gate_reads_the_same_either_unit() {
        let not_scored = withheld_of(Missing::SpeedNotScored, Metric::UpMbps, Basis::Any, 20);
        assert_eq!(
            withheld_text(&not_scored, 10, BasisUnit::Minutes),
            "the speed figure is shown but not counted, so it sets no verdict"
        );
        assert_eq!(
            withheld_text(&not_scored, 10, BasisUnit::Samples),
            "the speed figure is shown but not counted, so it sets no verdict"
        );
    }

    #[test]
    fn withheld_text_tells_a_missing_latency_apart_from_a_missing_anything_else() {
        // The exact shape of "a busy basis in which nothing ever came back
        // has a loss but no latency" (apps_vectors.rs): latency is the one
        // dimension whose blank names the basis it found nothing in.
        let no_latency = withheld_of(
            Missing::NoMeasurement,
            Metric::LatencyP95Ms,
            Basis::Busy,
            14,
        );
        assert_eq!(
            withheld_text(&no_latency, 10, BasisUnit::Minutes),
            "nothing came back on the busy minutes, so there is no delay to judge"
        );
        // A check's busy basis of ten samples or more, every one lost.
        assert_eq!(
            withheld_text(&no_latency, 10, BasisUnit::Samples),
            "nothing came back on the busy samples in this check, so there is no delay to judge"
        );
        let no_loss = withheld_of(Missing::NoMeasurement, Metric::LossPct, Basis::Quiet, 12);
        assert_eq!(
            withheld_text(&no_loss, 10, BasisUnit::Minutes),
            "not measured in this period"
        );
    }

    #[test]
    fn hop_split_follows_the_shape_with_more_minutes() {
        let three = || MinuteFigures {
            state: "ok".into(),
            load: "loaded".into(),
            internet_p95: Some(300.0),
            internet_loss: Some(0.0),
            local_p95: Some(200.0),
            isp_p95: Some(40.0),
            beyond_p95: Some(60.0),
            wan_p95: Some(100.0),
        };
        let two = || MinuteFigures {
            state: "ok".into(),
            load: "loaded".into(),
            internet_p95: Some(300.0),
            internet_loss: Some(0.0),
            local_p95: Some(5.0),
            isp_p95: None,
            beyond_p95: None,
            wan_p95: Some(295.0),
        };

        // Two-hop majority (10 vs 2): must pick 2-hop instead of letting two
        // 3-hop minutes override the window (apps.json 1.4.0, 2026-12-05).
        let mut majority_two: Vec<_> = (0..2).map(|_| three()).collect();
        majority_two.extend((0..10).map(|_| two()));
        let m = measure(&majority_two, None, None, false);
        assert_eq!(m.busy.near_p95, Some(5.0));
        assert_eq!(m.busy.isp_p95, None);
        assert_eq!(m.busy.beyond_p95, Some(295.0));

        // Tie (6 vs 6): 3-hop wins (n3 >= n2).
        let mut tied: Vec<_> = (0..6).map(|_| three()).collect();
        tied.extend((0..6).map(|_| two()));
        let m = measure(&tied, None, None, false);
        assert_eq!(m.busy.near_p95, Some(200.0));
        assert_eq!(m.busy.isp_p95, Some(40.0));
        assert_eq!(m.busy.beyond_p95, Some(60.0));

        // Neither split present: all hop figures stay None.
        let bare = vec![MinuteFigures {
            state: "ok".into(),
            load: "loaded".into(),
            internet_p95: Some(300.0),
            internet_loss: Some(0.0),
            local_p95: None,
            isp_p95: None,
            beyond_p95: None,
            wan_p95: None,
        }];
        let m = measure(&bare, None, None, false);
        assert_eq!(
            (m.busy.near_p95, m.busy.isp_p95, m.busy.beyond_p95),
            (None, None, None)
        );
    }
}
