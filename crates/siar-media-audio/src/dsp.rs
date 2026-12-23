//! Part 26 voice DSP: sample-rate conversion, echo cancellation, noise
//! suppression and automatic gain, in pure Rust, around the existing Opus path.
//!
//! ```text
//!  mic (any device rate/channels)                      speaker (any device rate/channels)
//!    │ downmix → resample to 48 kHz                       ▲ resample to device rate → interleave
//!    ▼                                                    │
//!  VoiceFrontEnd:  HPF → AEC → NS → AGC   ◄── reference ──┤  decoded 48 kHz mono (what we play)
//!    │  10 ms frames                                       │
//!    ▼                                                    │
//!  20 ms Opus frames  ──► network ──► Opus decode ────────┘
//! ```
//!
//! Choices, with the measurements behind them, are in `DSP_DECISIONS.md`:
//! `sonora` for AEC3 + NS + AGC2, optional `nnnoiseless` (RNNoise) for noisy
//! rooms, `rubato` for resampling and clock-drift correction.
//!
//! **Threading.** None of this may run inside a `cpal` audio callback: the
//! callback only moves samples into [`SharedPcmBuffer`](crate::SharedPcmBuffer)
//! / [`PlaybackQueue`](crate::PlaybackQueue). The conditioners below run on the
//! encode and decode threads, which already exist in `siar-calls`.
//!
//! **Safety.** This module is safe Rust. The DSP crates it calls use `unsafe`
//! internally for SIMD/FFT kernels (see the decision record); they are
//! third-party, not authored here.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use audioadapter_buffers::direct::InterleavedSlice;
use rubato::{
    Adjustable as _, Async, FixedAsync, Resampler as _, SincInterpolationParameters,
    SincInterpolationType, WindowFunction,
};
use sonora::config::{
    AdaptiveDigital, Config, EchoCanceller, GainController2, HighPassFilter,
    NoiseSuppression as SonoraNs, NoiseSuppressionLevel,
};
use sonora::{AudioProcessing, StreamConfig};

/// Everything inside the front-end runs at this rate, mono, in 10 ms frames.
pub const SAMPLE_RATE: u32 = 48_000;
pub const FRAME_SAMPLES: usize = 480;

#[derive(Debug, thiserror::Error)]
pub enum DspError {
    #[error("device rate {0} Hz is not supported: it must be a multiple of 100 Hz (10 ms = a whole number of samples)")]
    UnsupportedRate(u32),
    #[error("resampler: {0}")]
    Resampler(String),
    #[error("audio processing: {0}")]
    Processing(String),
    #[error("expected a {FRAME_SAMPLES}-sample frame, got {0}")]
    BadFrameLength(usize),
}

// ───────────────────────────────────────────────────────────── resampling

/// Mono streaming resampler (rubato async sinc: the same quality as the FFT
/// resampler, and the ratio can be nudged live to follow a drifting device clock).
///
/// Feed any number of samples at a time; frames come out as soon as a whole
/// 10 ms input chunk has accumulated.
pub struct MonoResampler {
    inner: Option<Async<f32>>, // None: same rate, pure pass-through
    pending: Vec<f32>,
    scratch: Vec<f32>,
    from_hz: u32,
    to_hz: u32,
}

impl MonoResampler {
    pub fn new(from_hz: u32, to_hz: u32) -> Result<Self, DspError> {
        if from_hz == 0 || to_hz == 0 || !from_hz.is_multiple_of(100) || !to_hz.is_multiple_of(100)
        {
            return Err(DspError::UnsupportedRate(if !from_hz.is_multiple_of(100) {
                from_hz
            } else {
                to_hz
            }));
        }
        let inner = if from_hz == to_hz {
            None
        } else {
            let params = SincInterpolationParameters::new(128, WindowFunction::Blackman2)
                .oversampling_factor(256)
                .interpolation(SincInterpolationType::Quadratic);
            let chunk = (from_hz / 100) as usize; // 10 ms of input
            Some(
                Async::<f32>::new_sinc(
                    f64::from(to_hz) / f64::from(from_hz),
                    1.1,
                    &params,
                    chunk,
                    1,
                    FixedAsync::Input,
                )
                .map_err(|e| DspError::Resampler(e.to_string()))?,
            )
        };
        let scratch = inner.as_ref().map_or(0, |r| r.output_frames_max());
        Ok(Self {
            inner,
            pending: Vec::new(),
            scratch: vec![0.0; scratch],
            from_hz,
            to_hz,
        })
    }

    pub fn from_hz(&self) -> u32 {
        self.from_hz
    }

    pub fn to_hz(&self) -> u32 {
        self.to_hz
    }

    /// Appends the resampled `input` to `out`.
    pub fn process(&mut self, input: &[f32], out: &mut Vec<f32>) -> Result<(), DspError> {
        let Some(rs) = self.inner.as_mut() else {
            out.extend_from_slice(input);
            return Ok(());
        };
        self.pending.extend_from_slice(input);
        loop {
            let need = rs.input_frames_next();
            if self.pending.len() < need {
                return Ok(());
            }
            let cap = self.scratch.len();
            let inp = InterleavedSlice::new(&self.pending[..need], 1, need)
                .map_err(|e| DspError::Resampler(e.to_string()))?;
            let mut outp = InterleavedSlice::new_mut(&mut self.scratch, 1, cap)
                .map_err(|e| DspError::Resampler(e.to_string()))?;
            let (used, made) = rs
                .process_into_buffer(&inp, &mut outp, None)
                .map_err(|e| DspError::Resampler(e.to_string()))?;
            out.extend_from_slice(&self.scratch[..made]);
            self.pending.drain(..used);
        }
    }

    /// Follows a device clock that runs `ppm` parts per million fast (+) or slow (−)
    /// relative to nominal, smoothly. Bounded to ±5 000 ppm: a larger error is a
    /// different sample rate, not drift.
    pub fn set_drift_ppm(&mut self, ppm: f64) -> Result<(), DspError> {
        let Some(rs) = self.inner.as_mut() else {
            return Ok(());
        };
        if !(-5_000.0..=5_000.0).contains(&ppm) {
            return Err(DspError::Resampler(format!(
                "drift of {ppm} ppm is out of range"
            )));
        }
        rs.set_resample_ratio_relative(1.0 + ppm / 1_000_000.0, true)
            .map_err(|e| DspError::Resampler(e.to_string()))
    }

    /// Group delay added by the filter, in output samples.
    pub fn delay_samples(&self) -> usize {
        self.inner.as_ref().map_or(0, |r| r.output_delay())
    }
}

/// Interleaved device PCM → mono `f32`, averaging channels.
pub fn downmix_to_mono(interleaved: &[i16], channels: usize, out: &mut Vec<f32>) {
    let ch = channels.max(1);
    for frame in interleaved.chunks_exact(ch) {
        let sum: i32 = frame.iter().map(|s| i32::from(*s)).sum();
        out.push(sum as f32 / (ch as f32 * 32768.0));
    }
}

fn to_i16(x: f32) -> i16 {
    (x.clamp(-1.0, 1.0) * 32767.0).round() as i16
}

// ──────────────────────────────────────────────────────────── front-end

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NsLevel {
    Low,
    Moderate,
    High,
    VeryHigh,
}

