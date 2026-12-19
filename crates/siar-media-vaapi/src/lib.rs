//! Linux hardware video codecs through VA-API.
//!
//! # Why VA-API via `cros-libva` / `cros-codecs`
//!
//! * VA-API is the one interface Intel, AMD (Mesa) and — through `nvidia-vaapi-driver` — NVIDIA
//!   expose on Linux; VDPAU/NVDEC/NVENC would each need their own backend for one vendor.
//! * `cros-codecs` (BSD-3, ChromiumOS) is the only maintained pure-Rust codec layer on top of it:
//!   stateless H.264/H.265/VP8/VP9/AV1 decoders and H.264/H.265/VP9/AV1 encoders, plus a V4L2
//!   backend (`v4l2` feature) for ARM SoCs and Chromebooks that have no VA-API driver. It is
//!   pre-1.0 (0.0.6), so it is pinned exactly and sits behind [`siar_media_hw::CodecBackend`].
//! * `libva` (0.1.x, ~1.5k downloads) was considered and rejected: far less exercised than
//!   `cros-libva` (2.3M downloads), which is what `cros-codecs` itself uses.
//!
//! # Status — read this before relying on it
//!
//! * **Probe: implemented** and compile-checked. It reads what the GPU driver says it supports
//!   ([`hardware_support`]).
//! * **Sessions: not implemented.** `cros-codecs`' encoder wants GBM-allocated, pooled frames,
//!   border extension and an asynchronous job/poll loop; that is ~300 lines that can only be
//!   validated on a machine with a render node, and this crate was written without one. Until
//!   sessions exist, [`VaapiBackend::probe`] advertises **nothing**, so negotiation never selects
//!   a path that cannot run. What the GPU *could* do is logged at `info` for diagnostics.
//! * When sessions land they go through `siar_media_hw::worker::Threaded{Encoder,Decoder}`
//!   (VA-API's `Display` is `Rc`-based, hence `!Send`) and must pass
//!   `BackendRegistry::self_test` on real hardware before being advertised.

#![cfg_attr(not(target_os = "linux"), allow(unused))]

use siar_media_core::{
    DecodeError, EncodeError, VideoCapabilities, VideoCodec, VideoCodecCapability, VideoDecoder,
    VideoEncoder,
};
use siar_media_hw::{CodecBackend, EncoderRequest};

/// What the GPU driver reports for one codec.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HardwareSupport {
    pub codec: VideoCodec,
    pub can_encode: bool,
    pub can_decode: bool,
}

/// Raw `(VAProfile, VAEntrypoint)` pairs as VA-API reports them. Plain integers so the mapping
/// below is testable without a GPU.
pub type ProfileEntrypoint = (i32, u32);

#[cfg(target_os = "linux")]
mod ids {
    use libva::{VAEntrypoint, VAProfile};
    pub const H264_PROFILES: [i32; 4] = [
        VAProfile::VAProfileH264ConstrainedBaseline,
        VAProfile::VAProfileH264Main,
        VAProfile::VAProfileH264High,
        VAProfile::VAProfileH264MultiviewHigh,
    ];
    pub const H265_PROFILES: [i32; 1] = [VAProfile::VAProfileHEVCMain];
    pub const AV1_PROFILES: [i32; 1] = [VAProfile::VAProfileAV1Profile0];
    pub const DECODE: u32 = VAEntrypoint::VAEntrypointVLD;
    pub const ENCODE: [u32; 2] = [VAEntrypoint::VAEntrypointEncSlice, VAEntrypoint::VAEntrypointEncSliceLP];
}

/// Maps driver-reported pairs to per-codec support. Pure.
#[cfg(target_os = "linux")]
pub fn summarize(pairs: &[ProfileEntrypoint]) -> Vec<HardwareSupport> {
    let mut out = Vec::new();
    for (codec, profiles) in [
        (VideoCodec::H264, &ids::H264_PROFILES[..]),
        (VideoCodec::H265, &ids::H265_PROFILES[..]),
        (VideoCodec::Av1, &ids::AV1_PROFILES[..]),
    ] {
        let relevant = pairs.iter().filter(|(p, _)| profiles.contains(p));
        let (mut enc, mut dec) = (false, false);
        for (_, ep) in relevant {
            enc |= ids::ENCODE.contains(ep);
            dec |= *ep == ids::DECODE;
        }
        if enc || dec {
            out.push(HardwareSupport { codec, can_encode: enc, can_decode: dec });
        }
    }
    out
}

