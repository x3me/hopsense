//! Arithmetic that must match the reference bit for bit.
//!
//! The reference is Python, whose `round()` is round-half-to-even on the
//! exact binary value, whose `statistics.median` averages the two middle
//! values, and whose `statistics.fmean` sums exactly (`math.fsum`) before
//! dividing. Each has a look-alike in Rust that behaves differently in the
//! last place, and the golden vectors are only as good as this module.

/// Port of Python's `round(x, n)`: round half to even on the exact value.
///
/// Rust's `f64::round` rounds half away from zero, so `2.5` would become
/// `3` where the reference says `2`. The formatter, however, is correctly
/// rounded with ties to even on the exact decimal expansion of the binary
/// value, which is precisely Python's rule; formatting and parsing back is
/// therefore the faithful implementation, not a shortcut.
pub fn round_half_even(x: f64, decimals: usize) -> f64 {
    if !x.is_finite() {
        return x;
    }
    let s = format!("{:.*}", decimals, x);
    let v: f64 = s.parse().unwrap_or(x);
    // Python never returns -0.0 from round() of a value that rounds to zero
    // ... except it does (round(-0.001, 2) == -0.0). Keep the sign; JSON
    // serialises -0.0 as "-0.0" and the vectors compare numerically.
    v
}

/// `int(round(x))` in the reference: half to even, to an integer.
pub fn round_to_int(x: f64) -> i64 {
    round_half_even(x, 0) as i64
}

/// Port of `statistics.median` on an already-sorted, non-empty slice.
pub fn median(sorted: &[f64]) -> f64 {
    let n = sorted.len();
    debug_assert!(n > 0);
    if n % 2 == 1 {
        sorted[n / 2]
    } else {
        (sorted[n / 2 - 1] + sorted[n / 2]) / 2.0
    }
}

/// Port of `math.fsum`: exactly rounded sum (Shewchuk's algorithm, as in
/// CPython's `mathmodule.c`). Overflow handling is omitted; the inputs here
/// are milliseconds.
pub fn fsum(values: &[f64]) -> f64 {
    let mut partials: Vec<f64> = Vec::new();
    for &x in values {
        let mut x = x;
        let mut i = 0;
        for j in 0..partials.len() {
            let mut y = partials[j];
            if x.abs() < y.abs() {
                std::mem::swap(&mut x, &mut y);
            }
            let hi = x + y;
            let lo = y - (hi - x);
            if lo != 0.0 {
                partials[i] = lo;
                i += 1;
            }
            x = hi;
        }
        partials.truncate(i);
        if x != 0.0 {
            partials.push(x);
        }
    }
    // Sum from the smallest partial up, with the half-way rounding rule
    // CPython applies to the last two partials.
    let mut hi = 0.0f64;
    if let Some((&last, rest)) = partials.split_last() {
        hi = last;
        let mut rest = rest.to_vec();
        let mut lo = 0.0f64;
        while let Some(y) = rest.pop() {
            let x = hi;
            hi = x + y;
            let yr = hi - x;
            lo = y - yr;
            if lo != 0.0 {
                break;
            }
        }
        if !rest.is_empty()
            && ((lo < 0.0 && *rest.last().unwrap() < 0.0)
                || (lo > 0.0 && *rest.last().unwrap() > 0.0))
        {
            let y = lo * 2.0;
            let x = hi + y;
            let yr = x - hi;
            if y == yr {
                hi = x;
            }
        }
    }
    hi
}

/// Port of `statistics.fmean` on a non-empty slice.
pub fn fmean(values: &[f64]) -> f64 {
    debug_assert!(!values.is_empty());
    fsum(values) / values.len() as f64
}

/// Plain `sum(values) / len(values)` — the reference uses the naive sum in
/// `score.index`, and a compensated one there would move a tie.
pub fn naive_mean(values: &[f64]) -> f64 {
    debug_assert!(!values.is_empty());
    values.iter().sum::<f64>() / values.len() as f64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn python_round_cases() {
        // Every pair checked against CPython 3.
        assert_eq!(round_half_even(9.125, 2), 9.12);
        assert_eq!(round_half_even(2.5, 0), 2.0);
        assert_eq!(round_half_even(3.5, 0), 4.0);
        assert_eq!(round_half_even(0.125, 2), 0.12);
        assert_eq!(round_half_even(2.675, 2), 2.67);
        assert_eq!(round_half_even(1.005, 2), 1.0);
        assert_eq!(round_half_even(0.5, 0), 0.0);
        assert_eq!(round_half_even(-2.5, 0), -2.0);
        assert_eq!(round_half_even(10.375, 2), 10.38);
        assert_eq!(round_to_int(7.5), 8);
        assert_eq!(round_to_int(6.5), 6);
    }

    #[test]
    fn median_and_means() {
        assert_eq!(median(&[1.0, 2.0, 3.0]), 2.0);
        assert_eq!(median(&[1.0, 2.0, 3.0, 4.0]), 2.5);
        assert_eq!(fmean(&[0.1, 0.2, 0.3]), 0.19999999999999998); // as CPython
        // fsum is exact where the naive sum is not.
        assert_eq!(fsum(&[1e100, 1.0, -1e100]), 1.0);
        assert_eq!(fsum(&[0.1; 10]), 1.0);
    }
}
