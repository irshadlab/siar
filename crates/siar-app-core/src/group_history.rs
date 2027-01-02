//! Group messages that survive a restart.
//!
//! MLS can't decrypt the same ciphertext twice, so what is kept is the
//! message re-sealed with a key derived from this device's identity. The
//! database holds ciphertext only, bound to its conversation and message id.

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use siar_crypto::DeviceIdentity;
use siar_domain::{ConversationId, DeviceId, MessageContent, MessageId};
use siar_storage::{MessageRepository, StoredMessage};
use siar_ui_state::TimelineWindow;
use zeroize::Zeroizing;

const CONTEXT: &str = "siar/group-history/v1/key";
const NONCE_LEN: usize = 12;
/// Newest messages restored per group.
pub(crate) const RESTORE_LIMIT: usize = 500;

pub struct GroupHistory {
    key: Zeroizing<[u8; 32]>,
    messages: Arc<dyn MessageRepository + Send + Sync>,
}

fn bound_to(conversation: ConversationId) -> Vec<u8> {
    conversation.to_string().into_bytes()
}

impl GroupHistory {
    pub fn new(
        identity: &DeviceIdentity,
        messages: Arc<dyn MessageRepository + Send + Sync>,
    ) -> Self {
        Self {
            key: identity.derive_secret(CONTEXT),
            messages,
        }
    }

    fn cipher(&self) -> ChaCha20Poly1305 {
        let key = Key::try_from(&self.key[..]).expect("a 32-byte key");
        ChaCha20Poly1305::new(&key)
    }

    fn seal(&self, aad: &[u8], id: MessageId, content: &MessageContent) -> Option<Vec<u8>> {
        let plain = Zeroizing::new(postcard::to_allocvec(&(id, content)).ok()?);
        let mut nonce = [0u8; NONCE_LEN];
        getrandom::fill(&mut nonce).ok()?;
        let sealed = self
            .cipher()
            .encrypt(
                &Nonce::try_from(&nonce[..]).ok()?,
                Payload { msg: &plain, aad },
            )
            .ok()?;
        Some([&nonce[..], &sealed].concat())
    }

    fn open(&self, aad: &[u8], record: &[u8]) -> Option<(MessageId, MessageContent)> {
        let (nonce, sealed) = record.split_at_checked(NONCE_LEN)?;
        let plain = Zeroizing::new(
            self.cipher()
                .decrypt(&Nonce::try_from(nonce).ok()?, Payload { msg: sealed, aad })
                .ok()?,
        );
        postcard::from_bytes(&plain).ok()
    }

    /// Keep one timeline entry. The row gets its own id: the send path already
    /// files the MLS ciphertext under the message’s id.
    pub(crate) fn remember(
        &self,
        conversation: ConversationId,
        entry: &TimelineWindow,
        my_device: DeviceId,
    ) {
        let aad = bound_to(conversation);
        let Some(payload) = self.seal(&aad, entry.message_id, &entry.content) else {
            tracing::warn!("couldn’t seal a group message for storage");
            return;
        };
        // Only "was it mine" is recorded about the sender.
        let sender_device = if entry.from_me {
            my_device
        } else {
            DeviceId::new()
        };
        let row = StoredMessage {
            message_id: MessageId::new(),
            conversation_id: conversation,
            sender_device,
            sequence: entry.sequence,
            timestamp_millis: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_millis() as u64),
            delivery_state: entry.delivery_state,
            payload,
        };
        if let Err(e) = self.messages.insert_if_new(&row) {
            tracing::warn!(error = %e, "couldn’t store a group message");
        }
    }

    /// Oldest first. Damaged rows are skipped.
    pub(crate) fn restore(
        &self,
        conversation: ConversationId,
        my_device: DeviceId,
    ) -> Vec<TimelineWindow> {
        let rows = match self
            .messages
            .timeline(conversation, None, 2 * RESTORE_LIMIT)
        {
            Ok(rows) => rows,
            Err(e) => {
                tracing::warn!(error = %e, "couldn’t read group history");
                return Vec::new();
            }
        };
        let mut out: Vec<TimelineWindow> = rows
            .into_iter()
            .filter_map(|m| {
                // MLS rows in the same conversation don't open, and are skipped.
                let (message_id, content) = self.open(&bound_to(conversation), &m.payload)?;
                Some(TimelineWindow {
                    message_id,
                    sequence: m.sequence,
                    content,
                    delivery_state: m.delivery_state,
                    from_me: m.sender_device == my_device,
                })
            })
            .collect();
        out.sort_by_key(|e| e.sequence);
        out
    }
}
