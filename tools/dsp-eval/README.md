# siar-dsp-eval

Reproduces every number in `crates/siar-media-audio/DSP_DECISIONS.md`.

```sh
# real speech: WebRTC's own VAD test recording, shipped inside the sonora-agc2 crate
export SPEECH_PCM=$(ls ~/.cargo/registry/src/*/sonora-agc2-0.3.0/tests/resources/rnn_vad/samples.pcm)
cargo run --release -- all        # or: sanity | aec | aec3 | ns | delay | resample | opus | opusx | opusfuzz
```

Needs `cmake` (builds libopus for the reference codec). The tests synthesize their own
echo paths and noise, so the *ground truth is known*; the speech itself is real.

Read the caveats in the decision record before quoting a figure: the recording carries its
own background noise (so "clean" is not a valid reference and noise suppression is scored
with a paired method), and nothing here is a perceptual-quality metric (no PESQ/DNSMOS).
