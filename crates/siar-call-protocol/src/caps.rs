//! Media capabilities and negotiated media (§31–42).
//!
//! Only *codecs* travel. Whether a peer decodes AV1 in hardware or software is local policy
//! (§34) and never appears here; the offer carries the sender's codec preference **order**, which
//! each side derives locally from its hardware/battery/thermal situation (§35).

use serde::{Deserialize, Serialize};

pub const MAX_VIDEO_CODECS: usize = 8;
pub const MAX_PROFILES: usize = 8;
pub const MAX_PROFILE_LEN: usize = 32;
pub const MAX_DIMENSION: u32 = 16_384;
pub const MAX_FPS: u16 = 240;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AudioCodec {
    Opus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum WireVideoCodec {
    H264,
    H265,
    Av1,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioCaps {
    /// Opus is mandatory (§174): a peer that does not list it cannot call.
    pub codecs: Vec<AudioCodec>,
    pub max_channels: u8,
    pub fec: bool,
    pub dtx: bool,
}

impl AudioCaps {
    pub fn opus() -> Self {
        Self { codecs: vec![AudioCodec::Opus], max_channels: 2, fec: true, dtx: true }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VideoCodecCaps {
    pub codec: WireVideoCodec,
    pub profiles: Vec<String>,
    pub max_width: u32,
    pub max_height: u32,
    pub max_fps: u16,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaCapabilitySet {
    pub audio: AudioCaps,
    /// Sender's preference order, best first.
    pub video: Vec<VideoCodecCaps>,
    pub screen_share: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidCaps(pub &'static str);

impl MediaCapabilitySet {
    pub fn validate(&self) -> Result<(), InvalidCaps> {
        if self.audio.codecs.is_empty() || self.audio.codecs.len() > 4 {
            return Err(InvalidCaps("audio codec list size"));
        }
        if self.audio.max_channels == 0 || self.audio.max_channels > 2 {
            return Err(InvalidCaps("audio channels"));
        }
        if self.video.len() > MAX_VIDEO_CODECS {
            return Err(InvalidCaps("too many video codecs"));
        }
        for v in &self.video {
            if v.profiles.len() > MAX_PROFILES || v.profiles.iter().any(|p| p.len() > MAX_PROFILE_LEN) {
                return Err(InvalidCaps("profile list"));
            }
            if v.max_width == 0 || v.max_height == 0 || v.max_width > MAX_DIMENSION || v.max_height > MAX_DIMENSION {
                return Err(InvalidCaps("resolution"));
            }
            if v.max_fps == 0 || v.max_fps > MAX_FPS {
                return Err(InvalidCaps("fps"));
            }
        }
        // a codec listed twice would make "first match wins" ambiguous
        for (i, a) in self.video.iter().enumerate() {
            if self.video[i + 1..].iter().any(|b| b.codec == a.codec) {
                return Err(InvalidCaps("duplicate video codec"));
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NegotiatedAudio {
    pub codec: AudioCodec,
    pub sample_rate: u32,
    pub channels: u8,
    pub packet_ms: u16,
    pub fec: bool,
    pub dtx: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NegotiatedVideo {
    pub codec: WireVideoCodec,
    pub profile: String,
    /// An upper bound (§40): runtime adaptation may go below it without renegotiating.
    pub max_width: u32,
    pub max_height: u32,
    pub max_fps: u16,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NegotiatedMedia {
    pub audio: Option<NegotiatedAudio>,
    pub video: Option<NegotiatedVideo>,
    pub screen_share: Option<NegotiatedVideo>,
    /// Remaining mutually supported video codecs in order, so a local codec failure can be
    /// answered by switching without a fresh negotiation round (§172–173).
    pub fallback_video: Vec<WireVideoCodec>,
}

impl NegotiatedMedia {
    pub fn validate(&self) -> Result<(), InvalidCaps> {
        if self.fallback_video.len() > MAX_VIDEO_CODECS {
            return Err(InvalidCaps("fallback list"));
        }
        for v in self.video.iter().chain(self.screen_share.iter()) {
            if v.profile.len() > MAX_PROFILE_LEN
                || v.max_width == 0 || v.max_height == 0
                || v.max_width > MAX_DIMENSION || v.max_height > MAX_DIMENSION
                || v.max_fps == 0 || v.max_fps > MAX_FPS
            {
                return Err(InvalidCaps("negotiated video bounds"));
            }
        }
        Ok(())
    }
}
