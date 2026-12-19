//! Replay protection (Part 28 §16).
//!
//! §16's own requirement is specific: "the same ciphertext arriving
//! through direct, relay, DTN, and multipath must remain one logical
//! message." That rules out a naive strictly-increasing-counter check
//! (`reject if counter <= highest_seen`) — this workspace's own
//! multipath/DTN design means a duplicate of an *older* message can
//! legitimately arrive after a newer one (a DTN carrier delivering a
//! bundle that raced a faster direct path, or a multipath duplicate
//! arriving on a slower link after the primary copy already landed).
//! `ReplayGuard` instead keeps a bounded sliding window of counters
//! already accepted and only rejects exact duplicates within it, or
//! anything so far behind the window that it can no longer be verified
//! either way — matching §16's own listed inputs (message IDs, ratchet
//! counters, bounded replay windows, security epochs).

use std::collections::{HashMap, HashSet};

use siar_domain::{ConversationId, DeviceId};

use crate::envelope::SecureMessageEnvelope;
use crate::epoch::SecurityEpoch;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ReplayError {
    #[error("counter already seen for this conversation/sender/epoch")]
    Duplicate,
    #[error("counter is older than this guard's replay window and can no longer be verified")]
    TooOld,
    #[error("too many distinct (conversation, sender, epoch) streams tracked; refusing a new one")]
    StreamLimit,
}

/// Outcome of comparing a counter with the window, as a pure function of three integers.
/// Separate from the `HashMap` bookkeeping so the arithmetic can be model-checked (Kani) over
/// *all* `u64` inputs: the original `counter + window < highest` overflowed for attacker-chosen
/// counters (panic in debug, wrong answer in release).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowVerdict {
    /// Counter is ahead of everything seen: advances the window.
    Ahead,
    /// Counter is behind the newest but still inside the window: accept once.
    InWindow,
    /// Counter is so far behind that it can no longer be verified either way.
    TooOld,
}

pub const fn window_verdict(counter: u64, highest_seen: u64, window: u64) -> WindowVerdict {
    if counter > highest_seen {
        WindowVerdict::Ahead
    } else if highest_seen - counter > window {
        WindowVerdict::TooOld
    } else {
        WindowVerdict::InWindow
    }
}

/// Whether an already-seen counter stays in the dedup set once `highest_seen` has moved.
pub const fn retained(counter: u64, highest_seen: u64, window: u64) -> bool {
    highest_seen.saturating_sub(counter) <= window
}

/// Default cap on distinct streams. A stream key is built from envelope fields, which an
/// attacker controls until authentication succeeds, so the map must not grow without bound.
pub const DEFAULT_MAX_STREAMS: usize = 4_096;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct StreamKey {
    conversation: ConversationId,
    sender_device: DeviceId,
    epoch: SecurityEpoch,
}

#[derive(Default)]
struct StreamState {
    highest_seen: u64,
    // Only counters within `[highest_seen - window, highest_seen]` are
    // ever kept — see `prune`. Bounded by `window_size`, not by message
    // volume, so this can't grow without limit for a long-lived stream.
    seen_in_window: HashSet<u64>,
}

/// One guard instance is meant to be scoped to a single local device's
/// receive path (it has no notion of "which device is receiving" itself
/// — that's implicit in which `ReplayGuard` instance a caller uses).
/// Tracks state per `(conversation, sender_device, epoch)` so that a
/// new epoch — e.g. after a device revocation — naturally starts that
/// stream's counter space fresh, since a genuinely new epoch's
/// `StreamKey` has never been seen before.
pub struct ReplayGuard {
    window_size: u64,
    max_streams: usize,
    streams: HashMap<StreamKey, StreamState>,
}

impl ReplayGuard {
    /// `window_size` is how far behind the highest counter seen so far
    /// a counter may still legitimately arrive (e.g. via a slow DTN
    /// path) and be accepted. Too small and legitimate delayed/
    /// multipath deliveries get rejected as `TooOld`; too large and the
    /// per-stream memory/dedup-set cost grows. The spec gives no
    /// concrete number — this is a caller-tunable policy, not a fixed
    /// constant this crate bakes in.
    pub fn new(window_size: u64) -> Self {
        Self::with_limits(window_size, DEFAULT_MAX_STREAMS)
    }

    pub fn with_limits(window_size: u64, max_streams: usize) -> Self {
        Self {
            window_size,
            max_streams,
            streams: HashMap::new(),
        }
    }

    fn key(envelope: &SecureMessageEnvelope) -> StreamKey {
        StreamKey {
            conversation: envelope.conversation,
            sender_device: envelope.sender_device,
            epoch: envelope.epoch,
        }
    }

