//! Client-side voice-message sessions: press-to-record and play-a-received-message.
//!
//! These sit between the UI and [`crate::voice_message`] (the codec/container) plus the device
//! wrappers. They do **not** touch the network: a finished recording is saved with
//! [`save_voice_file`] and sent through the ordinary `SendAttachment` command; a received message
//! comes from `Core::fetch_voice_message`.
//!
//! Both sessions are driven by a buffer/queue they are handed, so everything except the two
//! `start()` constructors (which open the default devices) is tested headless.
//!
//! `cpal::Stream` is not `Send` on every backend, so a session must stay on the thread that
//! created it (the UI thread); its worker thread only ever sees the shared buffer/queue.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::call_audio::CHUNK_SAMPLES;
use crate::capture::{AudioCapture, CaptureError, SharedPcmBuffer};
use crate::dsp::{DspError, ReferenceTap, RenderConditioner};
use crate::playback::{AudioPlayback, PlaybackError, PlaybackQueue};
use crate::voice_message::{
    message_front_end, VoiceMessage, VoiceMessageDecode, VoiceMessageError, VoiceMessageRecorder,
    DEFAULT_BITRATE_BPS, DEFAULT_WAVEFORM,
};

const POLL: Duration = Duration::from_millis(5);
/// Stop accepting audio one second before the container limit so `finish` still has room for
/// the flush tail (10 min = `MAX_PACKETS` frames).
pub const DEFAULT_MAX_RECORDING_MS: u64 = 599_000;
/// How far ahead of the speaker playback keeps the output queue filled.
const PLAYBACK_LEAD_MS: u64 = 300;

#[derive(Debug, thiserror::Error)]
pub enum VoiceSessionError {
    #[error("microphone: {0}")]
    Capture(String),
    #[error("speaker: {0}")]
    Playback(String),
    #[error(transparent)]
    Message(#[from] VoiceMessageError),
    #[error("dsp: {0}")]
    Dsp(#[from] DspError),
    #[error("the recording thread failed")]
    WorkerPanicked,
    #[error("could not write the voice file: {0}")]
    Io(String),
}

impl From<CaptureError> for VoiceSessionError {
    fn from(e: CaptureError) -> Self {
        Self::Capture(e.to_string())
    }
}
impl From<PlaybackError> for VoiceSessionError {
    fn from(e: PlaybackError) -> Self {
        Self::Playback(e.to_string())
    }
}

// ───────────────────────────────────────────────────────────────────────── recording

pub struct VoiceRecording {
    stop: Arc<AtomicBool>,
    limit_reached: Arc<AtomicBool>,
    elapsed_ms: Arc<AtomicU64>,
    worker: Option<JoinHandle<Result<VoiceMessage, VoiceMessageError>>>,
    /// Keeps the microphone stream alive (and on this thread) until the session ends.
    _device: Option<AudioCapture>,
}

impl VoiceRecording {
    /// Opens the default microphone and starts recording.
    pub fn start() -> Result<Self, VoiceSessionError> {
        let (capture, buf) = AudioCapture::start_any_rate()?;
        Self::start_with_buffer(
            buf,
            capture.sample_rate,
            capture.channels,
            DEFAULT_MAX_RECORDING_MS,
            Some(capture),
        )
    }

    pub(crate) fn start_with_buffer(
        buf: SharedPcmBuffer,
        device_rate: u32,
        device_channels: u16,
        max_ms: u64,
        device: Option<AudioCapture>,
    ) -> Result<Self, VoiceSessionError> {
        let mut recorder =
            VoiceMessageRecorder::new(device_rate, device_channels, message_front_end(), DEFAULT_BITRATE_BPS)?;
        let frame = (device_rate / 100) as usize * usize::from(device_channels.max(1));
        let stop = Arc::new(AtomicBool::new(false));
        let limit_reached = Arc::new(AtomicBool::new(false));
        let elapsed_ms = Arc::new(AtomicU64::new(0));
        let (stop_w, limit_w, elapsed_w) = (Arc::clone(&stop), Arc::clone(&limit_reached), Arc::clone(&elapsed_ms));

        let worker = thread::Builder::new()
            .name("siar-voice-record".into())
            .spawn(move || {
                let drain = |recorder: &mut VoiceMessageRecorder| -> Result<(), VoiceMessageError> {
                    while let Some(chunk) = buf.pull_frame(frame) {
                        if limit_w.load(Ordering::Relaxed) {
                            continue; // keep emptying the device buffer, discard the excess
                        }
                        recorder.push(&chunk)?;
                        elapsed_w.store(recorder.duration_ms(), Ordering::Relaxed);
                        if recorder.duration_ms() >= max_ms {
                            limit_w.store(true, Ordering::Relaxed);
                        }
                    }
                    Ok(())
                };
                while !stop_w.load(Ordering::Acquire) {
                    drain(&mut recorder)?;
                    thread::sleep(POLL);
                }
                drain(&mut recorder)?; // whatever arrived between the last poll and stop
                recorder.finish(DEFAULT_WAVEFORM)
            })
            .map_err(|e| VoiceSessionError::Capture(format!("cannot start the recording thread: {e}")))?;

        Ok(Self { stop, limit_reached, elapsed_ms, worker: Some(worker), _device: device })
    }

    /// Length recorded so far (for the UI timer).
    pub fn elapsed_ms(&self) -> u64 {
        self.elapsed_ms.load(Ordering::Relaxed)
    }

    /// True once the maximum length was hit: the UI should stop the recording.
    pub fn limit_reached(&self) -> bool {
        self.limit_reached.load(Ordering::Relaxed)
    }

    /// Stops and returns the finished message.
    pub fn finish(mut self) -> Result<VoiceMessage, VoiceSessionError> {
        self.stop.store(true, Ordering::Release);
        let worker = self.worker.take().expect("finish consumes the session once");
        worker.join().map_err(|_| VoiceSessionError::WorkerPanicked)?.map_err(Into::into)
    }

    /// Stops and throws the recording away (user swiped to cancel).
    pub fn cancel(mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
    }
}

impl Drop for VoiceRecording {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
    }
}

/// Writes `msg` to `path` (absolute, as `SendAttachment` requires) via a temporary file and an
/// atomic rename, so the daemon never reads a half-written recording. Returns the final path.
pub fn save_voice_file(msg: &VoiceMessage, path: &Path) -> Result<PathBuf, VoiceSessionError> {
    if !path.is_absolute() {
        return Err(VoiceSessionError::Io("the path must be absolute".into()));
    }
    let io = |e: std::io::Error| VoiceSessionError::Io(e.to_string());
    let tmp = path.with_extension("svm.part");
    {
        let mut f = std::fs::File::create(&tmp).map_err(io)?;
        f.write_all(&msg.to_bytes()).map_err(io)?;
        f.sync_all().map_err(io)?;
    }
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        io(e)
    })?;
    Ok(path.to_owned())
}

