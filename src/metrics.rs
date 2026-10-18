//! Lock-free latency histograms and operation counters.
//!
//! Recording costs a few atomic increments, so it stays on in production.
//! Latencies go into power-of-two buckets of microseconds; a percentile is the
//! upper bound of the bucket it falls in, so it is accurate to within a factor
//! of two and never under-reports.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// Bucket `i` counts latencies below `2^i` microseconds (bucket 0 is < 1 µs).
const BUCKETS: usize = 40;

/// A histogram of durations safe to update from many threads.
#[derive(Debug)]
pub struct Histogram {
    buckets: [AtomicU64; BUCKETS],
    count: AtomicU64,
    sum_micros: AtomicU64,
    max_micros: AtomicU64,
}

impl Default for Histogram {
    fn default() -> Self {
        Self::new()
    }
}

/// A point-in-time summary of a [`Histogram`], in whole microseconds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LatencySummary {
    pub count: u64,
    pub mean_micros: u64,
    pub p50_micros: u64,
    pub p99_micros: u64,
    pub max_micros: u64,
}

impl Histogram {
    pub fn new() -> Self {
        Histogram {
            buckets: std::array::from_fn(|_| AtomicU64::new(0)),
            count: AtomicU64::new(0),
            sum_micros: AtomicU64::new(0),
            max_micros: AtomicU64::new(0),
        }
    }

    fn bucket_for(micros: u64) -> usize {
        ((u64::BITS - micros.leading_zeros()) as usize).min(BUCKETS - 1)
    }

    /// Record one observation.
    pub fn record(&self, elapsed: Duration) {
        let micros = u64::try_from(elapsed.as_micros()).unwrap_or(u64::MAX);
        self.record_micros(micros);
    }

    pub fn record_micros(&self, micros: u64) {
        self.buckets[Self::bucket_for(micros)].fetch_add(1, Ordering::Relaxed);
        self.count.fetch_add(1, Ordering::Relaxed);
        self.sum_micros.fetch_add(micros, Ordering::Relaxed);
        self.max_micros.fetch_max(micros, Ordering::Relaxed);
    }

    pub fn count(&self) -> u64 {
        self.count.load(Ordering::Relaxed)
    }

    /// Upper bound, in microseconds, below which `fraction` of observations fall.
    pub fn percentile_micros(&self, fraction: f64) -> u64 {
        let total = self.count();
        if total == 0 {
            return 0;
        }
        let wanted = ((total as f64 * fraction.clamp(0.0, 1.0)).ceil() as u64).max(1);
        let mut seen = 0;
        for (i, bucket) in self.buckets.iter().enumerate() {
            seen += bucket.load(Ordering::Relaxed);
            if seen >= wanted {
                let upper = if i == 0 { 1 } else { 1u64 << i };
                return upper.min(self.max_micros.load(Ordering::Relaxed).max(1));
            }
        }
        self.max_micros.load(Ordering::Relaxed)
    }

    pub fn summary(&self) -> LatencySummary {
        let count = self.count();
        LatencySummary {
            count,
            mean_micros: self
                .sum_micros
                .load(Ordering::Relaxed)
                .checked_div(count)
                .unwrap_or(0),
            p50_micros: self.percentile_micros(0.50),
            p99_micros: self.percentile_micros(0.99),
            max_micros: self.max_micros.load(Ordering::Relaxed),
        }
    }
}

impl std::fmt::Display for LatencySummary {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "n={} mean={}us p50<={}us p99<={}us max={}us",
            self.count, self.mean_micros, self.p50_micros, self.p99_micros, self.max_micros
        )
    }
}

/// Everything a database measures about itself.
#[derive(Debug, Default)]
pub struct Metrics {
    pub put: Histogram,
    pub get: Histogram,
    pub delete: Histogram,
    pub write_batch: Histogram,
    pub flush: Histogram,
    pub compaction: Histogram,
    pub bytes_flushed: AtomicU64,
    pub compaction_bytes_read: AtomicU64,
    pub compaction_bytes_written: AtomicU64,
}

/// Plain-data copy of [`Metrics`] carried inside [`crate::Stats`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MetricsSnapshot {
    pub put: LatencySummary,
    pub get: LatencySummary,
    pub delete: LatencySummary,
    pub write_batch: LatencySummary,
    pub flush: LatencySummary,
    pub compaction: LatencySummary,
    pub bytes_flushed: u64,
    pub compaction_bytes_read: u64,
    pub compaction_bytes_written: u64,
}

