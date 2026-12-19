//! The handshake: authenticated, forward-secret key agreement bound to the call (§13, §27–28).
//!
//! ```text
//! caller → callee   Offer  : eph_c, Sig_caller(offer transcript)
//! callee → caller   Accept : eph_e, Sig_callee(accept transcript ⊇ H(offer transcript))
//! master = KDF(DH(eph_c, eph_e) ‖ H(offer transcript ‖ accept transcript))
//! ```
//!
//! * **Authenticated**: both messages are signed by the device identity key from Part 28's
//!   directory. Revoked devices fail at verification, and again before the call goes Active.
//! * **Bound**: the transcript covers call id, both device ids, call kind, the media
//!   capabilities offered, the negotiated media accepted, the lifetime, the security version and
//!   epoch, and both ephemeral keys. An accept for another call, another device, or different
//!   media does not verify; and the master key depends on all of it.
//! * **Forward secret**: ephemeral keys per call (and per callee device on a multi-device
//!   offer); compromise of a long-term identity key later does not reveal past calls.
//! * **Low-order points rejected**: a non-contributory DH result (all-zero shared secret from a
//!   hostile public key) fails the handshake instead of yielding a key the attacker knows.

use std::sync::{Arc, Mutex, PoisonError};
use std::sync::atomic::{AtomicU64, Ordering};

use ed25519_dalek::{Signature, VerifyingKey};
use rand_core::OsRng;
use siar_call_core::{CallSecurity, SecurityFailure};
use siar_call_protocol::*;
use siar_crypto::DeviceIdentity;
use siar_domain::DeviceId;
use x25519_dalek::{PublicKey, StaticSecret};
use zeroize::Zeroizing;

use crate::keys::{CallKeys, Role};

pub const SECURITY_VERSION: u8 = 1;
const MAX_TRACKED: usize = 64;

/// Part 28's device directory, as call security needs it.
pub trait DeviceKeyDirectory: Send + Sync {
    fn verifying_key(&self, device: DeviceId) -> Option<VerifyingKey>;
    fn is_revoked(&self, device: DeviceId) -> bool;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum HandshakeError {
    #[error("no completed handshake for this call and peer")]
    NoHandshake,
}

struct OfferSecret {
    call: CallId,
    callee: DeviceId,
    eph: StaticSecret,
    offer_hash: [u8; 32],
    epoch: u64,
}

struct Pending {
    call: CallId,
    peer: DeviceId,
    dh: Zeroizing<[u8; 32]>,
    transcript: [u8; 32],
    role: Role,
    epoch: u64,
}

#[derive(Default)]
struct State {
    offers: Vec<OfferSecret>,
    pending: Vec<Pending>,
}

pub struct DeviceCallSecurity {
    identity: Arc<DeviceIdentity>,
    local: DeviceId,
    dir: Arc<dyn DeviceKeyDirectory>,
    epoch: AtomicU64,
    state: Mutex<State>,
}

fn uuid(d: DeviceId) -> [u8; 16] {
    *d.as_uuid().as_bytes()
}

fn hash_of<T: serde::Serialize>(v: &T) -> [u8; 32] {
    *blake3::hash(&postcard::to_allocvec(v).expect("serializable")).as_bytes()
}

#[allow(clippy::too_many_arguments)]
fn offer_transcript(
    call: CallId, caller: DeviceId, callee: DeviceId, kind: CallKind, caps_hash: &[u8; 32],
    created: Timestamp, expires: Timestamp, version: u8, epoch: u64, eph: &[u8; 32],
) -> Vec<u8> {
    let mut t = Vec::with_capacity(220);
    t.extend_from_slice(b"siar/call/v1/offer");
    t.extend_from_slice(call.as_bytes());
    t.extend_from_slice(&uuid(caller));
    t.extend_from_slice(&uuid(callee));
    t.extend_from_slice(&postcard::to_allocvec(&kind).expect("kind"));
    t.extend_from_slice(caps_hash);
    t.extend_from_slice(&created.0.to_be_bytes());
    t.extend_from_slice(&expires.0.to_be_bytes());
    t.push(version);
    t.extend_from_slice(&epoch.to_be_bytes());
    t.extend_from_slice(eph);
    t
}

fn accept_transcript(offer_hash: &[u8; 32], accepter: DeviceId, session: CallSessionId, media_hash: &[u8; 32], version: u8, epoch: u64, eph: &[u8; 32]) -> Vec<u8> {
    let mut t = Vec::with_capacity(160);
    t.extend_from_slice(b"siar/call/v1/accept");
    t.extend_from_slice(offer_hash);
    t.extend_from_slice(&uuid(accepter));
    t.extend_from_slice(session.as_bytes());
    t.extend_from_slice(media_hash);
    t.push(version);
    t.extend_from_slice(&epoch.to_be_bytes());
    t.extend_from_slice(eph);
    t
}

fn sig_from(auth: &[u8]) -> Result<Signature, SecurityFailure> {
    let bytes: [u8; 64] = auth.try_into().map_err(|_| SecurityFailure)?;
    Ok(Signature::from_bytes(&bytes))
}

fn offer_transcript_of(o: &CallOffer) -> Vec<u8> {
    offer_transcript(o.call_id, o.caller, o.callee, o.kind, &hash_of(&o.media_caps), o.created_at, o.expires_at, o.security.version, o.security.security_epoch, &o.security.ephemeral)
}

impl DeviceCallSecurity {
    pub fn new(identity: Arc<DeviceIdentity>, local: DeviceId, dir: Arc<dyn DeviceKeyDirectory>, epoch: u64) -> Self {
        Self { identity, local, dir, epoch: AtomicU64::new(epoch), state: Mutex::new(State::default()) }
    }

