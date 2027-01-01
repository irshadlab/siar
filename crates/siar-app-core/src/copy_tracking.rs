//! Which copies of a sent message went to which of the contact's *other* devices.
//!
//! A contact is an account that may have several devices. When you send them a message, the first
//! device gets the message itself and every other device gets its own copy, filed under a hidden
//! conversation with its own `MessageId`, outbox row and `DeliveryState`. That is what makes
//! per-device delivery trackable at all: this module only has to remember the link
//! (`message -> [(device, copy)]`), because each copy's state is already kept by the message
//! store. Persisted in one small file (no storage migration) and bounded to the most recent
//! messages.

use std::path::Path;

use serde::{Deserialize, Serialize};
use siar_domain::{DeliveryState, DeviceId, MessageId};

const FILE: &str = "message_copies.bin";
/// Only the most recent messages are tracked; older ones just keep their overall state.
pub const MAX_TRACKED: usize = 2000;

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct MessageCopies {
    /// Oldest first, so trimming drops the oldest.
    entries: Vec<(MessageId, Vec<(DeviceId, MessageId)>)>,
}

/// One device's view of a sent message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeviceDelivery {
    /// `None` is the contact's first (primary) device; `Some` is one of its other devices.
    pub device: Option<DeviceId>,
    pub state: DeliveryState,
}

impl MessageCopies {
    #[must_use]
    pub fn load(dir: &Path) -> Self {
        std::fs::read(dir.join(FILE))
            .ok()
            .and_then(|b| postcard::from_bytes(&b).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, dir: &Path) -> std::io::Result<()> {
        let bytes = postcard::to_allocvec(self).expect("plain data always serializes");
        let tmp = dir.join(format!("{FILE}.tmp"));
        std::fs::write(&tmp, bytes)?;
        std::fs::rename(tmp, dir.join(FILE))
    }

    /// Remember the copies made for `message`. A message with no copies is not recorded.
    pub fn record(&mut self, message: MessageId, copies: Vec<(DeviceId, MessageId)>) {
        if copies.is_empty() {
            return;
        }
        self.entries.push((message, copies));
        let excess = self.entries.len().saturating_sub(MAX_TRACKED);
        if excess > 0 {
            self.entries.drain(..excess);
        }
    }

    #[must_use]
    pub fn copies_of(&self, message: MessageId) -> Vec<(DeviceId, MessageId)> {
        self.entries
            .iter()
            .rev()
            .find(|(m, _)| *m == message)
            .map(|(_, c)| c.clone())
            .unwrap_or_default()
    }
}

/// A message is delivered once *any* of the contact's devices has it: the person has it, and
/// waiting on a second device that may be switched off must not leave the message looking
/// undelivered. Only upgrades a message that is still in flight; never touches a failed, expired
/// or already-final one.
#[must_use]
pub fn aggregate_state(primary: DeliveryState, copies: &[DeliveryState]) -> DeliveryState {
    let in_flight = matches!(
        primary,
        DeliveryState::Sent | DeliveryState::CarriedByPeers { .. }
    );
    let any_has_it = copies
        .iter()
        .any(|s| matches!(s, DeliveryState::Delivered | DeliveryState::Read));
    if in_flight && any_has_it {
        DeliveryState::Delivered
    } else {
        primary
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids() -> (MessageId, DeviceId, MessageId) {
        (MessageId::new(), DeviceId::new(), MessageId::new())
    }

    #[test]
    fn any_device_having_the_message_makes_it_delivered_but_only_while_in_flight() {
        use DeliveryState::*;
        assert_eq!(aggregate_state(Sent, &[Delivered]), Delivered);
        assert_eq!(aggregate_state(Sent, &[Sent, Read]), Delivered);
        assert_eq!(
            aggregate_state(CarriedByPeers { copies: 2 }, &[Delivered]),
            Delivered
        );
        assert_eq!(
            aggregate_state(Sent, &[Sent, Queued]),
            Sent,
            "no copy has it yet"
        );
        assert_eq!(aggregate_state(Sent, &[]), Sent);
        // Never resurrect or rewrite a final or failed state.
        assert_eq!(aggregate_state(Failed, &[Delivered]), Failed);
        assert_eq!(aggregate_state(Expired, &[Delivered]), Expired);
        assert_eq!(aggregate_state(Read, &[Sent]), Read);
        assert_eq!(aggregate_state(Delivered, &[Read]), Delivered);
    }

    #[test]
    fn copies_round_trip_through_the_file_and_the_newest_record_wins() {
        let dir = std::env::temp_dir().join(format!("siar-copies-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (m, d, c) = ids();
        let mut t = MessageCopies::default();
        t.record(m, vec![(d, c)]);
        t.save(&dir).unwrap();
        assert_eq!(MessageCopies::load(&dir).copies_of(m), vec![(d, c)]);
        assert!(MessageCopies::load(&dir)
            .copies_of(MessageId::new())
            .is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn it_stays_bounded_and_forgets_the_oldest() {
        let mut t = MessageCopies::default();
        let first = MessageId::new();
        t.record(first, vec![(DeviceId::new(), MessageId::new())]);
        for _ in 0..MAX_TRACKED {
            t.record(MessageId::new(), vec![(DeviceId::new(), MessageId::new())]);
        }
        assert_eq!(t.entries.len(), MAX_TRACKED);
        assert!(t.copies_of(first).is_empty());
        t.record(MessageId::new(), vec![]); // nothing to remember
        assert_eq!(t.entries.len(), MAX_TRACKED);
    }

    #[test]
    fn a_damaged_file_means_nothing_tracked_not_a_crash() {
        let dir = std::env::temp_dir().join(format!("siar-copies-bad-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(FILE), b"\xff\xff garbage").unwrap();
        assert!(MessageCopies::load(&dir).entries.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
