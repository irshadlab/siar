//! Machine-checked properties of the small arithmetic kernels the security argument rests on.
//!
//! Two layers, same properties:
//!
//! * `#[cfg(kani)]` — **Kani proofs** (`cargo kani -p siar-crypto`): each harness quantifies
//!   over *every* input (`kani::any()`), so a pass is a proof for the whole `u64` domain, not
//!   a sample. CI runs them (`.github/workflows/ci.yml`, job `kani`).
//! * `#[cfg(test)]` — the same statements checked against a `u128` reference model on boundary
//!   values plus a few hundred thousand pseudo-random inputs. Not a proof; it exists so the
//!   properties are exercised on every plain `cargo test` and the model-checker cannot rot.
//!
//! What is *not* here, deliberately: the AEAD, the KDF and signatures (Kani does not model
//! them, and they come from audited crates), and the OpenMLS ratchet (a dependency, verified
//! upstream). Only code *this workspace* wrote and that decides replay/nonce safety is a kernel.

#[cfg(kani)]
mod proofs {
    use crate::envelope::derive_nonce;
    use crate::epoch::SecurityEpoch;
    use crate::replay::{retained, window_verdict, WindowVerdict};

    /// §22: advancing never moves an epoch backwards, never panics, never wraps to a smaller value.
    #[kani::proof]
    fn epoch_advance_is_monotone_and_total() {
        let e = SecurityEpoch(kani::any());
        let n = e.advance();
        assert!(n >= e);
        match e.checked_advance() {
            Some(c) => {
                assert!(e.as_u64() != u64::MAX);
                assert!(c.as_u64() == e.as_u64() + 1);
                assert!(c == n);
            }
            None => {
                assert!(e.as_u64() == u64::MAX);
                assert!(n == e);
            }
        }
    }

    /// §17: `(epoch, counter) -> nonce` is injective on its domain, and the domain is exactly
    /// the epochs that fit 32 bits. Two distinct messages under one key can never share a nonce.
    #[kani::proof]
    fn nonce_derivation_is_injective_and_refuses_what_it_cannot_encode() {
        let (e1, c1): (u64, u64) = (kani::any(), kani::any());
        let (e2, c2): (u64, u64) = (kani::any(), kani::any());
        let n1 = derive_nonce(SecurityEpoch(e1), c1);
        let n2 = derive_nonce(SecurityEpoch(e2), c2);
        assert!(n1.is_ok() == (e1 <= u64::from(u32::MAX)));
        if let (Ok(a), Ok(b)) = (n1, n2) {
            if a == b {
                assert!(e1 == e2 && c1 == c2);
            }
        }
    }

    /// §16: the replay-window comparison is total over all `u64` and says what it means.
    #[kani::proof]
    fn replay_window_verdict_is_total_and_exact() {
        let (counter, highest, window): (u64, u64, u64) = (kani::any(), kani::any(), kani::any());
        match window_verdict(counter, highest, window) {
            WindowVerdict::Ahead => assert!(counter > highest),
            WindowVerdict::TooOld => {
                assert!(counter < highest);
                assert!(u128::from(highest) - u128::from(counter) > u128::from(window));
            }
            WindowVerdict::InWindow => {
                assert!(counter <= highest);
                assert!(u128::from(highest) - u128::from(counter) <= u128::from(window));
            }
        }
    }

    /// The dedup set keeps exactly the counters the verdict would still accept, so memory is
    /// bounded by `window + 1` entries and nothing acceptable is ever forgotten early.
    #[kani::proof]
    fn replay_retention_agrees_with_verdict() {
        let (counter, highest, window): (u64, u64, u64) = (kani::any(), kani::any(), kani::any());
        kani::assume(counter <= highest);
        assert!(retained(counter, highest, window) == (window_verdict(counter, highest, window) != WindowVerdict::TooOld));
    }
}

#[cfg(test)]
mod reference_model {
    use crate::envelope::derive_nonce;
    use crate::epoch::SecurityEpoch;
    use crate::replay::{retained, window_verdict, WindowVerdict};

    struct Xorshift(u64);
    impl Xorshift {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        /// Skewed toward the edges, where overflow lives.
        fn edgy(&mut self) -> u64 {
            match self.next() % 6 {
                0 => 0,
                1 => u64::MAX - self.next() % 4,
                2 => self.next() % 8,
                3 => u64::from(u32::MAX) + self.next() % 4 - 2,
                _ => self.next(),
            }
        }
    }

    #[test]
    fn window_verdict_matches_u128_reference() {
        let mut r = Xorshift(0x1234_5678_9ABC_DEF1);
        for _ in 0..300_000 {
            let (c, h, w) = (r.edgy(), r.edgy(), r.edgy());
            let got = window_verdict(c, h, w);
            let want = if c > h {
                WindowVerdict::Ahead
            } else if u128::from(h) - u128::from(c) > u128::from(w) {
                WindowVerdict::TooOld
            } else {
                WindowVerdict::InWindow
            };
            assert_eq!(got, want, "c={c} h={h} w={w}");
            if c <= h {
                assert_eq!(retained(c, h, w), want != WindowVerdict::TooOld);
            }
        }
    }

    #[test]
    fn nonce_is_injective_on_sampled_pairs_and_total_exactly_on_u32_epochs() {
        let mut r = Xorshift(0xDEAD_BEEF_CAFE_F00D);
        for _ in 0..300_000 {
            let (e1, c1, e2, c2) = (r.edgy(), r.edgy(), r.edgy(), r.edgy());
            let a = derive_nonce(SecurityEpoch(e1), c1);
            let b = derive_nonce(SecurityEpoch(e2), c2);
            assert_eq!(a.is_ok(), e1 <= u64::from(u32::MAX));
            if let (Ok(a), Ok(b)) = (a, b) {
                assert_eq!(a == b, e1 == e2 && c1 == c2);
            }
        }
    }

    #[test]
    fn epoch_advance_matches_reference() {
        for e in [0, 1, u64::from(u32::MAX), u64::MAX - 1, u64::MAX] {
            let ep = SecurityEpoch(e);
            assert_eq!(ep.checked_advance().map(SecurityEpoch::as_u64), e.checked_add(1));
            assert_eq!(ep.advance().as_u64(), e.saturating_add(1));
        }
    }
}
