//! Call state on the wire. Audio never crosses this boundary: the process that
//! owns the core owns the devices.

use serde::{Deserialize, Serialize};
use siar_domain::AccountId;
use siar_ui_state::{CallLogEntry, CallPhase, CallSummary, CallsState};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PhaseDto {
    Ringing,
    Calling,
    Connecting,
    Active,
    Reconnecting,
    OnHold,
    Ending,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveDto {
    pub call: [u8; 16],
    pub peer: AccountId,
    pub peer_name: String,
    pub phase: PhaseDto,
    pub incoming: bool,
    pub muted: bool,
    pub remote_muted: bool,
    pub video_call: bool,
    pub camera_on: bool,
    pub remote_camera_on: bool,
    pub connected_at_millis: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogDto {
    pub call: [u8; 16],
    pub peer: AccountId,
    pub peer_name: String,
    pub incoming: bool,
    pub missed: bool,
    pub ended_at_millis: u64,
    pub duration_millis: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallsDto {
    pub available: bool,
    pub live: Vec<LiveDto>,
    pub recent: Vec<LogDto>,
    pub remote_frames_path: Option<String>,
    pub local_frames_path: Option<String>,
    pub callable: Vec<(siar_domain::ConversationId, AccountId)>,
}

macro_rules! phases {
    ($($v:ident),*) => {
        impl From<CallPhase> for PhaseDto {
            fn from(p: CallPhase) -> Self {
                match p { $(CallPhase::$v => Self::$v),* }
            }
        }
        impl From<PhaseDto> for CallPhase {
            fn from(p: PhaseDto) -> Self {
                match p { $(PhaseDto::$v => Self::$v),* }
            }
        }
    };
}
phases!(
    Ringing,
    Calling,
    Connecting,
    Active,
    Reconnecting,
    OnHold,
    Ending
);

impl From<&CallsState> for CallsDto {
    fn from(s: &CallsState) -> Self {
        Self {
            available: s.available,
            remote_frames_path: s.remote_frames_path.clone(),
            local_frames_path: s.local_frames_path.clone(),
            callable: s.callable.clone(),
            live: s
                .live
                .iter()
                .map(|c| LiveDto {
                    call: c.call,
                    peer: c.peer,
                    peer_name: c.peer_name.clone(),
                    phase: c.phase.into(),
                    incoming: c.incoming,
                    muted: c.muted,
                    remote_muted: c.remote_muted,
                    video_call: c.video_call,
                    camera_on: c.camera_on,
                    remote_camera_on: c.remote_camera_on,
                    connected_at_millis: c.connected_at_millis,
                })
                .collect(),
            recent: s
                .recent
                .iter()
                .map(|c| LogDto {
                    call: c.call,
                    peer: c.peer,
                    peer_name: c.peer_name.clone(),
                    incoming: c.incoming,
                    missed: c.missed,
                    ended_at_millis: c.ended_at_millis,
                    duration_millis: c.duration_millis,
                })
                .collect(),
        }
    }
}

impl From<&CallsDto> for CallsState {
    fn from(s: &CallsDto) -> Self {
        Self {
            available: s.available,
            remote_frames_path: s.remote_frames_path.clone(),
            local_frames_path: s.local_frames_path.clone(),
            callable: s.callable.clone(),
            live: s
                .live
                .iter()
                .map(|c| CallSummary {
                    call: c.call,
                    peer: c.peer,
                    peer_name: c.peer_name.clone(),
                    phase: c.phase.into(),
                    incoming: c.incoming,
                    muted: c.muted,
                    remote_muted: c.remote_muted,
                    video_call: c.video_call,
                    camera_on: c.camera_on,
                    remote_camera_on: c.remote_camera_on,
                    connected_at_millis: c.connected_at_millis,
                })
                .collect(),
            recent: s
                .recent
                .iter()
                .map(|c| CallLogEntry {
                    call: c.call,
                    peer: c.peer,
                    peer_name: c.peer_name.clone(),
                    incoming: c.incoming,
                    missed: c.missed,
                    ended_at_millis: c.ended_at_millis,
                    duration_millis: c.duration_millis,
                })
                .collect(),
        }
    }
}