impl MetricsSnapshot {
    /// Compaction write amplification: bytes written per byte flushed.
    /// Zero until something has been flushed.
    pub fn write_amplification(&self) -> f64 {
        if self.bytes_flushed == 0 {
            return 0.0;
        }
        (self.bytes_flushed + self.compaction_bytes_written) as f64 / self.bytes_flushed as f64
    }
}

impl Metrics {
    pub fn snapshot(&self) -> MetricsSnapshot {
        MetricsSnapshot {
            put: self.put.summary(),
            get: self.get.summary(),
            delete: self.delete.summary(),
            write_batch: self.write_batch.summary(),
            flush: self.flush.summary(),
            compaction: self.compaction.summary(),
            bytes_flushed: self.bytes_flushed.load(Ordering::Relaxed),
            compaction_bytes_read: self.compaction_bytes_read.load(Ordering::Relaxed),
            compaction_bytes_written: self.compaction_bytes_written.load(Ordering::Relaxed),
        }
    }

    pub fn add(counter: &AtomicU64, n: u64) {
        counter.fetch_add(n, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn empty_histogram_is_all_zero() {
        let h = Histogram::new();
        assert_eq!(h.summary(), LatencySummary::default());
        assert_eq!(h.percentile_micros(0.99), 0);
    }

    #[test]
    fn buckets_are_powers_of_two() {
        assert_eq!(Histogram::bucket_for(0), 0);
        assert_eq!(Histogram::bucket_for(1), 1);
        assert_eq!(Histogram::bucket_for(2), 2);
        assert_eq!(Histogram::bucket_for(3), 2);
        assert_eq!(Histogram::bucket_for(4), 3);
        assert_eq!(Histogram::bucket_for(1023), 10);
        assert_eq!(Histogram::bucket_for(1024), 11);
        assert_eq!(Histogram::bucket_for(u64::MAX), BUCKETS - 1);
    }

    #[test]
    fn percentiles_bound_the_true_value_within_a_factor_of_two() {
        let h = Histogram::new();
        for micros in 1..=1000u64 {
            h.record_micros(micros);
        }
        let s = h.summary();
        assert_eq!(s.count, 1000);
        assert_eq!(s.mean_micros, 500);
        assert_eq!(s.max_micros, 1000);
        // True p50 is 500 and p99 is 990; the estimate is the bucket's upper bound.
        assert!((500..=1024).contains(&s.p50_micros), "{s}");
        assert!((990..=1000).contains(&s.p99_micros), "{s}");
        assert!(s.p50_micros <= s.p99_micros && s.p99_micros <= s.max_micros);
    }

    #[test]
    fn a_single_slow_outlier_moves_only_the_tail() {
        let h = Histogram::new();
        for _ in 0..999 {
            h.record_micros(10);
        }
        h.record_micros(50_000);
        let s = h.summary();
        assert!(s.p50_micros <= 16, "{s}");
        assert!(s.p99_micros <= 16, "p99 ignores one outlier in 1000: {s}");
        assert_eq!(s.max_micros, 50_000);
        assert!(h.percentile_micros(1.0) >= 32_768);
    }

    #[test]
    fn durations_convert_and_saturate() {
        let h = Histogram::new();
        h.record(Duration::from_millis(3));
        h.record(Duration::from_nanos(400));
        assert_eq!(h.count(), 2);
        assert_eq!(h.summary().max_micros, 3000);
        h.record(Duration::MAX);
        assert_eq!(h.summary().max_micros, u64::MAX);
    }

    #[test]
    fn concurrent_recording_loses_nothing() {
        let h = Arc::new(Histogram::new());
        let threads: Vec<_> = (0..8)
            .map(|t| {
                let h = Arc::clone(&h);
                std::thread::spawn(move || {
                    for i in 0..5000u64 {
                        h.record_micros(i % 100 + t);
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        assert_eq!(h.count(), 40_000);
    }

    #[test]
    fn write_amplification_is_flush_plus_compaction_over_flush() {
        let mut m = MetricsSnapshot::default();
        assert_eq!(m.write_amplification(), 0.0);
        m.bytes_flushed = 100;
        m.compaction_bytes_written = 250;
        assert_eq!(m.write_amplification(), 3.5);
    }

    #[test]
    fn snapshot_reflects_counters() {
        let m = Metrics::default();
        m.get.record_micros(5);
        Metrics::add(&m.bytes_flushed, 7);
        Metrics::add(&m.compaction_bytes_read, 9);
        let s = m.snapshot();
        assert_eq!(s.get.count, 1);
        assert_eq!((s.bytes_flushed, s.compaction_bytes_read), (7, 9));
        assert_eq!(s.put.count, 0);
    }
}
