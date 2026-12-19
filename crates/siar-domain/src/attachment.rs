//! Attachment metadata (plan.md §22, §25). This crate stays
//! infra-free (plan.md §86) so it holds only the *shape* of an
//! attachment reference — the actual hashing/encryption lives in
//! `siar-crypto`, blob transfer in `siar-transport`.

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// A conservative allow-list rather than a free-form string (plan.md
/// §68: validate remote-influenced values) — `MediaType::Other` covers
/// anything else without letting an arbitrary string masquerade as a
/// trusted type the UI might render specially.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MediaType {
    ImagePng,
    ImageJpeg,
    ImageWebp,
    AudioOpus,
    VideoMp4,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlobSize(u64);

#[derive(Debug, Error, PartialEq, Eq)]
pub enum BlobSizeError {
    #[error("attachment is {0} bytes, exceeds the {MAX_ATTACHMENT_BYTES}-byte limit")]
    TooLarge(u64),
}

/// plan.md §61's decode-limits discipline applied to attachments: a
/// generous but finite cap (200 MiB) so a malicious/broken peer can't
/// declare an unbounded size and force an unbounded download attempt.
/// Chosen as a Phase-4 starting point, not a permanent constant — tune
/// once there's real usage data (plan.md §90's metrics).
pub const MAX_ATTACHMENT_BYTES: u64 = 200 * 1024 * 1024;

impl BlobSize {
    pub fn parse(bytes: u64) -> Result<Self, BlobSizeError> {
        if bytes > MAX_ATTACHMENT_BYTES {
            return Err(BlobSizeError::TooLarge(bytes));
        }
        Ok(Self(bytes))
    }

    pub fn bytes(&self) -> u64 {
        self.0
    }
}

/// What actually rides inside a message envelope for an attachment —
/// not the blob itself (plan.md §22's diagram: message carries a
/// reference, the blob travels separately over its own protocol).
// cryptaudit:allow(CA012) by design: the key rides only inside an already-encrypted envelope
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachmentReference {
    /// BLAKE3 hash of the *encrypted* blob (siar-crypto's `BlobHash`,
    /// represented here as raw bytes to keep this crate crypto-free).
    pub blob_hash: [u8; 32],
    pub encrypted_size: BlobSize,
    pub media_type: MediaType,
    /// The per-attachment AEAD key (siar-crypto's `AttachmentKey`,
    /// likewise represented as raw bytes here) — travels only inside
    /// the already-encrypted envelope payload (plan.md §23), never
    /// alongside the blob request itself.
    pub attachment_key: [u8; 32],
    pub thumbnail: Option<Box<AttachmentReference>>,
}

/// Never prints the attachment key: a `{:?}` of a message (log line, panic message, test
/// failure) must not be able to leak what decrypts the blob.
impl std::fmt::Debug for AttachmentReference {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AttachmentReference")
            .field("blob_hash", &self.blob_hash)
            .field("encrypted_size", &self.encrypted_size)
            .field("media_type", &self.media_type)
            .field("attachment_key", &"<redacted>")
            .field("thumbnail", &self.thumbnail)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_output_never_contains_the_key() {
        let r = AttachmentReference {
            blob_hash: [1; 32],
            encrypted_size: BlobSize::parse(10).unwrap(),
            media_type: MediaType::AudioOpus,
            attachment_key: [0xAB; 32],
            thumbnail: Some(Box::new(AttachmentReference {
                blob_hash: [2; 32],
                encrypted_size: BlobSize::parse(5).unwrap(),
                media_type: MediaType::ImageJpeg,
                attachment_key: [0xCD; 32],
                thumbnail: None,
            })),
        };
        let s = format!("{r:?} {r:#?}");
        assert!(s.contains("<redacted>"));
        assert!(!s.contains("171") && !s.contains("205"), "0xAB/0xCD key bytes printed: {s}");
    }

    #[test]
    fn accepts_reasonable_sizes() {
        assert!(BlobSize::parse(4 * 1024 * 1024).is_ok());
    }

    #[test]
    fn rejects_oversized_attachments() {
        let err = BlobSize::parse(MAX_ATTACHMENT_BYTES + 1).unwrap_err();
        assert_eq!(err, BlobSizeError::TooLarge(MAX_ATTACHMENT_BYTES + 1));
    }
}
