//! Port of `merged_stats` from `nexthopd/instruments.py` — the seated
//! instruments read as one internet leg, each counting once.

use crate::round::{fmean, round_half_even};
use crate::series::{Sample, Series, Stats};

/// Port of `instruments.merged_stats` (0.2.26).
///
/// Pooling the seated instruments' raw samples and calling `Series::stats`
/// on the pile manufactured jitter from two stable streams with different
/// base round trips, and weighted each instrument by how often it happened
/// to probe. Here each instrument's replies carry weight 1/n, percentiles
/// are the weighted nearest rank over the pool, jitter is the mean of the
/// instruments' own IPDVs, and loss is the mean of their loss rates. One
/// instrument reduces to `Series::stats` exactly.
pub fn merged_stats(sample_lists: &[Vec<Sample>]) -> Stats {
    let lists: Vec<&Vec<Sample>> = sample_lists.iter().filter(|l| !l.is_empty()).collect();
    if lists.is_empty() {
        return Series::stats(&[]);
    }
    if lists.len() == 1 {
        return Series::stats(lists[0]);
    }
    let per: Vec<Stats> = lists.iter().map(|l| Series::stats(l)).collect();
    let count: usize = per.iter().map(|p| p.count).sum();
    let losses: Vec<f64> = per.iter().map(|p| p.loss.unwrap_or(0.0)).collect();
    let loss = fmean(&losses);
    let replies: Vec<Vec<f64>> = lists
        .iter()
        .map(|l| {
            l.iter()
                .filter_map(|s| s.rtt.filter(|v| v.is_finite()))
                .collect()
        })
        .collect();
    let voiced: Vec<&Vec<f64>> = replies.iter().filter(|r| !r.is_empty()).collect();
    if voiced.is_empty() {
        return Stats {
            count,
            loss: Some(loss),
            ..Stats::default()
        };
    }
    let mut pooled: Vec<(f64, f64)> = Vec::new();
    for r in &voiced {
        let w = 1.0 / r.len() as f64;
        pooled.extend(r.iter().map(|&v| (v, w)));
    }
    pooled.sort_by(|a, b| a.0.total_cmp(&b.0));
    let total_w = voiced.len() as f64;
    let pct = |p: f64| -> f64 {
        let target = p * total_w - 1e-9;
        let mut cum = 0.0;
        for &(v, w) in &pooled {
            cum += w;
            if cum >= target {
                return v;
            }
        }
        pooled.last().unwrap().0
    };
    let jitters: Vec<f64> = per.iter().filter_map(|p| p.jitter).collect();
    // The newest reply across the lists, by timestamp.
    let mut newest: Option<Sample> = None;
    for l in &lists {
        if let Some(smp) = l.iter().rev().find(|s| s.rtt.is_some_and(f64::is_finite)) {
            if newest.is_none_or(|n| smp.t > n.t) {
                newest = Some(*smp);
            }
        }
    }
    Stats {
        count,
        loss: Some(loss),
        p50: Some(round_half_even(pct(0.5), 2)),
        p75: Some(round_half_even(pct(0.75), 2)),
        p95: Some(round_half_even(pct(0.95), 2)),
        max: Some(round_half_even(pooled.last().unwrap().0, 2)),
        jitter: Some(if jitters.is_empty() {
            0.0
        } else {
            round_half_even(fmean(&jitters), 2)
        }),
        last: newest.and_then(|s| s.rtt).map(|v| round_half_even(v, 2)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_stable_instruments_have_no_jitter() {
        // The 0.2.23 case: ICMP 3.41 ms at 500 ms, TCP 4.82 ms at 1 s.
        let icmp: Vec<Sample> = (0..60)
            .map(|i| Sample::new(i as f64 * 0.5, Some(3.41), false))
            .collect();
        let tcp: Vec<Sample> = (0..30)
            .map(|i| Sample::new(i as f64, Some(4.82), false))
            .collect();
        let st = merged_stats(&[icmp, tcp]);
        assert_eq!(st.jitter, Some(0.0));
        assert_eq!(st.count, 90);
        assert_eq!(st.loss, Some(0.0));
        // Each instrument weighs the same: the median sits between them.
        assert!(st.p50 == Some(3.41) || st.p50 == Some(4.82));
    }

    #[test]
    fn one_list_reduces_to_stats() {
        let l: Vec<Sample> = vec![
            Sample::new(0.0, Some(1.0), false),
            Sample::new(1.0, Some(3.0), false),
        ];
        assert_eq!(merged_stats(std::slice::from_ref(&l)), Series::stats(&l));
        assert_eq!(merged_stats(&[l.clone(), vec![]]), Series::stats(&l));
    }

    #[test]
    fn non_finite_rtts_do_not_panic_in_merged_stats() {
        let a = vec![
            Sample::new(1.0, Some(f64::NAN), false),
            Sample::new(2.0, Some(10.0), false),
        ];
        let b = vec![
            Sample::new(1.5, Some(20.0), false),
            Sample::new(3.0, Some(f64::INFINITY), false),
        ];
        let st = merged_stats(&[a, b]);
        assert_eq!(st.count, 4);
        assert_eq!(st.loss, Some(0.5));
        assert_eq!(st.max, Some(20.0));
        // Newest finite reply is t=2.0 (10.0); t=3.0 (Inf) is ignored.
        assert_eq!(st.last, Some(10.0));
    }
}
