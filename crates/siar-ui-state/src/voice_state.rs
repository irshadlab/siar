//! Voice message playback and recording, as a conversation view shows them.

use siar_domain::{ConversationId, MessageId};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoicePlayback {
    pub message_id: MessageId,
    /// False while the message is still being fetched.
    pub playing: bool,
    pub duration_millis: u64,
    /// One bar per entry, 0..=255. Empty until fetched.
    pub waveform: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceRecording {
    pub conversation: ConversationId,
    pub elapsed_millis: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VoiceState {
    pub playback: Option<VoicePlayback>,
    pub recording: Option<VoiceRecording>,
}
