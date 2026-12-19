//! Voice messages (Part 26): record → condition → Opus → `SVM1` container → decode.
//!
//! The container itself (parse/serialize/bounds) lives in `siar-voice-message` so the daemon can
//! validate messages without this crate's codec and device dependencies; it is re-exported here.
//!
//! Differences from a live call, all deliberate:
//! * **No echo canceller** (nobody is playing audio at us) and no reference tap.
//! * Opus tuned for quality, not latency: complexity 10, true VBR, no FEC, no DTX
//!   ([`OpusEncoder::tune_for_voice_message`]).
//! * A coarse waveform is stored so the UI can draw the message without decoding it.
//! * **No encryption here**: the attachment layer wraps the container bytes.

use siar_media_core::{AudioDecoder, AudioEncoder};
pub use siar_voice_message::{
    VoiceMessage, VoiceMessageError as ContainerError, DEFAULT_WAVEFORM, MAGIC, MAX_CONTAINER_BYTES,
    MAX_PACKETS, MAX_PACKET_BYTES, MAX_WAVEFORM,
};

use crate::call_audio::CHUNK_SAMPLES;
use crate::dsp::{CaptureConditioner, DspError, FrontEndConfig, NoiseSuppression, ReferenceTap, SAMPLE_RATE};
use crate::opus_codec::{AudioChannels, OpusDecoder, OpusEncoder};

pub const DEFAULT_BITRATE_BPS: i32 = 32_000;

