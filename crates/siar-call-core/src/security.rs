//! What the controller needs from Part 28 (§13, §27–28, §101–102). The cryptography lives in
//! `siar-call-security`; the controller only asks yes/no questions and carries opaque bytes, so
//! it can be tested exhaustively with a scripted implementation.

use siar_call_protocol::*;
use siar_domain::DeviceId;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SecurityFailure;

pub trait CallSecurity: Send + Sync {
    #[allow(clippy::too_many_arguments)]
    fn sign_offer(
        &self,
        call: CallId,
        caller: DeviceId,
        callee: DeviceId,
        kind: CallKind,
        caps: &MediaCapabilitySet,
        created: Timestamp,
        expires: Timestamp,
    ) -> Result<CallSecurityOffer, SecurityFailure>;

    /// Callee: authenticate the offer (caller identity, callee identity, CallId, caps, expiry).
    fn verify_offer(&self, offer: &CallOffer) -> Result<(), SecurityFailure>;

    fn sign_accept(&self, offer: &CallOffer, session: CallSessionId, media: &NegotiatedMedia) -> Result<CallSecurityAccept, SecurityFailure>;

    /// Caller: authenticate an accept against the offer *it sent to that device*.
    fn verify_accept(&self, offer: &CallOffer, accept: &CallAccept) -> Result<(), SecurityFailure>;

    fn is_revoked(&self, device: DeviceId) -> bool;
}
