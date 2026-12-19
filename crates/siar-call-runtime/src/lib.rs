//! The desktop call runtime: an async loop that connects the sans-I/O [`Coordinator`] to the
//! outside world.
//!
//! ```text
//!   CallLink (iroh / memory) ──events──▶ ┌────────────┐ ──signals/datagrams──▶ CallLink
//!   MediaDevices (mic/cam/speaker) ◀───▶ │   runner   │ ◀── commands / UI events ──▶ CallHandle
//!   CodecProvider (Opus, AV1, HW) ◀────▶ └─────┬──────┘
//!                                          Coordinator (keys, scheduler, history…)
//! ```
//! The runner owns no policy: every decision comes from the controller as an instruction, and
//! every outcome (codec built or not, devices ready, path up or lost) goes back as an event, so
//! a codec that cannot be created becomes the controller's own fallback/renegotiation, not a
//! special case here.

mod codecs;
mod desktop;
mod devices;
mod runner;

pub use codecs::{CodecPair, CodecProvider, DefaultCodecs};
pub use desktop::DesktopDevices;
pub use devices::MediaDevices;
pub use runner::{spawn, CallHandle, RuntimeConfig};
