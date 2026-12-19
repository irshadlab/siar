//! One call, as seen by one local device: state, commands, timers, teardown.
//! Inbound frames and events are handled in `call_rx.rs`.

use std::collections::HashMap;

use siar_call_protocol::*;
use siar_domain::{AccountId, DeviceId};

use crate::negotiate::{self, after_video_codec_failure};
use crate::policy::CallPolicy;
use crate::security::CallSecurity;
use crate::seq::{KeyframeLimiter, SeqWindow};
use crate::types::*;

pub(crate) struct Ctx<'a> {
    pub now: u64,
    pub security: &'a dyn CallSecurity,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CalleeState {
    Ringing,
    Declined(CallRejectReason),
    AnsweredElsewhere,
    Failed,
}

/// Insertion-ordered map keyed by device: callee order is the order offers were sent, which
/// keeps effect order (and therefore every simulation) deterministic. A call has a handful of
/// callee devices, so linear search is the right data structure.
#[derive(Debug, Clone)]
pub(crate) struct DeviceMap<V>(Vec<(DeviceId, V)>);

impl<V> Default for DeviceMap<V> {
    fn default() -> Self {
        Self(Vec::new())
    }
}

impl<V> DeviceMap<V> {
    pub fn insert(&mut self, k: DeviceId, v: V) {
        match self.0.iter_mut().find(|(d, _)| *d == k) {
            Some(slot) => slot.1 = v,
            None => self.0.push((k, v)),
        }
    }
    pub fn get(&self, k: &DeviceId) -> Option<&V> {
        self.0.iter().find(|(d, _)| d == k).map(|(_, v)| v)
    }
    pub fn contains_key(&self, k: &DeviceId) -> bool {
        self.get(k).is_some()
    }
    pub fn iter(&self) -> impl Iterator<Item = (&DeviceId, &V)> {
        self.0.iter().map(|(d, v)| (d, v))
    }
    pub fn values(&self) -> impl Iterator<Item = &V> {
        self.0.iter().map(|(_, v)| v)
    }
}

pub(crate) struct Pending {
    pub frame: CallFrame,
    pub attempts: usize,
    pub next_at: u64,
}

pub(crate) struct Call {
    pub id: CallId,
    pub direction: CallDirection,
    pub kind: CallKind,
    pub local: DeviceId,
    pub peer_account: AccountId,
    pub state: CallState,
    pub hold: HoldState,
    pub muted: bool,
    pub remote_muted: bool,
    pub video_local: bool,
    pub video_remote: bool,
    pub screen_local: bool,
    pub screen_remote: bool,
    pub media: NegotiatedMedia,
    pub local_caps: MediaCapabilitySet,
    /// Every codec either side offered: the ceiling for any later proposal.
    pub offered_codecs: Vec<WireVideoCodec>,
    pub session: Option<CallSessionId>,
    pub pending_session: Option<CallSessionId>,
    pub peer_device: Option<DeviceId>,
    pub callees: DeviceMap<CalleeState>,
    pub sent_offers: DeviceMap<CallOffer>,
    pub incoming_offer: Option<CallOffer>,
    pub accepted_locally: bool,
    pub ringing_reported: bool,

    pub revision: u64,
    pub remote_rev: HashMap<DeviceId, u64>,
    pub seq: u64,
    pub windows: HashMap<DeviceId, SeqWindow>,
    pub outbox: Vec<Pending>,

    pub ring_deadline: Option<u64>,
    pub connect_deadline: Option<u64>,
    pub grace_deadline: Option<u64>,
    pub next_heartbeat: u64,
    pub last_alive: u64,
    pub last_rekey: u64,
    pub security_epoch: u64,
    pub ending_since: u64,

    pub local_ready: bool,
    pub remote_ready: bool,
    pub transport_up: bool,
    pub reconnect: ReconnectState,
    pub resume_to: CallState,
    pub pending_end: Option<CallEndReason>,
    pub started_at: Timestamp,
    pub connected_at: Option<Timestamp>,
    pub ended_at: Option<u64>,
    pub linger_until: u64,

    pub kf: KeyframeLimiter,
    pub next_proposal: u32,
    pub pending_proposal: Option<(u32, RenegotiateReason, NegotiatedMedia)>,
    pub video_paused_since: Option<u64>,
    pub rekey_in_flight: bool,

