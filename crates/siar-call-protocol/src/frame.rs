//! The control envelope (§82–88).

use serde::{Deserialize, Serialize};
use siar_domain::DeviceId;

use crate::body::CallBody;
use crate::ids::{CallControlSeq, CallId, CallRevision};
use crate::{MAX_FRAME_BYTES, PROTOCOL_VERSION};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallFrame {
    pub version: u8,
    pub call_id: CallId,
    pub from: DeviceId,
    pub to: DeviceId,
    /// Per (sender, call) counter: ordering + duplicate detection.
    pub seq: CallControlSeq,
    /// The sender's call-state revision when this was sent: stale frames are ignored.
    pub revision: CallRevision,
    pub kind: u16,
    /// If set, a receiver that does not know `kind` must answer with a typed error rather than
    /// silently ignoring the message.
    pub required: bool,
    pub payload: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum CodecError {
    #[error("frame larger than {MAX_FRAME_BYTES} bytes")]
    TooLarge,
    #[error("unsupported call protocol version {0}")]
    UnsupportedVersion(u8),
    #[error("malformed frame")]
    Malformed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(clippy::large_enum_variant)] // short-lived, one per decoded frame
pub enum Opened {
    Known(CallBody),
    /// Unknown optional kind from a newer peer: safe to ignore (§84).
    IgnoredOptional { kind: u16 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum OpenError {
    #[error("peer requires message kind {0}, which this build does not support")]
    UnknownRequired(u16),
    #[error("malformed message body")]
    Malformed,
    #[error("invalid message: {0}")]
    Invalid(&'static str),
}

impl CallFrame {
    pub fn new(
        call_id: CallId,
        from: DeviceId,
        to: DeviceId,
        seq: CallControlSeq,
        revision: CallRevision,
        body: &CallBody,
    ) -> Self {
        Self {
            version: PROTOCOL_VERSION,
            call_id,
            from,
            to,
            seq,
            revision,
            kind: body.kind(),
            required: body.is_required(),
            payload: postcard::to_allocvec(body).expect("CallBody serializes"),
        }
    }

    pub fn encode(&self) -> Result<Vec<u8>, CodecError> {
        let bytes = postcard::to_allocvec(self).map_err(|_| CodecError::Malformed)?;
        if bytes.len() > MAX_FRAME_BYTES {
            return Err(CodecError::TooLarge);
        }
        Ok(bytes)
    }

    /// Parses and bounds-checks an envelope. The version byte is checked before anything else so
    /// that a future incompatible layout is reported as such rather than as "malformed".
    pub fn decode(bytes: &[u8]) -> Result<Self, CodecError> {
        if bytes.len() > MAX_FRAME_BYTES {
            return Err(CodecError::TooLarge);
        }
        match bytes.first() {
            None => return Err(CodecError::Malformed),
            Some(&v) if v != PROTOCOL_VERSION => return Err(CodecError::UnsupportedVersion(v)),
            Some(_) => {}
        }
        let (frame, rest): (Self, &[u8]) = postcard::take_from_bytes(bytes).map_err(|_| CodecError::Malformed)?;
        if !rest.is_empty() {
            return Err(CodecError::Malformed); // trailing garbage: refuse, do not guess
        }
        Ok(frame)
    }

    /// Decodes the body. A body whose `kind` this build knows but whose bytes are bad is
    /// `Malformed`; an unknown kind is ignored if optional and an error if required.
    pub fn open(&self) -> Result<Opened, OpenError> {
        if !(1..=22).contains(&self.kind) {
            return if self.required { Err(OpenError::UnknownRequired(self.kind)) } else { Ok(Opened::IgnoredOptional { kind: self.kind }) };
        }
        let (body, rest): (CallBody, &[u8]) = postcard::take_from_bytes(&self.payload).map_err(|_| OpenError::Malformed)?;
        if !rest.is_empty() || body.kind() != self.kind {
            return Err(OpenError::Malformed); // envelope and body must agree
        }
        body.validate().map_err(|e| OpenError::Invalid(e.0))?;
        Ok(Opened::Known(body))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::body::*;
    use crate::caps::*;
    use crate::ids::*;

    pub(crate) fn caps() -> MediaCapabilitySet {
        MediaCapabilitySet {
            audio: AudioCaps::opus(),
            video: vec![
                VideoCodecCaps { codec: WireVideoCodec::Av1, profiles: vec!["main".into()], max_width: 1280, max_height: 720, max_fps: 30 },
                VideoCodecCaps { codec: WireVideoCodec::H264, profiles: vec!["high".into()], max_width: 1920, max_height: 1080, max_fps: 60 },
            ],
            screen_share: true,
        }
    }

    fn offer() -> CallOffer {
        CallOffer {
            call_id: CallId::random(),
            caller: DeviceId::new(),
            callee: DeviceId::new(),
            kind: CallKind::Video,
            media_caps: caps(),
            security: CallSecurityOffer { version: 1, security_epoch: 3, ephemeral: [7; 32], auth: vec![1; 64] },
            created_at: Timestamp(1_000),
            expires_at: Timestamp(61_000),
        }
    }

    fn frame_of(body: &CallBody) -> CallFrame {
        CallFrame::new(CallId::random(), DeviceId::new(), DeviceId::new(), CallControlSeq(1), CallRevision(1), body)
    }

    #[test]
    fn every_body_roundtrips_through_the_envelope() {
        let o = offer();
        let bodies = vec![
            CallBody::Offer(o.clone()), CallBody::Ringing,
            CallBody::Accept(CallAccept { call_id: o.call_id, accepter_device: o.callee, session_id: CallSessionId::random(), selected_media: NegotiatedMedia::default(), security: o.security.clone() }),
            CallBody::Reject(CallRejectReason::Busy), CallBody::Cancel, CallBody::MediaReady, CallBody::MuteChanged(true),
            CallBody::VideoChanged(false), CallBody::Hold, CallBody::Resume, CallBody::ScreenShareStart, CallBody::ScreenShareStop,
            CallBody::PathChanged, CallBody::Renegotiate(Renegotiate { proposal_id: 9, reason: RenegotiateReason::CodecFailure(WireVideoCodec::Av1), media: NegotiatedMedia::default() }),
            CallBody::RenegotiateReply { proposal_id: 9, accepted: true }, CallBody::Hangup(HangupReason::Normal), CallBody::Ack(CallControlSeq(5)),
            CallBody::AnsweredElsewhere, CallBody::Heartbeat, CallBody::Rekey { epoch: 4 }, CallBody::Error(ProtocolError::Malformed),
            CallBody::ResumeSession { session: CallSessionId::random() },
        ];
        let mut kinds = std::collections::HashSet::new();
        for b in bodies {
            assert!(kinds.insert(b.kind()), "kind {} reused", b.kind());
            let f = frame_of(&b);
            let wire = f.encode().unwrap();
            assert_eq!(CallFrame::decode(&wire).unwrap(), f);
            assert_eq!(f.open().unwrap(), Opened::Known(b));
        }
        assert_eq!(kinds.len(), 22);
    }

    #[test]
    fn unknown_optional_is_ignored_and_unknown_required_is_a_typed_error() {
        let mut f = frame_of(&CallBody::Heartbeat);
        f.kind = 900;
        f.required = false;
        assert_eq!(f.open(), Ok(Opened::IgnoredOptional { kind: 900 }));
        f.required = true;
        assert_eq!(f.open(), Err(OpenError::UnknownRequired(900)));
    }

    #[test]
    fn a_future_protocol_version_is_reported_as_such() {
        let mut wire = frame_of(&CallBody::Heartbeat).encode().unwrap();
        wire[0] = 2;
        assert_eq!(CallFrame::decode(&wire), Err(CodecError::UnsupportedVersion(2)));
    }

    #[test]
    fn trailing_bytes_oversize_and_kind_body_mismatch_are_rejected() {
        let f = frame_of(&CallBody::Hold);
        let mut wire = f.encode().unwrap();
        wire.push(0);
        assert_eq!(CallFrame::decode(&wire), Err(CodecError::Malformed));
        assert_eq!(CallFrame::decode(&vec![1u8; MAX_FRAME_BYTES + 1]), Err(CodecError::TooLarge));
        let mut mismatched = f.clone();
        mismatched.kind = CallBody::Resume.kind();
        assert_eq!(mismatched.open(), Err(OpenError::Malformed));
    }

    #[test]
    fn hostile_offers_are_rejected_by_validation() {
        let mut o = offer();
        assert!(o.validate().is_ok());
        o.expires_at = Timestamp(o.created_at.0 + MAX_OFFER_TTL_MS + 1);
        assert!(o.validate().is_err(), "an offer must not claim a long lifetime");
        let mut o = offer();
        o.expires_at = o.created_at;
        assert!(o.validate().is_err());
        let mut o = offer();
        o.callee = o.caller;
        assert!(o.validate().is_err());
        let mut o = offer();
        o.media_caps.video = (0..9).map(|_| o.media_caps.video[0].clone()).collect();
        assert!(o.validate().is_err());
        let mut o = offer();
        o.media_caps.video[0].profiles = vec!["x".repeat(MAX_PROFILE_LEN + 1)];
        assert!(o.validate().is_err());
        let mut o = offer();
        o.media_caps.video[1].codec = o.media_caps.video[0].codec;
        assert!(o.validate().is_err(), "duplicate codec");
        let mut o = offer();
        o.security.auth = vec![0; MAX_SECURITY_AUTH_BYTES + 1];
        assert!(o.validate().is_err());
        // and the envelope refuses to open such an offer
        let f = frame_of(&CallBody::Offer(o));
        assert!(matches!(f.open(), Err(OpenError::Invalid(_))));
    }

    #[test]
    fn decode_never_panics_on_garbage_or_truncation() {
        let good = frame_of(&CallBody::Offer(offer())).encode().unwrap();
        for cut in 0..good.len() {
            let _ = CallFrame::decode(&good[..cut]).map(|f| f.open());
        }
        let mut x = 0x1234_5678_9ABC_DEF0u64;
        for len in 0..800usize {
            let mut b: Vec<u8> = (0..len)
                .map(|_| {
                    x ^= x << 13;
                    x ^= x >> 7;
                    x ^= x << 17;
                    x as u8
                })
                .collect();
            if let Some(f) = b.first_mut() {
                *f = 1;
            }
            let _ = CallFrame::decode(&b).map(|f| f.open());
        }
    }

    #[test]
    fn call_ids_are_ordered_for_glare_and_debug_hides_most_of_the_id() {
        let (a, b) = (CallId([0; 16]), CallId([1; 16]));
        assert!(a < b);
        assert_eq!(format!("{a:?}"), "CallId(00000000..)");
    }
}
