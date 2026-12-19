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
| Noise suppression | **`nnnoiseless` 0.5** (RNNoise) as the **default** (provisional), `sonora` NS as `FrontEndConfig::eco()` | On real speech with realistic noise, scored by DNSMOS, RNNoise was the best setting in all three noise types; sonora's classic NS only helped on steady noise (evidence below). Mature (since 2020), pure Rust | Treating this as settled: it is an estimator, not a listening test, and the effect is small |
| Gain control | **`sonora` AGC2** (adaptive digital + limiter) | Already in the pipeline. **`GainController2::default()` does nothing**, so the adaptive controller is enabled explicitly | `dasp_envelope`: last released **2020** (not maintained), only envelope detectors, we would write the AGC ourselves |
| Resampling / clock drift | **`rubato` 5.1** async sinc | >140 dB residual (f32 limit) at 44.1→48 kHz, RTF 0.003; ratio adjustable live for device-clock drift; poly mode is ~50 dB at a third of the cost (not used) | libsamplerate / speexdsp (C) |
| Codec | **libopus** (`opus` crate), unchanged | See "Opus" below: `opus-rs` conforms, but is too young to be the shipped default | Switching now |
| Device I/O | **`cpal`**, unchanged | Already in siar | |

## Measurements

**Echo cancellation.** Real far-end speech; echo paths simulated. The first row is the friendly case
(20 ms delay, a few reflections); the rest are deliberately harsher (decaying reverberant tails, a
saturating loudspeaker, a room change, clock drift). Mic noise ≈ −60 dBFS, echo ≈ −14 dBFS, 10 s.

| scenario | sonora ERLE | aec3 crate ERLE |
|---|---|---|
| simple path (converged) | 50.1 dB | 54.0 dB |
| S1 office, RT60 0.3 s, mild saturation (converged) | 41.9 dB | 33.5 → 39.0 dB |
| S2 RT60 0.6 s, **hard-clipped** loudspeaker | **11.5 dB** | 11.6 dB |
| S3 path change at 6 s (+25 ms, new room) | 41.9 → **~16 dB for 1-2 s** → recovers | 33.5 → 16 dB → recovers within 0.2 s |
| S4 500 ppm clock drift | 32.2 dB | 30.3 dB |
| sonora RTF | 0.007 | 0.014 (2× the CPU) |

What this teaches, in order of importance:

1. **A linear canceller cannot undo a loudspeaker driven into clipping** (S2: 11 dB for both
   engines, an audible residual). The remedy is in our hands: keep the render path below clipping
   (headroom/limiter *before* the speaker, with the reference taken after it) rather than hoping the
   canceller copes. Not yet implemented: see the checklist.
2. **Clock drift is expensive and fixable.** Uncorrected, echo reduction falls with drift
   (41.7 → 35.1 → 32.0 → 20.9 dB at 0 / 250 / 500 / 1000 ppm); resampling the capture stream by the
   drift restores 38-42 dB. `ClockDriftEstimator` + `relative_drift_ppm` + `set_device_drift_ppm` are the
   mechanism; wiring them to the live buffers is still to do.
3. A path change (someone moves the phone) costs a 1-2 s dip: expect brief echo at such moments.
4. Reverberation costs ~8 dB against the friendly case (50 → 42 dB).
Both engines are close; sonora stays the choice (half the CPU, one stable API).
These rooms are still *simulated*: real devices add effects not modelled here (microphone array
processing, speaker resonance, OS audio paths), so treat every figure as an optimistic bound.

**Noise suppression: what the evidence says and does not say.**

*Method.* Three real, clean recordings (JFK, a TIMIT-style utterance, a read-aloud passage; 9-10 s
each) × three realistic noises (steady pink noise; **babble made of the other speakers**; random
keyboard/dish transients) × three input SNRs (5, 10, 15 dB) = 27 conditions, each processed by six
settings and scored with **DNSMOS** (Microsoft's P.835 model, trained on human ratings of speech
quality SIG, background-noise BAK and overall OVRL) and with log-spectral distance (LSD, lower is
better) to the true clean signal. (An earlier version used SI-SDR; it is dropped because sonora's
band-split filterbank has frequency-dependent group delay that a single-lag, phase-sensitive metric
punishes even on *clean* input, 4-7 dB for sonora vs 19 dB for RNNoise, which listeners cannot hear.)
Sanity checks: clean speech scores OVRL 3.35, white noise 1.01; the clean reference is the ceiling.

