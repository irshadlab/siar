//! Public vocabulary of the call controller (§9, §43, §60, §66, §89, §266–268).

use serde::{Deserialize, Serialize};
use siar_call_protocol::*;
use siar_domain::{AccountId, DeviceId};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CallState {
    Idle,
    Creating,
    RingingOutgoing,
    RingingIncoming,
    Negotiating,
    Connecting,
    Active,
    Reconnecting,
    Held,
    Ending,
    Ended,
    Failed,
}

impl CallState {
    pub fn is_terminal(self) -> bool {
        matches!(self, CallState::Ended | CallState::Failed)
    }
    /// A call that has been answered (media exists or is being set up).
    pub fn is_established(self) -> bool {
        matches!(self, CallState::Negotiating | CallState::Connecting | CallState::Active | CallState::Reconnecting | CallState::Held)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum HoldState {
    Active,
    LocalHold,
    RemoteHold,
    BothHold,
}

impl HoldState {
    pub fn with_local(self, on: bool) -> Self {
        match (self, on) {
            (HoldState::Active | HoldState::LocalHold, true) => HoldState::LocalHold,
            (HoldState::RemoteHold | HoldState::BothHold, true) => HoldState::BothHold,
            (HoldState::Active | HoldState::LocalHold, false) => HoldState::Active,
            (HoldState::RemoteHold | HoldState::BothHold, false) => HoldState::RemoteHold,
        }
    }
    pub fn with_remote(self, on: bool) -> Self {
        match (self, on) {
            (HoldState::Active | HoldState::RemoteHold, true) => HoldState::RemoteHold,
            (HoldState::LocalHold | HoldState::BothHold, true) => HoldState::BothHold,
            (HoldState::Active | HoldState::RemoteHold, false) => HoldState::Active,
            (HoldState::LocalHold | HoldState::BothHold, false) => HoldState::LocalHold,
        }
    }
    pub fn is_held(self) -> bool {
        self != HoldState::Active
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReconnectState {
    None,
    Detecting,
    SearchingPath,
    Reauthenticating,
    ResumingMedia,
    Failed,
}

/// §89, plus three values this implementation needs and the spec's list lacks: `Merged` (a glare
/// loser folded into the winning call: never shown as a failure), `AnsweredElsewhere` (another
/// device of this account took the call: not a missed call) and `Abnormal` (found in the journal
/// after a crash).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CallEndReason {
    LocalHangup,
    RemoteHangup,
    Declined,
    Busy,
    Timeout,
    NetworkLost,
    SecurityError,
    MediaFailure,
    ResourceLimit,
    AppShutdown,
    Merged,
    AnsweredElsewhere,
    Abnormal,
}

impl CallEndReason {
    /// Deterministic precedence when several causes arrive for one call (§269); lower wins.
    ///
    /// Local hangup first, so "network dropped while I was pressing hang up" reads as a hangup.
    /// Then security (the user must learn an identity changed), then the peer's explicit
    /// intent, then setup refusals, then resource/media problems, and last the *inferred*
    /// causes (timeout, lost network), which are the weakest evidence.
    pub fn precedence(self) -> u8 {
        match self {
            CallEndReason::LocalHangup => 0,
            CallEndReason::SecurityError => 1,
            CallEndReason::RemoteHangup => 2,
            CallEndReason::Declined => 3,
            CallEndReason::Busy => 4,
            CallEndReason::Merged => 5,
            CallEndReason::AnsweredElsewhere => 6,
            CallEndReason::MediaFailure => 7,
            CallEndReason::ResourceLimit => 8,
            CallEndReason::Timeout => 9,
            CallEndReason::NetworkLost => 10,
            CallEndReason::AppShutdown => 11,
            CallEndReason::Abnormal => 12,
        }
    }
    pub fn beats(self, other: CallEndReason) -> bool {
        self.precedence() < other.precedence()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
pub enum CallError {
    #[error("the other person is offline")]
    PeerOffline,
    #[error("busy")]
    Busy,
    #[error("no media both sides support")]
    UnsupportedMedia,
    #[error("security check failed")]
    SecurityFailure,
    #[error("permission denied")]
    PermissionDenied,
    #[error("a required resource is unavailable")]
    ResourceUnavailable,
    #[error("transport failure")]
    TransportFailure,
    #[error("media failure")]
    MediaFailure,
    #[error("timed out")]
    Timeout,
    #[error("not valid in the current call state")]
    InvalidState,
}

pub type CallFailure = CallError;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CallEvent {
    Offered,
    Ringing,
    Accepted,
    Connected,
    Reconnecting,
    MediaChanged,
    Held,
    Resumed,
    Ended(CallEndReason),
    Failed(CallFailure),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AudioRoute {
    Earpiece,
    Speaker,
    Bluetooth,
    Wired,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CallCommand {
    Accept,
    Reject(CallRejectReason),
    Cancel,
    Hangup,
    SetMuted(bool),
    SetVideo(bool),
    SetHold(bool),
    StartScreenShare,
    StopScreenShare,
    ChangeAudioRoute(AudioRoute),
}

/// What to do with the current call when accepting a second one (§23).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitingAction {
    HoldCurrent,
    EndCurrent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Permission {
    Microphone,
    Camera,
    ScreenCapture,
}

/// What the media layer tells the controller (§157–177).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaEvent {
    /// Codecs and audio route are initialised on this side (§165).
    LocalReady,
    PermissionDenied(Permission),
    VideoCodecFailed(WireVideoCodec),
    AudioCodecFailed,
    SurfaceLost,
    SurfaceRestored,
    AudioRouteChanged(AudioRoute),
    ResourceExhausted,
    /// A decoded or received packet: liveness evidence only (silence/DTX is *not* its absence).
    PacketReceived,
    /// Decoder lost sync: ask for a keyframe (rate-limited, §207).
    DecoderNeedsKeyframe,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransportEvent {
    /// First usable path for this call.
    Connected,
    PathLost,
    PathRestored,
    /// Direct/relay/multipath switch that did not interrupt the call (§55–56).
    PathChanged,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecurityEvent {
    Revalidated,
    RevalidationFailed,
    DeviceRevoked(DeviceId),
    IdentityMismatch,
    RekeyFailed,
}

/// Cleanup steps, always emitted in this order (§91).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum TeardownStep {
    MarkEnding,
    StopNewMedia,
    StopCaptureDevices,
    StopCodecs,
    ReleaseSurfacesAndRoutes,
    CloseMediaStreams,
    /// `Effect::History` is emitted between this and `ReleaseTransport`.
    PersistHistory,
    ReleaseTransport,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MediaAction {
    StartAudio(NegotiatedAudio),
    StartVideo(NegotiatedVideo),
    SwitchVideoCodec(NegotiatedVideo),
    StopVideo,
    PauseVideo,
    ResumeVideo,
    SetMicMuted(bool),
    HoldMedia,
    ResumeMedia,
    RequestKeyframe,
    ResetJitter,
    NewSession(CallSessionId),
    SetAudioRoute(AudioRoute),
    StartScreenShare(NegotiatedVideo),
    StopScreenShare,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SecurityAction {
    /// Derive per-stream keys from the call transcript once the accept is verified.
    DeriveKeys { session: CallSessionId },
    Revalidate,
    Rekey { epoch: u64 },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallHistoryEntry {
    pub call_id: CallId,
    pub peer: AccountId,
    pub direction: CallDirection,
    pub kind: CallKind,
    pub started_at: Timestamp,
    pub connected_at: Option<Timestamp>,
    pub ended_at: Timestamp,
    pub end_reason: CallEndReason,
}

impl CallHistoryEntry {
    /// Counts from media connected, not from ringing (§96).
    pub fn duration_ms(&self) -> u64 {
        self.connected_at.map_or(0, |c| self.ended_at.0.saturating_sub(c.0))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissedCallEvent {
    pub call_id: CallId,
    pub caller: AccountId,
    pub kind: CallKind,
    pub timestamp: Timestamp,
}

/// Durable *intent* (§98): enough to say "a call was in progress" after a crash, never enough
/// to resurrect media.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JournalEntry {
    pub call_id: CallId,
    pub peer: AccountId,
    pub direction: CallDirection,
    pub kind: CallKind,
    pub started_at: Timestamp,
    pub connected_at: Option<Timestamp>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    /// Hand to the signalling transport (end-to-end encrypted, Part 28).
    Send(CallFrame),
    Event(CallId, CallEvent),
    /// Show an incoming call. `silent`: unknown caller under a restricted policy: list it, but do
    /// not ring or wake the device (§138). `waiting`: another call is in progress (§23).
    RingIncoming { call: CallId, from: AccountId, kind: CallKind, silent: bool, waiting: bool },
    StopRinging(CallId),
    Media(CallId, MediaAction),
    Security(CallId, SecurityAction),
    Teardown(CallId, TeardownStep),
    History(CallHistoryEntry),
    Missed(MissedCallEvent),
    JournalUpsert(JournalEntry),
    JournalRemove(CallId),
}

/// Read-only view for the UI (§127–128): the UI renders this and sends commands; it never owns
/// media state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallView {
    pub call_id: CallId,
    pub state: CallState,
    pub direction: CallDirection,
    pub kind: CallKind,
    pub peer: AccountId,
    /// The device actually carrying the call (after an accept); `None` while still ringing out.
    pub peer_device: Option<DeviceId>,
    pub hold: HoldState,
    pub muted: bool,
    pub remote_muted: bool,
    pub video_enabled: bool,
    pub remote_video_enabled: bool,
    pub screen_sharing: bool,
    pub reconnect: ReconnectState,
    pub media: NegotiatedMedia,
    pub connected_at: Option<Timestamp>,
}

#[cfg(test)]
mod finite_proofs {
    //! Finite domains are checked exhaustively: for these types that is a complete proof.
    use super::*;

    const ALL_END: [CallEndReason; 13] = [
        CallEndReason::LocalHangup, CallEndReason::RemoteHangup, CallEndReason::Declined, CallEndReason::Busy,
        CallEndReason::Timeout, CallEndReason::NetworkLost, CallEndReason::SecurityError, CallEndReason::MediaFailure,
        CallEndReason::ResourceLimit, CallEndReason::AppShutdown, CallEndReason::Merged, CallEndReason::AnsweredElsewhere,
        CallEndReason::Abnormal,
    ];
    const ALL_HOLD: [HoldState; 4] = [HoldState::Active, HoldState::LocalHold, HoldState::RemoteHold, HoldState::BothHold];

    #[test]
    fn end_reason_precedence_is_a_strict_total_order() {
        for a in ALL_END {
            for b in ALL_END {
                if a == b {
                    assert!(!a.beats(b), "irreflexive");
                } else {
                    assert!(a.beats(b) ^ b.beats(a), "{a:?} vs {b:?}: exactly one must win (deterministic, §269)");
                }
                for c in ALL_END {
                    if a.beats(b) && b.beats(c) {
                        assert!(a.beats(c), "transitive: {a:?} > {b:?} > {c:?}");
                    }
                }
            }
        }
        assert!(CallEndReason::LocalHangup.beats(CallEndReason::NetworkLost), "the user's intent beats an inferred network loss");
    }

    #[test]
    fn hold_state_is_the_product_of_two_independent_flags() {
        for h in ALL_HOLD {
            let (local, remote) = (matches!(h, HoldState::LocalHold | HoldState::BothHold), matches!(h, HoldState::RemoteHold | HoldState::BothHold));
            assert_eq!(h.is_held(), local || remote);
            for on in [false, true] {
                let l = h.with_local(on);
                assert_eq!((matches!(l, HoldState::LocalHold | HoldState::BothHold), matches!(l, HoldState::RemoteHold | HoldState::BothHold)), (on, remote), "with_local leaves the remote flag alone");
                let r = h.with_remote(on);
                assert_eq!((matches!(r, HoldState::LocalHold | HoldState::BothHold), matches!(r, HoldState::RemoteHold | HoldState::BothHold)), (local, on));
                assert_eq!(l.with_local(on), l, "idempotent");
                for on2 in [false, true] {
                    assert_eq!(h.with_local(on).with_remote(on2), h.with_remote(on2).with_local(on), "the two flags commute");
                }
            }
        }
    }
}

#[cfg(kani)]
mod proofs {
    use super::*;

    fn any_hold() -> HoldState {
        match kani::any::<u8>() % 4 {
            0 => HoldState::Active,
            1 => HoldState::LocalHold,
            2 => HoldState::RemoteHold,
            _ => HoldState::BothHold,
        }
    }

    #[kani::proof]
    fn hold_flags_commute_and_are_idempotent() {
        let (h, a, b): (HoldState, bool, bool) = (any_hold(), kani::any(), kani::any());
        assert!(h.with_local(a).with_remote(b) == h.with_remote(b).with_local(a));
        assert!(h.with_local(a).with_local(a) == h.with_local(a));
        assert!(h.with_local(false).with_remote(false) == HoldState::Active);
    }
}
