//! Software AV1 encode via `rav1e` — verified against `rav1e 0.8.1`'s
//! actual source (not just its docs): `Config::new()
//! .with_encoder_config(..).new_context::<u8>()`, `ctx.new_frame()`,
//! `frame.planes[i].copy_from_raw_u8(bytes, stride, bytewidth)`,
//! `ctx.send_frame(frame)`, `ctx.receive_packet()` returning
//! `Packet { data, frame_type, .. }`. All pure-Rust, no `unsafe` written
//! by this crate.
//!
//! One field's unit is not 100% confirmed by the doc comment alone:
//! `EncoderConfig::bitrate` (`i32`) is documented only as "the target
//! bitrate for the bitrate mode" without stating units in the struct
//! doc. Every external reference for rav1e (its own CLI's `--bitrate`
//! flag, which multiplies by 1000 before assigning this field) points
//! to bits/second, and that's what this module assumes — but this is
//! the one place in this file that's inference rather than something
//! read directly off a type signature. Worth a quick sanity check
//! (encode a few seconds at a known bitrate, measure output size) on
//! real hardware before trusting the target-bitrate numbers exactly.

use rav1e::prelude::{ChromaSampling, Config, Context, EncoderConfig, FrameParameters, FrameType, FrameTypeOverride};
use siar_media_core::{EncodeError, RawVideoFrame, VideoCodec, VideoEncoder};

pub struct Av1SoftwareEncoder {
    context: Context<u8>,
    width: usize,
    height: usize,
    force_keyframe: bool,
    /// Capture timestamps of frames still inside rav1e, keyed by input frame number: a packet
    /// belongs to an *earlier* input than the one just sent, so its timestamp must come from here.
    inflight_ts: std::collections::VecDeque<(u64, u64)>,
    next_input: u64,
}

pub struct Av1EncoderSettings {
    pub width: u32,
    pub height: u32,
    /// 0 (slowest/best quality) – 10 (fastest). rav1e's own
    /// `with_speed_preset` clamps anything above 10 to 10.
    pub speed: u8,
    pub target_bitrate_bps: i32,
    pub max_key_frame_interval: u64,
}

impl Av1SoftwareEncoder {
    pub fn new(settings: Av1EncoderSettings) -> Result<Self, EncodeError> {
        if settings.width < 16 || settings.height < 16 {
            // rav1e's own `InvalidConfig::InvalidWidth`/`InvalidHeight`
            // reject below 16 — checking here first gives a clearer
            // error than whatever `new_context` would report.
            return Err(EncodeError::Unsupported(format!(
                "AV1 requires width and height >= 16, got {}x{}",
                settings.width, settings.height
            )));
        }

        let mut enc_cfg = EncoderConfig::with_speed_preset(settings.speed);
        enc_cfg.width = settings.width as usize;
        enc_cfg.height = settings.height as usize;
        enc_cfg.bit_depth = 8;
        enc_cfg.chroma_sampling = ChromaSampling::Cs420;
        enc_cfg.bitrate = settings.target_bitrate_bps;
        enc_cfg.max_key_frame_interval = settings.max_key_frame_interval.max(1);
        // Realtime calling, not offline transcoding: don't reorder
        // frames waiting for a better encode decision (architecture
        // doc §48's "call quality controller" needs predictable,
        // in-order output to react to).
        enc_cfg.low_latency = true;
        // Measured (rav1e 0.8, 64x64, speed 10, low_latency): with the default
        // `rdo_lookahead_frames` the first packet appears only after 13 input frames
        // (~430 ms at 30 fps); with 1 it appears after 4 (~133 ms). 0 is rejected, and neither
        // scene detection nor the rate-control reservoir lowers it further, so 4 frames is
        // rav1e's floor. That latency is why hardware encoders rank above this one.
        enc_cfg.speed_settings.rdo_lookahead_frames = 1;

        let cfg = Config::new().with_encoder_config(enc_cfg);
        let context: Context<u8> = cfg
            .new_context()
            .map_err(|e| EncodeError::Backend(format!("rav1e config rejected: {e}")))?;

        Ok(Self {
            context,
            width: settings.width as usize,
            height: settings.height as usize,
            force_keyframe: false,
            inflight_ts: std::collections::VecDeque::new(),
            next_input: 0,
        })
    }
}

