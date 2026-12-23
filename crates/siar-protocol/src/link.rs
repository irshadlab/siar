//! Linking a new device to an account (wire shapes only).
//!
//! Three messages, all sent over the transport's authenticated connection
//! (the receiver learns who sent each from the connection, never from a
//! field here):
//!
//! * `Request` — the new device to the existing one: the one-time code it was
//!   shown, plus its own ids and public key.
//! * `Approved` — the existing device back, **after a person approved**: the
//!   account id, the account's root *public* key, and the certificate for the
//!   new device (postcard bytes of `siar-identity-multidevice`'s
//!   `DeviceCertificate`, kept opaque here so this crate stays independent of
//!   that one), plus who approved.
//! * `Denied` — a person declined, or the code was refused.
//!
//! The certificate is verified by the receiver against the root public key and
//! its own device id/key; nothing in this crate trusts these fields.

use serde::{Deserialize, Serialize};
use siar_domain::{AccountId, ConversationId, DeviceId, MessageId};

pub const MAX_LINK_CODE_BYTES: usize = 64;
pub const MAX_LINK_NAME_BYTES: usize = 256;
pub const MAX_LINK_CERTIFICATE_BYTES: usize = 2048;
/// A serialized MLS key package is a few KB; this bounds what a peer can make us hold.
pub const MAX_LINK_KEY_PACKAGE_BYTES: usize = 16 * 1024;
pub const MAX_LINK_TICKET_BYTES: usize = 4096;
/// Contacts an approving device may hand to the new one in one message.
pub const MAX_LINK_CONTACTS: usize = 64;
/// Text mirrored between a person's own devices (generous: a message is
/// already limited by `MessageText`).
pub const MAX_SYNC_TEXT_BYTES: usize = 16 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum LinkMessage {
    Request {
        code: String,
        device_id: DeviceId,
        device_public_key: [u8; 32],
        display_name: String,
        /// The new device's own ticket: how the account's contacts will reach
        /// it once the approving device announces it.
        device_ticket: String,
    },
    Approved {
        account_id: AccountId,
        root_public_key: [u8; 32],
        certificate: Vec<u8>,
        approver_device: DeviceId,
        approver_public_key: [u8; 32],
        approver_name: String,
        /// Tickets of the approver's contacts, included only if the person
        /// chose to share them with the new device.
        contact_tickets: Vec<String>,
    },
    Denied,
    /// From the approving device to one of its contacts: "my account now also
    /// has this device". The receiver trusts it because it arrives over the
    /// authenticated connection of an already-paired peer *and* the
    /// certificate verifies against the account root key (see
    /// `siar-app-core::contact_devices`). Appended last so earlier variants
    /// keep their wire indices.
    DeviceAdded {
        account_id: AccountId,
        root_public_key: [u8; 32],
        certificate: Vec<u8>,
        device_ticket: String,
    },
    /// From the approving device to a contact: "that device is no longer part
    /// of my account". Re-sent at start-up for contacts that were offline.
    DeviceRemoved {
        device_id: DeviceId,
    },
    /// Between a person's own linked devices: "I sent this in that
    /// conversation", so the other device's chat is complete. Fire-and-forget.
    SyncSent {
        conversation: ConversationId,
        message_id: MessageId,
        text: String,
        sent_at_millis: u64,
    },
    /// Between a person's own linked devices: "I just added this contact", so a contact made
    /// *after* linking reaches the other devices too. Appended last (wire indices of earlier
    /// variants are unchanged). The receiver trusts it only from a device it has linked.
    ContactAdded {
        ticket: String,
    },
    /// From a removed device back to the device that removed it: "I received the removal and
    /// left the account", so the remover can stop retrying. Appended last.
    RevocationAck {
        device_id: DeviceId,
    },
    /// From the account's root-key holder to one of its own devices: "you may approve new
    /// devices". Carries a root-signed, expiring `ApprovalDelegation` (postcard). The receiver
    /// trusts the *signature*, not the sender. Appended last.
    GrantApproval {
        delegation: Vec<u8>,
    },
    /// Root-key holder to a delegate: "that delegation (by serial) is revoked; discard it".
    /// Appended last.
    RevokeApproval {
        serial: u64,
    },
    /// Between a person's own devices: "send me a key package so I can add you to my groups".
    /// Appended last.
    KeyPackageRequest,
    /// The answer (and the follow-up after each group the device joins): one fresh, single-use
    /// MLS key package. Appended last.
    OwnKeyPackage {
        key_package: Vec<u8>,
    },
}