// ───────────────────────────────────────────────────────────────────────── playback

pub struct VoicePlayback {
    stop: Arc<AtomicBool>,
    done: Arc<AtomicBool>,
    queue: PlaybackQueue,
    baseline: u64,
    device_rate_x_channels: u64,
    duration_ms: u64,
    worker: Option<JoinHandle<()>>,
    _device: Option<AudioPlayback>,
}

impl VoicePlayback {
    /// Opens the default speaker and plays `msg`.
    pub fn start(msg: &VoiceMessage) -> Result<Self, VoiceSessionError> {
        let (playback, queue) = AudioPlayback::start_at_device_rate()?;
        Self::start_with_queue(msg, queue, playback.sample_rate, playback.channels, Some(playback))
    }

    pub(crate) fn start_with_queue(
        msg: &VoiceMessage,
        queue: PlaybackQueue,
        device_rate: u32,
        device_channels: u16,
        device: Option<AudioPlayback>,
    ) -> Result<Self, VoiceSessionError> {
        let mut render = RenderConditioner::new(device_rate, device_channels, ReferenceTap::new())?;
        let msg = msg.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let done = Arc::new(AtomicBool::new(false));
        let (stop_w, done_w, q) = (Arc::clone(&stop), Arc::clone(&done), queue.clone());
        let rate_x_ch = u64::from(device_rate) * u64::from(device_channels.max(1));
        let baseline = queue.samples_requested();
        let duration_ms = msg.duration_ms();

        let worker = thread::Builder::new()
            .name("siar-voice-play".into())
            .spawn(move || {
                // Decoding happens here, not on the UI thread.
                let pcm = match msg.decode_pcm() {
                    Ok(p) => p,
                    Err(e) => {
                        tracing::warn!(%e, "voice message could not be decoded");
                        done_w.store(true, Ordering::Release);
                        return;
                    }
                };
                let lead_samples = (rate_x_ch * PLAYBACK_LEAD_MS / 1000) as usize;
                let mut out = Vec::new();
                for chunk in pcm.chunks(CHUNK_SAMPLES) {
                    while q.buffered_samples() > lead_samples {
                        if stop_w.load(Ordering::Acquire) {
                            done_w.store(true, Ordering::Release);
                            return;
                        }
                        thread::sleep(POLL * 2);
                    }
                    if stop_w.load(Ordering::Acquire) {
                        break;
                    }
                    out.clear();
                    if render.push(chunk, &mut out).is_err() {
                        break;
                    }
                    q.push(&out);
                }
                // let the tail drain before reporting "finished"
                while !stop_w.load(Ordering::Acquire) && q.buffered_samples() > 0 {
                    thread::sleep(POLL * 2);
                }
                done_w.store(true, Ordering::Release);
            })
            .map_err(|e| VoiceSessionError::Playback(format!("cannot start the playback thread: {e}")))?;

        Ok(Self {
            stop,
            done,
            queue,
            baseline,
            device_rate_x_channels: rate_x_ch,
            duration_ms,
            worker: Some(worker),
            _device: device,
        })
    }

    /// Playback position for the UI scrubber, clamped to the message length.
    pub fn position_ms(&self) -> u64 {
        let consumed = self.queue.samples_requested().saturating_sub(self.baseline);
        (consumed * 1000 / self.device_rate_x_channels.max(1)).min(self.duration_ms)
    }

