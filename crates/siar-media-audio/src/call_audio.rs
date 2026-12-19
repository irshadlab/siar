//! Live-call audio path (Part 26 → Part 29): device capture/playback ⇄ DSP ⇄ codec pipelines.
//!
//! `siar-calls` deliberately knows nothing about audio devices or DSP; it moves `Vec<i16>`
//! chunks. This module is the missing middle: two halves, one per thread, joined only by the
//! lock-free [`SharedDrift`] and the [`ReferenceTap`].
//!
//! ```text
//! capture thread:  SharedPcmBuffer ─► CallAudioCapture ─► sink(20 ms mono 48 kHz chunk) ─► encode pipeline
//! render  thread:  decode pipeline ─► CallAudioRender ─► PlaybackQueue
//!                                        └─ limiter ─► ReferenceTap ─► (capture thread's AEC)
//! ```
//!
//! Both halves take the wall clock as an argument (`wall_ms`), so every decision here is
//! deterministic under test; the thread helpers supply `Instant`-based time.

use crate::capture::SharedPcmBuffer;
use crate::drift::{DriftTracker, RelativeDrift, SharedDrift};
use crate::dsp::{CaptureConditioner, DspError, FrontEndConfig, ReferenceTap, RenderConditioner};
use crate::playback::PlaybackQueue;

/// One Opus frame at 48 kHz mono: 20 ms.
pub const CHUNK_SAMPLES: usize = 960;

pub struct CallAudioCapture {
    cond: CaptureConditioner,
    tracker: DriftTracker,
    relative: RelativeDrift,
    render_drift: SharedDrift,
    own_drift: SharedDrift,
    scratch: Vec<Vec<i16>>,
}

impl CallAudioCapture {
    pub fn new(
        device_rate: u32,
        device_channels: u16,
        cfg: FrontEndConfig,
        tap: ReferenceTap,
        render_drift: SharedDrift,
    ) -> Result<Self, DspError> {
        Ok(Self {
            cond: CaptureConditioner::new(device_rate, device_channels, cfg, tap, CHUNK_SAMPLES)?,
            tracker: DriftTracker::new(device_rate, device_channels),
            relative: RelativeDrift::default(),
            render_drift,
            own_drift: SharedDrift::default(),
            scratch: Vec::new(),
        })
    }

    pub fn latency_ms(&self) -> f32 {
        self.cond.latency_ms()
    }

    /// Tell the canceller how long audio sits between `RenderConditioner` and the air
    /// (output queue + device latency), so it starts near the right delay.
    pub fn set_playout_delay_ms(&mut self, ms: i32) -> Result<(), DspError> {
        self.cond.front_end().set_playout_delay_ms(ms)
    }

    pub fn applied_drift_ppm(&self) -> f64 {
        self.relative.applied_ppm()
    }

    pub fn own_drift(&self) -> SharedDrift {
        self.own_drift.clone()
    }

    /// Process one device read. `cumulative_device_samples` is
    /// [`SharedPcmBuffer::samples_delivered`] at this moment.
    pub fn process(
        &mut self,
        wall_ms: u64,
        cumulative_device_samples: u64,
        interleaved: &[i16],
        sink: &mut dyn FnMut(Vec<i16>),
    ) -> Result<(), DspError> {
        if let Some(ppm) = self.tracker.observe(wall_ms, cumulative_device_samples) {
            self.own_drift.publish(ppm);
        }
        if let Some(rel) = self.relative.poll(self.own_drift.get(), self.render_drift.get()) {
            self.cond.set_device_drift_ppm(rel)?;
        }
        self.scratch.clear();
        self.cond.push(interleaved, &mut self.scratch)?;
        for chunk in self.scratch.drain(..) {
            sink(chunk);
        }
        Ok(())
    }

    /// Drain a device buffer (whole 10 ms device frames) through [`Self::process`].
    pub fn drain(
        &mut self,
        wall_ms: u64,
        buf: &SharedPcmBuffer,
        device_frame_samples: usize,
        sink: &mut dyn FnMut(Vec<i16>),
    ) -> Result<(), DspError> {
        while let Some(frame) = buf.pull_frame(device_frame_samples) {
            self.process(wall_ms, buf.samples_delivered(), &frame, sink)?;
        }
        Ok(())
    }
}

pub struct CallAudioRender {
    cond: RenderConditioner,
    tracker: DriftTracker,
    shared: SharedDrift,
    out: Vec<i16>,
}

impl CallAudioRender {
    pub fn new(
        device_rate: u32,
        device_channels: u16,
        tap: ReferenceTap,
    ) -> Result<(Self, SharedDrift), DspError> {
        let shared = SharedDrift::default();
        Ok((
            Self {
                cond: RenderConditioner::new(device_rate, device_channels, tap)?,
                tracker: DriftTracker::new(device_rate, device_channels),
                shared: shared.clone(),
                out: Vec::new(),
            },
            shared,
        ))
    }

    pub fn limiter_gain(&self) -> f32 {
        self.cond.limiter_gain()
    }

