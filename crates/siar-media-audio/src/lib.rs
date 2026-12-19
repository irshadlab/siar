//! Opus codec (`opus_codec.rs`) + real cross-platform device I/O
//! (`capture.rs`/`playback.rs` via `cpal`) implementing
//! `siar-media-core`'s `AudioEncoder`/`AudioDecoder` traits and device
//! access. Both the Opus FFI boundary and cpal's per-platform backends
//! use `unsafe` internally — permitted here per explicit instruction
//! (unsafe Rust calling into compiled libraries/OS APIs, rather than
//! this workspace authoring its own C/C++). Nothing in this crate's own
//! source is `unsafe`.
//!
//! Voice DSP lives in [`dsp`]: resampling (`rubato`), echo cancellation, noise
//! suppression and gain control (`sonora`, optionally `nnnoiseless`), plus the
//! conditioners that connect device capture/playback to the Opus path at any
//! device rate. Choices and measurements: `DSP_DECISIONS.md`. Jitter-buffer logic tying
//! capture → encode → network → decode → playback into one pipeline is still a
//! `calls`-crate concern.
pub mod call_audio;
pub mod call_threads;
#[cfg(test)]
mod call_loopback_tests;
pub mod capture;
pub mod drift;
pub mod dsp;
pub mod opus_codec;
pub mod playback;
pub mod voice_message;
pub mod voice_session;

pub use capture::{AudioCapture, CaptureError, SharedPcmBuffer};
pub use opus_codec::{AudioChannels, OpusDecoder, OpusEncoder};
pub use playback::{AudioPlayback, PlaybackError, PlaybackQueue};
