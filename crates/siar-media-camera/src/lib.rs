//! Desktop camera capture for calls.
//!
//! `siar-call-runtime` polls `MediaDevices::pull_video` and its encoder accepts frames of exactly
//! one size, so this crate's contract is: **hand back the newest frame as I420 at exactly the
//! requested size and rate**, whatever the camera natively offers.
//!
//! ```text
//!  device (V4L2 mmap) -> FrameSource -> pace -> convert -> crop/scale -> newest-frame slot
//!     I420/NV12/YUYV/MJPEG                  drop   to I420   exact size     Camera::take_frame
//! ```
//!
//! * [`format::choose_mode`] picks the cheapest native mode (see its doc for the order).
//! * Conversion and scaling are pure functions, so everything except the final ioctl layer
//!   (`v4l2`, Linux only) is unit-tested without a camera.
//! * Only Linux has a backend. macOS (AVFoundation) and Windows (Media Foundation) return
//!   [`CameraError::Unsupported`]; a Flatpak build would need the PipeWire camera portal instead
//!   of raw `/dev/video*`.
//! * This crate's own source contains no `unsafe`; the V4L2 mmap handling lives in the `v4l` crate.

pub mod camera;
pub mod convert;
pub mod error;
pub mod format;
pub mod pace;
pub mod pipeline;
pub mod scale;
#[cfg(target_os = "linux")]
pub mod v4l2;

pub use camera::{Camera, FrameSource};
pub use error::CameraError;
pub use format::{choose_mode, Mode, PixelFormat, Request};
pub use pipeline::{Pipeline, SourceLayout};
