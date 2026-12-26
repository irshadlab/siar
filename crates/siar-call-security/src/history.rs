//! Call history is private metadata: who, when, how long (§92–93). It is encrypted at rest under
//! a key derived from the device identity, and it never contains media (§94).

use chacha20poly1305::{aead::{Aead, KeyInit, Payload}, ChaCha20Poly1305, Key, Nonce};
use rand_core::{OsRng, RngCore};
use siar_call_core::{CallHistoryEntry, JournalEntry, MissedCallEvent};
use siar_call_protocol::CallId;
use siar_crypto::DeviceIdentity;
use zeroize::Zeroizing;

const DOMAIN: &[u8] = b"siar/call-history/v1";

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum VaultError {
    #[error("record too short")]
    Truncated,
    #[error("record failed authentication")]
    Tampered,
    #[error("record contents are malformed")]
    Malformed,
}

pub struct HistoryVault {
    key: Zeroizing<[u8; 32]>,
}

impl HistoryVault {
    pub fn from_identity(identity: &DeviceIdentity) -> Self {
        Self { key: identity.derive_secret("siar/call-history/v1/key") }
    }

    fn seal_bytes(&self, call: CallId, kind: u8, plain: &[u8]) -> Vec<u8> {
        let mut nonce = [0u8; 12];
        OsRng.fill_bytes(&mut nonce);
        let mut aad = DOMAIN.to_vec();
        aad.push(kind);
        aad.extend_from_slice(call.as_bytes());
        let ct = ChaCha20Poly1305::new(&Key::try_from(AsRef::<[u8]>::as_ref(&self.key[..])).expect("fixed-length AEAD input"))
            .encrypt(&Nonce::try_from(AsRef::<[u8]>::as_ref(&nonce)).expect("fixed-length AEAD input"), Payload { msg: plain, aad: &aad })
            .expect("AEAD encrypt cannot fail for in-memory buffers");
        // call id travels in the clear so records can be indexed without decrypting; it is
        // authenticated through the AAD, so swapping it is detected.
        let mut out = Vec::with_capacity(1 + 16 + 12 + ct.len());
        out.push(kind);
        out.extend_from_slice(call.as_bytes());
        out.extend_from_slice(&nonce);
        out.extend_from_slice(&ct);
        out
    }

    fn open_bytes(&self, expect_kind: u8, rec: &[u8]) -> Result<(CallId, Vec<u8>), VaultError> {
        if rec.len() < 1 + 16 + 12 + 16 {
            return Err(VaultError::Truncated);
        }
        if rec[0] != expect_kind {
            return Err(VaultError::Tampered);
        }
        let call = CallId(rec[1..17].try_into().expect("16"));
        let mut aad = DOMAIN.to_vec();
        aad.push(rec[0]);
        aad.extend_from_slice(call.as_bytes());
        let plain = ChaCha20Poly1305::new(&Key::try_from(AsRef::<[u8]>::as_ref(&self.key[..])).expect("fixed-length AEAD input"))
            .decrypt(&Nonce::try_from(AsRef::<[u8]>::as_ref(&rec[17..29])).expect("fixed-length AEAD input"), Payload { msg: &rec[29..], aad: &aad })
            .map_err(|_| VaultError::Tampered)?;
        Ok((call, plain))
    }

    pub fn seal_entry(&self, e: &CallHistoryEntry) -> Vec<u8> {
        self.seal_bytes(e.call_id, 1, &postcard::to_allocvec(e).expect("serializable"))
    }

    pub fn open_entry(&self, rec: &[u8]) -> Result<CallHistoryEntry, VaultError> {
        let (call, plain) = self.open_bytes(1, rec)?;
        let e: CallHistoryEntry = postcard::from_bytes(&plain).map_err(|_| VaultError::Malformed)?;
        if e.call_id != call {
            return Err(VaultError::Tampered);
        }
        Ok(e)
    }

    pub fn seal_missed(&self, m: &MissedCallEvent) -> Vec<u8> {
        self.seal_bytes(m.call_id, 2, &postcard::to_allocvec(m).expect("serializable"))
    }

    pub fn open_missed(&self, rec: &[u8]) -> Result<MissedCallEvent, VaultError> {
        let (call, plain) = self.open_bytes(2, rec)?;
        let m: MissedCallEvent = postcard::from_bytes(&plain).map_err(|_| VaultError::Malformed)?;
        if m.call_id != call {
            return Err(VaultError::Tampered);
        }
        Ok(m)
    }

    /// The crash journal holds peer and timing too: sealed like history.
    pub fn seal_journal(&self, j: &JournalEntry) -> Vec<u8> {
        self.seal_bytes(j.call_id, 3, &postcard::to_allocvec(j).expect("serializable"))
    }

    pub fn open_journal(&self, rec: &[u8]) -> Result<JournalEntry, VaultError> {
        let (call, plain) = self.open_bytes(3, rec)?;
        let j: JournalEntry = postcard::from_bytes(&plain).map_err(|_| VaultError::Malformed)?;
        if j.call_id != call {
            return Err(VaultError::Tampered);
        }
        Ok(j)
    }
}
