//! Threads that run [`CallAudioCapture`] / [`CallAudioRender`] against real (or fake) devices.
//!
//! Deliberately tokio-free: the caller hands in a `sink` (capture side) and a `source` (render
//! side). With `siar-calls` they are one-liners:
//!
//! ```ignore
//! let sink   = move |chunk: Vec<i16>| { let _ = enc.input.blocking_send(chunk); };
//! let source = move |wait: Duration| dec_rx.blocking_recv_timeout(wait); // or try_recv + sleep
//! ```
//!
//! Threading rules (Part 26): nothing here runs in a `cpal` callback; the callbacks only move
//! samples. Dropping [`CallAudioThreads`] stops and joins both threads.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::call_audio::{CallAudioCapture, CallAudioRender};
use crate::capture::{AudioCapture, CaptureError, SharedPcmBuffer};
use crate::dsp::{FrontEndConfig, ReferenceTap};
use crate::playback::{AudioPlayback, PlaybackError, PlaybackQueue};

const POLL: Duration = Duration::from_millis(5);
/// Re-tell the canceller the playout delay only when it moved this much.
const DELAY_STEP_MS: i32 = 10;
/// Fixed output-path latency we cannot measure from here (driver + DAC); a conservative guess
/// that the AEC then refines on its own.
const DEVICE_OUTPUT_LATENCY_MS: i32 = 20;

pub struct CallAudioThreads {
    stop: Arc<AtomicBool>,
    handles: Vec<JoinHandle<()>>,
}

impl CallAudioThreads {
    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Release);
        for h in self.handles.drain(..) {
            if h.join().is_err() {
                tracing::error!("call audio thread panicked");
            }
        }
    }
}

