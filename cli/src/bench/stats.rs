//! The numbers a benchmark reports about its samples (design section 11, `summary` record).

/// What a set of samples looked like.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Summary {
    /// The number of samples the numbers below are about.
    pub count: usize,
    /// The smallest value.
    pub min: u64,
    /// The median.
    pub p50: u64,
    /// The 95th percentile.
    pub p95: u64,
    /// The 99th percentile.
    pub p99: u64,
    /// The largest value.
    pub max: u64,
}

/// The value at a percentile by the nearest-rank method: the smallest value with at least `p` percent of the values
/// at or below it. It always returns a value that was measured, never an interpolation between two.
///
/// * `sorted` - the values, smallest first; must not be empty.
/// * `p` - the percentile, from 0 to 100.
// TEST:bench_stats[percentiles_are_nearest_rank]
pub fn percentile(sorted: &[u64], p: f64) -> u64 {
    let rank = ((p / 100.0) * sorted.len() as f64).ceil() as usize;
    sorted[rank.clamp(1, sorted.len()) - 1]
}

/// Summarizes values.
///
/// * `values` - the values in any order.
///
/// Returns `None` when there are none.
// TEST:bench_stats[percentiles_are_nearest_rank, nothing_to_summarize]
pub fn summarize(values: &[u64]) -> Option<Summary> {
    if values.is_empty() {
        return None;
    }
    let mut sorted = values.to_vec();
    sorted.sort_unstable();
    Some(Summary {
        count: sorted.len(),
        min: sorted[0],
        p50: percentile(&sorted, 50.0),
        p95: percentile(&sorted, 95.0),
        p99: percentile(&sorted, 99.0),
        max: sorted[sorted.len() - 1],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The nearest-rank percentile of 1..=100 is the number itself, and small sets never read out of range.
    // TEST:bench_stats[percentiles_are_nearest_rank]
    #[test]
    fn percentiles_are_nearest_rank() {
        let values: Vec<u64> = (1..=100).collect();
        let s = summarize(&values).unwrap();
        assert_eq!(
            (s.count, s.min, s.p50, s.p95, s.p99, s.max),
            (100, 1, 50, 95, 99, 100)
        );
        let one = summarize(&[7]).unwrap();
        assert_eq!((one.p50, one.p95, one.p99), (7, 7, 7));
        // The order of the input does not matter.
        let shuffled = summarize(&[30, 10, 20]).unwrap();
        assert_eq!((shuffled.min, shuffled.p50, shuffled.max), (10, 20, 30));
        assert_eq!(percentile(&[1, 2, 3, 4], 0.0), 1);
    }

    /// No values, no summary.
    // TEST:bench_stats[nothing_to_summarize]
    #[test]
    fn nothing_to_summarize() {
        assert_eq!(summarize(&[]), None);
    }
}
