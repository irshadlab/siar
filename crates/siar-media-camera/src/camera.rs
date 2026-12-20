use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Instant;

use siar_media_core::RawVideoFrame;

use crate::error::CameraError;
use crate::format::Request;
use crate::pipeline::{Pipeline, SourceLayout};

/// A device that produces frames. Implemented by V4L2 on Linux; tests use an in-memory one.
pub trait FrameSource: Send {
    fn layout(&self) -> SourceLayout;
    /// Wait a short, bounded time for the next frame and pass its bytes to `sink`. `Ok(false)`
    /// means "nothing yet" (timeout) so the caller can check for shutdown; it is not an error.
    fn read(&mut self, sink: &mut dyn FnMut(&[u8])) -> Result<bool, CameraError>;
}

/// A running camera. Holds only the newest converted frame (real-time video should never queue:
/// a late frame is worse than a dropped one). Dropping it stops the thread and **releases the
/// device**, which is what turns the camera's indicator light off.
pub struct Camera {
    slot: Arc<Mutex<Option<RawVideoFrame>>>,
    stop: Arc<AtomicBool>,
    failed: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Camera {
    /// Open the device at `path`, or the first usable camera when `None`.
    #[cfg(target_os = "linux")]
    pub fn open(path: Option<&Path>, req: Request) -> Result<Self, CameraError> {
        let source = crate::v4l2::open(path, &req)?;
        Ok(Self::start(Box::new(source), req))
    }

    #[cfg(not(target_os = "linux"))]
    pub fn open(_path: Option<&Path>, _req: Request) -> Result<Self, CameraError> {
        Err(CameraError::Unsupported)
    }

    /// Run any [`FrameSource`] through the standard pipeline on its own thread.
    pub fn start(mut source: Box<dyn FrameSource>, req: Request) -> Self {
        let slot = Arc::new(Mutex::new(None));
        let stop = Arc::new(AtomicBool::new(false));
        let failed = Arc::new(AtomicBool::new(false));
        let (t_slot, t_stop, t_failed) = (slot.clone(), stop.clone(), failed.clone());
        let thread = std::thread::Builder::new()
            .name("siar-camera".into())
            .spawn(move || {
                let mut pipe = Pipeline::new(source.layout(), req.width, req.height, req.fps, Instant::now());
                while !t_stop.load(Ordering::Relaxed) {
                    let mut out: Option<Result<Option<RawVideoFrame>, CameraError>> = None;
                    let got = source.read(&mut |bytes| out = Some(pipe.process(bytes, Instant::now())));
                    match (got, out) {
                        (Err(e), _) => {
                            tracing::error!(error = %e, "camera read failed; stopping capture");
                            t_failed.store(true, Ordering::Relaxed);
                            break;
                        }
                        (Ok(_), Some(Ok(Some(frame)))) => {
                            *t_slot.lock().unwrap_or_else(|p| p.into_inner()) = Some(frame);
                        }
                        // A corrupt frame (common right after start-up) is skipped, not fatal.
                        (Ok(_), Some(Err(e))) => tracing::warn!(error = %e, "dropping unusable camera frame"),
                        _ => {}
                    }
                }
                // `source` drops here: the device is closed on this thread before join returns.
            })
            .expect("spawn camera thread");
        Self { slot, stop, failed, thread: Some(thread) }
    }

    /// The newest frame not yet taken, if any. Each frame is returned once.
    pub fn take_frame(&self) -> Option<RawVideoFrame> {
        self.slot.lock().unwrap_or_else(|p| p.into_inner()).take()
    }

    /// True if the capture thread died (device unplugged or I/O error).
    pub fn has_failed(&self) -> bool {
        self.failed.load(Ordering::Relaxed)
    }
}

impl Drop for Camera {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}
