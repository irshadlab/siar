use std::sync::Arc;

use siar_call_protocol::WireVideoCodec;
use siar_media_av1::{Av1EncoderSettings, Av1SoftwareDecoder, Av1SoftwareEncoder};
use siar_media_core::capability::Resolution;
use siar_media_core::{VideoCodec, VideoDecoder, VideoEncoder};
use siar_media_hw::{BackendRegistry, EncoderRequest};

pub type CodecPair = (Box<dyn VideoEncoder>, Box<dyn VideoDecoder>);

/// Builds the video codecs the controller negotiated. A failure here is *not* fatal: the runtime
/// reports `VideoCodecFailed` and the controller walks its fallback list (H.264 → … → audio only).
pub trait CodecProvider: Send + 'static {
    fn video(&self, codec: WireVideoCodec, max_width: u32, max_height: u32, fps: u16) -> Result<CodecPair, String>;
}

pub struct DefaultCodecs {
    registry: Arc<BackendRegistry>,
    pub width: u32,
    pub height: u32,
    pub bitrate_bps: u32,
}

impl DefaultCodecs {
    /// `registry`: hardware (and any extra software) backends; software AV1 is built in.
    pub fn new(registry: Arc<BackendRegistry>, width: u32, height: u32, bitrate_bps: u32) -> Self {
        Self { registry, width, height, bitrate_bps }
    }
}

impl CodecProvider for DefaultCodecs {
    fn video(&self, codec: WireVideoCodec, max_w: u32, max_h: u32, fps: u16) -> Result<CodecPair, String> {
        // never exceed what was negotiated, never exceed what we chose to capture
        let (w, h) = (self.width.min(max_w), self.height.min(max_h));
        match codec {
            WireVideoCodec::Av1 => {
                let enc = Av1SoftwareEncoder::new(Av1EncoderSettings { width: w, height: h, speed: 10, target_bitrate_bps: self.bitrate_bps as i32, max_key_frame_interval: u64::from(fps) * 5 })
                    .map_err(|e| e.to_string())?;
                let dec = Av1SoftwareDecoder::new().map_err(|e| e.to_string())?;
                Ok((Box::new(enc), Box::new(dec)))
            }
            WireVideoCodec::H264 | WireVideoCodec::H265 => {
                let vc = if codec == WireVideoCodec::H264 { VideoCodec::H264 } else { VideoCodec::H265 };
                let (enc, _) = self
                    .registry
                    .create_encoder(&EncoderRequest { codec: vc, resolution: Resolution::new(w, h), fps, bitrate_bps: self.bitrate_bps, keyframe_interval_frames: u32::from(fps) * 5 })
                    .map_err(|e| e.to_string())?;
                let (dec, _) = self.registry.create_decoder(vc).map_err(|e| e.to_string())?;
                Ok((enc, dec))
            }
        }
    }
}