impl LinkMessage {
    /// Size limits, checked after decoding (the frame limit alone would let a
    /// megabyte "name" through).
    #[must_use]
    pub fn within_limits(&self) -> bool {
        match self {
            Self::Request {
                code,
                display_name,
                device_ticket,
                ..
            } => {
                code.len() <= MAX_LINK_CODE_BYTES
                    && display_name.len() <= MAX_LINK_NAME_BYTES
                    && device_ticket.len() <= MAX_LINK_TICKET_BYTES
            }
            Self::Approved {
                certificate,
                approver_name,
                contact_tickets,
                ..
            } => {
                certificate.len() <= MAX_LINK_CERTIFICATE_BYTES
                    && approver_name.len() <= MAX_LINK_NAME_BYTES
                    && contact_tickets.len() <= MAX_LINK_CONTACTS
                    && contact_tickets
                        .iter()
                        .all(|t| t.len() <= MAX_LINK_TICKET_BYTES)
            }
            Self::DeviceAdded {
                certificate,
                device_ticket,
                ..
            } => {
                certificate.len() <= MAX_LINK_CERTIFICATE_BYTES
                    && device_ticket.len() <= MAX_LINK_TICKET_BYTES
            }
            Self::SyncSent { text, .. } => text.len() <= MAX_SYNC_TEXT_BYTES,
            Self::ContactAdded { ticket } => ticket.len() <= MAX_LINK_TICKET_BYTES,
            Self::GrantApproval { delegation } => delegation.len() <= MAX_LINK_CERTIFICATE_BYTES,
            Self::OwnKeyPackage { key_package } => key_package.len() <= MAX_LINK_KEY_PACKAGE_BYTES,
            Self::Denied
            | Self::KeyPackageRequest
            | Self::DeviceRemoved { .. }
            | Self::RevocationAck { .. }
            | Self::RevokeApproval { .. } => true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limits_hold_and_every_message_round_trips_through_postcard() {
        let ok = LinkMessage::Request {
            code: "ABCD-EFGH".into(),
            device_id: DeviceId::new(),
            device_public_key: [1; 32],
            display_name: "phone".into(),
            device_ticket: "t".into(),
        };
        let bytes = postcard::to_allocvec(&ok).unwrap();
        assert_eq!(postcard::from_bytes::<LinkMessage>(&bytes).unwrap(), ok);
        assert!(ok.within_limits());

        let long = LinkMessage::Request {
            code: "x".repeat(MAX_LINK_CODE_BYTES + 1),
            device_id: DeviceId::new(),
            device_public_key: [1; 32],
            display_name: String::new(),
            device_ticket: String::new(),
        };
        assert!(!long.within_limits());
        let big_cert = LinkMessage::Approved {
            account_id: AccountId::new(),
            root_public_key: [2; 32],
            certificate: vec![0; MAX_LINK_CERTIFICATE_BYTES + 1],
            approver_device: DeviceId::new(),
            approver_public_key: [3; 32],
            approver_name: String::new(),
            contact_tickets: Vec::new(),
        };
        assert!(!big_cert.within_limits());
        let too_many = LinkMessage::Approved {
            account_id: AccountId::new(),
            root_public_key: [2; 32],
            certificate: Vec::new(),
            approver_device: DeviceId::new(),
            approver_public_key: [3; 32],
            approver_name: String::new(),
            contact_tickets: vec!["t".into(); MAX_LINK_CONTACTS + 1],
        };
        assert!(!too_many.within_limits());
        let announce = LinkMessage::DeviceAdded {
            account_id: AccountId::new(),
            root_public_key: [2; 32],
            certificate: vec![0; 10],
            device_ticket: "t".repeat(MAX_LINK_TICKET_BYTES + 1),
        };
        assert!(!announce.within_limits());
        assert!(LinkMessage::Denied.within_limits());
        assert!(LinkMessage::DeviceRemoved {
            device_id: DeviceId::new()
        }
        .within_limits());
        let sync = |n: usize| LinkMessage::SyncSent {
            conversation: ConversationId::new(),
            message_id: MessageId::new(),
            text: "x".repeat(n),
            sent_at_millis: 1,
        };
        assert!(sync(MAX_SYNC_TEXT_BYTES).within_limits());
        assert!(!sync(MAX_SYNC_TEXT_BYTES + 1).within_limits());
        let m = sync(5);
        let bytes = postcard::to_allocvec(&m).unwrap();
        assert_eq!(postcard::from_bytes::<LinkMessage>(&bytes).unwrap(), m);
    }

    #[test]
    fn variant_indices_are_pinned_and_the_new_messages_round_trip_within_limits() {
        // Deployed devices decode by index: appending is safe, reordering is a wire break.
        let first_byte = |m: &LinkMessage| postcard::to_allocvec(m).unwrap()[0];
        let device_id = DeviceId::new();
        assert_eq!(first_byte(&LinkMessage::Denied), 2);
        assert_eq!(first_byte(&LinkMessage::DeviceRemoved { device_id }), 4);
        let added = LinkMessage::ContactAdded { ticket: "t".into() };
        let ack = LinkMessage::RevocationAck { device_id };
        assert_eq!(first_byte(&added), 6);
        assert_eq!(first_byte(&ack), 7);
        assert_eq!(first_byte(&LinkMessage::GrantApproval { delegation: vec![1] }), 8);
        assert_eq!(first_byte(&LinkMessage::RevokeApproval { serial: 1 }), 9);
        assert_eq!(first_byte(&LinkMessage::KeyPackageRequest), 10);
        assert_eq!(first_byte(&LinkMessage::OwnKeyPackage { key_package: vec![1] }), 11);
        for m in [added, ack] {
            let bytes = postcard::to_allocvec(&m).unwrap();
            assert_eq!(postcard::from_bytes::<LinkMessage>(&bytes).unwrap(), m);
            assert!(m.within_limits());
        }
        let huge = LinkMessage::ContactAdded { ticket: "t".repeat(MAX_LINK_TICKET_BYTES + 1) };
        assert!(!huge.within_limits());
    }
}
