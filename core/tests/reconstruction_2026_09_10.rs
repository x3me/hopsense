//! A FITTED RECONSTRUCTION of the 2026-09-10 episode. Not a replay.
//!
//! Neither runtime stores per-sample RTTs — the agent's `minute.row` and the
//! sink's `minute_rows` both hold aggregates — so the episode cannot be
//! recomputed from history. What can be done is to synthesise a sample
//! stream that satisfies the stored aggregates and drive it through the REAL
//! `merged_stats` and `score::lag_ms`, which is what this does. Every number
//! it prints is therefore conditional on the fit, and the fit is stated.
//!
//! Stored aggregates for the 18:11 minute, internet leg, device
//! d_01M22A4H789RX7VNR1FGXRK4KE:
//!
//!   count 178   p50 8.54   p75 12.46   p95 1045.92   jitter 278.15
//!   loss 0.0%   lag 429.70   lag_icmp 18.10
//!
//! The fit: 120 ICMP at 2 Hz around 8.5 ms beside 58 TCP at 1 Hz, of which
//! `k` completed only after a SYN retransmit and so landed near 1035 ms.
//!
//! Bounds on k, in order of how much they actually constrain it:
//!   jitter  k >= 15  — merged jitter is the mean of the instruments' IPDVs
//!                      and ICMP's own is ~4.6, so TCP's is ~552; 57 deltas
//!                      at 552 is a sum near 31,500 and an isolated spike
//!                      contributes ~2 x 1035. ADJACENT spikes contribute
//!                      one delta up and one down, so clustering raises k
//!                      for the same sum: 15 is a floor, not an estimate.
//!   p75     k <= 29  — at k = 30 the p75 itself blows up to ~1035.
//!   p95     k >= 6   — nearly free. `merged_stats` weights each instrument
//!                      equally, so pct(0.95) targets 1.9 of a total weight
//!                      of 2.0 and the spikes only have to push cumulative
//!                      weight past 1.9, which happens once k > 5.8. It
//!                      cannot tell 9 from 15 from 25.
//!
//! So k is in [15, 29] and the aggregates cannot narrow it further. This
//! prints the whole range rather than picking a number.

use hopsense_core::merged::merged_stats;
use hopsense_core::score::{lag_ms, responsiveness};
use hopsense_core::series::Sample;

fn s(t: f64, rtt: Option<f64>) -> Sample {
    Sample {
        t,
        rtt,
        loaded: false,
    }
}

/// 120 ICMP replies at 2 Hz, jittering gently around 8.5 ms.
fn icmp() -> Vec<Sample> {
    (0..120)
        .map(|i| s(i as f64 * 0.5, Some(8.5 + ((i % 7) as f64 - 3.0) * 0.6)))
        .collect()
}

/// 58 TCP handshakes at 1 Hz, `k` of them rescued by a retransmit.
///
/// `after` is what the classifier does to the same stream: a rescued
/// handshake is a lost packet, so it becomes `None` rather than ~1035 ms.
fn tcp(k: usize, after: bool) -> Vec<Sample> {
    (0..58)
        .map(|i| {
            let base = 9.0 + ((i % 5) as f64 - 2.0) * 1.4;
            // Spread the rescued ones through the minute rather than
            // clustering them, which is the assumption the k >= 15 floor
            // is computed under.
            let rescued =
                k > 0 && i % (58 / k.max(1)).max(1) == 0 && (i / (58 / k.max(1)).max(1)) < k;
            match (rescued, after) {
                (true, false) => s(i as f64, Some(1035.0 + base)),
                (true, true) => s(i as f64, None),
                _ => s(i as f64, Some(base)),
            }
        })
        .collect()
}

/// The stored aggregates this fit has to satisfy.
const STORED_JITTER: f64 = 278.15;
const STORED_LAG: f64 = 429.70;
const STORED_P95: f64 = 1045.92;