    /// The Part 28 security epoch new calls are bound to.
    pub fn set_epoch(&self, epoch: u64) {
        self.epoch.store(epoch, Ordering::SeqCst);
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Ephemeral keys for the offers this device sent and handshakes still pending are bounded:
    /// a flood of unanswered calls cannot grow them.
    fn bounded<T>(v: &mut Vec<T>) {
        if v.len() >= MAX_TRACKED {
            v.remove(0);
        }
    }

    /// Finish the handshake for the winning peer and produce the call's keys. Everything else
    /// held for this call (other devices' ephemeral secrets) is wiped.
    pub fn derive_keys(&self, call: CallId, peer: DeviceId, session: CallSessionId, transport_binding: [u8; 32]) -> Result<CallKeys, HandshakeError> {
        let mut st = self.state();
        let pos = st.pending.iter().position(|p| p.call == call && p.peer == peer).ok_or(HandshakeError::NoHandshake)?;
        let p = st.pending.remove(pos);
        st.offers.retain(|o| o.call != call);
        st.pending.retain(|x| x.call != call);
        drop(st);
        let mut ikm = Zeroizing::new([0u8; 64]);
        ikm[..32].copy_from_slice(&p.dh[..]);
        ikm[32..].copy_from_slice(&p.transcript);
        let master = blake3::derive_key("siar/call/v1/master", &ikm[..]);
        Ok(CallKeys::new(master, call, session, transport_binding, self.local, peer, p.role, p.epoch))
    }

    /// Drop everything held for a call that ended before keys were derived.
    pub fn forget_call(&self, call: CallId) {
        let mut st = self.state();
        st.offers.retain(|o| o.call != call);
        st.pending.retain(|p| p.call != call);
    }

    pub fn tracked_handshakes(&self) -> usize {
        let st = self.state();
        st.offers.len() + st.pending.len()
    }
}

#[cfg(test)]
impl DeviceCallSecurity {
    /// Test-only: a *correctly signed* offer that carries an arbitrary (e.g. low-order) public
    /// key, as a compromised but authenticated peer could send.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn sign_offer_with_public(
        &self, call: CallId, caller: DeviceId, callee: DeviceId, kind: CallKind, caps: &MediaCapabilitySet,
        created: Timestamp, expires: Timestamp, eph_pub: [u8; 32],
    ) -> CallSecurityOffer {
        let epoch = self.epoch.load(Ordering::SeqCst);
        let t = offer_transcript(call, caller, callee, kind, &hash_of(caps), created, expires, SECURITY_VERSION, epoch, &eph_pub);
        CallSecurityOffer { version: SECURITY_VERSION, security_epoch: epoch, ephemeral: eph_pub, auth: self.identity.sign(&t).to_bytes().to_vec() }
    }
}

impl CallSecurity for DeviceCallSecurity {
    fn sign_offer(&self, call: CallId, caller: DeviceId, callee: DeviceId, kind: CallKind, caps: &MediaCapabilitySet, created: Timestamp, expires: Timestamp) -> Result<CallSecurityOffer, SecurityFailure> {
        if caller != self.local || self.dir.is_revoked(self.local) {
            return Err(SecurityFailure);
        }
        let eph = StaticSecret::random_from_rng(OsRng);
        let eph_pub = *PublicKey::from(&eph).as_bytes();
        let epoch = self.epoch.load(Ordering::SeqCst);
        let t = offer_transcript(call, caller, callee, kind, &hash_of(caps), created, expires, SECURITY_VERSION, epoch, &eph_pub);
        let sig = self.identity.sign(&t);
        let mut st = self.state();
        Self::bounded(&mut st.offers);
        st.offers.push(OfferSecret { call, callee, eph, offer_hash: *blake3::hash(&t).as_bytes(), epoch });
        Ok(CallSecurityOffer { version: SECURITY_VERSION, security_epoch: epoch, ephemeral: eph_pub, auth: sig.to_bytes().to_vec() })
    }