    pub policy: CallPolicy,
    pub out: Vec<Effect>,
}

impl Call {
    #[allow(clippy::too_many_arguments)]
    fn blank(now: u64, id: CallId, direction: CallDirection, kind: CallKind, local: DeviceId, peer_account: AccountId, local_caps: MediaCapabilitySet, policy: CallPolicy) -> Self {
        let offered_codecs = local_caps.video.iter().map(|v| v.codec).collect();
        Self {
            id, direction, kind, local, peer_account,
            state: CallState::Idle,
            hold: HoldState::Active,
            muted: false, remote_muted: false, video_local: false, video_remote: false, screen_local: false, screen_remote: false,
            media: NegotiatedMedia::default(),
            local_caps, offered_codecs,
            session: None, pending_session: None, peer_device: None,
            callees: DeviceMap::default(), sent_offers: DeviceMap::default(), incoming_offer: None,
            accepted_locally: false, ringing_reported: false,
            revision: 0, remote_rev: HashMap::new(), seq: 0, windows: HashMap::new(), outbox: Vec::new(),
            ring_deadline: None, connect_deadline: None, grace_deadline: None,
            next_heartbeat: now, last_alive: now, last_rekey: now, security_epoch: 0, ending_since: 0,
            local_ready: false, remote_ready: false, transport_up: false,
            reconnect: ReconnectState::None, resume_to: CallState::Active,
            pending_end: None, started_at: Timestamp(now), connected_at: None, ended_at: None, linger_until: 0,
            kf: KeyframeLimiter::default(), next_proposal: 1, pending_proposal: None, video_paused_since: None, rekey_in_flight: false,
            policy, out: Vec::new(),
        }
    }

    // ───────────────────────────────────────────────────────────── construction

    #[allow(clippy::too_many_arguments)]
    pub fn new_outgoing(
        ctx: &Ctx, id: CallId, local: DeviceId, peer_account: AccountId, kind: CallKind,
        local_caps: MediaCapabilitySet, callees: Vec<DeviceId>, policy: CallPolicy,
    ) -> Result<Self, CallError> {
        if callees.is_empty() {
            return Err(CallError::PeerOffline);
        }
        if !kind.is_one_to_one() || local_caps.validate().is_err() {
            return Err(CallError::UnsupportedMedia);
        }
        let mut c = Self::blank(ctx.now, id, CallDirection::Outgoing, kind, local, peer_account, local_caps, policy);
        c.state = CallState::Creating;
        let expires = Timestamp(ctx.now + c.policy.offer_ttl_ms.min(MAX_OFFER_TTL_MS));
        for callee in callees {
            let security = ctx
                .security
                .sign_offer(id, local, callee, kind, &c.local_caps, Timestamp(ctx.now), expires)
                .map_err(|_| CallError::SecurityFailure)?;
            let offer = CallOffer { call_id: id, caller: local, callee, kind, media_caps: c.local_caps.clone(), security, created_at: Timestamp(ctx.now), expires_at: expires };
            offer.validate().map_err(|_| CallError::UnsupportedMedia)?;
            c.sent_offers.insert(callee, offer);
            c.callees.insert(callee, CalleeState::Ringing);
        }
        let offers: Vec<(DeviceId, CallOffer)> = c.sent_offers.iter().map(|(d, o)| (*d, o.clone())).collect();
        for (d, o) in offers {
            c.send(ctx.now, d, CallBody::Offer(o));
        }
        c.state = CallState::RingingOutgoing;
        c.ring_deadline = Some(ctx.now + c.policy.ring_timeout_ms);
        c.journal(ctx.now);
        c.event(CallEvent::Offered);
        Ok(c)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn new_incoming(
        ctx: &Ctx, offer: CallOffer, local: DeviceId, peer_account: AccountId, local_caps: MediaCapabilitySet,
        silent: bool, waiting: bool, policy: CallPolicy,
    ) -> Self {
        let mut c = Self::blank(ctx.now, offer.call_id, CallDirection::Incoming, offer.kind, local, peer_account, local_caps, policy);
        for v in &offer.media_caps.video {
            if !c.offered_codecs.contains(&v.codec) {
                c.offered_codecs.push(v.codec);
            }
        }
        c.peer_device = Some(offer.caller);
        // The TTL is measured from *our* receipt, never from the sender's clock.
        let ttl = (offer.expires_at.0.saturating_sub(offer.created_at.0)).min(c.policy.offer_ttl_ms);
        c.ring_deadline = Some(ctx.now + ttl);
        let caller = offer.caller;
        c.incoming_offer = Some(offer);
        c.state = CallState::RingingIncoming;
        c.journal(ctx.now);
        c.send(ctx.now, caller, CallBody::Ringing);
        c.out.push(Effect::RingIncoming { call: c.id, from: peer_account, kind: c.kind, silent, waiting });
        c.event(CallEvent::Offered);
        c
    }

    // ───────────────────────────────────────────────────────────── plumbing

    pub fn take_effects(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.out)
    }
    pub(crate) fn event(&mut self, e: CallEvent) {
        self.out.push(Effect::Event(self.id, e));
    }
    pub(crate) fn media(&mut self, a: MediaAction) {
        self.out.push(Effect::Media(self.id, a));
    }
    pub(crate) fn security_action(&mut self, a: SecurityAction) {
        self.out.push(Effect::Security(self.id, a));
    }
    pub(crate) fn journal(&mut self, _now: u64) {
        self.out.push(Effect::JournalUpsert(JournalEntry {
            call_id: self.id, peer: self.peer_account, direction: self.direction, kind: self.kind,
            started_at: self.started_at, connected_at: self.connected_at,
        }));
    }
    pub(crate) fn bump(&mut self) {
        self.revision += 1;
    }
    pub(crate) fn alive(&mut self, now: u64) {
        self.last_alive = self.last_alive.max(now);
    }