    /// Read-only check: would this envelope be accepted right now? Changes **no state**, so an
    /// unauthenticated sender cannot influence the guard with it. Pair with [`Self::commit`]
    /// after `decrypt_envelope` has succeeded.
    pub fn check(&self, envelope: &SecureMessageEnvelope) -> Result<(), ReplayError> {
        match self.streams.get(&Self::key(envelope)) {
            None if self.streams.len() >= self.max_streams => Err(ReplayError::StreamLimit),
            None => Ok(()),
            Some(st) => match window_verdict(envelope.counter, st.highest_seen, self.window_size) {
                WindowVerdict::TooOld => Err(ReplayError::TooOld),
                WindowVerdict::InWindow if st.seen_in_window.contains(&envelope.counter) => {
                    Err(ReplayError::Duplicate)
                }
                _ => Ok(()),
            },
        }
    }

    /// Records an envelope **that has already authenticated** (AEAD tag verified). Recording
    /// before authentication lets anyone who can send one packet with `counter = u64::MAX`
    /// push `highest_seen` to the ceiling and make every genuine message `TooOld`.
    pub fn commit(&mut self, envelope: &SecureMessageEnvelope) -> Result<(), ReplayError> {
        self.check(envelope)?;
        self.check_and_record(envelope)
    }

