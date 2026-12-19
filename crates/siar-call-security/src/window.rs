//! Replay window for authenticated media frames.
//!
//! 128 wide (media reorders more than control does: a video frame is many packets).
//! **Only ever updated after a frame authenticated.** Recording a counter before the AEAD tag is
//! checked would let an unauthenticated sender push the window to the end of the sequence space
//! and make every genuine frame "too old": the same flaw `siar-crypto::ReplayGuard` documents.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowVerdict {
    Fresh,
    Duplicate,
    TooOld,
}

#[derive(Debug, Clone, Default)]
pub struct ReplayWindow {
    highest: u64,
    bitmap: u128, // bit i = (highest - i) seen
    any: bool,
}

pub const WINDOW_BITS: u64 = 128;

impl ReplayWindow {
    /// Read-only: what *would* happen. Safe to call on unauthenticated input.
    pub fn peek(&self, seq: u64) -> WindowVerdict {
        if !self.any || seq > self.highest {
            return WindowVerdict::Fresh;
        }
        let behind = self.highest - seq;
        if behind >= WINDOW_BITS {
            WindowVerdict::TooOld
        } else if self.bitmap & (1u128 << behind) != 0 {
            WindowVerdict::Duplicate
        } else {
            WindowVerdict::Fresh
        }
    }

    /// Record `seq` as seen. Call only for an authenticated frame.
    pub fn commit(&mut self, seq: u64) {
        if !self.any {
            self.any = true;
            self.highest = seq;
            self.bitmap = 1;
        } else if seq > self.highest {
            let shift = seq - self.highest;
            self.bitmap = if shift >= WINDOW_BITS { 0 } else { self.bitmap << shift };
            self.bitmap |= 1;
            self.highest = seq;
        } else if self.highest - seq < WINDOW_BITS {
            self.bitmap |= 1u128 << (self.highest - seq);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peek_never_mutates_and_commit_makes_duplicates() {
        let mut w = ReplayWindow::default();
        assert_eq!(w.peek(u64::MAX), WindowVerdict::Fresh);
        assert_eq!(w.peek(5), WindowVerdict::Fresh, "peeking a huge value did not poison the window");
        w.commit(5);
        assert_eq!(w.peek(5), WindowVerdict::Duplicate);
        assert_eq!(w.peek(4), WindowVerdict::Fresh);
        w.commit(200);
        assert_eq!(w.peek(5), WindowVerdict::TooOld);
        assert_eq!(w.peek(73), WindowVerdict::Fresh, "127 behind: inside");
        assert_eq!(w.peek(72), WindowVerdict::TooOld, "128 behind: outside");
    }

    #[test]
    fn matches_a_reference_model_on_edge_values() {
        use std::collections::BTreeSet;
        let mut x = 0xABCD_EF01_2345_6789u64;
        let mut next = || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        let mut w = ReplayWindow::default();
        let mut seen: BTreeSet<u64> = BTreeSet::new();
        let mut highest: Option<u64> = None;
        for _ in 0..50_000 {
            let base = highest.unwrap_or(1_000);
            let seq = match next() % 5 {
                0 => base.saturating_add(next() % 300),
                1 => base.saturating_sub(next() % 300),
                2 => base,
                3 => u64::MAX - next() % 3,
                _ => next() % 4,
            };
            let want = match highest {
                None => WindowVerdict::Fresh,
                Some(h) if seq > h => WindowVerdict::Fresh,
                Some(h) if h - seq >= WINDOW_BITS => WindowVerdict::TooOld,
                Some(_) if seen.contains(&seq) => WindowVerdict::Duplicate,
                Some(_) => WindowVerdict::Fresh,
            };
            assert_eq!(w.peek(seq), want, "seq {seq} highest {highest:?}");
            if want == WindowVerdict::Fresh {
                w.commit(seq);
                seen.insert(seq);
                highest = Some(highest.map_or(seq, |h| h.max(seq)));
            }
        }
    }
}

#[cfg(kani)]
mod proofs {
    use super::*;

    /// Total over all u64, and once a frame is committed the same number is never Fresh again:
    /// a replayed media frame cannot be accepted twice, whatever the sequence numbers are.
    #[kani::proof]
    fn replay_window_total_and_commit_blocks_replay() {
        let (a, b, c): (u64, u64, u64) = (kani::any(), kani::any(), kani::any());
        let mut w = ReplayWindow::default();
        w.commit(a);
        w.commit(b);
        let before = w.peek(c);
        if before == WindowVerdict::Fresh {
            w.commit(c);
            assert!(w.peek(c) != WindowVerdict::Fresh);
        }
    }

    /// `peek` is read-only by type (`&self`); this states the consequence: asking about any
    /// number never changes the answer for another.
    #[kani::proof]
    fn peeking_never_poisons() {
        let (a, x, y): (u64, u64, u64) = (kani::any(), kani::any(), kani::any());
        let mut w = ReplayWindow::default();
        w.commit(a);
        let first = w.peek(y);
        let _ = w.peek(x);
        assert!(w.peek(y) == first);
    }
}
