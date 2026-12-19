//! macOS hardware video codecs through VideoToolbox. **Shell only: not yet implemented.**
//!
//! Nothing here has been compiled or run: this crate was written on Linux. It exists so the
//! architecture is in place (dependencies chosen and resolving, the backend registered, the
//! contract written down) and so CI builds it on a macOS runner from day one.
//!
//! # Contract for the implementation (what `siar-media-hw` already provides)
//!
//! * `VTCompressionSession` calls back on its own thread and `VTDecompressionSession` is
//!   thread-affine in practice: build sessions inside `siar_media_hw::worker::Threaded{Encoder,
//!   Decoder}`'s factory and turn callbacks into the synchronous `encode`/`decode` the traits want.
//! * VideoToolbox emits **AVCC** with parameter sets only in the `CMFormatDescription`: convert
//!   with `siar_media_hw::h264::{avcc_to_annexb, ParameterSets::from_avcc_record}` and call
//!   `ensure_parameter_sets_before_idr` so every keyframe is self-contained (the wire convention).
//! * Encoder properties for calls: `RealTime = true`, `AllowFrameReordering = false` (no
//!   B-frames), `ProfileLevel = H264 High/Main AutoLevel`, `AverageBitRate`, `MaxKeyFrameInterval`,
//!   and hardware-only via `EnableHardwareAcceleratedVideoEncoder` +
//!   `RequireHardwareAcceleratedVideoEncoder` so a silent software fallback is an error.
//! * Capability honesty: AV1 *hardware decode* exists only on newer Apple silicon and there is no
//!   hardware AV1 encode; probe with `VTIsHardwareDecodeSupported`/`VTCopyVideoEncoderList`, do not
//!   assume. H.264 and HEVC are universal.
//! * It must pass `BackendRegistry::self_test` on a real Mac before it advertises anything.
//!
//! Until then [`VideoToolboxBackend::probe`] returns nothing, so negotiation uses software AV1.

#![cfg(target_os = "macos")]

use siar_media_core::{
    DecodeError, EncodeError, VideoCodec, VideoCodecCapability, VideoDecoder, VideoEncoder,
};
use siar_media_hw::{CodecBackend, EncoderRequest};

#[derive(Default)]
pub struct VideoToolboxBackend;

impl VideoToolboxBackend {
    pub fn new() -> Self {
        Self
    }
}

impl CodecBackend for VideoToolboxBackend {
    fn id(&self) -> &'static str {
        "videotoolbox"
    }
    fn probe(&self) -> Vec<VideoCodecCapability> {
        Vec::new()
    }
    fn create_encoder(&self, r: &EncoderRequest) -> Result<Box<dyn VideoEncoder>, EncodeError> {
        Err(EncodeError::Unsupported(format!("VideoToolbox {} encoder is not implemented", r.codec)))
    }
    fn create_decoder(&self, c: VideoCodec) -> Result<Box<dyn VideoDecoder>, DecodeError> {
        Err(DecodeError::Unsupported(format!("VideoToolbox {c} decoder is not implemented")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn inert_until_implemented() {
        assert!(VideoToolboxBackend::new().probe().is_empty());
    }
}
