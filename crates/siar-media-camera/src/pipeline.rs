//! Everything between "driver buffer" and `RawVideoFrame`, with no device and no thread, so it is
//! fully testable: pace -> convert -> crop/scale -> stamp.

use std::time::Instant;

use siar_media_core::{RawVideoFrame, Resolution};

use crate::convert::to_i420;
use crate::error::CameraError;
use crate::format::PixelFormat;
use crate::pace::FramePacer;
use crate::scale::Scaler;

/// Geometry of the buffers a [`crate::FrameSource`] hands out.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct SourceLayout {
    pub format: PixelFormat,
    pub width: u32,
    pub height: u32,
    /// Bytes per line as reported by the driver (ignored for MJPEG).
    pub stride: usize,
}

pub struct Pipeline {
    layout: SourceLayout,
    target: (u32, u32),
    pacer: FramePacer,
    scaler: Scaler,
    epoch: Instant,
}

impl Pipeline {
    pub fn new(layout: SourceLayout, target_width: u32, target_height: u32, fps: u32, epoch: Instant) -> Self {
        Self {
            layout,
            target: (target_width, target_height),
            pacer: FramePacer::new(fps),
            scaler: Scaler::default(),
            epoch,
        }
    }

    /// `Ok(None)` when the pacer dropped the frame (nothing is converted, so dropped frames are
    /// nearly free). The timestamp is monotonic microseconds since `epoch` (ordering and pacing
    /// only, as `RawVideoFrame` documents).
    pub fn process(&mut self, data: &[u8], now: Instant) -> Result<Option<RawVideoFrame>, CameraError> {
        if !self.pacer.should_emit(now) {
            return Ok(None);
        }
        let l = self.layout;
        let img = to_i420(l.format, data, l.width, l.height, l.stride)?;
        let img = self.scaler.fit(img, self.target.0, self.target.1)?;
        Ok(Some(RawVideoFrame {
            resolution: Resolution::new(img.width, img.height),
            y_plane: img.y,
            u_plane: img.u,
            v_plane: img.v,
            timestamp_micros: now.saturating_duration_since(self.epoch).as_micros() as u64,
        }))
    }
}