    pub(crate) fn send(&mut self, now: u64, to: DeviceId, body: CallBody) {
        self.seq += 1;
        let frame = CallFrame::new(self.id, self.local, to, CallControlSeq(self.seq), CallRevision(self.revision), &body);
        if body.is_reliable() {
            self.outbox.push(Pending { frame: frame.clone(), attempts: 1, next_at: now + self.policy.retransmit_ms[0] });
        }
        self.out.push(Effect::Send(frame));
    }

    pub(crate) fn request_keyframe(&mut self, now: u64) {
        if self.media.video.is_some() && self.kf.allow(now) {
            self.media(MediaAction::RequestKeyframe);
        }
    }

    // ───────────────────────────────────────────────────────────── commands

    pub fn command(&mut self, ctx: &Ctx, cmd: CallCommand) -> Result<(), CallError> {
        use CallCommand::*;
        match cmd {
            Accept => self.accept(ctx),
            Reject(reason) => self.reject(ctx, reason),
            Cancel => match (self.direction, self.state) {
                (CallDirection::Outgoing, CallState::RingingOutgoing | CallState::Negotiating | CallState::Connecting) => {
                    self.end(ctx, CallEndReason::LocalHangup);
                    Ok(())
                }
                (_, CallState::Ending | CallState::Ended | CallState::Failed) => Ok(()),
                _ => Err(CallError::InvalidState),
            },
            Hangup => {
                // idempotent (§85): hanging up an ended or ending call is not an error
                self.end(ctx, CallEndReason::LocalHangup);
                Ok(())
            }
            SetMuted(m) => self.set_muted(ctx, m),
            SetVideo(v) => self.set_video(ctx, v),
            SetHold(h) => self.set_hold(ctx, h),
            StartScreenShare => self.start_screen_share(ctx),
            StopScreenShare => self.stop_screen_share(ctx),
            ChangeAudioRoute(r) => {
                if !self.state.is_established() {
                    return Err(CallError::InvalidState);
                }
                self.media(MediaAction::SetAudioRoute(r));
                self.event(CallEvent::MediaChanged);
                Ok(())
            }
        }
    }