| mean over 9 conditions | steady pink | | babble | | transients | |
|---|---|---|---|---|---|---|
| | OVRL | BAK | OVRL | BAK | OVRL | BAK |
| no processing | 2.30 | 2.13 | 2.26 | 2.05 | 2.71 | 2.69 |
| sonora Moderate | 2.64 | 2.79 | 2.21 | 2.21 | 2.63 | 2.91 |
| sonora High | 2.59 | 2.99 | 2.26 | 2.38 | 2.59 | 2.93 |
| **RNNoise** | **2.74** | **3.51** | **2.35** | 2.40 | **2.75** | **3.20** |

Paired over all 27 conditions (OVRL, 95 % CI): RNNoise vs no processing **+0.19 ± 0.11** (better in
20/27); RNNoise vs sonora Moderate **+0.12 ± 0.10** (20/27); vs sonora High +0.13 ± 0.11 (17/27);
sonora High vs no processing +0.06 ± 0.14 (not distinguishable from zero).

*Reading it.* RNNoise removes the most background noise in every case and ends with the best
estimated overall quality. sonora's classic suppressor helps clearly only on **steady** noise and is
neutral-to-slightly-negative on babble and transients. Nothing helps much on babble: no single-channel
suppressor can separate talkers. Suppression costs speech quality: on steady noise RNNoise raises BAK by
1.4 but lowers SIG by 0.6; LSD shows the same trade (on sparse transients the *unprocessed* signal is
spectrally closest, 4.2 dB vs 6.2 for RNNoise and 8-10 for sonora).

*Limits.* DNSMOS is a **model**, not listeners; per-clip it is much less reliable than at system level, and
it may favour the output style of the suppressor families it was trained against. Three speakers and
27 conditions give confidence intervals about as wide as the differences (≈0.1 MOS). The noises are
synthetic or built from other speech, not field recordings. So the claim is: *an objective estimator
modestly and consistently prefers RNNoise*. **Not claimed: that listeners will.** That needs a blind
A/B listening test on real phones and real rooms (see "Still not established").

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

## Android: hardware voice processing

*Is there a Rust-native crate for Android's hardware DSP?* **No.** The hardware-backed effects
(`AcousticEchoCanceler`, `NoiseSuppressor`, `AutomaticGainControl`) are Java framework classes with no
NDK equivalent, and crates.io has nothing wrapping them. What exists on the Rust side:

| Crate | What it gives | Verdict |
|---|---|---|
| **`ndk` 0.9** (`audio` module) | Safe AAudio wrapper: `AudioStreamBuilder::input_preset(Unprocessed / VoiceCommunication / VoiceRecognition / …)`, `usage`, `session_id`, `performance_mode`. Maintained by rust-mobile; **already in siar's lockfile** (via `cpal`) | **Use this.** Input presets need Android 9 (API 28) |
| `oboe` 0.6 | Bindings to Google's C++ Oboe; same presets | Alternative; C++ build step, last published March 2024 |
| `jni` 0.22 | JNI, to ask `isAvailable()` of the Java effect classes | Use for the availability query (siar already has JNI glue) |
| `cpal` 0.18 (Android backend) | Plain AAudio, **sets no input preset**: you get default capture and no platform voice processing | Insufficient for this on its own |
| `kessel-audio`, `trombone-audio` | New (hundreds of downloads), pipelines claiming AEC | Not adopted: too little track record |

So the hardware path is not "use a DSP crate"; it is **opening the capture stream with
`VoiceCommunication`** (platform AEC/NS/AGC as the device implements them, sometimes in a dedicated DSP)
**or `Unprocessed`** (raw audio for our own chain). `dsp::plan_voice_chain` encodes the policy:

* **Software by default** (`Unprocessed` input + our chain): measured, identical on every device.
* **Hardware only for a device whose AEC is on a trusted list**, and then only the jobs the platform
  offers; our chain drops exactly those. A job is never done twice (a test enumerates all 16
  platform-capability combinations). Hardware AEC quality ranges from excellent to useless across OEMs and the
  API cannot tell which; WebRTC itself blocklists devices for this reason.

