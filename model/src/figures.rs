//! The speed figures' arithmetic: bytes and seconds in, megabits per second
//! out. Moved here from the agent's content check (`hopsense_core::content`,
//! 2026-10-02) so the web check computes its download and upload figures
//! with the agent's own functions (`design/web-check.md`); the
//! transfers, their clocks and their threads stay in the agent, and the
//! check's page only times its own.
//!
//! Also here, because both the agent and the check read them: the words a
//! failed check is read in (`spec/check-failures.json`), and how a figure is
//! said inside a sentence ([`quote`]).

use std::collections::BTreeMap;
use std::sync::OnceLock;

use crate::round::{median, round_half_even};

/// One transfer that crossed: its bytes and when it ran, in seconds on the
/// one clock every stream of a run shares (in the agent, seconds after the
/// first stream started; in a browser check, the page's monotonic clock).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StreamResult {
    pub bytes: u64,
    pub started_at: f64,
    pub ended_at: f64,
}

/// Megabits per second from bytes over seconds, or `None` when nothing was
/// transferred or no time passed (a rate from zero seconds is not one). A
/// window that is not a finite number of seconds is not one either.
pub fn mbps(bytes: u64, secs: f64) -> Option<f64> {
    if bytes == 0 || !secs.is_finite() || secs <= 0.0 {
        return None;
    }
    Some(bytes as f64 * 8.0 / secs / 1e6).filter(|v| v.is_finite())
}

/// Bytes of every stream over the window they jointly occupied, from the
/// first start to the last end: never a sum of per-stream rates, which
/// only equals the aggregate when the streams share the line equally and
/// otherwise reads above it. The aggregate cannot exceed the line.
pub fn aggregate_mbps(streams: &[StreamResult]) -> Option<f64> {
    if streams.is_empty() {
        return None;
    }
    let bytes = streams
        .iter()
        .fold(0u64, |sum, r| sum.saturating_add(r.bytes));
    let first = streams
        .iter()
        .map(|r| r.started_at)
        .fold(f64::INFINITY, f64::min);
    // Seeded below every end, as `first` is above every start: a seed of 0
    // would stretch a window that ends before zero (a page's clock may
    // read so) out to zero, and understate its rate.
    let last = streams
        .iter()
        .map(|r| r.ended_at)
        .fold(f64::NEG_INFINITY, f64::max);
    mbps(bytes, f64::max(0.0, last - first))
}

/// The median of the rounds' rates, `statistics.median`'s convention
/// ([`crate::round::median`]): the middle value, or on an even count (four
/// rounds before a fifth failed) the mean of the two middle ones. `None`
/// for none.
pub fn median_of(values: &[f64]) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    let mut v = values.to_vec();
    v.sort_by(f64::total_cmp);
    Some(median(&v))
}

/// The fewest rounds that make a median. A check stops uploading at the
/// first round in which an upload fails, and with fewer rounds than this it
/// reports no upload figure rather than one sample dressed as a median.
pub const UP_MIN_RUNS: usize = 3;

/// One upload round's rate: every upload's bytes over the window their
/// payloads jointly occupied ([`aggregate_mbps`], as for the download), and
/// only when every upload of the round crossed: a round missing one would
/// be a different shape of measurement. `crossed` are the uploads that
/// did.
pub fn round_mbps(crossed: &[StreamResult], every_upload_crossed: bool) -> Option<f64> {
    if every_upload_crossed {
        aggregate_mbps(crossed)
    } else {
        None
    }
}

/// The upload figure: the median of the rounds' rates, which are those of
/// the rounds run before the first that yielded none (a run stops there).
/// `None` with fewer than [`UP_MIN_RUNS`]: unknown, never zero, and never
/// two samples dressed as a median.
pub fn upload_mbps(rates: &[f64]) -> Option<f64> {
    if rates.len() >= UP_MIN_RUNS {
        median_of(rates)
    } else {
        None
    }
}

/// A rate as a check record publishes it: megabits per second to one
/// decimal, half to even (`round.rs`).
pub fn published(mbps: f64) -> f64 {
    round_half_even(mbps, 1)
}

/// A figure as a sentence says it: one decimal under ten, whole above
/// ("Your speed is low: 8.4 Mbps", "Round trip 23 ms"). The formatter rounds
/// half to even on the exact value, the model's rule. Moved from the tray
/// (`tray/verdict.rs`, its speed and its route lines), which says the app's
/// sentences with it, as the web check does.
pub fn quote(v: f64) -> String {
    if v < 10.0 {
        format!("{v:.1}")
    } else {
        format!("{v:.0}")
    }
}

const FAILURE_SPEC: &str = include_str!("../../spec/check-failures.json");

