use siar_call_core::AudioRoute;
use siar_media_core::{DecodedVideoFrame, RawVideoFrame};

/// Everything the runtime needs from the machine's audio and video hardware. Implementations own
/// their own threads; these calls are quick and non-blocking.
pub trait MediaDevices: Send + 'static {
    /// Open microphone and speaker (idempotent).
    fn start_audio(&mut self);
    /// The next conditioned capture frame (20 ms, mono, 48 kHz, 960 samples), if one is ready.
    fn pull_audio(&mut self) -> Option<Vec<i16>>;
    /// Far-end audio for the speaker.
    fn push_audio(&mut self, pcm: &[i16]);
    fn set_muted(&mut self, muted: bool);
    fn set_route(&mut self, route: AudioRoute);

    /// Open the camera at (about) this size and rate. Frames come back from [`Self::pull_video`].
    fn start_camera(&mut self, width: u32, height: u32, fps: u16);
    fn stop_camera(&mut self);
    fn pull_video(&mut self) -> Option<RawVideoFrame>;
    fn render(&mut self, frame: DecodedVideoFrame);

    /// Release everything (the last call ended).
    fn close(&mut self);
}
