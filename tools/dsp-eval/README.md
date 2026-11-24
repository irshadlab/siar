# siar-dsp-eval

Reproduces every number in `crates/siar-media-audio/DSP_DECISIONS.md`. Standalone (not in the siar
workspace); needs `cmake` (builds libopus as the reference codec).

```sh
cargo run --release -- sanity     # metric sanity checks + AGC2 level test
cargo run --release -- aec        # simple echo path           cargo run --release -- aec3     # the aec3 crate on it
cargo run --release -- aecstress  # reverberant / clipped / path change / drift scenarios
cargo run --release -- drift      # does correcting clock drift recover echo cancellation?
cargo run --release -- ns         # noise suppression on the WebRTC test recording (paired method)
cargo run --release -- quality    # noise suppression: clean speech + realistic noise, DNSMOS + LSD
cargo run --release -- delay      # algorithmic delay of each stage
cargo run --release -- resample   # rubato quality/speed       cargo run --release -- opus | opusx | opusfuzz
```

Data (not redistributed here; fetch it yourself, each file keeps its own licence):

```sh
mkdir -p ~/speech && cd ~/speech
B=https://raw.githubusercontent.com
curl -LO $B/ggerganov/whisper.cpp/master/samples/jfk.wav
curl -L  $B/mozilla/DeepSpeech/master/data/smoke_test/LDC93S1.wav                 -o ldc.wav
curl -L  $B/mozilla/DeepSpeech/master/data/smoke_test/new-home-in-the-stars-16k.wav -o newhome.wav
curl -L  $B/microsoft/DNS-Challenge/master/DNSMOS/DNSMOS/sig_bak_ovr.onnx          -O
export SPEECH_DIR=~/speech
# real speech for the AEC/NS tests: WebRTC's VAD recording, shipped inside the sonora-agc2 crate
export SPEECH_PCM=$(ls ~/.cargo/registry/src/*/sonora-agc2-0.3.0/tests/resources/rnn_vad/samples.pcm)
```

Read the limits in the decision record before quoting a figure. In short: DNSMOS is a model of human
ratings, not listeners; the echo rooms are simulated; the recording behind `ns` has its own background
noise (so it uses a paired method), which is why `quality` uses clean recordings instead.
