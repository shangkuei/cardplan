//! Percentiles of measured times.

use std::time::Duration;

/// The nearest-rank percentile `p` (0 to 100) of `samples`: the smallest sample with at
/// least `p`% of the samples at or below it. `None` when there are no samples.
pub fn percentile(samples: &[Duration], p: f64) -> Option<Duration> {
    if samples.is_empty() {
        return None;
    }
    let mut sorted = samples.to_vec();
    sorted.sort_unstable();
    let rank = ((p / 100.0) * sorted.len() as f64).ceil() as usize;
    Some(sorted[rank.clamp(1, sorted.len()) - 1])
}

/// Milliseconds with two decimals.
pub fn ms(d: Duration) -> String {
    format!("{:.2}", d.as_secs_f64() * 1_000.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms_list(values: &[u64]) -> Vec<Duration> {
        values.iter().map(|&v| Duration::from_millis(v)).collect()
    }

    #[test]
    fn nearest_rank_percentiles() {
        let samples = ms_list(&(1..=100).rev().collect::<Vec<_>>());
        assert_eq!(percentile(&samples, 95.0), Some(Duration::from_millis(95)));
        assert_eq!(percentile(&samples, 99.0), Some(Duration::from_millis(99)));
        assert_eq!(
            percentile(&samples, 100.0),
            Some(Duration::from_millis(100))
        );
        assert_eq!(percentile(&samples, 50.0), Some(Duration::from_millis(50)));
    }

    #[test]
    fn small_sets_round_up_to_a_sample() {
        let samples = ms_list(&[10, 30, 20]);
        assert_eq!(percentile(&samples, 95.0), Some(Duration::from_millis(30)));
        assert_eq!(percentile(&samples, 0.0), Some(Duration::from_millis(10)));
        assert_eq!(percentile(&[], 95.0), None);
    }

    #[test]
    fn milliseconds_show_two_decimals() {
        assert_eq!(ms(Duration::from_micros(12_346)), "12.35");
    }
}