#[test]
fn the_episode_scores_differently_once_a_timer_stops_being_latency() {
    // Sweep k and let the stored aggregates choose it, rather than
    // asserting a number somebody picked. Merged jitter is the sharp
    // constraint here: it is an EQUALITY the fit must hit, not a bound.
    let mut best = (0usize, f64::INFINITY);
    println!("\n  fitting k against stored jitter {STORED_JITTER} and lag {STORED_LAG}:");
    for k in 5..=32 {
        let before = merged_stats(&[icmp(), tcp(k, false)]);
        let jit = before.jitter.unwrap_or(0.0);
        let lag = lag_ms(&before).unwrap_or(0.0);
        let err =
            (jit - STORED_JITTER).abs() / STORED_JITTER + (lag - STORED_LAG).abs() / STORED_LAG;
        if err < best.1 {
            best = (k, err);
        }
        if (10..=20).contains(&k) {
            println!("    k={k:<3} jitter {jit:7.2}  lag {lag:6.1}");
        }
    }
    let k = best.0;
    println!("\n  best fit: k = {k} of 58 handshakes, spikes taken as ISOLATED");

    let before = merged_stats(&[icmp(), tcp(k, false)]);
    let after = merged_stats(&[icmp(), tcp(k, true)]);
    let (lb, la) = (lag_ms(&before), lag_ms(&after));
    let (rb, ra) = (responsiveness(lb), responsiveness(la));
    println!(
        "  before  p75 {:6.2}  p95 {:7.2}  jitter {:6.2}  loss {:4.1}%  lag {:6.1}  resp {:5.1}",
        before.p75.unwrap_or(0.0),
        before.p95.unwrap_or(0.0),
        before.jitter.unwrap_or(0.0),
        before.loss.unwrap_or(0.0) * 100.0,
        lb.unwrap_or(0.0),
        rb,
    );
    println!(
        "  after   p75 {:6.2}  p95 {:7.2}  jitter {:6.2}  loss {:4.1}%  lag {:6.1}  resp {:5.1}",
        after.p75.unwrap_or(0.0),
        after.p95.unwrap_or(0.0),
        after.jitter.unwrap_or(0.0),
        after.loss.unwrap_or(0.0) * 100.0,
        la.unwrap_or(0.0),
        ra,
    );

    // The fit is only worth reading if it lands near the row it is fitting.
    let jit = before.jitter.unwrap_or(0.0);
    assert!(
        (jit - STORED_JITTER).abs() / STORED_JITTER < 0.10,
        "the reconstruction does not reproduce the stored jitter: {jit} vs {STORED_JITTER}"
    );
    assert!(
        (lb.unwrap_or(0.0) - STORED_LAG).abs() / STORED_LAG < 0.15,
        "the reconstruction does not reproduce the stored lag: {:?} vs {STORED_LAG}",
        lb
    );
    assert!(
        (before.p95.unwrap_or(0.0) - STORED_P95).abs() < 20.0,
        "the reconstruction does not reproduce the stored tail"
    );

    // What the change does, stated as invariants rather than as a target:
    // NOT a number to tune toward. The minutes charge for SYN loss, and the
    // reconstruction keeps charging for it.
    let la = la.unwrap_or(0.0);
    assert!(
        la < lb.unwrap_or(0.0) / 2.0,
        "the timer must come out of the number"
    );
    assert!(after.p95.unwrap_or(0.0) < 100.0, "and out of the tail");
    assert!(
        after.loss.unwrap_or(0.0) > 0.0,
        "the SYNs were dropping; the leg still pays"
    );
    assert!(ra > rb + 20.0, "responsiveness must rise substantially");

    // And the honest part: k is not pinned by the aggregates. Clustered
    // spikes contribute one delta up and one down, so they cost the jitter
    // budget about the same as a single isolated spike — the same stored
    // jitter admits more of them. The upper bound is p75, which blows up at
    // k = 30. Report what that uncertainty does to the answer.
    let hi = merged_stats(&[icmp(), tcp(29, true)]);
    println!(
        "  if the spikes clustered, k could reach 29 and the after-lag is {:.1} ms rather than {:.1}\n",
        lag_ms(&hi).unwrap_or(0.0),
        la
    );
}
