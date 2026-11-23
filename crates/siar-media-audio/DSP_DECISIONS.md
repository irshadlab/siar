# Voice DSP: what siar uses, and why

Scope: Part 26 (Rust-first audio DSP) as consumed by Part 29's call media session.
Everything below was **measured** with `tools/dsp-eval` on real speech where it matters
(WebRTC's own VAD recording, resampled to 48 kHz) and synthetic echo/noise where ground
truth is needed. Release builds, one x86-64 core. "RTF" = processing time ÷ audio time
(0.01 means 1 % of one core).

## Decisions

| Job | Use | Why | Not this |
|---|---|---|---|
| AEC + NS + AGC + HPF | **`sonora` 0.3** (`AudioProcessing`) | One WebRTC-faithful pipeline with a stable, single-struct API; AEC3 + NS + **AGC2** in the order the spec wants; MSRV 1.91 = siar's pin; pure Rust, no build scripts | `aec3`: same AEC3 algorithm, graph API its README calls "work in progress", 2× the CPU, AEC only |
| Noise suppression, noisy rooms | **`nnnoiseless` 0.5** (RNNoise), *optional*, `NoiseSuppression::Rnnoise` | Neural; far stronger on sudden noise (see below). Mature (since 2020), pure Rust | Running it by default: +10 ms latency, speech alteration, and it costs more |
| Gain control | **`sonora` AGC2** (adaptive digital + limiter) | Already in the pipeline. **`GainController2::default()` does nothing**, so the adaptive controller is enabled explicitly | `dasp_envelope`: last released **2020** (not maintained), only envelope detectors, we would write the AGC ourselves |
| Resampling / clock drift | **`rubato` 5.1** async sinc | >140 dB residual (f32 limit) at 44.1→48 kHz, RTF 0.003; ratio adjustable live for device-clock drift; poly mode is ~50 dB at a third of the cost (not used) | libsamplerate / speexdsp (C) |
| Codec | **libopus** (`opus` crate), unchanged | See "Opus" below: `opus-rs` conforms, but is too young to be the shipped default | Switching now |
| Device I/O | **`cpal`**, unchanged | Already in siar | |

## Measurements

**Echo cancellation** (synthetic echo: 20 ms delay, 4 reflections, loudspeaker `tanh`;
real far-end speech; 10 s, 48 kHz):

| | converging (1–3 s) | converged (4–7 s) | RTF |
|---|---|---|---|
| sonora AEC3 | 46.4 dB | 50.1 dB | 0.008 |
| aec3 crate | 46.4 dB | 54.0 dB | 0.016 |

Real devices are worse than a synthetic path (non-linear speakers, room changes); treat
this as "the algorithm works and is cheap", not as a field figure.

**Noise-only floor in pauses** (real speech + added noise 10 dB below speech; floor before ≈ −39 dB):

| | stationary | non-stationary (clicks) |
|---|---|---|
| sonora NS Low / Moderate / High | −9 / −15 / −21 dB | −6 / −7 / −8 dB |
| nnnoiseless | **−30 dB** | **−32 dB** |

**Honest limits of the NS comparison.** The test recording has its own background noise,
so "clean" is not a valid reference; a paired method (same processor on clean and noisy
input) does not separate residual noise from how a neural suppressor treats speech, and
it penalises RNNoise (3.7 dB vs sonora's 12–14 dB on that metric) for reasons that are not
necessarily audible. **No speech-quality winner is claimed.** What *is* established: RNNoise
removes sudden noise sonora's classic NS barely touches, at a cost of about +10 ms latency
and 2× CPU (both small in absolute terms). Decide with listening tests (or DNSMOS) on real
devices before making it the default. On *synthetic* speech at a high noise level RNNoise
did much worse (11 dB), which is why the unit tests only pin robust properties.

**Latency added on the capture path** (white-noise cross-correlation): sonora AEC ≈ 9 ms,
sonora NS ≈ 7 ms (AEC+NS ≈ 15 ms), RNNoise = 10 ms, AGC2 and HPF 0. `FrontEndConfig::latency_ms()`
reports this and a test keeps it honest. It adds to Opus's 20 ms frame and the jitter buffer.

**CPU.** Whole chain (AEC+NS+AGC) ≈ 1 % of a core on this machine; resampling 0.3 %; RNNoise 0.5 %.
Mobile cores are slower: measure on a mid-range Android phone before shipping defaults.

**AGC2** lifts quiet speech ~16 dB (bounded by `max_gain_db`) and the limiter holds loud input at full scale.

### Opus: `opus-rs` (pure Rust) vs libopus

Measured on 6 mode/frame-size combinations (VoIP, Audio, LowDelay; 10–60 ms):

* decoding libopus packets: agrees with libopus to **~130 dB** (float rounding), 0 errors;
* libopus decodes `opus-rs` packets, and vice versa: 500/500 frames;
* in-band **FEC** recovery agrees to 140 dB; **DTX** reduces silence to 1 byte in both;
* PLC works (a lost packet yields a full frame) but differs from libopus's concealment
  (23 dB agreement): concealment is not normative in Opus, so this is quality, not conformance;
* 300 000 hostile packets: **0 panics**;
* speed: encode 0.011 vs libopus 0.008 RTF, decode 0.0019 vs 0.0015 (x86; ARM unmeasured).

**Decision: keep libopus as the shipped codec.** `opus-rs` is a credible future backend,
but: it is ~9 months old (0.1.x, one maintainer), contains **285 `unsafe` blocks** (it is a
port, not safe-Rust-by-construction), no sanitizer/Miri fuzzing has been done (a release-mode
no-panic run cannot show memory-safety bugs), and nothing is measured on ARM/Android.
`tests/opus_conformance.rs` keeps the evidence as a regression test; when those gaps close,
switching is a backend change, not a redesign.

### "Pure Rust" and `unsafe`

siar's own source here is `unsafe`-free. The DSP crates are not: SIMD/FFT kernels in sonora
(~140 `unsafe` uses), aec3 (~100), rubato (~50), and `opus-rs` (285). nnnoiseless documents
two. That is normal for DSP and not a reason to reject them, but it means "pure Rust" here
means *no C/C++ and no FFI*, not *memory-safe by construction*.

## How to use it

```rust
use siar_media_audio::{AudioCapture, AudioPlayback};
use siar_media_audio::dsp::{CaptureConditioner, RenderConditioner, ReferenceTap, FrontEndConfig};

// Devices at whatever rate/channels they offer (44.1 kHz stereo mics now work).
let (capture, cap_buf)   = AudioCapture::start_any_rate()?;
let (playback, play_q)   = AudioPlayback::start_at_device_rate()?;

let tap = ReferenceTap::new();                      // far-end signal: decode thread -> capture thread
let mut cap  = CaptureConditioner::new(capture.sample_rate, capture.channels,
                   FrontEndConfig::default(), tap.clone(), 960)?;   // 960 = one 20 ms Opus frame
let mut rend = RenderConditioner::new(playback.sample_rate, playback.channels, tap)?;

// Encode thread: device PCM -> echo-cancelled, denoised, levelled 20 ms mono 48 kHz chunks.
let mut chunks = Vec::new();
cap.drain(&cap_buf, &mut chunks)?;                  // send each chunk into AudioEncodePipeline
// Decode thread: decoded 48 kHz mono -> device-rate interleaved, and the AEC reference.
let mut out = Vec::new();
rend.push(&decoded_pcm, &mut out)?;                 // then play_q.push(&out)
```

Rules that matter:

1. **Never run any of this in a `cpal` callback.** The callbacks only move samples (and no
   longer allocate); conditioners run on the encode/decode threads that already exist.
2. **Feed the reference from the render path** (`RenderConditioner` does), at the rate it is
   *played*; call `front_end().set_playout_delay_ms(..)` with the real output-queue + device
   latency so the AEC starts near the right delay.
3. **Count the latency**: `CaptureConditioner::latency_ms()`.
4. **Headset or speaker?** On a headset, AEC can be turned off (`echo_cancellation: false`) to
   save CPU and latency; on speakerphone it is essential.
5. Offer `NoiseSuppression::Rnnoise` as a user-facing "noisy environment" option, not the default.
6. Follow device clock drift with `set_device_drift_ppm` once the encode loop can estimate it
   from the capture buffer's fill level.

## Re-running

```sh
cd tools/dsp-eval && cargo run --release -- all      # see its README
cargo test -p siar-media-audio                       # unit tests + Opus conformance
```