    pub fn accept(&mut self, ctx: &Ctx) -> Result<(), CallError> {
        if self.direction != CallDirection::Incoming {
            return Err(CallError::InvalidState);
        }
        if self.accepted_locally && self.state.is_established() {
            return Ok(()); // idempotent
        }
        if self.state != CallState::RingingIncoming {
            return Err(CallError::InvalidState);
        }
        let offer = self.incoming_offer.clone().expect("incoming call keeps its offer");
        let media = match negotiate::negotiate(&offer.media_caps, &self.local_caps, offer.kind, self.policy.negotiation) {
            Ok(m) => m,
            Err(_) => {
                self.reject(ctx, CallRejectReason::Unsupported).ok();
                return Err(CallError::UnsupportedMedia);
            }
        };
        let session = CallSessionId::random();
        let security = match ctx.security.sign_accept(&offer, session, &media) {
            Ok(s) => s,
            Err(_) => {
                self.reject(ctx, CallRejectReason::SecurityPolicy).ok();
                return Err(CallError::SecurityFailure);
            }
        };
        self.bump();
        self.security_epoch = security.security_epoch;
        self.accepted_locally = true;
        self.session = Some(session);
        self.media = media.clone();
        self.video_local = media.video.is_some();
        self.state = CallState::Negotiating;
        self.ring_deadline = None;
        self.connect_deadline = Some(ctx.now + self.policy.connect_timeout_ms);
        let caller = offer.caller;
        self.send(ctx.now, caller, CallBody::Accept(CallAccept { call_id: self.id, accepter_device: self.local, session_id: session, selected_media: media.clone(), security }));
        self.out.push(Effect::StopRinging(self.id));
        // Observers must see "accepted" before anything touches keys or media.
        self.event(CallEvent::Accepted);
        self.security_action(SecurityAction::DeriveKeys { session });
        if let Some(a) = media.audio.clone() {
            self.media(MediaAction::StartAudio(a));
        }
        self.journal(ctx.now);
        Ok(())
    }

    pub fn reject(&mut self, ctx: &Ctx, reason: CallRejectReason) -> Result<(), CallError> {
        if self.state != CallState::RingingIncoming {
            return Err(CallError::InvalidState);
        }
        let caller = self.peer_device.expect("incoming has a caller");
        self.send(ctx.now, caller, CallBody::Reject(reason));
        // we already told the peer; ending must not send a second message
        let end_reason = match reason {
            CallRejectReason::Busy => CallEndReason::Busy,
            CallRejectReason::SecurityPolicy => CallEndReason::SecurityError,
            CallRejectReason::ResourceUnavailable => CallEndReason::ResourceLimit,
            _ => CallEndReason::Declined,
        };
        self.end_quiet(ctx, end_reason);
        Ok(())
    }

    fn require_established(&self) -> Result<(), CallError> {
        if matches!(self.state, CallState::Active | CallState::Held | CallState::Connecting | CallState::Negotiating) {
            Ok(())
        } else {
            Err(CallError::InvalidState)
        }
    }

    fn set_muted(&mut self, ctx: &Ctx, muted: bool) -> Result<(), CallError> {
        self.require_established()?;
        if self.muted == muted {
            return Ok(());
        }
        self.muted = muted;
        self.bump();
        self.media(MediaAction::SetMicMuted(muted));
        let peer = self.peer_device.expect("established call has a peer");
        self.send(ctx.now, peer, CallBody::MuteChanged(muted));
        self.event(CallEvent::MediaChanged);
        Ok(())
    }

    fn set_video(&mut self, ctx: &Ctx, on: bool) -> Result<(), CallError> {
        self.require_established()?;
        let Some(v) = self.media.video.clone() else {
            return Err(CallError::UnsupportedMedia); // audio→video upgrade is a renegotiation: not in v1
        };
        if self.video_local == on {
            return Ok(());
        }
        self.video_local = on;
        self.bump();
        if on {
            self.media(MediaAction::StartVideo(v)); // the encoder's first frame is a keyframe
        } else {
            self.media(MediaAction::StopVideo);
        }
        let peer = self.peer_device.expect("peer");
        self.send(ctx.now, peer, CallBody::VideoChanged(on));
        self.event(CallEvent::MediaChanged);
        Ok(())
    }

    fn set_hold(&mut self, ctx: &Ctx, on: bool) -> Result<(), CallError> {
        if !matches!(self.state, CallState::Active | CallState::Held) {
            return Err(CallError::InvalidState);
        }
        let was_local = matches!(self.hold, HoldState::LocalHold | HoldState::BothHold);
        if was_local == on {
            return Ok(());
        }
        self.hold = self.hold.with_local(on);
        self.bump();
        let peer = self.peer_device.expect("peer");
        if on {
            self.state = CallState::Held;
            self.media(MediaAction::HoldMedia); // stop mic + camera, keep heartbeating (§67)
            if self.video_local {
                self.video_paused_since = Some(ctx.now);
            }
            self.send(ctx.now, peer, CallBody::Hold);
            self.event(CallEvent::Held);
        } else {
            self.send(ctx.now, peer, CallBody::Resume);
            self.media(MediaAction::ResumeMedia);
            self.finish_hold_change(ctx.now);
        }
        Ok(())
    }

