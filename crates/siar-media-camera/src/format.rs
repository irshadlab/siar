//! Pixel formats a camera can deliver and the pure logic that picks one.

/// Capture formats this crate can turn into I420, cheapest conversion first.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum PixelFormat {
    /// Planar 4:2:0 (`YU12`): already what the call pipeline wants.
    I420,
    /// Semi-planar 4:2:0 (`NV12`): chroma interleaved, a de-interleave away.
    Nv12,
    /// Packed 4:2:2 (`YUYV`): uncompressed, so USB bandwidth caps its frame rate at high sizes.
    Yuyv,
    /// Motion-JPEG: compressed on the camera, the usual way to get 720p30 over USB 2.
    Mjpeg,
}

impl PixelFormat {
    pub const fn fourcc(self) -> [u8; 4] {
        match self {
            Self::I420 => *b"YU12",
            Self::Nv12 => *b"NV12",
            Self::Yuyv => *b"YUYV",
            Self::Mjpeg => *b"MJPG",
        }
    }

    pub fn from_fourcc(code: [u8; 4]) -> Option<Self> {
        match &code {
            b"YU12" => Some(Self::I420),
            b"NV12" => Some(Self::Nv12),
            b"YUYV" => Some(Self::Yuyv),
            b"MJPG" | b"JPEG" => Some(Self::Mjpeg),
            _ => None,
        }
    }

    /// Lower is cheaper to convert; only a tie-breaker after size and frame rate.
    const fn cost(self) -> u8 {
        match self {
            Self::I420 => 0,
            Self::Nv12 => 1,
            Self::Yuyv => 2,
            Self::Mjpeg => 3,
        }
    }
}

/// One capture mode a device advertises.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Mode {
    pub format: PixelFormat,
    pub width: u32,
    pub height: u32,
    /// Highest frame rate the device offers at this format and size.
    pub max_fps: u32,
}

/// What the caller wants. The camera pipeline delivers *exactly* this size.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Request {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
}

/// Pick the mode that needs the least work to reach `req`, in priority order:
///
/// 1. one that can actually reach the requested frame rate (else the closest);
/// 2. one that is not smaller than the request (upscaling only blurs);
/// 3. one with the same aspect ratio (nothing to crop away);
/// 4. the least surplus resolution (less to scale and convert);
/// 5. the cheapest format to convert.
pub fn choose_mode(modes: &[Mode], req: &Request) -> Option<Mode> {
    modes
        .iter()
        .copied()
        .filter(|m| m.width > 0 && m.height > 0)
        .min_by_key(|m| {
            let fps_shortfall = req.fps.saturating_sub(m.max_fps);
            let upscales = m.width < req.width || m.height < req.height;
            // |w/h - rw/rh| in parts per million, integer only.
            let cross = (u64::from(m.width) * u64::from(req.height))
                .abs_diff(u64::from(m.height) * u64::from(req.width));
            let denom = u64::from(m.height) * u64::from(req.width).max(1);
            let aspect_ppm = cross * 1_000_000 / denom.max(1);
            let area = u64::from(m.width) * u64::from(m.height);
            let want = u64::from(req.width) * u64::from(req.height);
            (fps_shortfall, upscales, aspect_ppm, area.abs_diff(want), m.format.cost())
        })
}
