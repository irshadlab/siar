//! Voice playback and recording state on the wire. Audio stays with the daemon.

use serde::{Deserialize, Serialize};
use siar_domain::{ConversationId, MessageId};
use siar_ui_state::{VoicePlayback, VoiceRecording, VoiceState};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VoiceDto {
    pub playback: Option<(MessageId, bool, u64, Vec<u8>)>,
    pub recording: Option<(ConversationId, u64)>,
}

impl From<&VoiceState> for VoiceDto {
    fn from(s: &VoiceState) -> Self {
        Self {
            playback: s.playback.as_ref().map(|p| {
                (
                    p.message_id,
                    p.playing,
                    p.duration_millis,
                    p.waveform.clone(),
                )
            }),
            recording: s
                .recording
                .as_ref()
                .map(|r| (r.conversation, r.elapsed_millis)),
        }
    }
}

impl From<&VoiceDto> for VoiceState {
    fn from(d: &VoiceDto) -> Self {
        Self {
            playback: d.playback.as_ref().map(
                |(message_id, playing, duration_millis, waveform)| VoicePlayback {
                    message_id: *message_id,
                    playing: *playing,
                    duration_millis: *duration_millis,
                    waveform: waveform.clone(),
                },
            ),
            recording: d
                .recording
                .map(|(conversation, elapsed_millis)| VoiceRecording {
                    conversation,
                    elapsed_millis,
                }),
        }
    }
}