    /// Shared tail of "hold state changed": leave `Held` when nothing holds any more, and ask for
    /// a keyframe only if video was paused long enough for the decoder state to be stale (§69).
    pub(crate) fn finish_hold_change(&mut self, now: u64) {
        if !self.hold.is_held() {
            self.state = CallState::Active;
            if let Some(since) = self.video_paused_since.take() {
                if now.saturating_sub(since) >= self.policy.keyframe_resume_after_ms {
                    self.kf = KeyframeLimiter::default();
                    self.request_keyframe(now);
                }
            }
            self.event(CallEvent::Resumed);
        }
    }

    fn start_screen_share(&mut self, ctx: &Ctx) -> Result<(), CallError> {
        if !matches!(self.state, CallState::Active) {
            return Err(CallError::InvalidState);
        }
        if self.screen_local || self.pending_proposal.is_some() {
            return Ok(());
        }
        let Some(template) = self.media.video.clone() else {
            return Err(CallError::UnsupportedMedia);
        };
        if !self.local_caps.screen_share {
            return Err(CallError::UnsupportedMedia);
        }
        let mut proposal = self.media.clone();
        proposal.screen_share = Some(template);
        self.propose(ctx.now, RenegotiateReason::ScreenShareAdded, proposal);
        Ok(())
    }

    fn stop_screen_share(&mut self, ctx: &Ctx) -> Result<(), CallError> {
        if !self.screen_local {
            return Ok(());
        }
        self.screen_local = false;
        self.media.screen_share = None;
        self.bump();
        self.media(MediaAction::StopScreenShare);
        let peer = self.peer_device.expect("peer");
        self.send(ctx.now, peer, CallBody::ScreenShareStop);
        let media = self.media.clone();
        self.propose(ctx.now, RenegotiateReason::ScreenShareRemoved, media);
        self.event(CallEvent::MediaChanged);
        Ok(())
    }

    pub(crate) fn propose(&mut self, now: u64, reason: RenegotiateReason, media: NegotiatedMedia) {
        let id = self.next_proposal;
        self.next_proposal += 1;
        self.bump();
        self.pending_proposal = Some((id, reason, media.clone()));
        let peer = self.peer_device.expect("peer");
        self.send(now, peer, CallBody::Renegotiate(Renegotiate { proposal_id: id, reason, media }));
    }

    /// A local video codec failed (§171, §173): switch to the next negotiated codec, or drop
    /// video and keep the audio call.
    pub(crate) fn video_codec_failed(&mut self, now: u64, codec: WireVideoCodec) {
        if self.media.video.as_ref().map(|v| v.codec) != Some(codec) || self.pending_proposal.is_some() {
            return;
        }
        let next = after_video_codec_failure(&self.media, codec);
        self.propose(now, RenegotiateReason::CodecFailure(codec), next);
    }

    // ───────────────────────────────────────────────────────────── ending

    /// Tells the peer what it needs to know, then runs teardown. Which message depends on how
    /// far the call got: unanswered → Cancel (caller) / Reject (callee); answered → Hangup.
    pub fn end(&mut self, ctx: &Ctx, reason: CallEndReason) {
        match self.state {
            CallState::Ended | CallState::Failed => return,
            CallState::Ending => {
                if self.pending_end.is_none_or(|p| reason.beats(p)) {
                    self.pending_end = Some(reason);
                }
                return;
            }
            _ => {}
        }
        self.notify_peers_of_end(ctx.now, reason);
        self.end_quiet(ctx, reason);
    }

