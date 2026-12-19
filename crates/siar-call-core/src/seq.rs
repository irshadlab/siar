//! Sequence windows and the keyframe-request limiter (§86, §207).

/// What to do with a control frame's sequence number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeqVerdict {
    Fresh,
    /// Already processed: do not apply again, but do re-acknowledge (the sender may have lost
    /// our ack, and will retransmit until it gets one).
    Duplicate,
    /// Older than the window: treated like a duplicate.
    TooOld,
}

/// 64-frame sliding window: tolerates reordering, rejects replays.
#[derive(Debug, Clone, Default)]
pub struct SeqWindow {
    highest: u64,
    bitmap: u64, // bit i set = (highest - i) was seen
    any: bool,
}

impl SeqWindow {
    pub fn check(&mut self, seq: u64) -> SeqVerdict {
        if !self.any {
            self.any = true;
            self.highest = seq;
            self.bitmap = 1;
            return SeqVerdict::Fresh;
        }
        if seq > self.highest {
            let shift = seq - self.highest;
            self.bitmap = if shift >= 64 { 0 } else { self.bitmap << shift };
            self.bitmap |= 1;
            self.highest = seq;
            return SeqVerdict::Fresh;
        }
        let behind = self.highest - seq;
        if behind >= 64 {
            return SeqVerdict::TooOld;
        }
        let bit = 1u64 << behind;
        if self.bitmap & bit != 0 {
            SeqVerdict::Duplicate
        } else {
            self.bitmap |= bit;
            SeqVerdict::Fresh
        }
    }
}

/// Keyframe requests cost the *sender* a large frame, so a decoder that keeps failing must not
/// be able to turn into a request storm that starves audio (§207). The interval between
/// allowed requests doubles while requests keep coming and resets after a quiet period.
#[derive(Debug, Clone)]
pub struct KeyframeLimiter {
    last_allowed: Option<u64>,
    interval_ms: u64,
}

impl Default for KeyframeLimiter {
    fn default() -> Self {
        Self { last_allowed: None, interval_ms: Self::BASE_MS }
    }
}

impl KeyframeLimiter {
    pub const BASE_MS: u64 = 500;
    pub const MAX_MS: u64 = 4_000;

    pub fn allow(&mut self, now: u64) -> bool {
        match self.last_allowed {
            None => {
                self.last_allowed = Some(now);
                true
            }
            Some(last) if now >= last.saturating_add(self.interval_ms) => {
                // another request soon after the previous allowed one: it is a storm, back off
                self.interval_ms = if now - last < self.interval_ms * 2 { (self.interval_ms * 2).min(Self::MAX_MS) } else { Self::BASE_MS };
                self.last_allowed = Some(now);
                true
            }
            Some(_) => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_accepts_reordering_rejects_replay_and_old() {
        let mut w = SeqWindow::default();
        assert_eq!(w.check(10), SeqVerdict::Fresh);
        assert_eq!(w.check(12), SeqVerdict::Fresh);
        assert_eq!(w.check(11), SeqVerdict::Fresh, "reordered but new");
        assert_eq!(w.check(11), SeqVerdict::Duplicate);
        assert_eq!(w.check(12), SeqVerdict::Duplicate);
        assert_eq!(w.check(200), SeqVerdict::Fresh);
        assert_eq!(w.check(10), SeqVerdict::TooOld);
        assert_eq!(w.check(137), SeqVerdict::Fresh, "63 behind: still inside");
        assert_eq!(w.check(136), SeqVerdict::TooOld, "64 behind: just outside");
        assert_eq!(w.check(138), SeqVerdict::Fresh);
        assert_eq!(w.check(138), SeqVerdict::Duplicate);
    }

    #[test]
    fn window_arithmetic_is_total_over_u64() {
        let mut w = SeqWindow::default();
        for s in [0, u64::MAX, u64::MAX - 1, 1, u64::MAX - 63, u64::MAX - 64, 0] {
            let _ = w.check(s);
        }
        assert_eq!(w.check(u64::MAX), SeqVerdict::Duplicate);
    }

    #[test]
    fn keyframe_storm_is_bounded_and_backs_off() {
        let mut k = KeyframeLimiter::default();
        let allowed = (0..100).filter(|i| k.allow(i * 10)).count();
        assert!(allowed <= 2, "{allowed} requests in one second");
        // a persistent failure for 30 s asks far less than every 500 ms
        let mut k = KeyframeLimiter::default();
        let allowed = (0..3_000).filter(|i| k.allow(i * 10)).count();
        assert!(allowed < 20, "{allowed} requests in 30 s");
        // after a quiet period it is responsive again
        assert!(k.allow(1_000_000));
        assert!(!k.allow(1_000_100));
        assert!(k.allow(1_000_600));
    }
}

#[cfg(kani)]
mod proofs {
    use super::*;

    /// The window arithmetic is total over all u64 (the original `counter + window` style
    /// overflow cannot occur) and a sequence number accepted once is never accepted again.
    #[kani::proof]
    fn seq_window_total_and_never_accepts_a_number_twice() {
        let (a, b, c): (u64, u64, u64) = (kani::any(), kani::any(), kani::any());
        let mut w = SeqWindow::default();
        let _ = w.check(a);
        let _ = w.check(b);
        if w.check(c) == SeqVerdict::Fresh {
            assert!(w.check(c) != SeqVerdict::Fresh);
        }
    }
}
