//! Bridge between the operating system's call UI and the call runtime.
//!
//! The OS owns three things a messenger cannot ignore: the *incoming call screen* (and lock-screen
//! answer), the *audio session* (you may not touch the microphone until it is granted), and the
//! *process lifetime* (a VoIP push that does not immediately produce a reported call gets the app
//! killed, and repeated violations stop pushes being delivered at all). This crate is the
//! pure logic that keeps the OS's idea of a call and ours in step. Native shells (Swift
//! `CallProvider`/PushKit, Kotlin `ConnectionService`) only forward events in and execute
//! [`OsCommand`]s out; everything with a rule in it is here, where it is tested.
//!
//! Rules encoded and tested:
//! 1. **Push ⇒ report, now.** A push produces an OS-visible incoming call *in the same step*,
//!    before we know anything about the offer. If no real offer arrives in time (or it is not
//!    ring-worthy: expired, silent, blocked) the placeholder is ended, never left dangling.
//! 2. **Answer before offer.** A lock-screen answer on a placeholder is remembered and applied the
//!    moment the offer arrives.
//! 3. **Audio only when granted**: the call runtime is told when it may open devices.
//! 4. **No echo**: a hold/mute/end that came from the OS is not reported back to it.
//! 5. **Idempotent and total**: unknown ids, duplicate events and any ordering are harmless.

pub mod ffi;

use siar_call_coordinator::UiEvent;
use siar_call_core::{AudioRoute, CallCommand, CallEndReason, CallEvent, MediaEvent, Permission};
use siar_call_protocol::{CallId, CallKind};
use siar_domain::AccountId;

/// Identifier the OS uses for a call (CallKit UUID, Android connection tag).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct OsCallId(pub [u8; 16]);

