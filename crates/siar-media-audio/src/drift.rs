//! Clock-drift wiring for calls (Part 26): turns the two device odometers
//! (`SharedPcmBuffer::samples_delivered`, `PlaybackQueue::samples_requested`) into the single
//! number the echo canceller needs: how fast the capture clock runs against the render clock.
//!
//! The estimator itself is [`ClockDriftEstimator`]; this module adds the parts that were
//! missing: cumulative-frame bookkeeping, a lock-free hand-off between the capture and render
//! threads, and hysteresis so the resampler ratio is not nudged by estimator noise.

use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;

use crate::dsp::{relative_drift_ppm, ClockDriftEstimator};

/// 30 s least-squares window: long enough that callback burstiness averages out.
pub const WINDOW_MS: u64 = 30_000;
/// Do not touch the resampler ratio for changes smaller than this; estimator noise lives here.
pub const HYSTERESIS_PPM: f64 = 15.0;

const NONE: i64 = i64::MIN;

/// One thread publishes its estimate, the other reads it. Stored as micro-ppm in an atomic so
/// neither side ever blocks.
#[derive(Clone)]
pub struct SharedDrift(Arc<AtomicI64>);

impl Default for SharedDrift {
    fn default() -> Self {
        Self(Arc::new(AtomicI64::new(NONE)))
    }
}

impl SharedDrift {
    pub fn publish(&self, ppm: f64) {
        self.0.store((ppm * 1_000.0).round() as i64, Ordering::Relaxed);
    }
    pub fn get(&self) -> Option<f64> {
        match self.0.load(Ordering::Relaxed) {
            NONE => None,
            v => Some(v as f64 / 1_000.0),
        }
    }
}

/// Counts frames and feeds the estimator from raw odometer readings.
pub struct DriftTracker {
    est: ClockDriftEstimator,
    channels: u64,
    last_estimate: Option<f64>,
}

impl DriftTracker {
    pub fn new(device_rate: u32, channels: u16) -> Self {
        Self {
            est: ClockDriftEstimator::new(device_rate, WINDOW_MS),
            channels: u64::from(channels.max(1)),
            last_estimate: None,
        }
    }

    /// `cumulative_samples` is the interleaved odometer (all channels). Returns the newest
    /// estimate in ppm once enough history exists.
    pub fn observe(&mut self, wall_ms: u64, cumulative_samples: u64) -> Option<f64> {
        if let Some(ppm) = self.est.observe(wall_ms, cumulative_samples / self.channels) {
            self.last_estimate = Some(ppm);
        }
        self.last_estimate
    }
}

/// Decides when the capture resampler should be re-trimmed.
pub struct RelativeDrift {
    applied_ppm: f64,
}

impl Default for RelativeDrift {
    fn default() -> Self {
        Self { applied_ppm: 0.0 }
    }
}

impl RelativeDrift {
    /// Returns `Some(ppm)` only when both clocks have an estimate *and* the relative drift
    /// moved by at least [`HYSTERESIS_PPM`] since the last value handed out.
    pub fn poll(&mut self, capture_ppm: Option<f64>, render_ppm: Option<f64>) -> Option<f64> {
        let rel = relative_drift_ppm(capture_ppm?, render_ppm?);
        if (rel - self.applied_ppm).abs() >= HYSTERESIS_PPM {
            self.applied_ppm = rel;
            Some(rel)
        } else {
            None
        }
    }
    pub fn applied_ppm(&self) -> f64 {
        self.applied_ppm
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A device whose clock runs `ppm` fast, observed every 10 ms of wall time.
    fn run(tracker: &mut DriftTracker, rate: u32, ch: u16, ppm: f64, secs: u64) -> Option<f64> {
        let mut out = None;
        for step in 0..(secs * 100) {
            let wall = step * 10;
            let frames = (wall as f64 * f64::from(rate) / 1000.0 * (1.0 + ppm / 1e6)) as u64;
            out = tracker.observe(wall, frames * u64::from(ch));
        }
        out
    }

    #[test]
    fn tracker_recovers_known_drift_from_interleaved_odometer() {
        let mut t = DriftTracker::new(48_000, 2);
        let est = run(&mut t, 48_000, 2, 300.0, 20).expect("estimate after 20 s");
        assert!((est - 300.0).abs() < 20.0, "got {est}");
    }

    #[test]
    fn no_estimate_before_enough_history() {
        let mut t = DriftTracker::new(48_000, 1);
        assert!(run(&mut t, 48_000, 1, 100.0, 2).is_none());
    }

    #[test]
    fn hysteresis_ignores_noise_and_passes_real_change() {
        let mut r = RelativeDrift::default();
        assert!(r.poll(None, Some(0.0)).is_none());
        assert!(r.poll(Some(5.0), Some(0.0)).is_none(), "5 ppm is noise");
        let moved = r.poll(Some(200.0), Some(0.0)).expect("200 ppm is real");
        assert!((moved - 200.0).abs() < 0.1);
        assert!(r.poll(Some(205.0), Some(0.0)).is_none(), "5 ppm change after applying");
        assert!(r.poll(Some(0.0), Some(0.0)).is_some(), "return to zero is a real change");
    }

    #[test]
    fn shared_drift_roundtrips_and_starts_empty() {
        let s = SharedDrift::default();
        assert!(s.get().is_none());
        s.publish(-123.456);
        assert!((s.get().unwrap() + 123.456).abs() < 1e-3);
    }
}