impl VideoEncoder for Av1SoftwareEncoder {
    fn codec(&self) -> VideoCodec {
        VideoCodec::Av1
    }

    fn request_keyframe(&mut self) {
        self.force_keyframe = true;
    }

    fn encode(
        &mut self,
        frame: &RawVideoFrame,
    ) -> Result<siar_media_core::EncodedVideoFrame, EncodeError> {
        if !frame.is_well_formed() {
            return Err(EncodeError::MalformedFrame);
        }
        if frame.resolution.width as usize != self.width
            || frame.resolution.height as usize != self.height
        {
            return Err(EncodeError::Unsupported(format!(
                "encoder configured for {}x{}, got {}x{}",
                self.width, self.height, frame.resolution.width, frame.resolution.height
            )));
        }

        let mut rav1e_frame = self.context.new_frame();
        // Plane 0 = Y (full resolution), planes 1/2 = U/V (halved in
        // both dimensions for 4:2:0) — `RawVideoFrame`'s own doc comment
        // on `expected_plane_sizes` describes the same layout, so these
        // strides match what `is_well_formed` already validated above.
        rav1e_frame.planes[0].copy_from_raw_u8(&frame.y_plane, self.width, 1);
        let chroma_stride = self.width.div_ceil(2);
        rav1e_frame.planes[1].copy_from_raw_u8(&frame.u_plane, chroma_stride, 1);
        rav1e_frame.planes[2].copy_from_raw_u8(&frame.v_plane, chroma_stride, 1);

        let params = std::mem::take(&mut self.force_keyframe).then(|| FrameParameters {
            frame_type_override: FrameTypeOverride::Key,
            ..Default::default()
        });
        self.context
            .send_frame((rav1e_frame, params))
            .map_err(|e| EncodeError::Backend(format!("send_frame: {e}")))?;
        self.inflight_ts.push_back((self.next_input, frame.timestamp_micros));
        self.next_input += 1;

        // rav1e can buffer several frames before it starts producing
        // packets (lookahead) even in low-latency mode's reduced form —
        // `EncoderStatus::NeedMoreData` is not a real error here, it
        // just means "no packet yet, feed more frames," which for a
        // realtime caller means: this call produced no output this
        // time, and that's fine, the caller keeps calling `encode` for
        // the next frame.
        loop {
            match self.context.receive_packet() {
                Ok(packet) => {
                    // The packet encodes input `input_frameno`, which is *not* the frame we just
                    // sent (rav1e buffers a few). Stamp it with the capture time of the frame it
                    // actually contains, not the newest input's.
                    let mut ts = frame.timestamp_micros;
                    while let Some((n, t)) = self.inflight_ts.front().copied() {
                        if n < packet.input_frameno {
                            self.inflight_ts.pop_front();
                        } else {
                            if n == packet.input_frameno {
                                ts = t;
                            }
                            break;
                        }
                    }
                    return Ok(siar_media_core::EncodedVideoFrame {
                        codec: VideoCodec::Av1,
                        data: packet.data,
                        is_keyframe: packet.frame_type == FrameType::KEY,
                        timestamp_micros: ts,
                    });
                }
                Err(rav1e::EncoderStatus::NeedMoreData) => {
                    // No packet ready yet for *this* call. Real-time
                    // callers feed frames one at a time and just accept
                    // an empty result here; this thin wrapper reports
                    // it as an empty (zero-byte) non-keyframe rather
                    // than an error, since "no output yet" isn't a
                    // failure — it's normal lookahead behavior.
                    return Ok(siar_media_core::EncodedVideoFrame {
                        codec: VideoCodec::Av1,
                        data: Vec::new(),
                        is_keyframe: false,
                        timestamp_micros: frame.timestamp_micros,
                    });
                }
                Err(rav1e::EncoderStatus::Encoded) => continue,
                Err(e) => return Err(EncodeError::Backend(format!("receive_packet: {e}"))),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use siar_media_core::capability::Resolution;

    fn blank_frame(width: u32, height: u32, timestamp_micros: u64) -> RawVideoFrame {
        let (y, u, v) = RawVideoFrame::expected_plane_sizes(Resolution::new(width, height));
        RawVideoFrame {
            resolution: Resolution::new(width, height),
            y_plane: vec![16; y],  // 16 = standard "black" in limited-range YUV
            u_plane: vec![128; u], // 128 = neutral chroma
            v_plane: vec![128; v],
            timestamp_micros,
        }
    }

    fn gradient_frame(w: u32, h: u32, n: u64) -> RawVideoFrame {
        let (y, u, v) = RawVideoFrame::expected_plane_sizes(Resolution::new(w, h));
        RawVideoFrame {
            resolution: Resolution::new(w, h),
            y_plane: (0..y).map(|i| (((i % w as usize) as u64 * 3 + n * 5) % 220) as u8 + 16).collect(),
            u_plane: vec![128; u],
            v_plane: vec![128; v],
            timestamp_micros: n * 33_333,
        }
    }

    fn encoder(max_key: u64) -> Av1SoftwareEncoder {
        Av1SoftwareEncoder::new(Av1EncoderSettings { width: 64, height: 64, speed: 10, target_bitrate_bps: 200_000, max_key_frame_interval: max_key }).unwrap()
    }

    #[test]
    fn output_packets_carry_the_capture_time_of_the_frame_they_contain() {
        let mut enc = encoder(10_000);
        let mut outputs = Vec::new();
        for n in 0..40u64 {
            let f = enc.encode(&gradient_frame(64, 64, n)).unwrap();
            if !f.data.is_empty() {
                outputs.push(f.timestamp_micros);
            }
        }
        assert!(outputs.len() >= 30, "steady state: one packet per input after the pipeline fills ({})", outputs.len());
        // every timestamp is one of the real capture times, in order, none repeated
        for w in outputs.windows(2) {
            assert!(w[1] > w[0], "timestamps strictly increase: {outputs:?}");
        }
        assert!(outputs.iter().all(|t| t % 33_333 == 0), "each is an actual capture timestamp: {outputs:?}");
        assert_eq!(outputs[0], 0, "the first packet is frame 0's, not the newest input's");
    }

    #[test]
    fn the_first_packet_appears_within_the_measured_pipeline_latency() {
        let mut enc = encoder(10_000);
        let first = (0..20u64).find(|n| !enc.encode(&gradient_frame(64, 64, *n)).unwrap().data.is_empty());
        assert!(first.is_some_and(|n| n <= 4), "first packet after {first:?} inputs; rav1e's measured floor is 4, the default was 13");
    }

    #[test]
    fn a_requested_keyframe_is_the_very_next_frame_encoded_and_only_that_one() {
        let mut enc = encoder(10_000); // no scheduled keyframes
        let mut keys = Vec::new();
        for n in 0..40u64 {
            if n == 20 {
                enc.request_keyframe();
            }
            let f = enc.encode(&gradient_frame(64, 64, n)).unwrap();
            if f.is_keyframe {
                keys.push(f.timestamp_micros / 33_333); // which *input frame* became a keyframe
            }
        }
        assert_eq!(keys, vec![0, 20], "stream-start keyframe, then exactly the requested frame");
    }

    #[test]
    fn rejects_sub_16_dimensions_before_touching_rav1e() {
        let result = Av1SoftwareEncoder::new(Av1EncoderSettings {
            width: 8,
            height: 8,
            speed: 10,
            target_bitrate_bps: 500_000,
            max_key_frame_interval: 120,
        });
        assert!(matches!(result, Err(EncodeError::Unsupported(_))));
    }

    #[test]
    fn encoding_a_well_formed_frame_does_not_error() {
        // Speed 10 (fastest) keeps this test from being slow; still a
        // real rav1e encode of a real (blank) frame, not a mock.
        let mut encoder = Av1SoftwareEncoder::new(Av1EncoderSettings {
            width: 64,
            height: 64,
            speed: 10,
            target_bitrate_bps: 200_000,
            max_key_frame_interval: 30,
        })
        .unwrap();

        let frame = blank_frame(64, 64, 0);
        let result = encoder.encode(&frame);
        assert!(result.is_ok(), "{result:?}");
    }

    #[test]
    fn mismatched_resolution_is_rejected() {
        let mut encoder = Av1SoftwareEncoder::new(Av1EncoderSettings {
            width: 64,
            height: 64,
            speed: 10,
            target_bitrate_bps: 200_000,
            max_key_frame_interval: 30,
        })
        .unwrap();

        let frame = blank_frame(32, 32, 0);
        assert!(matches!(
            encoder.encode(&frame),
            Err(EncodeError::Unsupported(_))
        ));
    }

    #[test]
    fn malformed_frame_is_rejected_before_reaching_rav1e() {
        let mut encoder = Av1SoftwareEncoder::new(Av1EncoderSettings {
            width: 64,
            height: 64,
            speed: 10,
            target_bitrate_bps: 200_000,
            max_key_frame_interval: 30,
        })
        .unwrap();

        let mut frame = blank_frame(64, 64, 0);
        frame.u_plane.pop();
        assert_eq!(encoder.encode(&frame), Err(EncodeError::MalformedFrame));
    }
}

/// Encode speed on *this* machine. `cargo test -p siar-media-av1 -- --ignored --nocapture bench`.
///
/// Two build pitfalls measured while writing this (single throttled core, no `asm` feature):
/// * rav1e's encoder is generic (`Context<u8>`), so its hot code is compiled in **this** crate,
///   not in rav1e: `[profile.dev.package.rav1e] opt-level = 3` alone changed nothing. Set the
///   override on `siar-media-av1` too, and turn off `debug-assertions` for both (rav1e's are
///   expensive). With both: 64x64 3.9 ms, 320x180 39 ms, 640x360 102 ms per frame; without:
///   39 ms, 522 ms, 1668 ms.
/// * even optimised, software AV1 at 360p is ~10 fps on a weak core. Advertise software AV1
///   conservatively (or calibrate with this loop at startup): Part 29 §35.
#[cfg(test)]
mod bench {
    use super::*;
    use siar_media_core::capability::Resolution;

    #[test]
    #[ignore = "benchmark: prints ms/frame"]
    fn bench_encode_ms_per_frame() {
        for (w, h) in [(64u32, 64u32), (320, 180), (640, 360)] {
            let mut enc = Av1SoftwareEncoder::new(Av1EncoderSettings { width: w, height: h, speed: 10, target_bitrate_bps: 300_000, max_key_frame_interval: 300 }).unwrap();
            let (y, u, v) = RawVideoFrame::expected_plane_sizes(Resolution::new(w, h));
            let t = std::time::Instant::now();
            let n = 40;
            for i in 0..n {
                let f = RawVideoFrame { resolution: Resolution::new(w, h), y_plane: (0..y).map(|k| ((k + i * 7) % 200) as u8 + 20).collect(), u_plane: vec![128; u], v_plane: vec![128; v], timestamp_micros: i as u64 * 33_333 };
                enc.encode(&f).unwrap();
            }
            println!("{w}x{h}: {:.1} ms/frame", t.elapsed().as_secs_f64() * 1000.0 / n as f64);
        }
    }
}