impl Drop for CallAudioThreads {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Drives both halves. `device_frame_samples` = 10 ms of interleaved capture samples.
/// `playout_samples_buffered` reports the render queue depth (interleaved samples) and
/// `render_rate_x_channels` is `rate * channels` of the output device, to turn it into ms.
#[allow(clippy::too_many_arguments)]
pub fn run_call_audio(
    mut capture: CallAudioCapture,
    capture_buf: SharedPcmBuffer,
    device_frame_samples: usize,
    mut sink: impl FnMut(Vec<i16>) + Send + 'static,
    mut render: CallAudioRender,
    render_queue: PlaybackQueue,
    render_rate_x_channels: u32,
    mut source: impl FnMut(Duration) -> Option<Vec<i16>> + Send + 'static,
) -> CallAudioThreads {
    let stop = Arc::new(AtomicBool::new(false));
    let t0 = Instant::now();

    let stop_c = Arc::clone(&stop);
    let q_probe = render_queue.clone();
    let cap_handle = thread::Builder::new()
        .name("siar-call-capture".into())
        .spawn(move || {
            let mut last_delay: Option<i32> = None;
            while !stop_c.load(Ordering::Acquire) {
                let wall = t0.elapsed().as_millis() as u64;
                let delay_ms = (q_probe.buffered_samples() as u64 * 1000
                    / u64::from(render_rate_x_channels.max(1))) as i32
                    + DEVICE_OUTPUT_LATENCY_MS;
                if last_delay.is_none_or(|d| (delay_ms - d).abs() >= DELAY_STEP_MS) {
                    match capture.set_playout_delay_ms(delay_ms) {
                        Ok(()) => last_delay = Some(delay_ms),
                        Err(e) => tracing::warn!(%e, "set_playout_delay_ms failed"),
                    }
                }
                if let Err(e) = capture.drain(wall, &capture_buf, device_frame_samples, &mut sink) {
                    tracing::warn!(%e, "capture conditioning failed; dropping this read");
                }
                thread::sleep(POLL);
            }
        })
        .expect("spawn capture thread");

    let stop_r = Arc::clone(&stop);
    let ren_handle = thread::Builder::new()
        .name("siar-call-render".into())
        .spawn(move || {
            while !stop_r.load(Ordering::Acquire) {
                if let Some(pcm) = source(POLL) {
                    let wall = t0.elapsed().as_millis() as u64;
                    let requested = render_queue.samples_requested();
                    if let Err(e) = render.process(wall, requested, &pcm, &render_queue) {
                        tracing::warn!(%e, "render conditioning failed; dropping this packet");
                    }
                }
            }
        })
        .expect("spawn render thread");

    CallAudioThreads {
        stop,
        handles: vec![cap_handle, ren_handle],
    }
}

#[derive(Debug, thiserror::Error)]
pub enum StartError {
    #[error("capture device: {0}")]
    Capture(CaptureError),
    #[error("playback device: {0}")]
    Playback(PlaybackError),
    #[error("dsp: {0}")]
    Dsp(#[from] crate::dsp::DspError),
}

/// Owns the cpal streams and the threads. Field order matters: threads stop first, then the
/// device streams close.
pub struct LiveCallAudio {
    pub threads: CallAudioThreads,
    pub capture: AudioCapture,
    pub playback: AudioPlayback,
}

/// Opens the default input and output devices at their native rates and starts a call.
pub fn start_default_devices(
    cfg: FrontEndConfig,
    sink: impl FnMut(Vec<i16>) + Send + 'static,
    source: impl FnMut(Duration) -> Option<Vec<i16>> + Send + 'static,
) -> Result<LiveCallAudio, StartError> {
    let (capture, cap_buf) = AudioCapture::start_any_rate().map_err(StartError::Capture)?;
    let (playback, play_q) = AudioPlayback::start_at_device_rate().map_err(StartError::Playback)?;
    let tap = ReferenceTap::new();
    let (render, drift) = CallAudioRender::new(playback.sample_rate, playback.channels, tap.clone())?;
    let cap_half = CallAudioCapture::new(capture.sample_rate, capture.channels, cfg, tap, drift)?;
    let frame = (capture.sample_rate / 100) as usize * usize::from(capture.channels.max(1));
    let threads = run_call_audio(
        cap_half,
        cap_buf,
        frame,
        sink,
        render,
        play_q,
        playback.sample_rate * u32::from(playback.channels.max(1)),
        source,
    );
    Ok(LiveCallAudio {
        threads,
        capture,
        playback,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::NoiseSuppression;
    use std::sync::mpsc;
    use std::sync::Mutex;

    fn plain() -> FrontEndConfig {
        FrontEndConfig {
            high_pass: false,
            echo_cancellation: false,
            noise_suppression: NoiseSuppression::Off,
            auto_gain: false,
        }
    }

    #[test]
    fn fake_devices_flow_through_both_threads_and_shut_down_cleanly() {
        let tap = ReferenceTap::new();
        let queue = PlaybackQueue::new();
        let (render, drift) = CallAudioRender::new(48_000, 1, tap.clone()).unwrap();
        let cap = CallAudioCapture::new(48_000, 1, plain(), tap, drift).unwrap();
        let buf = SharedPcmBuffer::new();

        let chunks = Arc::new(Mutex::new(Vec::<Vec<i16>>::new()));
        let chunks_w = Arc::clone(&chunks);
        let (tx, rx) = mpsc::channel::<Vec<i16>>();
        let rx = Mutex::new(rx);

        let mut threads = run_call_audio(
            cap,
            buf.clone(),
            480,
            move |c| chunks_w.lock().unwrap().push(c),
            render,
            queue.clone(),
            48_000,
            move |wait| rx.lock().unwrap().recv_timeout(wait).ok(),
        );

        // 200 ms of "microphone" and 200 ms of "network audio"
        for _ in 0..20 {
            buf.push(&[1000i16; 480]);
        }
        for _ in 0..10 {
            tx.send(vec![2000i16; 960]).unwrap();
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline
            && (chunks.lock().unwrap().len() < 8 || queue.buffered_samples() < 9_000)
        {
            thread::sleep(Duration::from_millis(10));
        }
        threads.stop();

        assert!(chunks.lock().unwrap().len() >= 8, "capture produced {} chunks", chunks.lock().unwrap().len());
        assert!(chunks.lock().unwrap().iter().all(|c| c.len() == crate::call_audio::CHUNK_SAMPLES));
        assert!(queue.buffered_samples() >= 9_000, "render queued {}", queue.buffered_samples());
        // idempotent
        threads.stop();
    }

    #[test]
    fn dropping_the_handle_joins_the_threads() {
        let tap = ReferenceTap::new();
        let (render, drift) = CallAudioRender::new(48_000, 1, tap.clone()).unwrap();
        let cap = CallAudioCapture::new(48_000, 1, plain(), tap, drift).unwrap();
        let t = run_call_audio(cap, SharedPcmBuffer::new(), 480, |_| {}, render, PlaybackQueue::new(), 48_000, |_| None);
        let start = Instant::now();
        drop(t);
        assert!(start.elapsed() < Duration::from_secs(2), "shutdown hung");
    }
}