/// Opens the first usable DRM render node and asks the driver. `Ok(vec![])` when there is no
/// GPU, no VA-API driver, or none of the codecs we care about; never panics.
#[cfg(target_os = "linux")]
pub fn hardware_support() -> Vec<HardwareSupport> {
    let Some(display) = libva::Display::open() else {
        tracing::debug!("VA-API: no usable DRM render node / driver");
        return Vec::new();
    };
    let profiles = match display.query_config_profiles() {
        Ok(p) => p,
        Err(e) => {
            tracing::debug!(?e, "VA-API: could not list profiles");
            return Vec::new();
        }
    };
    let mut pairs = Vec::new();
    for p in profiles {
        if let Ok(eps) = display.query_config_entrypoints(p) {
            pairs.extend(eps.into_iter().map(|ep| (p, ep)));
        }
    }
    summarize(&pairs)
}

#[cfg(not(target_os = "linux"))]
pub fn hardware_support() -> Vec<HardwareSupport> {
    Vec::new()
}

#[derive(Default)]
pub struct VaapiBackend;

impl VaapiBackend {
    pub fn new() -> Self {
        Self
    }
}

impl CodecBackend for VaapiBackend {
    fn id(&self) -> &'static str {
        "vaapi"
    }

    /// Advertises nothing until sessions exist (see the crate docs): a capability we cannot
    /// serve would be selected by negotiation and then fail mid-call setup.
    fn probe(&self) -> Vec<VideoCodecCapability> {
        for s in hardware_support() {
            tracing::info!(
                codec = %s.codec, encode = s.can_encode, decode = s.can_decode,
                "VA-API hardware supports this codec; software path stays in use (sessions not implemented)"
            );
        }
        Vec::new()
    }

    fn create_encoder(&self, request: &EncoderRequest) -> Result<Box<dyn VideoEncoder>, EncodeError> {
        Err(EncodeError::Unsupported(format!("VA-API {} encoder sessions are not implemented", request.codec)))
    }

    fn create_decoder(&self, codec: VideoCodec) -> Result<Box<dyn VideoDecoder>, DecodeError> {
        Err(DecodeError::Unsupported(format!("VA-API {codec} decoder sessions are not implemented")))
    }
}

#[allow(dead_code)]
fn _assert_object_safe(_: &dyn CodecBackend, _: VideoCapabilities) {}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use libva::{VAEntrypoint as E, VAProfile as P};

    #[test]
    fn typical_intel_report_maps_to_codecs() {
        let pairs = [
            (P::VAProfileH264Main, E::VAEntrypointVLD),
            (P::VAProfileH264Main, E::VAEntrypointEncSliceLP),
            (P::VAProfileH264High, E::VAEntrypointVLD),
            (P::VAProfileHEVCMain, E::VAEntrypointVLD),
            (P::VAProfileAV1Profile0, E::VAEntrypointVLD),
            (P::VAProfileVP9Profile0, E::VAEntrypointVLD), // not a codec we negotiate
        ];
        let s = summarize(&pairs);
        let find = |c| s.iter().find(|x| x.codec == c).copied();
        assert_eq!(find(VideoCodec::H264), Some(HardwareSupport { codec: VideoCodec::H264, can_encode: true, can_decode: true }));
        assert_eq!(find(VideoCodec::H265), Some(HardwareSupport { codec: VideoCodec::H265, can_encode: false, can_decode: true }));
        assert_eq!(find(VideoCodec::Av1), Some(HardwareSupport { codec: VideoCodec::Av1, can_encode: false, can_decode: true }));
        assert_eq!(s.len(), 3);
    }

    #[test]
    fn nothing_reported_means_nothing_claimed() {
        assert!(summarize(&[]).is_empty());
        assert!(summarize(&[(P::VAProfileVP8Version0_3, E::VAEntrypointVLD)]).is_empty());
    }

    #[test]
    fn probe_does_not_panic_without_a_gpu_and_advertises_nothing() {
        // On CI/sandboxes there is no render node: must degrade to an empty answer.
        let _ = hardware_support();
        assert!(VaapiBackend::new().probe().is_empty());
    }

    #[test]
    fn unimplemented_sessions_say_so_and_registry_survives() {
        use siar_media_hw::BackendRegistry;
        use std::sync::Arc;
        let mut r = BackendRegistry::new();
        r.register(Arc::new(VaapiBackend::new()));
        assert!(r.capabilities().codecs.is_empty(), "nothing advertised -> negotiation falls back to software AV1");
        assert!(r.self_test().is_empty());
    }
}