/// How long a push-created placeholder waits for the real offer before it is ended.
pub const PLACEHOLDER_TIMEOUT_MS: u64 = 15_000;
/// How long a handled push token is remembered: a retry of the same push inside this window is
/// reported (the OS requires it) and ended at once, never rung.
pub const TOKEN_MEMORY_MS: u64 = 120_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OsEvent {
    /// A VoIP push (PushKit / high-priority FCM) arrived. `token` identifies the call so a retried
    /// push does not create a second incoming call.
    PushReceived { os: OsCallId, token: u64 },
    UserAnswered(OsCallId),
    UserEnded(OsCallId),
    SetHeld(OsCallId, bool),
    SetMuted(OsCallId, bool),
    /// The OS granted (true) or took away (false) the audio session / audio focus.
    AudioSession(bool),
    RouteChanged(AudioRoute),
    PermissionResult { microphone: bool, camera: bool },
    /// The user started a call from the system UI (contacts, recents, Siri/intent).
    StartCallRequested { os: OsCallId, peer: AccountId, kind: CallKind },
    /// CallKit `providerDidReset`: the system tore everything down.
    ProviderReset,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OsEndReason {
    Failed,
    RemoteEnded,
    Unanswered,
    AnsweredElsewhere,
    DeclinedElsewhere,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OsCommand {
    ReportIncoming { os: OsCallId, silent_placeholder: bool, kind: Option<CallKind> },
    /// The placeholder now has a real call behind it (kind/caller known).
    UpdateIncoming { os: OsCallId, kind: CallKind, from: AccountId },
    ReportOutgoingStarted(OsCallId),
    ReportConnected(OsCallId),
    ReportEnded(OsCallId, OsEndReason),
    ReportHeld(OsCallId, bool),
    ReportMuted(OsCallId, bool),
    RequestPermissions { microphone: bool, camera: bool },
    PostMissedCall(AccountId),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallAction {
    StartCall { peer: AccountId, kind: CallKind, os: OsCallId },
    Command(CallId, CallCommand),
    MediaEvent(CallId, MediaEvent),
    /// May the runtime open microphone and speaker? (`false` until the OS says so.)
    AudioAllowed(bool),
    SetRoute(CallId, AudioRoute),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// Reported to the OS on a push; waiting for the real offer.
    Placeholder { since: u64 },
    Ringing,
    Active,
}

struct Link {
    os: OsCallId,
    call: Option<CallId>,
    phase: Phase,
    /// User answered on the OS UI before the offer arrived.
    answer_pending: bool,
    /// We already told the call layer to accept (do not repeat).
    accepted: bool,
    /// The OS initiated the end/hold we are about to see echoed back.
    os_ended: bool,
    outgoing: bool,
    held: bool,
}

#[derive(Default)]
pub struct Bridge {
    links: Vec<Link>,
    /// Push tokens already handled (live or finished), with their expiry.
    handled: Vec<(u64, u64)>,
    audio_granted: bool,
    mic_granted: Option<bool>,
    os_out: Vec<OsCommand>,
    call_out: Vec<CallAction>,
}

impl Bridge {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn take_os(&mut self) -> Vec<OsCommand> {
        std::mem::take(&mut self.os_out)
    }
    /// The next OS command, oldest first (for callers that hand them over one at a time).
    pub fn next_os(&mut self) -> Option<OsCommand> {
        if self.os_out.is_empty() {
            None
        } else {
            Some(self.os_out.remove(0))
        }
    }
    pub fn take_calls(&mut self) -> Vec<CallAction> {
        std::mem::take(&mut self.call_out)
    }

    /// Calls the OS currently knows about (placeholders included).
    pub fn os_calls(&self) -> usize {
        self.links.len()
    }

    fn by_os(&mut self, os: OsCallId) -> Option<&mut Link> {
        self.links.iter_mut().find(|l| l.os == os)
    }

    fn by_call(&mut self, call: CallId) -> Option<&mut Link> {
        self.links.iter_mut().find(|l| l.call == Some(call))
    }

    pub fn on_os(&mut self, now: u64, ev: OsEvent) {
        match ev {
            OsEvent::PushReceived { os, token } => {
                if self.by_os(os).is_some() {
                    return; // the shell reused an OS id: nothing new to report
                }
                // Rule 1: *every* push is reported to the OS, immediately, before anything else is
                // known. A retry of a push we already handled (still ringing, or just finished or
                // declined) is reported and ended on the spot: the OS is satisfied, the user is
                // not rung a second time for the same call.
                self.os_out.push(OsCommand::ReportIncoming { os, silent_placeholder: false, kind: None });
                if self.handled.iter().any(|(t, until)| *t == token && *until > now) {
                    self.os_out.push(OsCommand::ReportEnded(os, OsEndReason::Unanswered));
                    return;
                }
                self.handled.push((token, now + TOKEN_MEMORY_MS));
                self.links.push(Link { os, call: None, phase: Phase::Placeholder { since: now }, answer_pending: false, accepted: false, os_ended: false, outgoing: false, held: false });
            }
            OsEvent::UserAnswered(os) => {
                if self.mic_granted == Some(false) {
                    self.os_out.push(OsCommand::RequestPermissions { microphone: true, camera: false });
                }
                let Some(l) = self.by_os(os) else { return };
                match l.call {
                    Some(call) if !l.accepted => {
                        l.accepted = true;
                        self.call_out.push(CallAction::Command(call, CallCommand::Accept));
                    }
                    Some(_) => {}
                    None => l.answer_pending = true, // Rule 2: remembered until the offer arrives
                }
            }
            OsEvent::UserEnded(os) => {
                let Some(l) = self.by_os(os) else { return };
                l.os_ended = true;
                match (l.call, l.phase) {
                    (Some(call), Phase::Ringing) if !l.outgoing => self.call_out.push(CallAction::Command(call, CallCommand::Reject(siar_call_protocol::CallRejectReason::UserDeclined))),
                    (Some(call), _) => self.call_out.push(CallAction::Command(call, CallCommand::Hangup)),
                    (None, _) => {
                        // a placeholder the user dismissed: no call exists to end, just forget it
                        self.links.retain(|x| x.os != os);
                    }
                }
            }
            OsEvent::SetHeld(os, on) => {
                if let Some(l) = self.by_os(os) {
                    l.held = on;
                    if let Some(c) = l.call {
                        self.call_out.push(CallAction::Command(c, CallCommand::SetHold(on)));
                    }
                }
            }
            OsEvent::SetMuted(os, on) => {
                if let Some(c) = self.by_os(os).and_then(|l| l.call) {
                    self.call_out.push(CallAction::Command(c, CallCommand::SetMuted(on)));
                }
            }
            OsEvent::AudioSession(granted) => {
                self.audio_granted = granted;
                self.call_out.push(CallAction::AudioAllowed(granted)); // Rule 3
            }
            OsEvent::RouteChanged(r) => {
                if let Some(c) = self.links.iter().find_map(|l| l.call) {
                    self.call_out.push(CallAction::SetRoute(c, r));
                }
            }
            OsEvent::PermissionResult { microphone, camera } => {
                self.mic_granted = Some(microphone);
                for c in self.links.iter().filter_map(|l| l.call).collect::<Vec<_>>() {
                    if !microphone {
                        self.call_out.push(CallAction::MediaEvent(c, MediaEvent::PermissionDenied(Permission::Microphone)));
                    }
                    if !camera {
                        self.call_out.push(CallAction::MediaEvent(c, MediaEvent::PermissionDenied(Permission::Camera)));
                    }
                }
            }
            OsEvent::StartCallRequested { os, peer, kind } => {
                if self.by_os(os).is_some() {
                    return;
                }
                self.links.push(Link { os, call: None, phase: Phase::Ringing, answer_pending: false, accepted: true, os_ended: false, outgoing: true, held: false });
                self.call_out.push(CallAction::StartCall { peer, kind, os });
            }
            OsEvent::ProviderReset => {
                for l in std::mem::take(&mut self.links) {
                    if let Some(c) = l.call {
                        self.call_out.push(CallAction::Command(c, CallCommand::Hangup));
                    }
                }
            }
        }
    }

    /// The runtime created the call for an OS-initiated outgoing request.
    pub fn outgoing_started(&mut self, os: OsCallId, call: CallId) {
        if let Some(l) = self.by_os(os) {
            l.call = Some(call);
            self.os_out.push(OsCommand::ReportOutgoingStarted(os));
        }
    }

    /// The runtime could not start it (peer offline, busy...): the OS call must not linger.
    pub fn outgoing_failed(&mut self, os: OsCallId) {
        if self.links.iter().any(|l| l.os == os) {
            self.links.retain(|l| l.os != os);
            self.os_out.push(OsCommand::ReportEnded(os, OsEndReason::Failed));
        }
    }

    pub fn on_call(&mut self, now: u64, ev: &UiEvent, fresh_os_id: impl FnOnce() -> OsCallId) {
        match ev {
            UiEvent::Incoming { call, from, kind, silent, .. } => {
                if self.by_call(*call).is_some() {
                    return;
                }
                let placeholder = self.links.iter().position(|l| l.call.is_none() && matches!(l.phase, Phase::Placeholder { .. }));
                if *silent {
                    // Not ring-worthy. If a push forced us to show a call, end that quietly.
                    if let Some(i) = placeholder {
                        let l = self.links.remove(i);
                        self.os_out.push(OsCommand::ReportEnded(l.os, OsEndReason::Unanswered));
                    }
                    return; // otherwise it is only listed in the app: the OS is not involved
                }
                match placeholder {
                    Some(i) => {
                        let l = &mut self.links[i];
                        l.call = Some(*call);
                        l.phase = Phase::Ringing;
                        let os = l.os;
                        self.os_out.push(OsCommand::UpdateIncoming { os, kind: *kind, from: *from });
                        if l.answer_pending {
                            l.accepted = true;
                            l.answer_pending = false;
                            self.call_out.push(CallAction::Command(*call, CallCommand::Accept)); // Rule 2
                        }
                    }
                    None => {
                        let os = fresh_os_id();
                        self.os_out.push(OsCommand::ReportIncoming { os, silent_placeholder: false, kind: Some(*kind) });
                        self.os_out.push(OsCommand::UpdateIncoming { os, kind: *kind, from: *from });
                        self.links.push(Link { os, call: Some(*call), phase: Phase::Ringing, answer_pending: false, accepted: false, os_ended: false, outgoing: false, held: false });
                    }
                }
                let _ = now;
            }
            UiEvent::Call(call, CallEvent::Accepted) => {
                if let Some(l) = self.by_call(*call) {
                    l.phase = Phase::Active;
                }
            }
            UiEvent::Call(call, CallEvent::Connected) => {
                if let Some(l) = self.by_call(*call) {
                    l.phase = Phase::Active;
                    let os = l.os;
                    self.os_out.push(OsCommand::ReportConnected(os));
                }
            }
            UiEvent::Call(call, ev @ (CallEvent::Held | CallEvent::Resumed)) => {
                let on = matches!(ev, CallEvent::Held);
                if let Some(l) = self.by_call(*call) {
                    if l.held != on {
                        l.held = on;
                        let os = l.os;
                        self.os_out.push(OsCommand::ReportHeld(os, on)); // only when the OS did not cause it
                    }
                }
            }
            UiEvent::Call(call, CallEvent::Ended(reason)) => {
                let Some(i) = self.links.iter().position(|l| l.call == Some(*call)) else { return };
                let l = self.links.remove(i);
                if !l.os_ended {
                    self.os_out.push(OsCommand::ReportEnded(l.os, map_end(*reason)));
                }
            }
            UiEvent::Missed(m) => self.os_out.push(OsCommand::PostMissedCall(m.caller)),
            UiEvent::StopRinging(_) | UiEvent::Call(..) => {}
        }
    }

    /// Time passes: placeholders that never got their offer are ended (Rule 1, second half).
    pub fn poll(&mut self, now: u64) {
        let mut expired = Vec::new();
        self.handled.retain(|(_, until)| *until > now);
        self.links.retain(|l| match l.phase {
            Phase::Placeholder { since } if l.call.is_none() && now.saturating_sub(since) >= PLACEHOLDER_TIMEOUT_MS => {
                expired.push(l.os);
                false
            }
            _ => true,
        });
        for os in expired {
            self.os_out.push(OsCommand::ReportEnded(os, OsEndReason::Unanswered));
        }
    }
}

fn map_end(reason: CallEndReason) -> OsEndReason {
    match reason {
        CallEndReason::RemoteHangup | CallEndReason::Merged | CallEndReason::LocalHangup => OsEndReason::RemoteEnded,
        CallEndReason::Timeout => OsEndReason::Unanswered,
        CallEndReason::AnsweredElsewhere => OsEndReason::AnsweredElsewhere,
        CallEndReason::Declined | CallEndReason::Busy => OsEndReason::DeclinedElsewhere,
        _ => OsEndReason::Failed,
    }
}

#[cfg(test)]
mod tests;