    /// Feed decoded mono 48 kHz PCM; device-rate interleaved PCM goes to `queue`.
    /// `cumulative_device_samples` is [`PlaybackQueue::samples_requested`] now.
    pub fn process(
        &mut self,
        wall_ms: u64,
        cumulative_device_samples: u64,
        decoded: &[i16],
        queue: &PlaybackQueue,
    ) -> Result<(), DspError> {
        if let Some(ppm) = self.tracker.observe(wall_ms, cumulative_device_samples) {
            self.shared.publish(ppm);
        }
        self.out.clear();
        self.cond.push(decoded, &mut self.out)?;
        queue.push(&self.out);
        Ok(())
    }

    /// Same, but returning the samples (no device): for tests and offline rendering.
    pub fn process_to_vec(
        &mut self,
        wall_ms: u64,
        cumulative_device_samples: u64,
        decoded: &[i16],
    ) -> Result<Vec<i16>, DspError> {
        if let Some(ppm) = self.tracker.observe(wall_ms, cumulative_device_samples) {
            self.shared.publish(ppm);
        }
        let mut out = Vec::new();
        self.cond.push(decoded, &mut out)?;
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::opus_codec::{AudioChannels, OpusDecoder, OpusEncoder};
    use siar_media_core::{AudioDecoder, AudioEncoder};

    fn tone(n: usize, hz: f32, amp: f32, rate: u32, phase0: usize) -> Vec<i16> {
        (0..n)
            .map(|i| {
                let t = (i + phase0) as f32 / rate as f32;
                ((t * hz * std::f32::consts::TAU).sin() * amp * 32767.0) as i16
            })
            .collect()
    }

    fn quiet_cfg() -> FrontEndConfig {
        FrontEndConfig {
            high_pass: false,
            echo_cancellation: false,
            noise_suppression: crate::dsp::NoiseSuppression::Off,
            auto_gain: false,
        }
    }

    #[test]
    fn capture_emits_whole_20ms_chunks_and_survives_opus_roundtrip() {
        let tap = ReferenceTap::new();
        let (_render, shared) = CallAudioRender::new(48_000, 1, tap.clone()).unwrap();
        let mut cap = CallAudioCapture::new(44_100, 2, quiet_cfg(), tap, shared).unwrap();
        let mut enc = OpusEncoder::new(48_000, AudioChannels::Mono, 24_000).unwrap();
        enc.tune_for_call(10).unwrap();
        let mut dec = OpusDecoder::new(48_000, AudioChannels::Mono).unwrap();

        let mut chunks = Vec::new();
        let mut total = 0u64;
        for step in 0..100u64 {
            // 10 ms of 44.1 kHz stereo
            let mono = tone(441, 440.0, 0.3, 44_100, step as usize * 441);
            let inter: Vec<i16> = mono.iter().flat_map(|s| [*s, *s]).collect();
            total += inter.len() as u64;
            cap.process(step * 10, total, &inter, &mut |c| chunks.push(c)).unwrap();
        }
        assert!(chunks.len() >= 40, "1 s of audio should give ~49 chunks, got {}", chunks.len());
        assert!(chunks.iter().all(|c| c.len() == CHUNK_SAMPLES));

        let mut decoded_energy = 0.0f64;
        for c in &chunks {
            let pkt = enc.encode(c).unwrap();
            let pcm = dec.decode(&pkt.data, false).unwrap();
            assert_eq!(pcm.len(), CHUNK_SAMPLES);
            decoded_energy += pcm.iter().map(|s| f64::from(*s).powi(2)).sum::<f64>();
        }
        assert!(decoded_energy > 0.0, "tone must survive capture→opus→decode");
    }

    #[test]
    fn render_limiter_caps_the_speaker_and_the_aec_reference() {
        let tap = ReferenceTap::new();
        let (mut r, _s) = CallAudioRender::new(48_000, 1, tap.clone()).unwrap();
        let loud = tone(4800, 1000.0, 1.0, 48_000, 0);
        let out = r.process_to_vec(0, 4800, &loud).unwrap();
        let ceiling = (10f32.powf(-1.0 / 20.0) * 32768.0) as i32 + 64; // resampler overshoot slack
        assert!(!out.is_empty());
        assert!(out.iter().all(|s| i32::from(*s).abs() <= ceiling), "speaker signal exceeded ceiling");
        assert!(r.limiter_gain() < 1.0, "limiter should be engaged on full-scale input");
        assert!(tap.buffered_samples() >= 4800, "reference must be taken (after limiting)");
    }

    #[test]
    fn measured_relative_drift_reaches_the_capture_resampler() {
        let tap = ReferenceTap::new();
        let (mut render, shared) = CallAudioRender::new(48_000, 1, tap.clone()).unwrap();
        let mut cap = CallAudioCapture::new(48_000, 1, quiet_cfg(), tap, shared).unwrap();
        for step in 0..3_000u64 {
            let wall = step * 10;
            // capture clock +400 ppm, render clock exact
            let cs = ((step + 1) as f64 * 480.0 * 1.0004) as u64;
            let rs = (step + 1) * 480;
            let _ = render.process_to_vec(wall, rs, &[0i16; 480]).unwrap();
            cap.process(wall, cs, &[0i16; 480], &mut |_| {}).unwrap();
        }
        let applied = cap.applied_drift_ppm();
        assert!(applied > 250.0 && applied < 550.0, "applied {applied} ppm");
    }
}