impl From<NsLevel> for NoiseSuppressionLevel {
    fn from(l: NsLevel) -> Self {
        match l {
            NsLevel::Low => Self::Low,
            NsLevel::Moderate => Self::Moderate,
            NsLevel::High => Self::High,
            NsLevel::VeryHigh => Self::VeryHigh,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoiseSuppression {
    Off,
    /// WebRTC's classic suppressor: cheapest, no speech distortion to speak of, strong on
    /// steady noise (fans, hiss), weak on sudden noise (keys, dishes).
    WebRtc(NsLevel),
    /// RNNoise (neural): far stronger on non-stationary noise, ~10 ms more latency, more
    /// CPU (still well under 1 % of a core on a desktop), and it can alter speech more.
    Rnnoise,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrontEndConfig {
    pub high_pass: bool,
    pub echo_cancellation: bool,
    pub noise_suppression: NoiseSuppression,
    pub auto_gain: bool,
}

impl Default for FrontEndConfig {
    /// RNNoise for noise: under DNSMOS on real speech with realistic noise it was the best of
    /// the six suppressor settings tried in all three noise types (+0.12 ± 0.10 OVRL over
    /// sonora's Moderate, paired over 27 conditions), while sonora's classic NS only helped on
    /// steady noise. **Provisional**: that is an estimator trained on human ratings, not a
    /// listening test, and the effect is small (see `DSP_DECISIONS.md`). Costs about +10 ms and
    /// roughly twice the CPU of the classic suppressor; use [`FrontEndConfig::eco`] on weak devices.
    fn default() -> Self {
        Self {
            high_pass: true,
            echo_cancellation: true,
            noise_suppression: NoiseSuppression::Rnnoise,
            auto_gain: true,
        }
    }
}

impl FrontEndConfig {
    /// Lowest-CPU chain: WebRTC's classic suppressor instead of RNNoise.
    pub fn eco() -> Self {
        Self {
            noise_suppression: NoiseSuppression::WebRtc(NsLevel::Moderate),
            ..Self::default()
        }
    }
}

impl FrontEndConfig {
    /// Algorithmic delay the capture path adds, in ms, measured on the pinned
    /// versions (white-noise cross-correlation): AEC ≈ 9, WebRTC NS ≈ 7 (together ≈ 15),
    /// RNNoise = 10, AGC and the high-pass add none. Count it in the call latency budget.
    pub fn latency_ms(&self) -> f32 {
        let aec = if self.echo_cancellation { 9.1 } else { 0.0 };
        match self.noise_suppression {
            NoiseSuppression::Off => aec,
            NoiseSuppression::WebRtc(_) if self.echo_cancellation => 15.1,
            NoiseSuppression::WebRtc(_) => 7.1,
            NoiseSuppression::Rnnoise => aec + 10.0,
        }
    }
}

fn apm(config: Config) -> AudioProcessing {
    AudioProcessing::builder()
        .config(config)
        .capture_config(StreamConfig::new(SAMPLE_RATE, 1))
        .render_config(StreamConfig::new(SAMPLE_RATE, 1))
        .build()
}

fn agc_config() -> Option<GainController2> {
    // `GainController2::default()` leaves the adaptive controller *off* (measured: output
    // identical to input), so it has to be enabled explicitly.
    Some(GainController2 {
        adaptive_digital: Some(AdaptiveDigital::default()),
        ..GainController2::default()
    })
}

/// The capture-side voice chain on 10 ms, 48 kHz, mono frames.
pub struct VoiceFrontEnd {
    cfg: FrontEndConfig,
    /// HPF + AEC (+ WebRTC NS + AGC when not using RNNoise).
    main: Option<AudioProcessing>,
    rnnoise: Option<Box<nnnoiseless::DenoiseState<'static>>>,
    /// AGC after RNNoise (a second, AGC-only instance: AGC2 belongs after noise removal).
    post_agc: Option<AudioProcessing>,
    render_scratch: Vec<f32>,
    rnn_in: Vec<f32>,
    rnn_out: Vec<f32>,
    tmp: Vec<f32>,
}

impl VoiceFrontEnd {
    pub fn new(cfg: FrontEndConfig) -> Self {
        let rnn = cfg.noise_suppression == NoiseSuppression::Rnnoise;
        let (main_cfg, post_agc) = if rnn {
            (
                Config {
                    echo_canceller: cfg.echo_cancellation.then(EchoCanceller::default),
                    high_pass_filter: cfg.high_pass.then(HighPassFilter::default),
                    ..Default::default()
                },
                cfg.auto_gain.then(|| {
                    apm(Config {
                        gain_controller2: agc_config(),
                        ..Default::default()
                    })
                }),
            )
        } else {
            (
                Config {
                    echo_canceller: cfg.echo_cancellation.then(EchoCanceller::default),
                    high_pass_filter: cfg.high_pass.then(HighPassFilter::default),
                    noise_suppression: match cfg.noise_suppression {
                        NoiseSuppression::WebRtc(l) => Some(SonoraNs {
                            level: l.into(),
                            ..SonoraNs::default()
                        }),
                        _ => None,
                    },
                    gain_controller2: if cfg.auto_gain { agc_config() } else { None },
                    ..Default::default()
                },
                None,
            )
        };
        let needs_main = cfg.echo_cancellation
            || cfg.high_pass
            || (!rnn && (cfg.auto_gain || cfg.noise_suppression != NoiseSuppression::Off));
        Self {
            cfg,
            main: needs_main.then(|| apm(main_cfg)),
            rnnoise: rnn.then(nnnoiseless::DenoiseState::new),
            post_agc,
            render_scratch: vec![0.0; FRAME_SAMPLES],
            rnn_in: vec![0.0; FRAME_SAMPLES],
            rnn_out: vec![0.0; FRAME_SAMPLES],
            tmp: vec![0.0; FRAME_SAMPLES],
        }
    }

    pub fn config(&self) -> FrontEndConfig {
        self.cfg
    }

    pub fn latency_ms(&self) -> f32 {
        self.cfg.latency_ms()
    }

    /// Far-end reference: the 10 ms frame that is being played. Call it before
    /// the matching `process_capture`, once per frame (silence when nothing plays).
    pub fn process_render(&mut self, frame: &[f32]) -> Result<(), DspError> {
        if frame.len() != FRAME_SAMPLES {
            return Err(DspError::BadFrameLength(frame.len()));
        }
        if !self.cfg.echo_cancellation {
            return Ok(());
        }
        if let Some(apm) = self.main.as_mut() {
            apm.process_render_f32(&[frame], &mut [&mut self.render_scratch[..]])
                .map_err(|e| DspError::Processing(e.to_string()))?;
        }
        Ok(())
    }

    /// Time between a sample being handed to the playback queue and its echo
    /// reaching the microphone (queue depth + device output + input latency).
    pub fn set_playout_delay_ms(&mut self, ms: i32) -> Result<(), DspError> {
        if let Some(apm) = self.main.as_mut() {
            apm.set_stream_delay_ms(ms.clamp(0, 500))
                .map_err(|e| DspError::Processing(e.to_string()))?;
        }
        Ok(())
    }

    pub fn process_capture(&mut self, frame: &[f32], out: &mut [f32]) -> Result<(), DspError> {
        if frame.len() != FRAME_SAMPLES || out.len() != FRAME_SAMPLES {
            return Err(DspError::BadFrameLength(frame.len().min(out.len())));
        }
        out.copy_from_slice(frame);
        if let Some(apm) = self.main.as_mut() {
            apm.process_capture_f32(&[frame], &mut [&mut self.tmp[..]])
                .map_err(|e| DspError::Processing(e.to_string()))?;
            out.copy_from_slice(&self.tmp);
        }
        if let Some(st) = self.rnnoise.as_mut() {
            // RNNoise works in 16-bit scale.
            for (d, s) in self.rnn_in.iter_mut().zip(out.iter()) {
                *d = s * 32768.0;
            }
            st.process_frame(&mut self.rnn_out, &self.rnn_in);
            for (d, s) in out.iter_mut().zip(&self.rnn_out) {
                *d = (s / 32768.0).clamp(-1.0, 1.0);
            }
            if let Some(agc) = self.post_agc.as_mut() {
                let staged = out.to_vec();
                agc.process_capture_f32(&[&staged], &mut [&mut self.tmp[..]])
                    .map_err(|e| DspError::Processing(e.to_string()))?;
                out.copy_from_slice(&self.tmp);
            }
        }
        Ok(())
    }
}

// ───────────────────────────────────────────────────────── render limiter

/// Safety limiter on the **render path**, applied *before* the speaker and *before* the
/// echo-canceller reference is taken.
///
/// Why: a linear canceller cannot undo a saturated loudspeaker (measured: ~11 dB ERLE, see
/// `DSP_DECISIONS.md`, scenario S2). Keeping the digital signal under a ceiling stops *us*
/// from being the one that clips; it cannot stop an analogue amplifier driven past its own
/// limit by the volume knob, which is why the reference is taken after this stage so the
/// canceller models what was actually played.
///
/// Instant attack (the ceiling is a hard guarantee for every sample), exponential release
/// (the gain recovers over ~50 ms instead of pumping).
#[derive(Debug, Clone)]
pub struct OutputLimiter {
    ceiling: f32,
    gain: f32,
    release: f32,
}

impl OutputLimiter {
    /// −1 dBFS: leaves headroom for the reconstruction filter's inter-sample overshoot.
    pub const DEFAULT_CEILING_DBFS: f32 = -1.0;
    const RELEASE_MS: f32 = 50.0;

    pub fn new(ceiling_dbfs: f32) -> Self {
        let ceiling = 10f32.powf(ceiling_dbfs.clamp(-24.0, 0.0) / 20.0);
        let release = 1.0 - (-1.0 / (Self::RELEASE_MS * 1e-3 * SAMPLE_RATE as f32)).exp();
        Self {
            ceiling,
            gain: 1.0,
            release,
        }
    }

    pub fn ceiling(&self) -> f32 {
        self.ceiling
    }

    /// Current gain (1.0 = not limiting). Useful for diagnostics ("we are limiting hard:
    /// tell the user the volume is too high").
    pub fn gain(&self) -> f32 {
        self.gain
    }

    pub fn process(&mut self, samples: &mut [f32]) {
        for x in samples.iter_mut() {
            // NaN/inf must never reach a DAC: treat as silence.
            let v = if x.is_finite() { *x } else { 0.0 };
            let peak = v.abs();
            let needed = if peak * self.gain > self.ceiling {
                self.ceiling / peak
            } else {
                1.0
            };
            if needed < self.gain {
                self.gain = needed; // attack: immediate
            } else {
                self.gain += (needed - self.gain) * self.release;
            }
            *x = (v * self.gain).clamp(-self.ceiling, self.ceiling);
        }
    }
}

impl Default for OutputLimiter {
    fn default() -> Self {
        Self::new(Self::DEFAULT_CEILING_DBFS)
    }
}

// ───────────────────────────────────────────────────── reference plumbing

/// Carries the far-end signal from the decode thread (which knows what is being
/// played) to the capture thread (which owns the AEC), without sharing the
/// processor itself. Bounded: if capture stops draining, the oldest audio is dropped.
#[derive(Clone)]
pub struct ReferenceTap {
    inner: Arc<Mutex<VecDeque<f32>>>,
}

impl ReferenceTap {
    const MAX_SAMPLES: usize = (SAMPLE_RATE as usize) / 2; // 500 ms

    pub fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(VecDeque::new())),
        }
    }

    pub fn push(&self, mono_48k: &[f32]) {
        let mut q = self.inner.lock().expect("reference tap poisoned");
        q.extend(mono_48k.iter().copied());
        while q.len() > Self::MAX_SAMPLES {
            q.pop_front();
        }
    }

    /// One 10 ms frame, or silence if nothing is being played (the speaker really is silent).
    fn pop_frame(&self, out: &mut [f32]) {
        let mut q = self.inner.lock().expect("reference tap poisoned");
        for o in out.iter_mut() {
            *o = q.pop_front().unwrap_or(0.0);
        }
    }

    pub fn buffered_samples(&self) -> usize {
        self.inner.lock().expect("reference tap poisoned").len()
    }
}

impl Default for ReferenceTap {
    fn default() -> Self {
        Self::new()
    }
}

// ──────────────────────────────────────────────── platform voice processing

/// What the platform's own voice processing offers on this device (on Android: the answers of
/// `AcousticEchoCanceler` / `NoiseSuppressor` / `AutomaticGainControl.isAvailable()`, obtained
/// over JNI). There is no Rust crate for those Java effect classes; the Rust-side switch is the
/// AAudio **input preset** (`ndk::audio::AudioStreamBuilder::input_preset`, Android 9+), which
/// `cpal` does not expose.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PlatformEffects {
    pub aec: bool,
    pub ns: bool,
    pub agc: bool,
    /// This device model is on the list of devices whose hardware echo canceller has been
    /// verified to be good. OEM implementations vary from excellent to absent-in-practice
    /// and cannot be told apart from the API, so without a verdict the answer is "not trusted".
    pub aec_trusted: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureInput {
    /// Raw microphone (Android: `Unprocessed` preset): our own chain does everything.
    Raw,
    /// Platform voice processing engaged (Android: `VoiceCommunication` preset).
    PlatformVoice,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceChainPlan {
    pub input: CaptureInput,
    /// What *our* software chain still has to do.
    pub config: FrontEndConfig,
    pub notes: Vec<&'static str>,
}

/// Decides who does what. Two rules carry it:
///
/// 1. **A job is done once.** Two echo cancellers (or two suppressors) in series fight each other
///    and produce artefacts, so whatever the platform does, the software chain does not.
/// 2. **Hardware only when proven.** Software is the default because its behaviour was measured
///    and is the same on every device; the platform path is used only for a device whose
///    hardware AEC is trusted, and then only for the jobs the platform actually offers.
///
/// This is policy, not measurement: no device-level quality data exists in this repository.
pub fn plan_voice_chain(user: FrontEndConfig, platform: PlatformEffects) -> VoiceChainPlan {
    if !(platform.aec && platform.aec_trusted) {
        let note = if platform.aec {
            "platform AEC exists but is not on the trusted list: raw input, software chain"
        } else {
            "no platform AEC: raw input, software chain"
        };
        return VoiceChainPlan {
            input: CaptureInput::Raw,
            config: user,
            notes: vec![note],
        };
    }
    let mut config = user;
    let mut notes = vec!["trusted platform AEC: voice-communication input, no software AEC"];
    config.echo_cancellation = false;
    if platform.ns {
        config.noise_suppression = NoiseSuppression::Off;
        notes.push("platform noise suppression engaged: software suppression off");
    } else if config.noise_suppression != NoiseSuppression::Off {
        notes.push("platform has no noise suppression: software suppression kept");
    }
    if platform.agc {
        config.auto_gain = false;
        notes.push("platform gain control engaged: software AGC off");
    }
    VoiceChainPlan {
        input: CaptureInput::PlatformVoice,
        config,
        notes,
    }
}

// ───────────────────────────────────────────────────────────── clock drift

/// Estimates how fast a device clock runs against wall time, in ppm, from
/// `(wall ms, cumulative frames delivered)` observations (e.g. once per capture callback).
///
/// A least-squares slope over a long window rather than two end points: callbacks arrive in
/// bursts, and end points would turn a few milliseconds of jitter into hundreds of ppm.
/// Feed the *difference* between the capture and render estimates to
/// [`CaptureConditioner::set_device_drift_ppm`], since the echo canceller only cares about
/// the clocks relative to each other.
pub struct ClockDriftEstimator {
    nominal_hz: f64,
    window_ms: u64,
    obs: VecDeque<(f64, f64)>,
}

impl ClockDriftEstimator {
    const MIN_SPAN_MS: f64 = 5_000.0;

    pub fn new(nominal_hz: u32, window_ms: u64) -> Self {
        Self {
            nominal_hz: f64::from(nominal_hz),
            window_ms: window_ms.max(10_000),
            obs: VecDeque::new(),
        }
    }

    /// Returns the estimate once at least five seconds of history exist. Bounded to ±5 000 ppm,
    /// the same bound `set_drift_ppm` accepts: anything beyond is a different rate, not drift.
    pub fn observe(&mut self, wall_ms: u64, cumulative_frames: u64) -> Option<f64> {
        let t = wall_ms as f64;
        self.obs.push_back((t, cumulative_frames as f64));
        while self
            .obs
            .front()
            .is_some_and(|(t0, _)| t - t0 > self.window_ms as f64)
        {
            self.obs.pop_front();
        }
        let (first, last) = (self.obs.front()?.0, self.obs.back()?.0);
        if last - first < Self::MIN_SPAN_MS || self.obs.len() < 20 {
            return None;
        }
        let n = self.obs.len() as f64;
        let (mt, mf) = self
            .obs
            .iter()
            .fold((0.0, 0.0), |a, (t, f)| (a.0 + t / n, a.1 + f / n));
        let (num, den) = self.obs.iter().fold((0.0, 0.0), |a, (t, f)| {
            (a.0 + (t - mt) * (f - mf), a.1 + (t - mt).powi(2))
        });
        if den <= 0.0 {
            return None;
        }
        let frames_per_ms = num / den;
        Some(((frames_per_ms / (self.nominal_hz / 1000.0) - 1.0) * 1e6).clamp(-5_000.0, 5_000.0))
    }
}

/// How fast the capture clock runs relative to the render clock, in ppm.
pub fn relative_drift_ppm(capture_ppm: f64, render_ppm: f64) -> f64 {
    ((1.0 + capture_ppm / 1e6) / (1.0 + render_ppm / 1e6) - 1.0) * 1e6
}

// ───────────────────────────────────────────────────────────── conditioners

/// Microphone side: device PCM (any supported rate, any channel count) →
/// echo-cancelled, denoised, levelled **mono 48 kHz** chunks of `chunk_samples`
/// (e.g. 960 = one 20 ms Opus frame), ready for `AudioEncodePipeline`.
pub struct CaptureConditioner {
    channels: usize,
    resampler: MonoResampler,
    front: VoiceFrontEnd,
    reference: ReferenceTap,
    chunk_samples: usize,
    mono: Vec<f32>,
    at48: Vec<f32>,
    pending: Vec<f32>,
    pcm_chunk: Vec<i16>,
}

impl CaptureConditioner {
    pub fn new(
        device_rate: u32,
        device_channels: u16,
        cfg: FrontEndConfig,
        reference: ReferenceTap,
        chunk_samples: usize,
    ) -> Result<Self, DspError> {
        assert!(
            chunk_samples > 0 && chunk_samples.is_multiple_of(FRAME_SAMPLES),
            "chunk must be whole 10 ms frames"
        );
        Ok(Self {
            channels: usize::from(device_channels).max(1),
            resampler: MonoResampler::new(device_rate, SAMPLE_RATE)?,
            front: VoiceFrontEnd::new(cfg),
            reference,
            chunk_samples,
            mono: Vec::new(),
            at48: Vec::new(),
            pending: Vec::new(),
            pcm_chunk: Vec::new(),
        })
    }

    pub fn front_end(&mut self) -> &mut VoiceFrontEnd {
        &mut self.front
    }

    pub fn set_device_drift_ppm(&mut self, ppm: f64) -> Result<(), DspError> {
        self.resampler.set_drift_ppm(ppm)
    }

    /// Total capture-side latency this adds: front-end + resampler filter, in ms.
    pub fn latency_ms(&self) -> f32 {
        self.front.latency_ms()
            + self.resampler.delay_samples() as f32 * 1000.0 / SAMPLE_RATE as f32
    }

    /// Feed interleaved device samples (any length); finished chunks are appended to `out`.
    pub fn push(&mut self, interleaved: &[i16], out: &mut Vec<Vec<i16>>) -> Result<(), DspError> {
        self.mono.clear();
        downmix_to_mono(interleaved, self.channels, &mut self.mono);
        self.at48.clear();
        self.resampler.process(&self.mono, &mut self.at48)?;
        self.pending.extend_from_slice(&self.at48);

        let mut near = vec![0.0f32; FRAME_SAMPLES];
        let mut far = vec![0.0f32; FRAME_SAMPLES];
        let mut done = vec![0.0f32; FRAME_SAMPLES];
        while self.pending.len() >= FRAME_SAMPLES {
            near.copy_from_slice(&self.pending[..FRAME_SAMPLES]);
            self.pending.drain(..FRAME_SAMPLES);
            self.reference.pop_frame(&mut far);
            self.front.process_render(&far)?;
            self.front.process_capture(&near, &mut done)?;
            self.pcm_chunk.extend(done.iter().map(|x| to_i16(*x)));
            if self.pcm_chunk.len() >= self.chunk_samples {
                out.push(self.pcm_chunk.drain(..self.chunk_samples).collect());
            }
        }
        Ok(())
    }

    /// Pulls whatever the capture buffer holds, in whole 10 ms device frames.
    pub fn drain(
        &mut self,
        buf: &crate::SharedPcmBuffer,
        out: &mut Vec<Vec<i16>>,
    ) -> Result<(), DspError> {
        let device_frame = (self.resampler.from_hz() / 100) as usize * self.channels;
        while let Some(frame) = buf.pull_frame(device_frame) {
            self.push(&frame, out)?;
        }
        Ok(())
    }
}

/// Speaker side: decoded mono 48 kHz PCM → device-rate interleaved PCM for the
/// playback queue, tapping the same signal into the echo canceller's reference.
pub struct RenderConditioner {
    channels: usize,
    resampler: MonoResampler,
    limiter: Option<OutputLimiter>,
    reference: ReferenceTap,
    mono: Vec<f32>,
    at_device: Vec<f32>,
}

impl RenderConditioner {
    pub fn new(
        device_rate: u32,
        device_channels: u16,
        reference: ReferenceTap,
    ) -> Result<Self, DspError> {
        Ok(Self {
            channels: usize::from(device_channels).max(1),
            resampler: MonoResampler::new(SAMPLE_RATE, device_rate)?,
            limiter: Some(OutputLimiter::default()),
            reference,
            mono: Vec::new(),
            at_device: Vec::new(),
        })
    }

    /// Replace the render limiter's ceiling, or pass `None` to disable it (only sensible
    /// when something downstream already limits).
    pub fn set_limiter(&mut self, ceiling_dbfs: Option<f32>) {
        self.limiter = ceiling_dbfs.map(OutputLimiter::new);
    }

    /// Current limiter gain, `1.0` when idle or disabled.
    pub fn limiter_gain(&self) -> f32 {
        self.limiter.as_ref().map_or(1.0, OutputLimiter::gain)
    }

    pub fn set_device_drift_ppm(&mut self, ppm: f64) -> Result<(), DspError> {
        self.resampler.set_drift_ppm(ppm)
    }

    /// `decoded` is mono 48 kHz (what `AudioDecodePipeline` produces); `out` receives
    /// interleaved samples at the device rate, ready for `PlaybackQueue::push`.
    pub fn push(&mut self, decoded: &[i16], out: &mut Vec<i16>) -> Result<(), DspError> {
        self.mono.clear();
        self.mono
            .extend(decoded.iter().map(|s| f32::from(*s) / 32768.0));
        if let Some(l) = self.limiter.as_mut() {
            l.process(&mut self.mono);
        }
        self.reference.push(&self.mono);
        self.at_device.clear();
        self.resampler.process(&self.mono, &mut self.at_device)?;
        for s in &self.at_device {
            let v = to_i16(*s);
            for _ in 0..self.channels {
                out.push(v);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SharedPcmBuffer;

    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
        }
        fn unit(&mut self) -> f32 {
            (self.next() >> 40) as f32 / (1u64 << 24) as f32
        }
        fn noise(&mut self) -> f32 {
            (self.unit() + self.unit() + self.unit() + self.unit() - 2.0) * 1.732
        }
    }

    /// Speech surrogate (harmonics, formants, syllables, 0.5 s pauses every 2.5 s).
    /// Exercises adaptive filters and noise estimators; says nothing about perceptual quality.
    fn speechlike(n: usize, seed: u64) -> Vec<f32> {
        let mut rng = Rng(seed | 1);
        let (mut phase, mut f0) = (0.0f32, 120.0f32);
        let mut out = vec![0.0f32; n];
        for (i, o) in out.iter_mut().enumerate() {
            let t = i as f32 / SAMPLE_RATE as f32;
            f0 += rng.noise() * 0.02 - (f0 - 130.0) * 0.00002;
            phase += f0 / SAMPLE_RATE as f32;
            phase -= phase.floor();
            let mut s = 0.0;
            for h in 1..=40 {
                let f = h as f32 * f0;
                let a = (-((f - 700.0) / 500.0).powi(2)).exp()
                    + 0.5 * (-((f - 1800.0) / 700.0).powi(2)).exp()
                    + 0.03;
                s += a / h as f32 * (2.0 * std::f32::consts::PI * h as f32 * phase).sin();
            }
            let syll = (2.0 * std::f32::consts::PI * 3.5 * t + seed as f32)
                .sin()
                .abs()
                .powf(0.7);
            *o = s * syll * if (t % 2.5) > 2.0 { 0.0 } else { 1.0 };
        }
        let peak = out.iter().fold(1e-6f32, |m, x| m.max(x.abs()));
        out.iter_mut().for_each(|x| *x *= 0.3 / peak);
        out
    }

    fn power(x: &[f32]) -> f64 {
        x.iter().map(|v| f64::from(*v).powi(2)).sum::<f64>() / x.len().max(1) as f64
    }
    fn db(r: f64) -> f64 {
        10.0 * r.max(1e-30).log10()
    }

    fn run(front: &mut VoiceFrontEnd, far: &[f32], mic: &[f32]) -> Vec<f32> {
        let mut out = vec![0.0f32; mic.len()];
        for c in 0..mic.len() / FRAME_SAMPLES {
            let r = c * FRAME_SAMPLES..(c + 1) * FRAME_SAMPLES;
            front.process_render(&far[r.clone()]).unwrap();
            let mut o = vec![0.0f32; FRAME_SAMPLES];
            front.process_capture(&mic[r.clone()], &mut o).unwrap();
            out[r].copy_from_slice(&o);
        }
        out
    }

    fn only(f: impl Fn(&mut FrontEndConfig)) -> FrontEndConfig {
        let mut c = FrontEndConfig {
            high_pass: false,
            echo_cancellation: false,
            noise_suppression: NoiseSuppression::Off,
            auto_gain: false,
        };
        f(&mut c);
        c
    }

    // ------------------------------------------------------------ resampler

    fn sine(rate: u32, hz: f32, amp: f32, secs: usize) -> Vec<f32> {
        (0..rate as usize * secs)
            .map(|i| amp * (2.0 * std::f32::consts::PI * hz * i as f32 / rate as f32).sin())
            .collect()
    }

    /// SNR of the best-fit sinusoid at `hz` over the middle of `y`.
    fn tone_snr(y: &[f32], rate: u32, hz: f64) -> f64 {
        let (lo, hi) = (y.len() / 4, y.len() * 3 / 4);
        let w = 2.0 * std::f64::consts::PI * hz / f64::from(rate);
        let (mut sc, mut cc, mut ysc, mut yss, mut s2) = (0.0, 0.0, 0.0, 0.0, 0.0);
        for (i, v) in y.iter().enumerate().take(hi).skip(lo) {
            let (s, c) = ((w * i as f64).sin(), (w * i as f64).cos());
            let v = f64::from(*v);
            ysc += v * c;
            yss += v * s;
            sc += s * s;
            cc += c * c;
            s2 += v * v;
        }
        let sig = ((yss / sc).powi(2) * sc + (ysc / cc).powi(2) * cc) / (hi - lo) as f64;
        db(sig / (s2 / (hi - lo) as f64 - sig).max(1e-30))
    }

    #[test]
    fn resampling_44k1_to_48k_keeps_a_tone_clean_and_the_length_right() {
        let mut rs = MonoResampler::new(44_100, 48_000).unwrap();
        let input = sine(44_100, 1000.0, 0.5, 3);
        let mut out = Vec::new();
        rs.process(&input, &mut out).unwrap();
        let expected = input.len() as f64 * 48_000.0 / 44_100.0;
        assert!(
            (out.len() as f64 - expected).abs() < 1_000.0,
            "{} vs {expected}",
            out.len()
        );
        assert!(tone_snr(&out, 48_000, 1000.0) > 80.0);
        // …and back down again.
        let mut back = MonoResampler::new(48_000, 44_100).unwrap();
        let mut down = Vec::new();
        back.process(&out, &mut down).unwrap();
        let round_trip = tone_snr(&down, 44_100, 1000.0);
        eprintln!("round trip 44.1k->48k->44.1k tone SNR {round_trip:.1} dB");
        assert!(round_trip > 40.0, "round trip {round_trip:.1} dB");
    }

    #[test]
    fn streaming_in_odd_sized_pieces_gives_exactly_the_same_samples_as_one_push() {
        let input = sine(16_000, 440.0, 0.4, 2);
        let mut whole = Vec::new();
        MonoResampler::new(16_000, 48_000)
            .unwrap()
            .process(&input, &mut whole)
            .unwrap();
        let (mut rs, mut piecewise, mut rng, mut i) = (
            MonoResampler::new(16_000, 48_000).unwrap(),
            Vec::new(),
            Rng(3),
            0,
        );
        while i < input.len() {
            let n = (1 + rng.next() % 777) as usize;
            let end = (i + n).min(input.len());
            rs.process(&input[i..end], &mut piecewise).unwrap();
            i = end;
        }
        assert_eq!(whole, piecewise);
    }

    #[test]
    fn same_rate_is_a_pass_through_and_awkward_rates_are_refused_not_mangled() {
        let mut rs = MonoResampler::new(48_000, 48_000).unwrap();
        let mut out = Vec::new();
        rs.process(&[0.1, 0.2, 0.3], &mut out).unwrap();
        assert_eq!(out, [0.1, 0.2, 0.3]);
        assert!(matches!(
            MonoResampler::new(44_123, 48_000),
            Err(DspError::UnsupportedRate(44_123))
        ));
        assert!(matches!(
            MonoResampler::new(0, 48_000),
            Err(DspError::UnsupportedRate(_))
        ));
        assert!(
            MonoResampler::new(22_050, 48_000).is_err(),
            "22 050 Hz is not 100 Hz-aligned"
        );
    }

    #[test]
    fn drift_correction_changes_the_output_rate_by_that_many_ppm_and_rejects_nonsense() {
        let input = sine(48_000, 300.0, 0.3, 20);
        let len = |ppm: f64| {
            let mut rs = MonoResampler::new(44_100, 48_000).unwrap();
            rs.set_drift_ppm(ppm).unwrap();
            let mut out = Vec::new();
            rs.process(&input[..44_100 * 20], &mut out).unwrap();
            out.len() as f64
        };
        let (base, fast) = (len(0.0), len(1_000.0));
        let measured = (fast / base - 1.0) * 1e6;
        assert!(
            (measured - 1_000.0).abs() < 150.0,
            "asked for +1000 ppm, got {measured:.0}"
        );
        let mut rs = MonoResampler::new(44_100, 48_000).unwrap();
        assert!(rs.set_drift_ppm(50_000.0).is_err() && rs.set_drift_ppm(f64::NAN).is_err());
    }

    #[test]
    fn downmix_averages_channels() {
        let mut out = Vec::new();
        downmix_to_mono(&[1000, 3000, -2000, -2000, 32767, -32768], 2, &mut out);
        let want = [2000.0 / 32768.0, -2000.0 / 32768.0, -0.5 / 32768.0];
        for (a, b) in out.iter().zip(want) {
            assert!((a - b).abs() < 1e-6);
        }
    }

    // ------------------------------------------------------------ front-end

    fn echo_of(far: &[f32]) -> Vec<f32> {
        let taps: [(usize, f32); 4] = [(960, 0.6), (1100, 0.25), (1500, 0.12), (2300, 0.06)];
        (0..far.len())
            .map(|i| {
                let s: f32 = taps
                    .iter()
                    .filter(|(d, _)| i >= *d)
                    .map(|(d, g)| g * far[i - d])
                    .sum();
                (2.0 * s).tanh() / 2.0
            })
            .collect()
    }

    #[test]
    fn echo_cancellation_removes_a_simulated_echo_after_convergence() {
        let n = 10 * SAMPLE_RATE as usize;
        let far = speechlike(n, 1);
        let echo = echo_of(&far);
        let mut f = VoiceFrontEnd::new(only(|c| c.echo_cancellation = true));
        let y = run(&mut f, &far, &echo);
        let (a, b) = (4 * SAMPLE_RATE as usize, 7 * SAMPLE_RATE as usize);
        let erle = db(power(&echo[a..b]) / power(&y[a..b]));
        assert!(
            erle > 30.0,
            "echo return loss enhancement only {erle:.1} dB"
        );
    }

    fn noise_floor_reduction(cfg: FrontEndConfig, click_noise: bool) -> f64 {
        let n = 10 * SAMPLE_RATE as usize;
        let speech = speechlike(n, 3);
        let mut rng = Rng(77);
        let mut noise = vec![0.0f32; n];
        let mut env = 0.0f32;
        for x in noise.iter_mut() {
            if click_noise && rng.unit() < 0.0004 {
                env = 1.0;
            }
            env *= 0.9992;
            *x = if click_noise {
                env * rng.noise()
            } else {
                rng.noise()
            };
        }
        let k = (0.003 / power(&noise)).sqrt() as f32; // about -25 dBFS rms
        let noisy: Vec<f32> = speech.iter().zip(&noise).map(|(s, w)| s + k * w).collect();
        let mut f = VoiceFrontEnd::new(cfg);
        let y = run(&mut f, &vec![0.0; n], &noisy);
        // 0.5 s pauses start at 2.0 s of every 2.5 s: measure inside the second one, after settling.
        let p = 4_500 * 48..4_900 * 48;
        db(power(&noisy[p.clone()]) / power(&y[p]))
    }

    #[test]
    fn both_noise_suppressors_lower_the_noise_floor_and_rnnoise_is_not_worse_on_sudden_noise() {
        let webrtc = only(|c| c.noise_suppression = NoiseSuppression::WebRtc(NsLevel::High));
        let rnn = only(|c| c.noise_suppression = NoiseSuppression::Rnnoise);
        let (w_steady, r_steady) = (
            noise_floor_reduction(webrtc, false),
            noise_floor_reduction(rnn, false),
        );
        let (w_clicks, r_clicks) = (
            noise_floor_reduction(webrtc, true),
            noise_floor_reduction(rnn, true),
        );
        assert!(
            w_steady > 8.0,
            "WebRTC NS on steady noise: {w_steady:.1} dB"
        );
        eprintln!("noise floor reduction: WebRTC High steady {w_steady:.1} / clicks {w_clicks:.1} dB, RNNoise steady {r_steady:.1} / clicks {r_clicks:.1} dB");
        assert!(r_steady > 8.0, "RNNoise on steady noise: {r_steady:.1} dB");
        // Synthetic "speech" is a poor stand-in for what RNNoise was trained on, so this test only
        // pins robust properties (both reduce noise; RNNoise is not worse on sudden noise). The
        // real-speech comparison lives in the reproducible `tools/dsp-eval` harness.
        assert!(r_clicks > 5.0, "RNNoise on clicks: {r_clicks:.1} dB");
        assert!(
            r_clicks > w_clicks + 2.0,
            "on sudden noise: clicks {r_clicks:.1} vs {w_clicks:.1} dB"
        );
    }

    fn active_level_db(v: &[f32]) -> f64 {
        let mut r: Vec<f64> = v
            .chunks(FRAME_SAMPLES)
            .map(power)
            .filter(|p| *p > 1e-9)
            .map(db)
            .collect();
        r.sort_by(|a, b| a.partial_cmp(b).unwrap());
        r[r.len() * 8 / 10]
    }

    #[test]
    fn agc_lifts_quiet_speech_and_never_exceeds_full_scale() {
        let n = 10 * SAMPLE_RATE as usize;
        let speech = speechlike(n, 4);
        let scale = |peak_db: f32| -> Vec<f32> {
            speech
                .iter()
                .map(|x| x * 10f32.powf(peak_db / 20.0) / 0.3)
                .collect()
        };
        let silent = vec![0.0f32; n];
        let mut f = VoiceFrontEnd::new(only(|c| c.auto_gain = true));
        let quiet = scale(-45.0);
        let y = run(&mut f, &silent, &quiet);
        let gain = active_level_db(&y[5 * 48_000..]) - active_level_db(&quiet[5 * 48_000..]);
        assert!(gain > 6.0, "AGC added only {gain:.1} dB to quiet speech");
        let mut f = VoiceFrontEnd::new(only(|c| c.auto_gain = true));
        let y = run(&mut f, &silent, &scale(-6.0));
        assert!(
            y.iter().all(|v| v.abs() <= 1.0),
            "the limiter keeps output within full scale"
        );
    }

    /// Cross-correlation lag of white noise through the chain, in ms.
    fn measured_delay_ms(cfg: FrontEndConfig) -> f32 {
        let n = 4 * SAMPLE_RATE as usize;
        let mut rng = Rng(5);
        let x: Vec<f32> = (0..n).map(|_| 0.1 * rng.noise()).collect();
        let mut f = VoiceFrontEnd::new(cfg);
        let y = run(&mut f, &vec![0.0; n], &x);
        let (mut best, mut lag) = (f64::MIN, 0usize);
        for l in 0..1500usize {
            let c: f64 = (48_000..n - 1500)
                .step_by(2)
                .map(|i| f64::from(x[i]) * f64::from(y[i + l]))
                .sum();
            if c.abs() > best {
                best = c.abs();
                lag = l;
            }
        }
        lag as f32 * 1000.0 / SAMPLE_RATE as f32
    }

    #[test]
    fn the_latency_the_config_reports_matches_what_the_chain_really_adds() {
        use NoiseSuppression::{Rnnoise, WebRtc};
        for cfg in [
            only(|c| c.echo_cancellation = true),
            only(|c| c.noise_suppression = WebRtc(NsLevel::Moderate)),
            only(|c| {
                c.echo_cancellation = true;
                c.noise_suppression = WebRtc(NsLevel::Moderate);
                c.auto_gain = true;
            }),
            only(|c| c.noise_suppression = Rnnoise),
            only(|c| c.auto_gain = true),
            FrontEndConfig::default(),
        ] {
            let (reported, measured) = (cfg.latency_ms(), measured_delay_ms(cfg));
            assert!(
                (reported - measured).abs() < 3.0,
                "{cfg:?}: reported {reported} ms, measured {measured} ms"
            );
        }
    }

    #[test]
    fn wrong_sized_frames_are_errors_not_panics() {
        let mut f = VoiceFrontEnd::new(FrontEndConfig::default());
        let mut out = vec![0.0f32; FRAME_SAMPLES];
        assert!(matches!(
            f.process_render(&[0.0; 100]),
            Err(DspError::BadFrameLength(100))
        ));
        assert!(f.process_capture(&[0.0; 481], &mut out).is_err());
        assert!(f
            .process_capture(&[0.0; FRAME_SAMPLES], &mut out[..10])
            .is_err());
        assert!(
            f.set_playout_delay_ms(-5).is_ok() && f.set_playout_delay_ms(10_000).is_ok(),
            "clamped, not rejected"
        );
    }

    // ---------------------------------------------------------- conditioners

    #[test]
    fn reference_tap_is_bounded_and_returns_silence_when_empty() {
        let tap = ReferenceTap::new();
        let mut frame = vec![1.0f32; 4];
        tap.pop_frame(&mut frame);
        assert_eq!(frame, [0.0; 4]);
        tap.push(&vec![0.5; 3 * SAMPLE_RATE as usize]);
        assert!(tap.buffered_samples() <= ReferenceTap::MAX_SAMPLES);
    }

    fn stereo_s16(mono: &[f32]) -> Vec<i16> {
        mono.iter().flat_map(|s| [to_i16(*s), to_i16(*s)]).collect()
    }

    #[test]
    fn a_44k1_stereo_microphone_becomes_20ms_mono_48k_chunks_at_the_right_level() {
        let cfg = only(|c| c.high_pass = true);
        let mut cap = CaptureConditioner::new(44_100, 2, cfg, ReferenceTap::new(), 960).unwrap();
        let input = sine(44_100, 1000.0, 0.3, 2);
        let pcm = stereo_s16(&input);
        let (mut chunks, mut rng, mut i) = (Vec::new(), Rng(9), 0);
        while i < pcm.len() {
            let n = 2 * (1 + (rng.next() % 600) as usize); // whole stereo frames, any size
            let end = (i + n).min(pcm.len());
            cap.push(&pcm[i..end], &mut chunks).unwrap();
            i = end;
        }
        assert!(chunks.iter().all(|c| c.len() == 960));
        let secs = chunks.len() as f64 * 0.02;
        assert!(secs > 1.9 && secs <= 2.0, "{secs} s of audio came out");
        let tail: Vec<f32> = chunks[chunks.len() / 2..]
            .iter()
            .flatten()
            .map(|s| f32::from(*s) / 32768.0)
            .collect();
        let level = db(power(&tail));
        let want = db(0.5 * 0.3f64.powi(2));
        assert!(
            (level - want).abs() < 1.0,
            "level {level:.1} dB, expected {want:.1} dB"
        );
        assert!(cap.latency_ms() > 0.0);
    }

    #[test]
    fn the_render_path_resamples_to_the_device_interleaves_and_feeds_the_aec_reference() {
        let tap = ReferenceTap::new();
        let mut rend = RenderConditioner::new(44_100, 2, tap.clone()).unwrap();
        let decoded: Vec<i16> = sine(48_000, 500.0, 0.5, 1)
            .iter()
            .map(|s| to_i16(*s))
            .collect();
        let mut out = Vec::new();
        rend.push(&decoded, &mut out).unwrap();
        let frames = out.len() / 2;
        assert!(
            (frames as f64 - 44_100.0).abs() < 600.0,
            "{frames} device frames"
        );
        assert!(
            out.as_chunks::<2>().0.iter().all(|f| f[0] == f[1]),
            "mono is duplicated to both channels"
        );
        assert_eq!(
            tap.buffered_samples(),
            24_000,
            "the reference holds the last 500 ms of what was played, at 48 kHz"
        );
    }

    /// The whole loop: far-end speech → render conditioner → (device-rate echo) → capture
    /// conditioner with the AEC on. Proves the reference plumbing and the resampling agree.
    fn through_the_loop(echo_cancellation: bool) -> Vec<f32> {
        let n = 10 * SAMPLE_RATE as usize;
        let far = speechlike(n, 1);
        let far_pcm: Vec<i16> = far.iter().map(|s| to_i16(*s)).collect();
        let tap = ReferenceTap::new();
        let mut rend = RenderConditioner::new(44_100, 1, tap.clone()).unwrap();
        let cfg = only(|c| c.echo_cancellation = echo_cancellation);
        let mut cap = CaptureConditioner::new(44_100, 1, cfg, tap, 480).unwrap();
        let mut played: Vec<f32> = Vec::new(); // mono at 44.1 kHz, what the speaker emitted
        let (mut out_chunks, mut dev) = (Vec::new(), Vec::new());
        let taps: [(usize, f32); 3] = [(882, 0.6), (1010, 0.25), (1380, 0.1)]; // ~20 ms at 44.1 kHz
        for block in far_pcm.chunks(480) {
            dev.clear();
            rend.push(block, &mut dev).unwrap();
            played.extend(dev.iter().map(|s| f32::from(*s) / 32768.0));
            let from = played.len() - dev.len();
            let mic: Vec<i16> = (from..played.len())
                .map(|i| {
                    to_i16(
                        taps.iter()
                            .filter(|(d, _)| i >= *d)
                            .map(|(d, g)| g * played[i - d])
                            .sum(),
                    )
                })
                .collect();
            cap.push(&mic, &mut out_chunks).unwrap();
        }
        out_chunks
            .iter()
            .flatten()
            .map(|s| f32::from(*s) / 32768.0)
            .collect()
    }

    #[test]
    fn echo_is_cancelled_through_the_real_render_and_capture_conditioners_at_44k1() {
        let (without, with) = (through_the_loop(false), through_the_loop(true));
        let (a, b) = (4 * 48_000, 7 * 48_000);
        let erle = db(power(&without[a..b]) / power(&with[a..b]));
        assert!(erle > 20.0, "end-to-end echo reduction only {erle:.1} dB");
    }

    #[test]
    fn drain_pulls_whole_device_frames_from_the_shared_capture_buffer() {
        let buf = SharedPcmBuffer::new();
        let mut cap =
            CaptureConditioner::new(48_000, 1, only(|_| {}), ReferenceTap::new(), 960).unwrap();
        buf.push(&vec![1000i16; 480 * 5 + 123]); // 50 ms and a partial frame
        let mut out = Vec::new();
        cap.drain(&buf, &mut out).unwrap();
        assert_eq!(
            out.len(),
            2,
            "five 10 ms frames make two 20 ms chunks, one 10 ms frame carried over"
        );
        assert!(out.iter().all(|c| c.len() == 960));
        assert!(
            buf.pull_frame(123).is_some(),
            "the partial frame stays in the buffer for later"
        );
    }

    // ------------------------------------------------- platform policy, drift, default

    fn hw(aec: bool, ns: bool, agc: bool, trusted: bool) -> PlatformEffects {
        PlatformEffects {
            aec,
            ns,
            agc,
            aec_trusted: trusted,
        }
    }

    #[test]
    fn software_is_the_default_unless_the_platform_aec_is_both_present_and_trusted() {
        for p in [
            hw(false, false, false, false),
            hw(true, true, true, false),
            hw(false, true, true, true),
        ] {
            let plan = plan_voice_chain(FrontEndConfig::default(), p);
            assert_eq!(plan.input, CaptureInput::Raw, "{p:?}");
            assert_eq!(
                plan.config,
                FrontEndConfig::default(),
                "the software chain is untouched: {p:?}"
            );
        }
    }

    #[test]
    fn a_trusted_platform_aec_hands_over_exactly_the_jobs_the_platform_does() {
        let plan = plan_voice_chain(FrontEndConfig::default(), hw(true, true, true, true));
        assert_eq!(plan.input, CaptureInput::PlatformVoice);
        assert!(
            !plan.config.echo_cancellation
                && plan.config.noise_suppression == NoiseSuppression::Off
                && !plan.config.auto_gain
        );

        // AEC only: we keep our suppressor and gain control: no job is done twice, none is dropped.
        let plan = plan_voice_chain(FrontEndConfig::default(), hw(true, false, false, true));
        assert_eq!(plan.input, CaptureInput::PlatformVoice);
        assert!(!plan.config.echo_cancellation);
        assert_eq!(plan.config.noise_suppression, NoiseSuppression::Rnnoise);
        assert!(plan.config.auto_gain);
        assert!(!plan.notes.is_empty());
    }

    #[test]
    fn the_planned_chain_never_runs_a_job_in_both_places() {
        for mask in 0..16u8 {
            let p = hw(mask & 1 != 0, mask & 2 != 0, mask & 4 != 0, mask & 8 != 0);
            let plan = plan_voice_chain(FrontEndConfig::default(), p);
            if plan.input == CaptureInput::PlatformVoice {
                assert!(p.aec && !plan.config.echo_cancellation);
                assert!(!(p.ns && plan.config.noise_suppression != NoiseSuppression::Off));
                assert!(!(p.agc && plan.config.auto_gain));
            }
        }
    }

    /// Wall-clock observations of a device whose clock runs `ppm` fast, callbacks of 480 frames
    /// arriving with +-`jitter_ms` of scheduling noise.
    fn observe_device(ppm: f64, jitter_ms: f64, secs: u64) -> Option<f64> {
        let mut est = ClockDriftEstimator::new(48_000, 30_000);
        let mut rng = Rng(11);
        let (mut last, mut frames) = (None, 0u64);
        let rate = 48_000.0 * (1.0 + ppm / 1e6);
        for k in 0..secs * 100 {
            frames += 480;
            let ideal_ms = frames as f64 / rate * 1000.0;
            let t = (ideal_ms + (rng.unit() as f64 - 0.5) * 2.0 * jitter_ms).max(0.0) as u64;
            last = est.observe(t, frames).or(last);
            let _ = k;
        }
        last
    }

    #[test]
    fn the_drift_estimator_finds_a_device_clock_error_through_scheduling_jitter() {
        assert!(
            observe_device(0.0, 3.0, 4).is_none(),
            "no estimate before enough history"
        );
        for ppm in [0.0, 150.0, -300.0, 800.0] {
            let got = observe_device(ppm, 5.0, 40).expect("estimate after 40 s");
            assert!(
                (got - ppm).abs() < 80.0,
                "true {ppm:+} ppm, estimated {got:+.0} ppm"
            );
        }
        assert!((relative_drift_ppm(500.0, 200.0) - 300.0).abs() < 1.0);
        assert!(relative_drift_ppm(100.0, 100.0).abs() < 1e-6);
    }

    #[test]
    fn the_default_chain_still_cancels_echo_with_rnnoise_and_agc_behind_the_aec() {
        let n = 10 * SAMPLE_RATE as usize;
        let far = speechlike(n, 1);
        let echo = echo_of(&far);
        let mut f = VoiceFrontEnd::new(FrontEndConfig::default());
        let y = run(&mut f, &far, &echo);
        let (a, b) = (4 * SAMPLE_RATE as usize, 7 * SAMPLE_RATE as usize);
        let erle = db(power(&echo[a..b]) / power(&y[a..b]));
        assert!(
            erle > 25.0,
            "default chain echo reduction only {erle:.1} dB"
        );
        assert_eq!(
            FrontEndConfig::eco().noise_suppression,
            NoiseSuppression::WebRtc(NsLevel::Moderate)
        );
    }
}
