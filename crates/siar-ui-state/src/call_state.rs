//! What a calls screen renders. Plain data: the core owns every decision.

use siar_domain::AccountId;

/// Opaque call identifier, echoed back in call commands.
pub type CallKey = [u8; 16];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallPhase {
    Ringing,
    Calling,
    Connecting,
    Active,
    Reconnecting,
    OnHold,
    Ending,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallSummary {
    pub call: CallKey,
    pub peer: AccountId,
    pub peer_name: String,
    pub phase: CallPhase,
    pub incoming: bool,
    pub muted: bool,
    pub remote_muted: bool,
    /// Placed as a video call: say so before it is answered.
    pub video_call: bool,
    pub camera_on: bool,
    pub remote_camera_on: bool,
    /// Unix milliseconds at which media connected; drives the duration label.
    pub connected_at_millis: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallLogEntry {
    pub call: CallKey,
    pub peer: AccountId,
    pub peer_name: String,
    pub incoming: bool,
    /// Media never connected on an incoming call.
    pub missed: bool,
    pub ended_at_millis: u64,
    pub duration_millis: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CallsState {
    /// False when this build or this machine can’t place calls: hide the buttons.
    pub available: bool,
    /// Calls in progress or ringing.
    pub live: Vec<CallSummary>,
    /// Newest first, bounded by the core.
    pub recent: Vec<CallLogEntry>,
    /// Where the latest remote frame is; read with `video_frames::read`.
    pub remote_frames_path: Option<String>,
    /// Your own camera’s latest frame, while it is on.
    pub local_frames_path: Option<String>,
    /// Direct chats whose peer is a saved contact, and who to ring for each.
    pub callable: Vec<(siar_domain::ConversationId, AccountId)>,
}
