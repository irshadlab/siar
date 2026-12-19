//! Windows hardware video codecs through Media Foundation. **Shell only: not yet implemented.**
//!
//! Nothing here has been compiled or run: this crate was written on Linux. See
//! `siar-media-videotoolbox` for the same caveat; CI builds this on a Windows runner.
//!
//! # Why Media Foundation and not NVENC/`cudarc` first
//!
//! Intel, AMD and NVIDIA all ship hardware H.264/HEVC (and, on recent GPUs, AV1) as Media
//! Foundation transforms, so one `IMFTransform` backend covers every vendor. A direct NVENC path
//! (`nvidia-video-codec-sdk`; note `cudarc` is a CUDA driver wrapper, not a codec API, and
//! `nvcodec-rs` does not exist on crates.io) would serve one vendor and can be added later as a
//! second backend in the same registry, ranked above this one, if measurements justify it.
//!
//! # Contract for the implementation
//!
//! * Enumerate with `MFTEnumEx(MFT_CATEGORY_VIDEO_ENCODER/DECODER, MFT_ENUM_FLAG_HARDWARE | SORTANDFILTER)`;
//!   a hardware MFT is *asynchronous* (`MF_TRANSFORM_ASYNC`, must be unlocked) and yields
//!   `METransformNeedInput`/`METransformHaveOutput` events: wrap that into the synchronous trait
//!   calls inside a `siar_media_hw::worker::Threaded{Encoder,Decoder}` (COM apartment per thread:
//!   `CoInitializeEx` on the worker thread, `CoUninitialize` when it ends).
//! * Low-latency encode: `CODECAPI_AVLowLatencyMode`, `CODECAPI_AVEncCommonRateControlMode` =
//!   CBR, `CODECAPI_AVEncMPVDefaultBPictureCount` = 0, `CODECAPI_AVEncMPVGOPSize`.
//! * Output is Annex B; hardware MFTs often emit SPS/PPS on the first frame only: normalise with
//!   `siar_media_hw::h264::ensure_parameter_sets_before_idr`.
//! * AV1 needs the Microsoft AV1 Video Extension; probe, never assume.
//! * It must pass `BackendRegistry::self_test` on real hardware before advertising anything.
//!
//! Until then [`MediaFoundationBackend::probe`] returns nothing.

#![cfg(windows)]

use siar_media_core::{
    DecodeError, EncodeError, VideoCodec, VideoCodecCapability, VideoDecoder, VideoEncoder,
};
use siar_media_hw::{CodecBackend, EncoderRequest};

#[derive(Default)]
pub struct MediaFoundationBackend;

impl MediaFoundationBackend {
    pub fn new() -> Self {
        Self
    }
}

impl CodecBackend for MediaFoundationBackend {
    fn id(&self) -> &'static str {
        "mediafoundation"
    }
    fn probe(&self) -> Vec<VideoCodecCapability> {
        Vec::new()
    }
    fn create_encoder(&self, r: &EncoderRequest) -> Result<Box<dyn VideoEncoder>, EncodeError> {
        Err(EncodeError::Unsupported(format!("Media Foundation {} encoder is not implemented", r.codec)))
    }
    fn create_decoder(&self, c: VideoCodec) -> Result<Box<dyn VideoDecoder>, DecodeError> {
        Err(DecodeError::Unsupported(format!("Media Foundation {c} decoder is not implemented")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn inert_until_implemented() {
        assert!(MediaFoundationBackend::new().probe().is_empty());
    }
}