/// What a person reads for a record's `failure` (`down:http-429`), from
/// `spec/check-failures.json`: the status's own words, else any status's,
/// else `other`'s. `None` for a string that is not a failure.
pub fn failure_words(failure: &str) -> Option<String> {
    #[derive(serde::Deserialize)]
    struct Spec {
        words: BTreeMap<String, String>,
    }
    static WORDS: OnceLock<BTreeMap<String, String>> = OnceLock::new();
    let words = WORDS.get_or_init(|| {
        serde_json::from_str::<Spec>(FAILURE_SPEC)
            .expect("spec/check-failures.json")
            .words
    });
    let (_, kind) = failure
        .split_once(':')
        .filter(|(dir, k)| matches!(*dir, "down" | "up") && !k.is_empty())?;
    words
        .get(kind)
        .or_else(|| {
            kind.starts_with("http-")
                .then(|| words.get("http"))
                .flatten()
        })
        .or_else(|| words.get("other"))
        .cloned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stream(bytes: u64, started_at: f64, ended_at: f64) -> StreamResult {
        StreamResult {
            bytes,
            started_at,
            ended_at,
        }
    }

    #[test]
    fn a_rate_needs_bytes_and_a_finite_window() {
        assert_eq!(mbps(1_000_000, 1.0), Some(8.0));
        assert_eq!(mbps(0, 1.0), None);
        assert_eq!(mbps(1000, 0.0), None);
        assert_eq!(mbps(1000, -1.0), None);
        assert_eq!(mbps(1000, f64::INFINITY), None);
        assert_eq!(mbps(1000, f64::NAN), None);
        assert_eq!(
            mbps(1_000_000, 1e-310),
            None,
            "a finite but subnormal window must not overflow into a scored infinity"
        );
    }

    #[test]
    fn the_aggregate_is_all_bytes_over_the_joint_window_not_a_sum_of_rates() {
        // 160 + 3 × 96 = 448 summed per stream; 12 MB over 0.25 s is 384.
        let staggered = [
            stream(3_000_000, 0.0, 0.15),
            stream(3_000_000, 0.0, 0.25),
            stream(3_000_000, 0.0, 0.25),
            stream(3_000_000, 0.0, 0.25),
        ];
        assert_eq!(aggregate_mbps(&staggered), Some(384.0));
        assert_eq!(aggregate_mbps(&[]), None);
        // Byte counts no transfer could carry saturate rather than wrap.
        let absurd = [stream(u64::MAX, 0.0, 1.0), stream(u64::MAX, 0.0, 1.0)];
        assert!(aggregate_mbps(&absurd).is_some_and(f64::is_finite));
    }

    #[test]
    fn a_window_that_ends_before_zero_is_its_own_length() {
        // 6 MB over the 3 s from -5 to -2 is 16 Mbps; a window stretched
        // to zero would read 5 s and 9.6 Mbps.
        let early = [stream(3_000_000, -5.0, -3.0), stream(3_000_000, -4.0, -2.0)];
        assert_eq!(aggregate_mbps(&early), Some(16.0));
        // Across zero and after it, the same rule as ever.
        let across = [stream(3_000_000, -1.0, 1.0), stream(3_000_000, 0.0, 2.0)];
        assert_eq!(aggregate_mbps(&across), Some(16.0));
    }

    #[test]
    fn a_round_with_an_upload_missing_has_no_rate() {
        let pair = [stream(2_000_000, 0.0, 0.1), stream(2_000_000, 0.0, 0.2)];
        assert_eq!(round_mbps(&pair, true), Some(160.0));
        assert_eq!(round_mbps(&pair[..1], false), None);
    }

    #[test]
    fn fewer_rounds_than_the_floor_is_no_upload_figure() {
        assert_eq!(upload_mbps(&[]), None);
        assert_eq!(upload_mbps(&[120.0, 140.0]), None);
        assert_eq!(upload_mbps(&[100.0, 2.0, 150.0]), Some(100.0));
        assert_eq!(upload_mbps(&[10.0, 30.0, 20.0, 40.0]), Some(25.0));
    }

    #[test]
    fn a_figure_is_published_to_one_decimal_half_to_even() {
        assert_eq!(published(92.25), 92.2);
        assert_eq!(published(92.35), 92.3, "92.35 is 92.3499… in binary");
        assert_eq!(published(400.0), 400.0);
    }

    #[test]
    fn a_figure_is_said_with_a_decimal_only_under_ten() {
        assert_eq!(quote(8.44), "8.4");
        assert_eq!(quote(9.96), "10.0", "rounds up into the next band's look");
        assert_eq!(quote(10.0), "10");
        assert_eq!(quote(23.5), "24");
        assert_eq!(quote(22.5), "22", "half to even");
        assert_eq!(quote(0.25), "0.2", "half to even");
    }

    #[test]
    fn a_failure_reads_as_the_specs_words() {
        assert_eq!(
            failure_words("down:http-429").as_deref(),
            Some("last check refused by the test server: too many checks from this address")
        );
        assert_eq!(
            failure_words("down:http-503").as_deref(),
            Some("last check refused by the test server")
        );
        assert_eq!(
            failure_words("up:timeout").as_deref(),
            Some("last check timed out")
        );
        assert_eq!(
            failure_words("down:reset").as_deref(),
            Some("last check failed")
        );
        for not_one in ["", "timeout", "down:", "sideways:timeout"] {
            assert_eq!(failure_words(not_one), None, "{not_one:?}");
        }
    }
}
