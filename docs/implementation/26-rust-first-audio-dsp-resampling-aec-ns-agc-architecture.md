# Part 26 — Rust-First Audio DSP, Resampling, AEC/NS/AGC & Hardware-Aware Audio Pipeline Architecture

Source spec: `sys-arch/26-rust-first-audio-dsp-resampling-aec-ns-agc-architecture.md` — 220 numbered sections (verified via `grep -c '^# [0-9]*\.'`).

## Implementation status

⚪ **Not yet reconciled against the codebase.** Note: the `SVM1` voice-message container was split out into `siar-voice-message` (no codec/audio deps) and is re-exported by `siar-media-audio`, which keeps recording and decoding (`decode_pcm`).

## Candidate implementing crate(s) (unverified)

- `siar-media-audio`
- `siar-voice-message` (extracted `SVM1` container, daemon-safe validation)


## Note
This file is a placeholder generated from the spec's own section count only. Nobody has yet done the read-the-spec / read-the-code reconciliation pass this doc is meant to hold — that reconciliation, not this stub, is the real next step for this spec.
