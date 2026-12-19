//! Security epoch (Part 28 §22).
//!
//! A monotonically-increasing counter over the lifetime of an
//! account/conversation's security state. The spec's own list of
//! advance-triggers — device revocation, group membership change,
//! identity recovery, major security incident — are all events this
//! crate doesn't itself decide to fire (that's `siar-identity-multidevice`
//! for revocation, a future group-membership crate for membership
//! changes, etc). This type only gives every layer a single, ordered
//! way to *represent* "which security generation is this", plus the one
//! operation (`advance`) that's unambiguous regardless of which caller
//! triggers it.
//!
//! `SecureMessageEnvelope` (`envelope.rs`) folds the epoch into both its
//! associated data (§15) and its nonce derivation (§17) specifically so
//! that a ciphertext from a stale epoch can never be replayed as if it
//! were current — see `envelope.rs` and `replay.rs` for how.

use serde::{Deserialize, Serialize};

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
pub struct SecurityEpoch(pub u64);

impl SecurityEpoch {
    /// The starting epoch for a freshly-provisioned identity/conversation.
    pub const fn zero() -> Self {
        Self(0)
    }

    /// Largest epoch the envelope layer can bind into a nonce (`derive_nonce` carries 4 bytes
    /// of epoch). Epochs above this are refused by `encrypt_envelope`/`decrypt_envelope`
    /// instead of being truncated, because truncation would map two epochs to one nonce.
    pub const MAX_ENVELOPE_EPOCH: u64 = u32::MAX as u64;

    /// Advance to the next epoch, or `None` if the counter is exhausted.
    ///
    /// Callers that *decide* to advance (revocation, membership change, recovery) must use
    /// this and treat `None` as "cannot advance: rekey into a fresh conversation".
    #[must_use]
    pub const fn checked_advance(self) -> Option<Self> {
        match self.0.checked_add(1) {
            Some(n) => Some(Self(n)),
            None => None,
        }
    }

    /// Advance to the next epoch, **saturating** at `u64::MAX`.
    ///
    /// The previous `self.0 + 1` panicked in debug builds and *wrapped to 0 in release*,
    /// i.e. an epoch rollback that re-opens every replay window. Saturation can never move
    /// backwards; use [`Self::checked_advance`] where exhaustion must be surfaced.
    #[must_use]
    pub const fn advance(self) -> Self {
        Self(self.0.saturating_add(1))
    }

    pub const fn as_u64(self) -> u64 {
        self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn starts_at_zero() {
        assert_eq!(SecurityEpoch::zero().as_u64(), 0);
        assert_eq!(SecurityEpoch::default(), SecurityEpoch::zero());
    }

    #[test]
    fn advance_is_monotonic() {
        let e0 = SecurityEpoch::zero();
        let e1 = e0.advance();
        let e2 = e1.advance();
        assert!(e1 > e0);
        assert!(e2 > e1);
        assert_eq!(e2.as_u64(), 2);
    }

    #[test]
    fn advance_never_wraps_or_panics_at_the_ceiling() {
        let max = SecurityEpoch(u64::MAX);
        assert_eq!(max.advance(), max, "saturates instead of wrapping to 0");
        assert_eq!(max.checked_advance(), None);
        assert_eq!(SecurityEpoch(u64::MAX - 1).checked_advance(), Some(max));
        assert_eq!(SecurityEpoch(7).checked_advance(), Some(SecurityEpoch(8)));
    }

    #[test]
    fn ordering_is_by_value() {
        let mut epochs = vec![SecurityEpoch(3), SecurityEpoch(1), SecurityEpoch(2)];
        epochs.sort();
        assert_eq!(
            epochs,
            vec![SecurityEpoch(1), SecurityEpoch(2), SecurityEpoch(3)]
        );
    }
}