**Not done, and why:** the Android capture glue (`ndk` stream with the chosen preset, JNI availability
queries, allow-list lookup) is *not written*: this environment has no Android toolchain, and untestable
glue would be a guess. The policy is pure and tested; the glue is a checklist:
1. AAudio capture/playback with `ndk` (input preset from the plan; `usage(VoiceCommunication)` on output;
   low-latency performance mode), delivering into `SharedPcmBuffer` / `PlaybackQueue` exactly as `cpal` does;
2. `PlatformEffects` from JNI (`isAvailable()` ×3) plus a device allow-list (needs field data we do not have);
3. `Unprocessed` is optional per device (query `AudioManager.PROPERTY_SUPPORT_AUDIO_SOURCE_UNPROCESSED`,
   from platform documentation, **not verified here**) with fallback to `Generic`;
4. measure CPU, battery and echo on at least a low-end and a mid-range phone before choosing defaults.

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
6. Follow device clock drift: feed `ClockDriftEstimator` with `(wall ms, cumulative frames)` from the
   capture and render sides (30 s window), then `set_device_drift_ppm(relative_drift_ppm(capture, render))`.
7. Keep the render path below clipping; the canceller cannot recover a saturated speaker (S2 above).
8. On Android, call `plan_voice_chain` first and open the stream accordingly (see above).

## Re-running

```sh
cd tools/dsp-eval && cargo run --release -- all      # see its README
cargo test -p siar-media-audio                       # unit tests + Opus conformance
```

## Still not established

* **Whether listeners prefer RNNoise.** DNSMOS says so modestly; a blind A/B test (ABX or MUSHRA-style)
  with real phones, real rooms and real noise is the missing evidence, and the default should be revisited
  after it. Until then `FrontEndConfig::default()` is provisional and `eco()` exists.
* **Echo on real devices.** Everything above uses simulated paths.
* **Mobile CPU, battery, latency** of RNNoise + AEC + AGC on a mid-range Android phone.
* **The Android glue and the trusted-device list** (checklist above).
* **`opus-rs` memory safety** under a sanitizer/Miri, and ARM speed.

## Wiring status (update)

Done in `siar-media-audio` (all tested, clippy clean):

* `call_audio::{CallAudioCapture, CallAudioRender}`: the two thread halves between the device
  buffers and `siar-calls`' encode/decode pipelines (20 ms mono 48 kHz chunks out, decoded PCM in).
* `drift`: device odometers (`SharedPcmBuffer::samples_delivered`, `PlaybackQueue::samples_requested`)
  → `ClockDriftEstimator` → lock-free hand-off → capture resampler, with 15 ppm hysteresis.
  Checklist item 6 above is now implemented; verified against synthetic +400 ppm drift only.
* `dsp::OutputLimiter` on the render path *before* the reference tap (checklist item 7). It stops
  digital clipping; it cannot stop an analogue amplifier clipping at high volume.
* `OpusEncoder::tune_for_call` (in-band FEC + DTX sized to observed loss) and
  `tune_for_voice_message` (complexity 10, true VBR).
* `voice_message`: record → DSP (no AEC) → Opus → `SVM1` container → decode, with waveform.
  Untrusted-input parser: every length bounded, no panics on truncation/random bytes (tested).
  **Not encrypted here**: the blob/attachment layer must wrap it.

* `call_threads`: capture and render threads (`run_call_audio`, `start_default_devices`) with clean
  join-on-drop and live playout-delay updates to the echo canceller. Tested with fake devices;
  `start_default_devices` itself has never opened a real device.

* `call_loopback_tests`: fake mic → capture thread → real `siar-calls` Opus encode pipeline → network (optionally dropping every 10th packet, recovered via in-band FEC) → decode pipeline → render thread → speaker queue. Passes lossless and at 10% loss; 1 s synthetic tone, so it proves plumbing and non-silence, not speech quality.

* `voice_session`: `VoiceRecording` (press-to-record, timer, 10-minute cap, cancel) and `VoicePlayback` (position/duration for a scrubber, stop), plus `save_voice_file` (atomic write for `SendAttachment`). Tested headless with fake buffers/queues; `start()` on real devices has not been run.

Still open: Android AAudio/JNI glue, a listening test, and
mobile CPU/latency measurement. Nothing in this list has run on a real device.
