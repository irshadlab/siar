//! The platform-neutral half of hardware video codecs.
//!
//! Hardware codecs are split into *thin, OS-native backend crates* (`siar-media-vaapi` on Linux,
//! `siar-media-videotoolbox` on macOS, `siar-media-mediafoundation` on Windows), each behind the
//! one [`CodecBackend`] trait defined here. Everything that is not an OS API lives in this crate,
//! where it is compiled and tested on every platform:
//!
//! * [`registry`] — which backends exist, what they really can do, in what order to try them,
//!   and a **self-test** (encode → decode round trip) that keeps a broken hardware path from
//!   ever being *advertised* in call signalling.
//! * [`worker`] — hardware sessions are frequently thread-affine or `!Send` (VA-API's `Display`
//!   is `Rc`-based; Media Foundation transforms live in a COM apartment; VideoToolbox answers
//!   on its own callback thread) while `siar-media-core`'s `VideoEncoder`/`VideoDecoder` are
//!   `Send`. [`worker::ThreadedEncoder`]/[`worker::ThreadedDecoder`] build the session *on* a
//!   dedicated thread and proxy calls to it, with a watchdog so a stalled driver degrades one
//!   call instead of freezing the pipeline.
//! * [`h264`] — the bitstream conventions all three platforms disagree on (Annex B vs AVCC,
//!   parameter sets in-band or in a format description), normalised to **one wire convention**:
//!   Annex B, SPS+PPS prepended to every keyframe.
//!
//! The existing negotiation (`siar-media-core::negotiate_call`) already ranks hardware AV1/H.265/
//! H.264 above software AV1; backends feed it by reporting truthful
//! [`siar_media_core::VideoCodecCapability`] values.

pub mod h264;
pub mod registry;
pub mod worker;

pub use registry::{BackendRegistry, CodecBackend, EncoderRequest, Role, SelfTestReport};
pub use worker::{EncodeSession, DecodeSession, ThreadedDecoder, ThreadedEncoder};
