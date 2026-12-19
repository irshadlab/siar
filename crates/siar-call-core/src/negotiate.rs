//! Media negotiation (§31–42, §171–174).
//!
//! * Opus is mandatory; no common audio ⇒ no call (§174).
//! * Video is negotiated per *codec*, never per implementation (§34): the offerer's order wins
//!   among codecs both sides can do. Both sides need to both encode and decode it, since a call
//!   is bidirectional. The rest of the common codecs become the ordered fallback set (§172).
//! * Failure to agree on video degrades to an audio call (§36) unless the caller insisted.
//! * Resolution/fps are *upper bounds* (§40): the minimum of both sides.

use siar_call_protocol::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum NegotiationError {
    #[error("no common audio codec")]
    NoCommonAudio,
    #[error("video was required but no common video codec exists")]
    NoCommonVideo,
    #[error("group calls are not supported in call/1 v1")]
    UnsupportedKind,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct NegotiationPolicy {
    /// Fail instead of falling back to audio when video cannot be agreed.
    pub require_video: bool,
}

fn common_profile(a: &[String], b: &[String]) -> Option<String> {
    if a.is_empty() || b.is_empty() {
        return Some(String::new()); // "unspecified / default profile"
    }
    a.iter().find(|p| b.iter().any(|q| q.eq_ignore_ascii_case(p))).cloned()
}

/// Per-codec agreement, in the offerer's preference order.
fn common_video(offerer: &MediaCapabilitySet, answerer: &MediaCapabilitySet) -> Vec<NegotiatedVideo> {
    offerer
        .video
        .iter()
        .filter_map(|o| {
            let a = answerer.video.iter().find(|a| a.codec == o.codec)?;
            Some(NegotiatedVideo {
                codec: o.codec,
                profile: common_profile(&o.profiles, &a.profiles)?,
                max_width: o.max_width.min(a.max_width),
                max_height: o.max_height.min(a.max_height),
                max_fps: o.max_fps.min(a.max_fps),
            })
        })
        .collect()
}

pub fn negotiate(
    offerer: &MediaCapabilitySet,
    answerer: &MediaCapabilitySet,
    kind: CallKind,
    policy: NegotiationPolicy,
) -> Result<NegotiatedMedia, NegotiationError> {
    if !kind.is_one_to_one() {
        return Err(NegotiationError::UnsupportedKind);
    }
    if !offerer.audio.codecs.contains(&AudioCodec::Opus) || !answerer.audio.codecs.contains(&AudioCodec::Opus) {
        return Err(NegotiationError::NoCommonAudio);
    }
    let audio = NegotiatedAudio {
        codec: AudioCodec::Opus,
        sample_rate: 48_000,
        channels: 1, // mono voice by default; stereo is an explicit later renegotiation
        packet_ms: 20,
        fec: offerer.audio.fec && answerer.audio.fec,
        dtx: offerer.audio.dtx && answerer.audio.dtx,
    };

    let common = common_video(offerer, answerer);
    let mut media = NegotiatedMedia { audio: Some(audio), ..Default::default() };
    if kind.wants_video() || kind == CallKind::ScreenShare {
        match common.split_first() {
            Some((primary, rest)) => {
                if kind.wants_video() {
                    media.video = Some(primary.clone());
                    media.fallback_video = rest.iter().map(|v| v.codec).collect();
                }
                if kind == CallKind::ScreenShare && offerer.screen_share && answerer.screen_share {
                    media.screen_share = Some(primary.clone());
                    media.fallback_video = rest.iter().map(|v| v.codec).collect();
                }
            }
            None if policy.require_video => return Err(NegotiationError::NoCommonVideo),
            None => {} // audio-only (§36)
        }
    }
    Ok(media)
}

/// The proposal that follows a local video-codec failure (§173): next codec from the fallback
/// set, or no video at all (audio continues) when none is left. Bounds carry over from the
/// current negotiation and the profile becomes "unspecified", because a profile name is only
/// meaningful for its own codec.
pub fn after_video_codec_failure(current: &NegotiatedMedia, failed: WireVideoCodec) -> NegotiatedMedia {
    let mut next = current.clone();
    let template = current.video.clone();
    next.fallback_video.retain(|c| *c != failed);
    match (template, next.fallback_video.first().copied()) {
        (Some(t), Some(codec)) if t.codec == failed => {
            next.video = Some(NegotiatedVideo { codec, profile: String::new(), ..t });
            next.fallback_video.remove(0);
        }
        (Some(t), _) if t.codec == failed => next.video = None,
        _ => {} // the failed codec is not the one in use: nothing to change
    }
    next
}

/// A peer's renegotiation proposal is acceptable only if it stays inside what *this call already
/// agreed*: same audio, no codec that was never negotiated, no bigger bounds (a peer must not be
/// able to talk us into a 16K stream mid-call).
pub fn proposal_is_within(current: &NegotiatedMedia, proposal: &NegotiatedMedia, offered_codecs: &[WireVideoCodec]) -> bool {
    if proposal.audio != current.audio {
        return false;
    }
    let known = |c: WireVideoCodec| {
        offered_codecs.contains(&c) || current.video.as_ref().is_some_and(|v| v.codec == c) || current.fallback_video.contains(&c)
    };
    let bounded = |p: &NegotiatedVideo, base: Option<&NegotiatedVideo>| {
        known(p.codec)
            && base.is_none_or(|b| p.max_width <= b.max_width && p.max_height <= b.max_height && p.max_fps <= b.max_fps)
    };
    let video_ok = proposal.video.as_ref().is_none_or(|p| {
        // bounds may only shrink relative to what is in use, or equal the negotiated envelope
        bounded(p, current.video.as_ref())
    });
    let share_ok = proposal.screen_share.as_ref().is_none_or(|p| bounded(p, current.screen_share.as_ref().or(current.video.as_ref())));
    video_ok && share_ok && proposal.fallback_video.iter().all(|c| known(*c))
}

#[cfg(any(test, feature = "testkit"))]
pub fn test_caps(codecs: &[(WireVideoCodec, u32, u32, u16)], screen: bool) -> MediaCapabilitySet {
    MediaCapabilitySet {
        audio: AudioCaps::opus(),
        video: codecs
            .iter()
            .map(|(c, w, h, f)| VideoCodecCaps { codec: *c, profiles: vec![], max_width: *w, max_height: *h, max_fps: *f })
            .collect(),
        screen_share: screen,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use WireVideoCodec::*;

    #[test]
    fn offerers_order_wins_and_bounds_are_the_minimum() {
        let a = test_caps(&[(Av1, 1920, 1080, 60), (H265, 1920, 1080, 60), (H264, 1920, 1080, 60)], true);
        let b = test_caps(&[(H264, 1280, 720, 30), (Av1, 1280, 720, 30)], true);
        let m = negotiate(&a, &b, CallKind::Video, Default::default()).unwrap();
        let v = m.video.unwrap();
        assert_eq!((v.codec, v.max_width, v.max_height, v.max_fps), (Av1, 1280, 720, 30));
        assert_eq!(m.fallback_video, vec![H264], "H.265 is not common, H.264 is the fallback");
        assert!(m.audio.is_some() && m.screen_share.is_none());
    }

    #[test]
    fn video_failure_degrades_to_audio_unless_required() {
        let a = test_caps(&[(Av1, 1280, 720, 30)], false);
        let b = test_caps(&[(H264, 1280, 720, 30)], false);
        let m = negotiate(&a, &b, CallKind::Video, Default::default()).unwrap();
        assert!(m.video.is_none() && m.audio.is_some(), "audio-only fallback (§36)");
        assert_eq!(negotiate(&a, &b, CallKind::Video, NegotiationPolicy { require_video: true }), Err(NegotiationError::NoCommonVideo));
    }

    #[test]
    fn audio_calls_never_negotiate_video_and_opus_is_mandatory() {
        let a = test_caps(&[(Av1, 1280, 720, 30)], false);
        assert!(negotiate(&a, &a, CallKind::Audio, Default::default()).unwrap().video.is_none());
        let mut no_opus = a.clone();
        no_opus.audio.codecs.clear();
        assert_eq!(negotiate(&no_opus, &a, CallKind::Audio, Default::default()), Err(NegotiationError::NoCommonAudio));
        assert_eq!(negotiate(&a, &a, CallKind::GroupAudio, Default::default()), Err(NegotiationError::UnsupportedKind));
    }

    #[test]
    fn profiles_must_intersect_when_both_sides_list_them() {
        let mut a = test_caps(&[(H264, 1280, 720, 30)], false);
        let mut b = a.clone();
        a.video[0].profiles = vec!["high".into()];
        b.video[0].profiles = vec!["baseline".into()];
        assert!(negotiate(&a, &b, CallKind::Video, Default::default()).unwrap().video.is_none());
        b.video[0].profiles = vec!["Baseline".into(), "HIGH".into()];
        assert_eq!(negotiate(&a, &b, CallKind::Video, Default::default()).unwrap().video.unwrap().profile, "high");
    }

    #[test]
    fn codec_failure_walks_the_fallback_set_then_drops_video_not_the_call() {
        let a = test_caps(&[(Av1, 1280, 720, 30), (H265, 1280, 720, 30), (H264, 1280, 720, 30)], false);
        let m = negotiate(&a, &a, CallKind::Video, Default::default()).unwrap();
        assert_eq!(m.fallback_video, vec![H265, H264]);
        let m2 = after_video_codec_failure(&m, Av1);
        assert_eq!(m2.video.as_ref().unwrap().codec, H265);
        assert_eq!(m2.fallback_video, vec![H264]);
        let m3 = after_video_codec_failure(&m2, H265);
        assert_eq!(m3.video.as_ref().unwrap().codec, H264);
        let m4 = after_video_codec_failure(&m3, H264);
        assert!(m4.video.is_none() && m4.audio.is_some(), "no codec left: audio continues");
        // a failure report for a codec not in use changes nothing
        assert_eq!(after_video_codec_failure(&m, H264), m.clone().tap_remove(H264));
    }

    trait Tap {
        fn tap_remove(self, c: WireVideoCodec) -> Self;
    }
    impl Tap for NegotiatedMedia {
        fn tap_remove(mut self, c: WireVideoCodec) -> Self {
            self.fallback_video.retain(|x| *x != c);
            self
        }
    }

    #[test]
    fn a_peer_cannot_widen_the_call_through_renegotiation() {
        let a = test_caps(&[(Av1, 1280, 720, 30), (H264, 1280, 720, 30)], true);
        let cur = negotiate(&a, &a, CallKind::Video, Default::default()).unwrap();
        let offered = [Av1, H264];
        assert!(proposal_is_within(&cur, &after_video_codec_failure(&cur, Av1), &offered));
        let mut bigger = cur.clone();
        bigger.video.as_mut().unwrap().max_width = 3840;
        assert!(!proposal_is_within(&cur, &bigger, &offered));
        let mut other_codec = cur.clone();
        other_codec.video.as_mut().unwrap().codec = H265;
        assert!(!proposal_is_within(&cur, &other_codec, &offered), "H.265 was never negotiated");
        let mut other_audio = cur.clone();
        other_audio.audio.as_mut().unwrap().channels = 2;
        assert!(!proposal_is_within(&cur, &other_audio, &offered));
    }
}