    fn notify_peers_of_end(&mut self, now: u64, reason: CallEndReason) {
        let wire = match reason {
            CallEndReason::LocalHangup | CallEndReason::AppShutdown => Some(HangupReason::Normal),
            CallEndReason::SecurityError => Some(HangupReason::SecurityError),
            CallEndReason::MediaFailure => Some(HangupReason::MediaFailure),
            CallEndReason::ResourceLimit => Some(HangupReason::ResourceLimit),
            _ => None,
        };
        match (self.direction, self.state) {
            (CallDirection::Outgoing, CallState::RingingOutgoing | CallState::Creating) => {
                if wire.is_some() || matches!(reason, CallEndReason::Timeout | CallEndReason::Merged) {
                    let ringing: Vec<DeviceId> = self.callees.iter().filter(|(_, s)| **s == CalleeState::Ringing).map(|(d, _)| *d).collect();
                    for d in ringing {
                        self.send(now, d, CallBody::Cancel);
                    }
                }
            }
            (CallDirection::Outgoing, CallState::Negotiating | CallState::Connecting) if reason == CallEndReason::LocalHangup => {
                let p = self.peer_device.expect("peer");
                self.send(now, p, CallBody::Cancel);
            }
            (CallDirection::Incoming, CallState::RingingIncoming) => {
                let caller = self.peer_device.expect("caller");
                match reason {
                    CallEndReason::LocalHangup => self.send(now, caller, CallBody::Reject(CallRejectReason::UserDeclined)),
                    CallEndReason::SecurityError => self.send(now, caller, CallBody::Reject(CallRejectReason::SecurityPolicy)),
                    _ => {}
                }
            }
            _ if self.state.is_established() => {
                if let (Some(w), Some(p)) = (wire, self.peer_device) {
                    self.send(now, p, CallBody::Hangup(w));
                }
            }
            _ => {}
        }
    }

    pub(crate) fn end_quiet(&mut self, ctx: &Ctx, reason: CallEndReason) {
        if self.state.is_terminal() || self.state == CallState::Ending {
            return;
        }
        if self.state == CallState::RingingIncoming {
            self.out.push(Effect::StopRinging(self.id));
        }
        self.pending_end = Some(reason);
        self.state = CallState::Ending;
        self.ending_since = ctx.now;
        self.ring_deadline = None;
        self.connect_deadline = None;
        self.grace_deadline = None;
        // Only farewell messages stay in the outbox: a pending Hold or MuteChanged is moot now.
        self.outbox.retain(|p| matches!(p.frame.kind, 5 | 4 | 16 | 18 | 3));
        for step in [
            TeardownStep::MarkEnding,
            TeardownStep::StopNewMedia,
            TeardownStep::StopCaptureDevices,
            TeardownStep::StopCodecs,
            TeardownStep::ReleaseSurfacesAndRoutes,
            TeardownStep::CloseMediaStreams,
        ] {
            self.out.push(Effect::Teardown(self.id, step));
        }
    }

    /// The application confirms media, devices and surfaces are released (§91).
    pub fn teardown_complete(&mut self, ctx: &Ctx) {
        if self.state == CallState::Ending {
            self.finalize(ctx.now);
        }
    }

    fn finalize(&mut self, now: u64) {
        let reason = self.pending_end.unwrap_or(CallEndReason::LocalHangup);
        self.out.push(Effect::Teardown(self.id, TeardownStep::PersistHistory));
        if reason != CallEndReason::Merged {
            self.out.push(Effect::History(CallHistoryEntry {
                call_id: self.id, peer: self.peer_account, direction: self.direction, kind: self.kind,
                started_at: self.started_at, connected_at: self.connected_at, ended_at: Timestamp(now), end_reason: reason,
            }));
        }
        // §95: missed = incoming, never answered by us, ended by the caller or by expiry.
        if self.direction == CallDirection::Incoming
            && !self.accepted_locally
            && matches!(reason, CallEndReason::RemoteHangup | CallEndReason::Timeout)
        {
            self.out.push(Effect::Missed(MissedCallEvent { call_id: self.id, caller: self.peer_account, kind: self.kind, timestamp: Timestamp(now) }));
        }
        self.out.push(Effect::JournalRemove(self.id));
        self.out.push(Effect::Teardown(self.id, TeardownStep::ReleaseTransport));
        self.event(CallEvent::Ended(reason));
        self.state = CallState::Ended;
        self.ended_at = Some(now);
        self.linger_until = now + self.policy.linger_ms;
    }

    // ───────────────────────────────────────────────────────────── timers