    /// Checks whether `envelope` is new (not a replay within this
    /// guard's window) and, if so, records it as seen. Does **not**
    /// verify authenticity — call this alongside (either before or
    /// after) `decrypt_envelope`, not as a substitute for it. Checking
    /// before decrypt avoids doing AEAD work for a ciphertext that
    /// would be rejected as a replay anyway; checking after avoids
    /// letting an attacker who can't forge a valid envelope still
    /// influence this guard's state. Either order is safe from a
    /// correctness standpoint since this guard makes no confidentiality
    /// claim of its own — this crate checks before, since it's cheaper.
    pub fn check_and_record(
        &mut self,
        envelope: &SecureMessageEnvelope,
    ) -> Result<(), ReplayError> {
        let key = Self::key(envelope);
        if !self.streams.contains_key(&key) && self.streams.len() >= self.max_streams {
            return Err(ReplayError::StreamLimit);
        }
        let window_size = self.window_size;
        let state = self.streams.entry(key).or_default();
        let counter = envelope.counter;

        let verdict = window_verdict(counter, state.highest_seen, window_size);
        if verdict == WindowVerdict::TooOld {
            return Err(ReplayError::TooOld);
        }
        if !state.seen_in_window.insert(counter) {
            return Err(ReplayError::Duplicate);
        }
        if verdict == WindowVerdict::Ahead {
            state.highest_seen = counter;
            let highest = state.highest_seen;
            state
                .seen_in_window
                .retain(|&c| retained(c, highest, window_size));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::epoch::SecurityEpoch;
    use bytes::Bytes;
    use siar_domain::MessageId;

    fn envelope_with_counter(
        conversation: ConversationId,
        sender: DeviceId,
        epoch: SecurityEpoch,
        counter: u64,
    ) -> SecureMessageEnvelope {
        SecureMessageEnvelope {
            conversation,
            sender_device: sender,
            message_id: MessageId::new(),
            epoch,
            counter,
            ciphertext: Bytes::new(),
            authentication: crate::envelope::AuthenticationTag([0u8; 16]),
        }
    }

    #[test]
    fn first_message_is_accepted() {
        let mut guard = ReplayGuard::new(16);
        let e = envelope_with_counter(
            ConversationId::new(),
            DeviceId::new(),
            SecurityEpoch::zero(),
            0,
        );
        assert!(guard.check_and_record(&e).is_ok());
    }

    #[test]
    fn exact_duplicate_is_rejected() {
        let mut guard = ReplayGuard::new(16);
        let conversation = ConversationId::new();
        let sender = DeviceId::new();
        let epoch = SecurityEpoch::zero();

        let e = envelope_with_counter(conversation, sender, epoch, 5);
        assert!(guard.check_and_record(&e).is_ok());
        // Same conversation/sender/epoch/counter arriving a second time
        // (e.g. delivered via both a direct path and a DTN bundle).
        let e_again = envelope_with_counter(conversation, sender, epoch, 5);
        assert_eq!(
            guard.check_and_record(&e_again),
            Err(ReplayError::Duplicate)
        );
    }

    #[test]
    fn reordered_delivery_within_window_is_accepted_once() {
        let mut guard = ReplayGuard::new(16);
        let conversation = ConversationId::new();
        let sender = DeviceId::new();
        let epoch = SecurityEpoch::zero();

        // Message 10 arrives first (e.g. over a fast direct link),
        // then message 3 arrives late (e.g. over a slower DTN path).
        // Both are legitimate, distinct messages and must both be
        // accepted despite arriving out of counter order.
        let ten = envelope_with_counter(conversation, sender, epoch, 10);
        let three = envelope_with_counter(conversation, sender, epoch, 3);
        assert!(guard.check_and_record(&ten).is_ok());
        assert!(guard.check_and_record(&three).is_ok());
    }

    #[test]
    fn counter_far_behind_the_window_is_too_old() {
        let mut guard = ReplayGuard::new(4);
        let conversation = ConversationId::new();
        let sender = DeviceId::new();
        let epoch = SecurityEpoch::zero();

        let recent = envelope_with_counter(conversation, sender, epoch, 100);
        assert!(guard.check_and_record(&recent).is_ok());

        // 100 - 4 = 96 is the oldest counter still inside the window;
        // 90 is well outside it.
        let stale = envelope_with_counter(conversation, sender, epoch, 90);
        assert_eq!(guard.check_and_record(&stale), Err(ReplayError::TooOld));
    }

    #[test]
    fn different_epochs_are_independent_streams() {
        let mut guard = ReplayGuard::new(16);
        let conversation = ConversationId::new();
        let sender = DeviceId::new();

        let e_epoch0 = envelope_with_counter(conversation, sender, SecurityEpoch(0), 5);
        let e_epoch1 = envelope_with_counter(conversation, sender, SecurityEpoch(1), 5);
        // Same counter, but a new epoch (e.g. after a device
        // revocation advanced it) starts a fresh counter space —
        // counter 5 under epoch 1 is not a replay of counter 5 under
        // epoch 0.
        assert!(guard.check_and_record(&e_epoch0).is_ok());
        assert!(guard.check_and_record(&e_epoch1).is_ok());
    }

    #[test]
    fn different_senders_are_independent_streams() {
        let mut guard = ReplayGuard::new(16);
        let conversation = ConversationId::new();
        let epoch = SecurityEpoch::zero();

        let alice = envelope_with_counter(conversation, DeviceId::new(), epoch, 0);
        let bob = envelope_with_counter(conversation, DeviceId::new(), epoch, 0);
        assert!(guard.check_and_record(&alice).is_ok());
        assert!(guard.check_and_record(&bob).is_ok());
    }

    #[test]
    fn extreme_counters_neither_panic_nor_wrap() {
        let (conv, dev) = (ConversationId::new(), DeviceId::new());
        let ev = |counter: u64, epoch: SecurityEpoch| envelope_with_counter(conv, dev, epoch, counter);
        // `counter + window` used to overflow here.
        let mut g = ReplayGuard::new(64);
        assert!(g.check_and_record(&ev(u64::MAX, SecurityEpoch(0))).is_ok());
        assert_eq!(
            g.check_and_record(&ev(u64::MAX, SecurityEpoch(0))),
            Err(ReplayError::Duplicate)
        );
        let mut huge_window = ReplayGuard::new(u64::MAX);
        assert!(huge_window.check_and_record(&ev(u64::MAX, SecurityEpoch(0))).is_ok());
        assert!(huge_window.check_and_record(&ev(0, SecurityEpoch(0))).is_ok());
    }

    #[test]
    fn window_verdict_boundaries_are_exact() {
        assert_eq!(window_verdict(10, 10, 5), WindowVerdict::InWindow);
        assert_eq!(window_verdict(11, 10, 5), WindowVerdict::Ahead);
        assert_eq!(window_verdict(5, 10, 5), WindowVerdict::InWindow); // exactly `window` behind
        assert_eq!(window_verdict(4, 10, 5), WindowVerdict::TooOld); // one further
        assert_eq!(window_verdict(0, u64::MAX, u64::MAX), WindowVerdict::InWindow);
        assert_eq!(window_verdict(0, u64::MAX, u64::MAX - 1), WindowVerdict::TooOld);
        assert!(retained(5, 10, 5) && !retained(4, 10, 5));
    }

    #[test]
    fn check_is_read_only_so_unauthenticated_input_cannot_poison_the_window() {
        let (conv, dev) = (ConversationId::new(), DeviceId::new());
        let ev = |counter: u64, epoch: SecurityEpoch| envelope_with_counter(conv, dev, epoch, counter);
        let mut g = ReplayGuard::new(64);
        g.commit(&ev(1, SecurityEpoch(0))).unwrap();
        // forged, never authenticated: `check` must not move highest_seen
        assert!(g.check(&ev(u64::MAX, SecurityEpoch(0))).is_ok());
        assert!(g.commit(&ev(2, SecurityEpoch(0))).is_ok(), "genuine traffic unaffected");
        assert_eq!(g.check(&ev(2, SecurityEpoch(0))), Err(ReplayError::Duplicate));
    }

    #[test]
    fn stream_table_is_bounded() {
        let (conv, dev) = (ConversationId::new(), DeviceId::new());
        let ev = |counter: u64, epoch: SecurityEpoch| envelope_with_counter(conv, dev, epoch, counter);
        let mut g = ReplayGuard::with_limits(8, 3);
        for e in 0..3 {
            g.commit(&ev(0, SecurityEpoch(e))).unwrap();
        }
        assert_eq!(g.commit(&ev(0, SecurityEpoch(99))), Err(ReplayError::StreamLimit));
        assert!(g.commit(&ev(1, SecurityEpoch(0))).is_ok(), "existing streams keep working");
    }
}