    pub fn duration_ms(&self) -> u64 {
        self.duration_ms
    }

    pub fn is_finished(&self) -> bool {
        self.done.load(Ordering::Acquire)
    }

    pub fn stop(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
    }
}

impl Drop for VoicePlayback {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn speechish(n: usize, rate: u32) -> Vec<i16> {
        (0..n)
            .map(|i| {
                let t = i as f32 / rate as f32;
                (((t * 200.0 * std::f32::consts::TAU).sin() * 0.4) * (((t * 3.0).sin()).abs()).powf(0.5) * 32767.0) as i16
            })
            .collect()
    }

    /// Feeds `secs` of audio in real-ish time (10 ms reads) from a helper thread.
    fn feed(buf: SharedPcmBuffer, rate: u32, secs: u32) -> JoinHandle<()> {
        thread::spawn(move || {
            let pcm = speechish((rate * secs) as usize, rate);
            for c in pcm.chunks((rate / 100) as usize) {
                buf.push(c);
                thread::sleep(Duration::from_millis(2));
            }
        })
    }

    #[test]
    fn record_stop_save_reload_and_play() {
        let rate = 44_100;
        let buf = SharedPcmBuffer::new();
        let rec = VoiceRecording::start_with_buffer(buf.clone(), rate, 1, DEFAULT_MAX_RECORDING_MS, None).unwrap();
        feed(buf, rate, 2).join().unwrap();
        thread::sleep(Duration::from_millis(100));
        assert!(rec.elapsed_ms() > 1_000, "timer should advance: {}", rec.elapsed_ms());
        assert!(!rec.limit_reached());
        let msg = rec.finish().unwrap();
        assert!((1_800..=2_300).contains(&msg.duration_ms()), "{} ms", msg.duration_ms());

        // saved file is exactly what the core's SendAttachment will validate and send
        let dir = std::env::temp_dir().join(format!("siar-voice-session-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = save_voice_file(&msg, &dir.join("note.svm")).unwrap();
        assert!(!dir.join("note.svm.part").exists());
        assert_eq!(VoiceMessage::from_bytes(&std::fs::read(&path).unwrap()).unwrap(), msg);
        assert!(save_voice_file(&msg, Path::new("relative.svm")).is_err());
        std::fs::remove_dir_all(dir).ok();

        // play it through a fake speaker that pulls like a device would
        let queue = PlaybackQueue::new();
        let play = VoicePlayback::start_with_queue(&msg, queue.clone(), 48_000, 2, None).unwrap();
        assert_eq!(play.duration_ms(), msg.duration_ms());
        let mut heard = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !play.is_finished() && Instant::now() < deadline {
            let mut out = vec![0i16; 960]; // 10 ms stereo at 48 kHz
            queue.fill_or_silence(&mut out);
            heard.extend(out);
            thread::sleep(Duration::from_millis(2));
        }
        assert!(play.is_finished(), "playback did not finish");
        let rms = (heard.iter().map(|s| f64::from(*s).powi(2)).sum::<f64>() / heard.len() as f64).sqrt();
        assert!(rms > 300.0, "speaker got near-silence (rms {rms})");
        assert!(play.position_ms() > 1_500, "position {}", play.position_ms());
        assert!(play.position_ms() <= play.duration_ms());
    }

    #[test]
    fn recording_stops_accepting_audio_at_the_limit_and_still_finishes() {
        let rate = 48_000;
        let buf = SharedPcmBuffer::new();
        let rec = VoiceRecording::start_with_buffer(buf.clone(), rate, 1, 500, None).unwrap();
        feed(buf, rate, 3).join().unwrap();
        thread::sleep(Duration::from_millis(100));
        assert!(rec.limit_reached());
        let msg = rec.finish().unwrap();
        assert!(msg.duration_ms() < 1_000, "{} ms: audio past the cap must be discarded", msg.duration_ms());
    }

    #[test]
    fn cancel_and_drop_join_the_worker_quickly() {
        let buf = SharedPcmBuffer::new();
        let t0 = Instant::now();
        VoiceRecording::start_with_buffer(buf.clone(), 48_000, 1, DEFAULT_MAX_RECORDING_MS, None).unwrap().cancel();
        drop(VoiceRecording::start_with_buffer(buf, 48_000, 1, DEFAULT_MAX_RECORDING_MS, None).unwrap());
        let msg = VoiceMessage {
            sample_rate: 48_000,
            pre_skip: 0,
            samples: 960 * 3,
            waveform: vec![1],
            packets: vec![vec![1, 2, 3]; 3],
        };
        // Audio is queued but no device ever pulls it: dropping must still stop and join the
        // worker promptly instead of waiting for a tail that will never drain.
        let p = VoicePlayback::start_with_queue(&msg, PlaybackQueue::new(), 48_000, 1, None).unwrap();
        thread::sleep(Duration::from_millis(100));
        let t1 = Instant::now();
        drop(p);
        assert!(t1.elapsed() < Duration::from_secs(2), "drop took {:?}", t1.elapsed());
        assert!(t0.elapsed() < Duration::from_secs(5));
    }
}
