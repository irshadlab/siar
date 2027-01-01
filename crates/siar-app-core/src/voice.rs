//! Voice message record and playback. Device streams are not `Send`, so each
//! operation runs on its own OS thread and is cancelled with a flag.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use siar_media_audio::dsp::MonoResampler;
use siar_media_audio::voice_message::{
    message_front_end, VoiceMessageRecorder, DEFAULT_BITRATE_BPS, DEFAULT_WAVEFORM, MAX_PACKETS,
};
use siar_media_audio::{AudioCapture, AudioPlayback};

const DECODED_RATE: u32 = 48_000;

/// The audio hardware, replaceable for tests. Both calls block.
pub trait VoiceIo: Send + Sync {
    /// Play 48 kHz mono PCM until it ends or `stop` is set.
    fn play(&self, pcm: Vec<i16>, stop: &AtomicBool) -> Result<(), String>;
    /// Record until `stop`, reporting elapsed time. Returns an `SVM1` container.
    fn record(&self, stop: &AtomicBool, elapsed: &dyn Fn(u64)) -> Result<Vec<u8>, String>;
}

pub struct DesktopVoice;

impl VoiceIo for DesktopVoice {
    fn play(&self, pcm: Vec<i16>, stop: &AtomicBool) -> Result<(), String> {
        let (out, queue) = AudioPlayback::start_at_device_rate().map_err(|e| e.to_string())?;
        let channels = usize::from(out.channels.max(1));
        let mono: Vec<f32> = pcm.iter().map(|&s| f32::from(s)).collect();
        let mono = if out.sample_rate == DECODED_RATE {
            mono
        } else {
            let mut r =
                MonoResampler::new(DECODED_RATE, out.sample_rate).map_err(|e| e.to_string())?;
            let mut resampled = Vec::new();
            let mut input = mono;
            // Silence on the end flushes what the filter still holds.
            input.resize(input.len() + DECODED_RATE as usize / 10, 0.0);
            r.process(&input, &mut resampled)
                .map_err(|e| e.to_string())?;
            resampled
        };
        let device: Vec<i16> = mono
            .iter()
            .flat_map(|&s| std::iter::repeat_n(s.clamp(-32768.0, 32767.0) as i16, channels))
            .collect();
        let half_second = out.sample_rate as usize * channels / 2;
        let mut chunks = device.chunks(half_second.max(1));
        let mut next = chunks.next();
        while !stop.load(Ordering::Relaxed) && (next.is_some() || queue.buffered_samples() > 0) {
            if queue.buffered_samples() < half_second {
                if let Some(c) = next {
                    queue.push(c);
                    next = chunks.next();
                }
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        Ok(())
    }

    fn record(&self, stop: &AtomicBool, elapsed: &dyn Fn(u64)) -> Result<Vec<u8>, String> {
        let (input, buffer) = AudioCapture::start_any_rate().map_err(|e| e.to_string())?;
        let mut recorder = VoiceMessageRecorder::new(
            input.sample_rate,
            input.channels,
            message_front_end(),
            DEFAULT_BITRATE_BPS,
        )
        .map_err(|e| e.to_string())?;
        let frame = input.sample_rate as usize / 100 * usize::from(input.channels.max(1));
        // Leave room for the tail `finish` appends.
        let limit = u64::from(MAX_PACKETS) * 20 - 1_000;
        while !stop.load(Ordering::Relaxed) && recorder.duration_ms() < limit {
            while let Some(pcm) = buffer.pull_frame(frame) {
                recorder.push(&pcm).map_err(|e| e.to_string())?;
                if recorder.duration_ms() >= limit {
                    break;
                }
            }
            elapsed(recorder.duration_ms());
            std::thread::sleep(Duration::from_millis(50));
        }
        let message = recorder
            .finish(DEFAULT_WAVEFORM)
            .map_err(|e| e.to_string())?;
        Ok(message.to_bytes())
    }
}

/// At most one playback and one recording at a time.
#[derive(Default)]
pub(crate) struct VoiceSlots {
    play: Mutex<Option<Arc<AtomicBool>>>,
    /// Stop flag plus "send it" flag.
    record: Mutex<Option<(Arc<AtomicBool>, Arc<AtomicBool>)>>,
}

impl VoiceSlots {
    /// Stop any playback and hand out the flag for the next one.
    pub(crate) fn begin_playback(&self) -> Arc<AtomicBool> {
        let flag = Arc::new(AtomicBool::new(false));
        let old = self
            .play
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .replace(flag.clone());
        if let Some(old) = old {
            old.store(true, Ordering::Relaxed);
        }
        flag
    }

    pub(crate) fn stop_playback(&self) {
        if let Some(f) = self
            .play
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        {
            f.store(true, Ordering::Relaxed);
        }
    }

    /// `None` if a recording is already running.
    pub(crate) fn begin_recording(&self) -> Option<(Arc<AtomicBool>, Arc<AtomicBool>)> {
        let mut slot = self.record.lock().unwrap_or_else(PoisonError::into_inner);
        if slot.is_some() {
            return None;
        }
        let flags = (
            Arc::new(AtomicBool::new(false)),
            Arc::new(AtomicBool::new(false)),
        );
        *slot = Some(flags.clone());
        Some(flags)
    }

    pub(crate) fn finish_recording(&self, send: bool) {
        let slot = self.record.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((stop, keep)) = slot.as_ref() {
            keep.store(send, Ordering::Relaxed);
            stop.store(true, Ordering::Release);
        }
    }

    /// Called by the recording task once the microphone is released.
    pub(crate) fn recording_ended(&self) {
        *self.record.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }

    pub(crate) fn stop_all(&self) {
        self.stop_playback();
        self.finish_recording(false);
    }
}
