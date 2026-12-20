//! Frame-rate decimation: a camera runs at its own rate, the call at the call's.

use std::time::{Duration, Instant};

/// Drops frames so the output never exceeds the target rate. Passes a frame once at least 90 %
/// of the target interval has elapsed, which keeps 30 -> 30 (jittery timestamps) lossless and
/// turns 30 -> 15 into exactly every second frame.
pub struct FramePacer {
    interval: Duration,
    last: Option<Instant>,
}

impl FramePacer {
    pub fn new(fps: u32) -> Self {
        Self { interval: Duration::from_secs(1) / fps.max(1), last: None }
    }

    pub fn should_emit(&mut self, now: Instant) -> bool {
        let due = match self.last {
            None => true,
            Some(last) => now.saturating_duration_since(last) >= self.interval.mul_f32(0.9),
        };
        if due {
            self.last = Some(now);
        }
        due
    }
}
