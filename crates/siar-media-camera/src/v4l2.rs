//! Linux capture through V4L2 mmap streaming. **Not exercised against real hardware in the
//! environment this was written in** (no camera); the device-independent logic around it is
//! tested. Run `cargo test -p siar-media-camera -- --ignored --nocapture` on a machine with a
//! camera to check this layer.

use std::path::{Path, PathBuf};
use std::time::Duration;

use v4l::buffer::Type;
use v4l::framesize::FrameSizeEnum;
use v4l::io::mmap::Stream as MmapStream;
use v4l::io::traits::CaptureStream;
use v4l::video::Capture;
use v4l::{Device, Format, FourCC};

use crate::camera::FrameSource;
use crate::error::CameraError;
use crate::format::{choose_mode, Mode, PixelFormat, Request};
use crate::pipeline::SourceLayout;

const BUFFERS: u32 = 4;
/// How long a steady-state read waits before reporting "nothing yet", so a stop request is
/// noticed promptly.
const READ_TIMEOUT_MS: i32 = 250;
/// How long the very first frame may take (sensors need time for exposure/white balance).
/// Past this the camera is treated as dead instead of blocking forever.
const FIRST_FRAME_TIMEOUT: Duration = Duration::from_secs(3);

/// A device node that can capture something we can convert.
#[derive(Clone, Debug)]
pub struct DeviceInfo {
    pub path: PathBuf,
    pub name: String,
}

/// Every `/dev/videoN` that offers a supported capture format, in numeric order. A USB camera
/// usually exposes a second node carrying only metadata; it has no capture formats, so it is
/// skipped here rather than opened by mistake.
pub fn list_devices() -> Vec<DeviceInfo> {
    let mut nodes: Vec<(u32, PathBuf)> = std::fs::read_dir("/dev")
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let n = e.file_name().to_str()?.strip_prefix("video")?.parse().ok()?;
            Some((n, e.path()))
        })
        .collect();
    nodes.sort();
    nodes
        .into_iter()
        .filter_map(|(_, path)| {
            let dev = Device::with_path(&path).ok()?;
            if enumerate_modes(&dev).is_empty() {
                return None;
            }
            let name = dev.query_caps().map(|c| c.card).unwrap_or_default();
            Some(DeviceInfo { path, name })
        })
        .collect()
}

fn fps_of(dev: &Device, fourcc: FourCC, w: u32, h: u32) -> u32 {
    use v4l::frameinterval::FrameIntervalEnum;
    let Ok(list) = dev.enum_frameintervals(fourcc, w, h) else { return 30 };
    list.into_iter()
        .map(|fi| match fi.interval {
            FrameIntervalEnum::Discrete(f) => f.denominator / f.numerator.max(1),
            FrameIntervalEnum::Stepwise(s) => s.min.denominator / s.min.numerator.max(1),
        })
        .max()
        .unwrap_or(30)
}

fn enumerate_modes(dev: &Device) -> Vec<Mode> {
    let mut modes = Vec::new();
    for desc in dev.enum_formats().unwrap_or_default() {
        let Some(format) = PixelFormat::from_fourcc(desc.fourcc.repr) else { continue };
        for fs in dev.enum_framesizes(desc.fourcc).unwrap_or_default() {
            let sizes: Vec<(u32, u32)> = match fs.size {
                FrameSizeEnum::Discrete(d) => vec![(d.width, d.height)],
                // Continuous/stepwise: offer the common call sizes that the range admits.
                FrameSizeEnum::Stepwise(s) => [(1920, 1080), (1280, 720), (960, 540), (640, 480), (640, 360), (320, 240)]
                    .into_iter()
                    .filter(|&(w, h)| {
                        (s.min_width..=s.max_width).contains(&w)
                            && (s.min_height..=s.max_height).contains(&h)
                            && (w - s.min_width) % s.step_width.max(1) == 0
                            && (h - s.min_height) % s.step_height.max(1) == 0
                    })
                    .collect(),
            };
            for (width, height) in sizes {
                modes.push(Mode { format, width, height, max_fps: fps_of(dev, desc.fourcc, width, height) });
            }
        }
    }
    modes
}