#[derive(Debug, thiserror::Error)]
pub enum VoiceMessageError {
    #[error("{0}")]
    Container(#[from] ContainerError),
    #[error("dsp: {0}")]
    Dsp(#[from] DspError),
    #[error("codec: {0}")]
    Codec(String),
}

/// Decoding needs the codec, so it is an extension of the (codec-free) container type.
pub trait VoiceMessageDecode {
    /// Decodes to mono 48 kHz PCM, trimmed to the recorded length.
    fn decode_pcm(&self) -> Result<Vec<i16>, VoiceMessageError>;
}

impl VoiceMessageDecode for VoiceMessage {
    fn decode_pcm(&self) -> Result<Vec<i16>, VoiceMessageError> {
        let mut dec = OpusDecoder::new(self.sample_rate, AudioChannels::Mono)
            .map_err(|e| VoiceMessageError::Codec(e.to_string()))?;
        let mut pcm = Vec::with_capacity(self.packets.len() * CHUNK_SAMPLES);
        for p in &self.packets {
            pcm.extend(dec.decode(p, false).map_err(|e| VoiceMessageError::Codec(e.to_string()))?);
        }
        let skip = usize::from(self.pre_skip).min(pcm.len());
        pcm.drain(..skip);
        pcm.truncate(self.samples as usize);
        Ok(pcm)
    }
}

/// Voice chain for messages: no AEC; high-pass, RNNoise and AGC on.
pub fn message_front_end() -> FrontEndConfig {
    FrontEndConfig {
        high_pass: true,
        echo_cancellation: false,
        noise_suppression: NoiseSuppression::Rnnoise,
        auto_gain: true,
    }
}

pub struct VoiceMessageRecorder {
    cond: CaptureConditioner,
    enc: OpusEncoder,
    packets: Vec<Vec<u8>>,
    frame_peaks: Vec<i16>,
    chunks: Vec<Vec<i16>>,
    pre_skip: u16,
    device_frame_samples: usize,
    fed: u64,
}

impl VoiceMessageRecorder {
    pub fn new(device_rate: u32, device_channels: u16, cfg: FrontEndConfig, bitrate_bps: i32) -> Result<Self, VoiceMessageError> {
        let cond = CaptureConditioner::new(device_rate, device_channels, cfg, ReferenceTap::new(), CHUNK_SAMPLES)?;
        let mut enc = OpusEncoder::new(SAMPLE_RATE, AudioChannels::Mono, bitrate_bps.clamp(6_000, 128_000))
            .map_err(|e| VoiceMessageError::Codec(e.to_string()))?;
        enc.tune_for_voice_message().map_err(|e| VoiceMessageError::Codec(e.to_string()))?;
        let lookahead = enc.lookahead_samples().map_err(|e| VoiceMessageError::Codec(e.to_string()))?;
        // The decoded stream starts with encoder look-ahead *and* the DSP chain's group delay.
        let dsp_delay = (cond.latency_ms() * SAMPLE_RATE as f32 / 1000.0).ceil() as u32;
        let pre_skip = (lookahead + dsp_delay).min(u32::from(u16::MAX)) as u16;
        Ok(Self {
            cond,
            enc,
            packets: Vec::new(),
            frame_peaks: Vec::new(),
            chunks: Vec::new(),
            pre_skip,
            device_frame_samples: (device_rate / 100) as usize * usize::from(device_channels.max(1)),
            fed: 0,
        })
    }

    pub fn duration_ms(&self) -> u64 {
        self.packets.len() as u64 * 20
    }

    /// Feed interleaved device samples. Errors once the message would exceed [`MAX_PACKETS`].
    pub fn push(&mut self, interleaved: &[i16]) -> Result<(), VoiceMessageError> {
        self.fed += (interleaved.len() / self.device_frame_samples.max(1)) as u64 * 10;
        self.chunks.clear();
        self.cond.push(interleaved, &mut self.chunks)?;
        for c in self.chunks.drain(..) {
            if self.packets.len() as u32 >= MAX_PACKETS {
                return Err(VoiceMessageError::Container(ContainerError::TooLong(MAX_PACKETS)));
            }
            self.frame_peaks.push(c.iter().map(|s| s.saturating_abs()).max().unwrap_or(0));
            let pkt = self.enc.encode(&c).map_err(|e| VoiceMessageError::Codec(e.to_string()))?;
            self.packets.push(pkt.data);
        }
        Ok(())
    }

    /// Flushes the pipeline with trailing silence (so the last syllable is not cut by the
    /// DSP/codec delay) and returns the message.
    pub fn finish(mut self, waveform_bars: usize) -> Result<VoiceMessage, VoiceMessageError> {
        let spoken_samples = self.packets.len() as u64 * CHUNK_SAMPLES as u64;
        let tail = (u64::from(self.pre_skip) + CHUNK_SAMPLES as u64) as usize;
        let device_per_ms = self.device_frame_samples / 10;
        let silence = vec![0i16; (tail * device_per_ms / 48).max(self.device_frame_samples) + self.device_frame_samples];
        self.push(&silence)?;
        let valid = spoken_samples.min(self.packets.len() as u64 * CHUNK_SAMPLES as u64);
        let waveform = waveform(&self.frame_peaks, waveform_bars.clamp(1, MAX_WAVEFORM));
        Ok(VoiceMessage {
            sample_rate: SAMPLE_RATE,
            pre_skip: self.pre_skip,
            samples: valid,
            waveform,
            packets: self.packets,
        })
    }
}

/// `bars` values 0..=255, each the loudest 20 ms frame in its slice, scaled to the loudest bar.
fn waveform(peaks: &[i16], bars: usize) -> Vec<u8> {
    if peaks.is_empty() {
        return vec![0; bars];
    }
    let mut out = Vec::with_capacity(bars);
    for i in 0..bars {
        let (a, b) = (i * peaks.len() / bars, ((i + 1) * peaks.len() / bars).max(i * peaks.len() / bars + 1));
        out.push(peaks[a.min(peaks.len() - 1)..b.min(peaks.len())].iter().copied().max().unwrap_or(0));
    }
    let top = f32::from(out.iter().copied().max().unwrap_or(1).max(1));
    out.into_iter().map(|p| ((f32::from(p) / top).sqrt() * 255.0).round() as u8).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn speechish(n: usize, rate: u32) -> Vec<i16> {
        (0..n)
            .map(|i| {
                let t = i as f32 / rate as f32;
                let env = ((t * 3.0).sin().abs()).powf(0.5);
                let v = (t * 180.0 * std::f32::consts::TAU).sin() * 0.5 + (t * 540.0 * std::f32::consts::TAU).sin() * 0.25;
                (v * env * 0.4 * 32767.0) as i16
            })
            .collect()
    }

    fn lean() -> FrontEndConfig {
        FrontEndConfig { noise_suppression: NoiseSuppression::Off, auto_gain: false, high_pass: false, echo_cancellation: false }
    }

    fn record(secs: usize, cfg: FrontEndConfig) -> VoiceMessage {
        let rate = 44_100u32;
        let mut r = VoiceMessageRecorder::new(rate, 1, cfg, DEFAULT_BITRATE_BPS).unwrap();
        let pcm = speechish(secs * rate as usize, rate);
        for c in pcm.chunks(441) {
            r.push(c).unwrap();
        }
        r.finish(DEFAULT_WAVEFORM).unwrap()
    }

    #[test]
    fn record_serialize_parse_decode_roundtrip() {
        let m = record(2, lean());
        assert!((1900..=2200).contains(&m.duration_ms()), "duration {} ms", m.duration_ms());
        assert_eq!(m.waveform.len(), DEFAULT_WAVEFORM);
        assert!(m.waveform.iter().any(|b| *b > 200));
        let bytes = m.to_bytes();
        let back = VoiceMessage::from_bytes(&bytes).unwrap();
        assert_eq!(back, m);
        let pcm = back.decode_pcm().unwrap();
        assert_eq!(pcm.len() as u64, m.samples);
        let e: f64 = pcm.iter().map(|s| f64::from(*s).powi(2)).sum::<f64>() / pcm.len() as f64;
        assert!(e.sqrt() > 500.0, "decoded audio is silent (rms {})", e.sqrt());
    }

    #[test]
    fn full_default_chain_records_without_error() {
        let m = record(1, message_front_end());
        assert!(!m.packets.is_empty());
        assert!(m.decode_pcm().unwrap().len() > 40_000);
    }

    #[test]
    fn waveform_is_scaled_to_loudest_bar() {
        let w = waveform(&[0, 100, 200, 400, 50, 0, 0, 10], 4);
        assert_eq!(w.len(), 4);
        assert_eq!(*w.iter().max().unwrap(), 255);
    }
}
