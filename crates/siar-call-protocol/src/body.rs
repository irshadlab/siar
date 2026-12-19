//! The `call/1` message set (§82) and the semantic types they carry.

use serde::{Deserialize, Serialize};
use siar_domain::DeviceId;

use crate::caps::{InvalidCaps, MediaCapabilitySet, NegotiatedMedia, WireVideoCodec};
use crate::ids::{CallControlSeq, CallId, CallKind, CallSessionId, Timestamp};

pub const MAX_SECURITY_AUTH_BYTES: usize = 256;
/// Offers must be short-lived (§14): reject anything claiming to be valid for longer.
pub const MAX_OFFER_TTL_MS: u64 = 120_000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallSecurityOffer {
    pub version: u8,
    /// Part 28 security epoch the call is bound to.
    pub security_epoch: u64,
    /// Fresh X25519 public key for this call's key agreement.
    pub ephemeral: [u8; 32],
    /// Signature/MAC over the transcript (call id, both device ids, media caps, expiry...).
    /// Produced and verified by `siar-call-security`; opaque here.
    pub auth: Vec<u8>,
}

pub type CallSecurityAccept = CallSecurityOffer;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallOffer {
    pub call_id: CallId,
    pub caller: DeviceId,
    pub callee: DeviceId,
    pub kind: CallKind,
    pub media_caps: MediaCapabilitySet,
    pub security: CallSecurityOffer,
    pub created_at: Timestamp,
    pub expires_at: Timestamp,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallAccept {
    pub call_id: CallId,
    pub accepter_device: DeviceId,
    pub session_id: CallSessionId,
    pub selected_media: NegotiatedMedia,
    pub security: CallSecurityAccept,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CallRejectReason {
    UserDeclined,
    Busy,
    Unsupported,
    PermissionDenied,
    SecurityPolicy,
    ResourceUnavailable,
}

/// Why the *sender* is hanging up, as far as the peer needs to know.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum HangupReason {
    Normal,
    SecurityError,
    MediaFailure,
    ResourceLimit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RenegotiateReason {
    CodecFailure(WireVideoCodec),
    ScreenShareAdded,
    ScreenShareRemoved,
    Reconnect,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Renegotiate {
    pub proposal_id: u32,
    pub reason: RenegotiateReason,
    pub media: NegotiatedMedia,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProtocolError {
    UnsupportedRequired(u16),
    UnsupportedVersion,
    Malformed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CallBody {
    Offer(CallOffer),
    Ringing,
    Accept(CallAccept),
    Reject(CallRejectReason),
    /// Caller withdraws the offer (RingingOutgoing / Negotiating / Connecting, §25).
    Cancel,
    MediaReady,
    MuteChanged(bool),
    VideoChanged(bool),
    Hold,
    Resume,
    ScreenShareStart,
    ScreenShareStop,
    PathChanged,
    Renegotiate(Renegotiate),
    RenegotiateReply { proposal_id: u32, accepted: bool },
    Hangup(HangupReason),
    /// Acknowledges a reliable control message by its sequence number.
    Ack(CallControlSeq),
    /// Another device of the callee account answered first (§17–18).
    AnsweredElsewhere,
    Heartbeat,
    /// Ratchet the media keys to `epoch` (§103).
    Rekey { epoch: u64 },
    Error(ProtocolError),
    /// After a reconnect the media session is re-bound: same `CallId`, new `CallSessionId`
    /// (§6, §63). The caller chooses it; the callee applies it.
    ResumeSession { session: CallSessionId },
}

impl CallBody {
    /// Stable numeric kind (the envelope's discriminant). Never reuse a number.
    pub fn kind(&self) -> u16 {
        match self {
            CallBody::Offer(_) => 1,
            CallBody::Ringing => 2,
            CallBody::Accept(_) => 3,
            CallBody::Reject(_) => 4,
            CallBody::Cancel => 5,
            CallBody::MediaReady => 6,
            CallBody::MuteChanged(_) => 7,
            CallBody::VideoChanged(_) => 8,
            CallBody::Hold => 9,
            CallBody::Resume => 10,
            CallBody::ScreenShareStart => 11,
            CallBody::ScreenShareStop => 12,
            CallBody::PathChanged => 13,
            CallBody::Renegotiate(_) => 14,
            CallBody::RenegotiateReply { .. } => 15,
            CallBody::Hangup(_) => 16,
            CallBody::Ack(_) => 17,
            CallBody::AnsweredElsewhere => 18,
            CallBody::Heartbeat => 19,
            CallBody::Rekey { .. } => 20,
            CallBody::Error(_) => 21,
            CallBody::ResumeSession { .. } => 22,
        }
    }

    /// Must be acknowledged and retransmitted until it is. Heartbeats, acks, `PathChanged` and
    /// `Ringing` are advisory: losing one costs nothing the next one will not repair.
    pub fn is_reliable(&self) -> bool {
        !matches!(
            self,
            CallBody::Heartbeat | CallBody::Ack(_) | CallBody::PathChanged | CallBody::Ringing | CallBody::Error(_)
        )
    }

    /// Whether a peer that does not understand this kind must refuse (vs ignore) it (§84).
    pub fn is_required(&self) -> bool {
        !matches!(self, CallBody::Heartbeat | CallBody::Ack(_) | CallBody::PathChanged | CallBody::Ringing)
    }

    pub fn validate(&self) -> Result<(), InvalidCaps> {
        match self {
            CallBody::Offer(o) => o.validate(),
            CallBody::Accept(a) => {
                a.selected_media.validate()?;
                if a.security.auth.len() > MAX_SECURITY_AUTH_BYTES {
                    return Err(InvalidCaps("security auth too long"));
                }
                Ok(())
            }
            CallBody::Renegotiate(r) => r.media.validate(),
            _ => Ok(()),
        }
    }
}

impl CallOffer {
    pub fn validate(&self) -> Result<(), InvalidCaps> {
        self.media_caps.validate()?;
        if self.security.auth.len() > MAX_SECURITY_AUTH_BYTES {
            return Err(InvalidCaps("security auth too long"));
        }
        if self.expires_at.0 <= self.created_at.0 {
            return Err(InvalidCaps("offer already expired at creation"));
        }
        if self.expires_at.0 - self.created_at.0 > MAX_OFFER_TTL_MS {
            return Err(InvalidCaps("offer lifetime too long"));
        }
        if self.caller == self.callee {
            return Err(InvalidCaps("caller and callee are the same device"));
        }
        Ok(())
    }
}