pub struct V4l2Source {
    // Declared before `_dev` so the stream (and its mmaps) is torn down before the fd closes.
    stream: MmapStream<'static>,
    _dev: Device,
    layout: SourceLayout,
    /// False until the first `next()` has queued the buffers and started streaming.
    started: bool,
}

pub(crate) fn open(path: Option<&Path>, req: &Request) -> Result<V4l2Source, CameraError> {
    let candidates: Vec<PathBuf> = match path {
        Some(p) => vec![p.to_path_buf()],
        None => list_devices().into_iter().map(|d| d.path).collect(),
    };
    if candidates.is_empty() {
        return Err(CameraError::NoDevice);
    }
    let mut last = CameraError::NoDevice;
    for p in candidates {
        match open_one(&p, req) {
            Ok(s) => return Ok(s),
            Err(e) => {
                tracing::warn!(device = %p.display(), error = %e, "camera unusable, trying next");
                last = e;
            }
        }
    }
    Err(last)
}

fn open_one(path: &Path, req: &Request) -> Result<V4l2Source, CameraError> {
    let dev = Device::with_path(path)?;
    let modes = enumerate_modes(&dev);
    let mode = choose_mode(&modes, req).ok_or(CameraError::NoSupportedMode)?;

    let want = Format::new(mode.width, mode.height, FourCC::new(&mode.format.fourcc()));
    let got = dev.set_format(&want)?;
    // The driver may adjust size or format; believe what it reports.
    let format = PixelFormat::from_fourcc(got.fourcc.repr).ok_or(CameraError::NoSupportedMode)?;
    // Best effort: some drivers fix the rate and reject this.
    let fps = req.fps.min(mode.max_fps).max(1);
    if let Err(e) = dev.set_params(&v4l::video::capture::Parameters::with_fps(fps)) {
        tracing::debug!(error = %e, "driver ignored the frame-rate request");
    }
    tracing::info!(device = %path.display(), ?format, width = got.width, height = got.height, fps, "camera opened");

    // No steady-state timeout on the stream itself: see `read` for why.
    let mut stream = MmapStream::with_buffers(&dev, Type::VideoCapture, BUFFERS)?;
    stream.set_timeout(FIRST_FRAME_TIMEOUT);
    // The stream owns an `Arc` of the device's fd handle (its `'a` only covers the mmap'd
    // buffer slices), so it does not borrow `dev`; `_dev` is kept anyway so the node stays open
    // for exactly as long as this source lives.
    Ok(V4l2Source {
        stream,
        _dev: dev,
        layout: SourceLayout { format, width: got.width, height: got.height, stride: got.stride as usize },
        started: false,
    })
}

impl FrameSource for V4l2Source {
    fn layout(&self) -> SourceLayout {
        self.layout
    }

    fn read(&mut self, sink: &mut dyn FnMut(&[u8])) -> Result<bool, CameraError> {
        // v4l 0.14's `MmapStream::next()` re-queues the previously returned buffer *before*
        // dequeuing. If a timeout fires inside it, that buffer is still queued in the kernel, so
        // the next call queues it again and fails with EINVAL, killing capture (seen on real
        // hardware during sensor warm-up). Therefore, once streaming, wait for readiness with our
        // own `poll` first and only call `next()` when a frame is certain to be there.
        if self.started && self.stream.handle().poll(libc::POLLIN, READ_TIMEOUT_MS)? == 0 {
            return Ok(false);
        }
        // The first `next()` queues every buffer and starts streaming, so it cannot be pre-polled;
        // it uses the bounded FIRST_FRAME_TIMEOUT set at open instead. A timeout there is fatal
        // (the stream would be poisoned as above), which is reported as an error, not a hang.
        match self.stream.next() {
            Ok((buf, meta)) => {
                self.started = true;
                let used = (meta.bytesused as usize).min(buf.len());
                if used > 0 {
                    sink(&buf[..used]);
                }
                Ok(true)
            }
            Err(e) if !self.started && e.kind() == std::io::ErrorKind::TimedOut => {
                Err(CameraError::Io(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "camera produced no frame within the start-up timeout",
                )))
            }
            Err(e) => Err(e.into()),
        }
    }
}