    fn verify_offer(&self, offer: &CallOffer) -> Result<(), SecurityFailure> {
        if offer.callee != self.local || offer.security.version != SECURITY_VERSION {
            return Err(SecurityFailure);
        }
        if self.dir.is_revoked(offer.caller) {
            return Err(SecurityFailure);
        }
        let vk = self.dir.verifying_key(offer.caller).ok_or(SecurityFailure)?;
        let sig = sig_from(&offer.security.auth)?;
        DeviceIdentity::verify(&vk, &offer_transcript_of(offer), &sig).map_err(|_| SecurityFailure)
    }

    fn sign_accept(&self, offer: &CallOffer, session: CallSessionId, media: &NegotiatedMedia) -> Result<CallSecurityAccept, SecurityFailure> {
        // Never answer an offer we would not have accepted as authentic.
        self.verify_offer(offer)?;
        let eph = StaticSecret::random_from_rng(OsRng);
        let eph_pub = *PublicKey::from(&eph).as_bytes();
        let shared = eph.diffie_hellman(&PublicKey::from(offer.security.ephemeral));
        if !shared.was_contributory() {
            return Err(SecurityFailure); // hostile low-order public key
        }
        let offer_t = offer_transcript_of(offer);
        let offer_hash = *blake3::hash(&offer_t).as_bytes();
        let epoch = offer.security.security_epoch;
        let acc_t = accept_transcript(&offer_hash, self.local, session, &hash_of(media), SECURITY_VERSION, epoch, &eph_pub);
        let sig = self.identity.sign(&acc_t);
        let mut full = offer_t;
        full.extend_from_slice(&acc_t);
        let mut st = self.state();
        Self::bounded(&mut st.pending);
        st.pending.push(Pending {
            call: offer.call_id, peer: offer.caller, dh: Zeroizing::new(*shared.as_bytes()),
            transcript: *blake3::hash(&full).as_bytes(), role: Role::Callee, epoch,
        });
        Ok(CallSecurityOffer { version: SECURITY_VERSION, security_epoch: epoch, ephemeral: eph_pub, auth: sig.to_bytes().to_vec() })
    }

    fn verify_accept(&self, offer: &CallOffer, accept: &CallAccept) -> Result<(), SecurityFailure> {
        let accepter = accept.accepter_device;
        if accept.call_id != offer.call_id || accepter != offer.callee || accept.security.version != SECURITY_VERSION {
            return Err(SecurityFailure);
        }
        if self.dir.is_revoked(accepter) {
            return Err(SecurityFailure);
        }
        let vk = self.dir.verifying_key(accepter).ok_or(SecurityFailure)?;
        let mut st = self.state();
        let pos = st.offers.iter().position(|o| o.call == offer.call_id && o.callee == accepter).ok_or(SecurityFailure)?;
        // the callee must echo the epoch we offered
        if accept.security.security_epoch != st.offers[pos].epoch {
            return Err(SecurityFailure);
        }
        let offer_t = offer_transcript_of(offer);
        let offer_hash = *blake3::hash(&offer_t).as_bytes();
        if offer_hash != st.offers[pos].offer_hash {
            return Err(SecurityFailure); // not the offer we actually sent
        }
        let acc_t = accept_transcript(&offer_hash, accepter, accept.session_id, &hash_of(&accept.selected_media), SECURITY_VERSION, accept.security.security_epoch, &accept.security.ephemeral);
        let sig = sig_from(&accept.security.auth)?;
        DeviceIdentity::verify(&vk, &acc_t, &sig).map_err(|_| SecurityFailure)?;
        let o = st.offers.remove(pos);
        let shared = o.eph.diffie_hellman(&PublicKey::from(accept.security.ephemeral));
        if !shared.was_contributory() {
            return Err(SecurityFailure);
        }
        let mut full = offer_t;
        full.extend_from_slice(&acc_t);
        Self::bounded(&mut st.pending);
        st.pending.push(Pending {
            call: offer.call_id, peer: accepter, dh: Zeroizing::new(*shared.as_bytes()),
            transcript: *blake3::hash(&full).as_bytes(), role: Role::Caller, epoch: o.epoch,
        });
        Ok(())
    }

    fn is_revoked(&self, device: DeviceId) -> bool {
        self.dir.is_revoked(device)
    }
}
