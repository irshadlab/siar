//! Desktop audio devices (cpal) for the call runtime.
//!
//! **Compile-checked only**: this was written on a machine with no audio hardware, so it has
//! never opened a real microphone or speaker. The conditioned capture/playback machinery it wraps
//! (`siar-media-audio::call_threads`, DSP, drift correction) is tested headless; what is untested
//! is the cpal device layer underneath it.
//!
//! `cpal::Stream` is not `Send` on every backend, so the streams live on a dedicated thread and
//! this type only holds channels, which is what lets the runtime keep `MediaDevices: Send`.
//! Camera capture is `siar-media-camera` (V4L2, Linux only; also **not yet run against real
//! hardware**, see that crate). On macOS/Windows `start_camera` logs and sends no video until an
//! AVFoundation / Media Foundation backend exists. Decoded remote frames go to `on_frame`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use siar_call_core::AudioRoute;
use siar_media_audio::call_threads::start_default_devices;
use siar_media_audio::dsp::{FrontEndConfig, NoiseSuppression};
use siar_media_camera::{Camera, Request as CameraRequest};
use siar_media_core::{DecodedVideoFrame, RawVideoFrame};

use crate::MediaDevices;

pub struct DesktopDevices {
    cap_rx: Option<Receiver<Vec<i16>>>,
    play_tx: Option<Sender<Vec<i16>>>,
    stop: Arc<AtomicBool>,
    muted: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    camera: Option<Camera>,
    on_frame: Box<dyn FnMut(DecodedVideoFrame) + Send>,
}

impl DesktopDevices {
    /// `on_frame`: where decoded remote video goes (the UI's renderer).
    pub fn new(on_frame: impl FnMut(DecodedVideoFrame) + Send + 'static) -> Self {
        Self { cap_rx: None, play_tx: None, stop: Arc::new(AtomicBool::new(false)), muted: Arc::new(AtomicBool::new(false)), thread: None, camera: None, on_frame: Box::new(on_frame) }
    }
}

impl MediaDevices for DesktopDevices {
    fn start_audio(&mut self) {
        if self.thread.is_some() {
            return;
        }
        let (cap_tx, cap_rx) = channel::<Vec<i16>>();
        let (play_tx, play_rx) = channel::<Vec<i16>>();
        let (stop, muted) = (self.stop.clone(), self.muted.clone());
        stop.store(false, Ordering::SeqCst);
        self.thread = Some(std::thread::spawn(move || {
            let cfg = FrontEndConfig { high_pass: true, echo_cancellation: true, noise_suppression: NoiseSuppression::Rnnoise, auto_gain: true };
            let sink = move |chunk: Vec<i16>| {
                if !muted.load(Ordering::Relaxed) {
                    let _ = cap_tx.send(chunk);
                }
            };
            let source = move |wait: Duration| play_rx.recv_timeout(wait).ok();
            match start_default_devices(cfg, sink, source) {
                Ok(_live) => {
                    // `_live` owns the cpal streams: it must stay on this thread until the call ends
                    while !stop.load(Ordering::SeqCst) {
                        std::thread::park_timeout(Duration::from_millis(100));
                    }
                }
                Err(e) => tracing::warn!(error = %e, "could not open the default audio devices"),
            }
        }));
        self.cap_rx = Some(cap_rx);
        self.play_tx = Some(play_tx);
    }

    fn pull_audio(&mut self) -> Option<Vec<i16>> {
        self.cap_rx.as_ref()?.try_recv().ok()
    }

    fn push_audio(&mut self, pcm: &[i16]) {
        if let Some(tx) = &self.play_tx {
            let _ = tx.send(pcm.to_vec());
        }
    }

    fn set_muted(&mut self, muted: bool) {
        self.muted.store(muted, Ordering::Relaxed);
    }

    fn set_route(&mut self, _route: AudioRoute) {
        // Desktop routing is the OS mixer's job; nothing to do.
    }

    fn start_camera(&mut self, width: u32, height: u32, fps: u16) {
        // Release any previous device first: two opens of one node would fail with EBUSY.
        self.camera = None;
        match Camera::open(None, CameraRequest { width, height, fps: u32::from(fps) }) {
            Ok(camera) => self.camera = Some(camera),
            Err(e) => tracing::warn!(width, height, fps, error = %e, "no camera available: sending no video"),
        }
    }
    fn stop_camera(&mut self) {
        // Dropping the handle stops the capture thread and closes the device (camera light off).
        self.camera = None;
    }
    fn pull_video(&mut self) -> Option<RawVideoFrame> {
        let camera = self.camera.as_ref()?;
        if camera.has_failed() {
            tracing::warn!("camera stopped delivering (unplugged?): sending no video");
            self.camera = None;
            return None;
        }
        camera.take_frame()
    }
    fn render(&mut self, frame: DecodedVideoFrame) {
        (self.on_frame)(frame);
    }

    fn close(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            t.thread().unpark();
            let _ = t.join();
        }
        self.cap_rx = None;
        self.play_tx = None;
        self.camera = None;
    }
}