    pub fn next_deadline(&self) -> Option<u64> {
        let mut d: Vec<u64> = Vec::new();
        d.extend(self.outbox.iter().map(|p| p.next_at));
        match self.state {
            CallState::Ended | CallState::Failed => {
                if self.outbox.is_empty() {
                    return None;
                }
                d.push(self.linger_until);
            }
            CallState::Ending => d.push(self.ending_since + self.policy.teardown_timeout_ms),
            CallState::RingingOutgoing | CallState::RingingIncoming => d.extend(self.ring_deadline),
            CallState::Negotiating | CallState::Connecting => d.extend(self.connect_deadline),
            CallState::Active | CallState::Held => {
                d.push(self.next_heartbeat);
                d.push(self.last_alive + self.policy.liveness_timeout_ms);
                if self.direction == CallDirection::Outgoing {
                    d.push(self.last_rekey + self.policy.rekey_interval_ms);
                }
            }
            CallState::Reconnecting => {
                d.push(self.next_heartbeat);
                d.extend(self.grace_deadline);
            }
            _ => {}
        }
        d.into_iter().min()
    }

    pub fn tick(&mut self, ctx: &Ctx) {
        let now = ctx.now;
        self.retransmit(now);
        match self.state {
            CallState::Ending => {
                if now >= self.ending_since + self.policy.teardown_timeout_ms {
                    self.finalize(now);
                }
            }
            CallState::RingingOutgoing | CallState::RingingIncoming => {
                if self.ring_deadline.is_some_and(|d| now >= d) {
                    self.end(ctx, CallEndReason::Timeout);
                }
            }
            CallState::Negotiating | CallState::Connecting => {
                if self.connect_deadline.is_some_and(|d| now >= d) {
                    // no media path within the startup window (§167)
                    self.end(ctx, CallEndReason::MediaFailure);
                }
            }
            CallState::Active | CallState::Held => {
                self.heartbeat(now);
                if now >= self.last_alive + self.policy.liveness_timeout_ms {
                    self.begin_reconnect(now);
                } else if self.direction == CallDirection::Outgoing && !self.rekey_in_flight && now >= self.last_rekey + self.policy.rekey_interval_ms {
                    self.start_rekey(ctx);
                }
            }
            CallState::Reconnecting => {
                self.heartbeat(now);
                if self.grace_deadline.is_some_and(|d| now >= d) {
                    self.reconnect = ReconnectState::Failed;
                    self.end(ctx, CallEndReason::NetworkLost);
                }
            }
            _ => {}
        }
        if self.state == CallState::Ended && (self.outbox.is_empty() || now >= self.linger_until) {
            self.outbox.clear();
        }
    }

    fn heartbeat(&mut self, now: u64) {
        if now >= self.next_heartbeat {
            if let Some(p) = self.peer_device {
                self.send(now, p, CallBody::Heartbeat);
            }
            self.next_heartbeat = now + self.policy.heartbeat_ms;
        }
    }

    fn retransmit(&mut self, now: u64) {
        let schedule = self.policy.retransmit_ms;
        let mut resend = Vec::new();
        self.outbox.retain_mut(|p| {
            if now < p.next_at {
                return true;
            }
            if p.attempts >= schedule.len() {
                return false; // gave up: the liveness machinery decides what a dead peer means
            }
            resend.push(p.frame.clone());
            p.next_at = now + schedule[p.attempts.min(schedule.len() - 1)];
            p.attempts += 1;
            true
        });
        for f in resend {
            self.out.push(Effect::Send(f));
        }
    }

    pub(crate) fn start_rekey(&mut self, ctx: &Ctx) {
        let Some(epoch) = self.security_epoch.checked_add(1) else {
            // epoch space exhausted: the only safe continuation is a new call
            self.end(ctx, CallEndReason::SecurityError);
            return;
        };
        self.security_epoch = epoch;
        self.last_rekey = ctx.now;
        self.rekey_in_flight = true;
        let peer = self.peer_device.expect("peer");
        self.send(ctx.now, peer, CallBody::Rekey { epoch });
        self.security_action(SecurityAction::Rekey { epoch });
        self.rekey_in_flight = false;
    }

    // ───────────────────────────────────────────────────────────── view

    pub fn view(&self) -> CallView {
        CallView {
            call_id: self.id, state: self.state, direction: self.direction, kind: self.kind, peer: self.peer_account, peer_device: self.peer_device,
            hold: self.hold, muted: self.muted, remote_muted: self.remote_muted,
            video_enabled: self.video_local, remote_video_enabled: self.video_remote,
            screen_sharing: self.screen_local, reconnect: self.reconnect, media: self.media.clone(), connected_at: self.connected_at,
        }
    }
}
