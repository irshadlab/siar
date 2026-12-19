//! Inbound side of a call: control frames, media/transport/security events.

use siar_call_protocol::*;
use siar_domain::DeviceId;

use crate::call::*;
use crate::negotiate::proposal_is_within;
use crate::seq::{KeyframeLimiter, SeqVerdict};
use crate::types::*;

/// Epoch jumps larger than this are not a plausible reliable-ordered rekey sequence.
const MAX_REKEY_GAP: u64 = 4;

impl Call {
    /// `body` was already decoded and validated by the manager. Returns nothing: all output is in
    /// the effect buffer.
    pub fn on_frame(&mut self, ctx: &Ctx, from: DeviceId, frame: &CallFrame, body: CallBody) {
        let now = ctx.now;

        // Late acks matter even for finished calls: they stop retransmission.
        if let CallBody::Ack(seq) = &body {
            self.outbox.retain(|p| !(p.frame.seq == *seq && p.frame.to == from));
            return;
        }
        if self.state.is_terminal() {
            // An ended call ignores the message but still acknowledges it: the peer may be
            // retransmitting a hangup because our earlier ack was lost, and must be able to stop.
            let known = self.peer_device == Some(from) || self.callees.contains_key(&from);
            if known && body.is_reliable() {
                self.send(now, from, CallBody::Ack(frame.seq));
            }
            return;
        }

        // Only the devices this call is talking to may speak for it.
        let allowed = match (self.direction, self.peer_device) {
            (CallDirection::Outgoing, None) => self.callees.contains_key(&from),
            (_, Some(p)) => p == from,
            _ => false,
        };
        if !allowed {
            return;
        }

        let verdict = self.windows.entry(from).or_default().check(frame.seq.0);
        if verdict != SeqVerdict::Fresh {
            if body.is_reliable() {
                self.send(now, from, CallBody::Ack(frame.seq)); // sender lost our ack
            }
            return;
        }
        self.alive(now);

        // Stale state updates (older revision than one already applied) are ignored, but acked.
        let state_bearing = matches!(
            body,
            CallBody::Hold | CallBody::Resume | CallBody::MuteChanged(_) | CallBody::VideoChanged(_) | CallBody::ScreenShareStart | CallBody::ScreenShareStop
        );
        let rev = self.remote_rev.entry(from).or_insert(0);
        let stale = state_bearing && frame.revision.0 < *rev;
        if !stale {
            *rev = (*rev).max(frame.revision.0);
            self.dispatch(ctx, from, body.clone());
        }
        if body.is_reliable() {
            self.send(now, from, CallBody::Ack(frame.seq));
        }
    }

    fn dispatch(&mut self, ctx: &Ctx, from: DeviceId, body: CallBody) {
        let now = ctx.now;
        match body {
            CallBody::Offer(_) | CallBody::Heartbeat | CallBody::Error(_) | CallBody::PathChanged | CallBody::Ack(_) => {}
            CallBody::Ringing => {
                if self.direction == CallDirection::Outgoing && self.state == CallState::RingingOutgoing && !self.ringing_reported {
                    self.ringing_reported = true;
                    self.event(CallEvent::Ringing);
                }
            }
            CallBody::Accept(a) => self.on_accept(ctx, from, a),
            CallBody::Reject(reason) => self.on_reject(ctx, from, reason),
            CallBody::Cancel => {
                if self.direction == CallDirection::Incoming && matches!(self.state, CallState::RingingIncoming | CallState::Negotiating | CallState::Connecting) {
                    self.end(ctx, CallEndReason::RemoteHangup);
                }
            }
            CallBody::AnsweredElsewhere => {
                if self.direction == CallDirection::Incoming && matches!(self.state, CallState::RingingIncoming | CallState::Negotiating | CallState::Connecting) {
                    self.end(ctx, CallEndReason::AnsweredElsewhere);
                }
            }
            CallBody::Hangup(reason) => {
                let mapped = match reason {
                    HangupReason::Normal => CallEndReason::RemoteHangup,
                    HangupReason::SecurityError => CallEndReason::SecurityError,
                    HangupReason::MediaFailure => CallEndReason::MediaFailure,
                    HangupReason::ResourceLimit => CallEndReason::ResourceLimit,
                };
                // The peer already knows: end without echoing a hangup back.
                if self.state == CallState::Ending {
                    self.end(ctx, mapped);
                } else {
                    self.end_quiet(ctx, mapped);
                }
            }
            CallBody::MediaReady => {
                self.remote_ready = true;
                self.check_active(ctx);
            }
            CallBody::MuteChanged(m) => {
                if self.state.is_established() {
                    self.remote_muted = m;
                    self.event(CallEvent::MediaChanged);
                }
            }
            CallBody::VideoChanged(v) => {
                if self.state.is_established() && self.media.video.is_some() {
                    self.video_remote = v;
                    self.event(CallEvent::MediaChanged);
                }
            }
            CallBody::Hold => {
                if matches!(self.state, CallState::Active | CallState::Held) {
                    let was = self.hold;
                    self.hold = self.hold.with_remote(true);
                    if was != self.hold {
                        self.state = CallState::Held;
                        self.event(CallEvent::Held);
                    }
                }
            }
            CallBody::Resume => {
                if matches!(self.state, CallState::Active | CallState::Held) {
                    let was = self.hold;
                    self.hold = self.hold.with_remote(false);
                    if was != self.hold && !self.hold.is_held() {
                        self.state = CallState::Active;
                        self.event(CallEvent::Resumed);
                        // the peer re-enabled its encoder: our decoder wants a fresh IDR (§69)
                        self.kf = KeyframeLimiter::default();
                        self.request_keyframe(now);
                    }
                }
            }
            CallBody::ScreenShareStart => {
                if self.state.is_established() && self.media.screen_share.is_some() {
                    self.screen_remote = true;
                    self.event(CallEvent::MediaChanged);
                }
            }
            CallBody::ScreenShareStop => {
                if self.state.is_established() {
                    self.screen_remote = false;
                    self.event(CallEvent::MediaChanged);
                }
            }
            CallBody::Renegotiate(r) => self.on_proposal(ctx, from, r),
            CallBody::RenegotiateReply { proposal_id, accepted } => self.on_proposal_reply(ctx, proposal_id, accepted),
            CallBody::Rekey { epoch } => {
                if self.state.is_established()
                    && epoch > self.security_epoch
                    && epoch - self.security_epoch <= MAX_REKEY_GAP
                {
                    self.security_epoch = epoch;
                    self.last_rekey = now;
                    self.security_action(SecurityAction::Rekey { epoch });
                }
            }
            CallBody::ResumeSession { session } => self.on_resume_session(ctx, session),
        }
    }

    // ───────────────────────────────────────────────────── caller: answers

    fn on_accept(&mut self, ctx: &Ctx, from: DeviceId, a: CallAccept) {
        let now = ctx.now;
        if self.direction != CallDirection::Outgoing || self.state != CallState::RingingOutgoing {
            if self.peer_device != Some(from) {
                // a second device accepted after another already won, or after we gave up
                self.send(now, from, CallBody::AnsweredElsewhere);
            }
            return;
        }
        if a.call_id != self.id || a.accepter_device != from || self.callees.get(&from) != Some(&CalleeState::Ringing) {
            return;
        }
        let offer = self.sent_offers.get(&from).cloned().expect("every callee has an offer");
        // Authenticate before believing anything in the accept (§27); a revoked device never wins.
        let media_ok = a.selected_media.audio.is_some()
            && a.selected_media.video.as_ref().is_none_or(|v| self.local_caps.video.iter().any(|c| c.codec == v.codec));
        if ctx.security.is_revoked(from) || ctx.security.verify_accept(&offer, &a).is_err() {
            self.callees.insert(from, CalleeState::Failed);
            self.send(now, from, CallBody::Hangup(HangupReason::SecurityError));
            self.all_callees_done(ctx, CallEndReason::SecurityError);
            return;
        }
        if !media_ok {
            self.callees.insert(from, CalleeState::Failed);
            self.send(now, from, CallBody::Hangup(HangupReason::MediaFailure));
            self.all_callees_done(ctx, CallEndReason::MediaFailure);
            return;
        }

        // First accept wins (§17–19). Everyone else still ringing learns it was answered elsewhere.
        let others: Vec<DeviceId> = self.callees.iter().filter(|(d, s)| **d != from && **s == CalleeState::Ringing).map(|(d, _)| *d).collect();
        for d in others {
            self.callees.insert(d, CalleeState::AnsweredElsewhere);
            self.send(now, d, CallBody::AnsweredElsewhere);
        }
        self.callees.insert(from, CalleeState::Ringing); // winner stays recorded as the peer below
        self.peer_device = Some(from);
        self.session = Some(a.session_id);
        self.security_epoch = a.security.security_epoch;
        self.media = a.selected_media.clone();
        self.video_local = self.media.video.is_some();
        self.accepted_locally = true;
        self.ring_deadline = None;
        self.connect_deadline = Some(now + self.policy.connect_timeout_ms);
        self.state = CallState::Negotiating;
        self.event(CallEvent::Accepted);
        self.security_action(SecurityAction::DeriveKeys { session: a.session_id });
        if let Some(au) = self.media.audio.clone() {
            self.media(MediaAction::StartAudio(au));
        }
        self.journal(now);
    }

    fn on_reject(&mut self, ctx: &Ctx, from: DeviceId, reason: CallRejectReason) {
        if self.direction != CallDirection::Outgoing || self.state != CallState::RingingOutgoing {
            return;
        }
        if self.callees.get(&from) == Some(&CalleeState::Ringing) {
            self.callees.insert(from, CalleeState::Declined(reason));
            self.all_callees_done(ctx, CallEndReason::Declined);
        }
    }

    /// If no device is still ringing and none accepted, the call is over. Reason: Busy if every
    /// device was busy, otherwise the supplied one.
    fn all_callees_done(&mut self, ctx: &Ctx, fallback: CallEndReason) {
        if self.state != CallState::RingingOutgoing {
            return;
        }
        if self.callees.values().any(|s| *s == CalleeState::Ringing) {
            return;
        }
        let all_busy = self.callees.values().all(|s| matches!(s, CalleeState::Declined(CallRejectReason::Busy)));
        let any_security = self.callees.values().any(|s| *s == CalleeState::Failed) && fallback == CallEndReason::SecurityError;
        let reason = if all_busy { CallEndReason::Busy } else if any_security { CallEndReason::SecurityError } else { fallback };
        self.end(ctx, reason);
    }

    // ───────────────────────────────────────────────────── becoming active

    pub fn check_active(&mut self, ctx: &Ctx) {
        let now = ctx.now;
        if self.state == CallState::Negotiating && self.local_ready {
            self.state = CallState::Connecting;
        }
        if self.state != CallState::Connecting || !(self.local_ready && self.remote_ready && self.transport_up) {
            return;
        }
        // A revoked device never reaches Active (§102, §249).
        if self.peer_device.is_some_and(|p| ctx.security.is_revoked(p)) {
            self.end(ctx, CallEndReason::SecurityError);
            return;
        }
        self.state = CallState::Active;
        self.connect_deadline = None;
        self.connected_at = Some(Timestamp(now));
        self.next_heartbeat = now + self.policy.heartbeat_ms;
        self.last_alive = now;
        self.last_rekey = now;
        self.event(CallEvent::Connected);
        self.journal(now);
        // Audio first (§168): the call is Active on audio alone; video joins right after.
        if let Some(v) = self.media.video.clone() {
            if self.video_local {
                self.media(MediaAction::StartVideo(v));
            }
        }
    }

    pub fn on_local_media_ready(&mut self, ctx: &Ctx) {
        if self.local_ready || !self.state.is_established() {
            return;
        }
        self.local_ready = true;
        let peer = self.peer_device.expect("peer");
        self.send(ctx.now, peer, CallBody::MediaReady);
        self.check_active(ctx);
    }

    // ───────────────────────────────────────────────────── renegotiation

    fn on_proposal(&mut self, ctx: &Ctx, from: DeviceId, r: Renegotiate) {
        let now = ctx.now;
        if !matches!(self.state, CallState::Active | CallState::Held | CallState::Connecting | CallState::Negotiating) {
            return;
        }
        // Crossed proposals: the caller's wins. The callee abandons its own and answers.
        if self.pending_proposal.is_some() {
            if self.direction == CallDirection::Outgoing {
                self.send(now, from, CallBody::RenegotiateReply { proposal_id: r.proposal_id, accepted: false });
                return;
            }
            self.pending_proposal = None;
        }
        let acceptable = proposal_is_within(&self.media, &r.media, &self.offered_codecs)
            && match r.reason {
                RenegotiateReason::ScreenShareAdded => self.local_caps.screen_share,
                _ => true,
            };
        self.send(now, from, CallBody::RenegotiateReply { proposal_id: r.proposal_id, accepted: acceptable });
        if !acceptable {
            return;
        }
        let video_before = self.media.video.clone();
        self.media = r.media;
        self.apply_video_change(video_before);
        match r.reason {
            RenegotiateReason::ScreenShareRemoved => self.screen_remote = false,
            RenegotiateReason::ScreenShareAdded => {}
            _ => {}
        }
        self.event(CallEvent::MediaChanged);
    }

    /// Switch/stop the local video pipeline after `self.media` changed.
    fn apply_video_change(&mut self, before: Option<NegotiatedVideo>) {
        match (&before, self.media.video.clone()) {
            (Some(b), Some(n)) if b.codec != n.codec => {
                if self.video_local {
                    self.media(MediaAction::SwitchVideoCodec(n));
                }
                // a different codec means fresh decoder state on the far side
                self.kf = KeyframeLimiter::default();
            }
            (Some(_), None) => {
                self.video_local = false;
                self.video_remote = false;
                self.media(MediaAction::StopVideo);
            }
            _ => {}
        }
    }

    fn on_proposal_reply(&mut self, ctx: &Ctx, proposal_id: u32, accepted: bool) {
        let Some((id, reason, media)) = self.pending_proposal.clone() else { return };
        if id != proposal_id {
            return; // a reply to a proposal we abandoned
        }
        self.pending_proposal = None;
        let now = ctx.now;
        if accepted {
            let video_before = self.media.video.clone();
            self.media = media;
            self.apply_video_change(video_before);
            if reason == RenegotiateReason::ScreenShareAdded {
                if let Some(s) = self.media.screen_share.clone() {
                    self.screen_local = true;
                    self.media(MediaAction::StartScreenShare(s));
                    let peer = self.peer_device.expect("peer");
                    self.send(now, peer, CallBody::ScreenShareStart);
                }
            }
            self.event(CallEvent::MediaChanged);
        } else if let RenegotiateReason::CodecFailure(c) = reason {
            // Nothing the peer would accept: stop video, keep the call (§36, §173).
            let mut audio_only = self.media.clone();
            audio_only.video = None;
            audio_only.fallback_video.clear();
            let _ = c;
            self.propose(now, RenegotiateReason::CodecFailure(c), audio_only);
        } else if reason == RenegotiateReason::ScreenShareAdded {
            self.event(CallEvent::Failed(CallError::UnsupportedMedia));
        }
    }

    // ───────────────────────────────────────────────────── reconnect

    pub fn begin_reconnect(&mut self, now: u64) {
        if !matches!(self.state, CallState::Active | CallState::Held) {
            return;
        }
        self.resume_to = self.state;
        self.state = CallState::Reconnecting;
        self.reconnect = ReconnectState::SearchingPath;
        self.grace_deadline = Some(now + self.policy.grace_ms());
        if self.media.video.is_some() {
            self.media(MediaAction::PauseVideo);
            self.video_paused_since.get_or_insert(now);
        }
        self.event(CallEvent::Reconnecting);
    }

    pub fn on_transport(&mut self, ctx: &Ctx, ev: TransportEvent) {
        let now = ctx.now;
        match ev {
            TransportEvent::Connected => {
                self.transport_up = true;
                self.alive(now);
                self.check_active(ctx);
            }
            TransportEvent::PathLost => match self.state {
                CallState::Active | CallState::Held => self.begin_reconnect(now),
                CallState::Negotiating | CallState::Connecting => self.transport_up = false,
                _ => {}
            },
            TransportEvent::PathRestored => {
                self.alive(now);
                if self.state == CallState::Reconnecting && matches!(self.reconnect, ReconnectState::SearchingPath | ReconnectState::Detecting) {
                    self.reconnect = ReconnectState::Reauthenticating;
                    self.security_action(SecurityAction::Revalidate);
                } else {
                    self.transport_up = true;
                }
            }
            TransportEvent::PathChanged => {
                self.alive(now);
                // direct↔relay switch that kept the call up: nothing to renegotiate (§55–56)
            }
        }
    }

    pub fn on_security(&mut self, ctx: &Ctx, ev: SecurityEvent) {
        let now = ctx.now;
        match ev {
            SecurityEvent::Revalidated => {
                if self.state == CallState::Reconnecting && self.reconnect == ReconnectState::Reauthenticating {
                    self.reconnect = ReconnectState::ResumingMedia;
                    if self.direction == CallDirection::Outgoing {
                        let session = CallSessionId::random();
                        let peer = self.peer_device.expect("peer");
                        self.send(now, peer, CallBody::ResumeSession { session });
                        self.complete_resume(now, session);
                    } else if let Some(s) = self.pending_session.take() {
                        self.complete_resume(now, s);
                    }
                }
            }
            SecurityEvent::RevalidationFailed | SecurityEvent::IdentityMismatch | SecurityEvent::RekeyFailed => {
                self.end(ctx, CallEndReason::SecurityError);
            }
            SecurityEvent::DeviceRevoked(d) => {
                if d == self.local || Some(d) == self.peer_device {
                    self.end(ctx, CallEndReason::SecurityError);
                } else if self.callees.get(&d) == Some(&CalleeState::Ringing) && self.peer_device.is_none() {
                    self.callees.insert(d, CalleeState::Failed);
                    self.all_callees_done(ctx, CallEndReason::SecurityError);
                }
            }
        }
    }

    fn on_resume_session(&mut self, ctx: &Ctx, session: CallSessionId) {
        let now = ctx.now;
        match (self.state, self.reconnect) {
            (CallState::Reconnecting, ReconnectState::ResumingMedia) => self.complete_resume(now, session),
            (CallState::Reconnecting, _) => self.pending_session = Some(session), // not re-authenticated yet
            (CallState::Active | CallState::Held, _) => {
                // the caller noticed an outage we did not: rebind to the new session anyway
                self.apply_new_session(now, session);
                self.event(CallEvent::Resumed);
            }
            _ => {}
        }
    }

    fn apply_new_session(&mut self, now: u64, session: CallSessionId) {
        self.session = Some(session);
        self.security_action(SecurityAction::DeriveKeys { session });
        self.media(MediaAction::NewSession(session));
        self.media(MediaAction::ResetJitter); // never replay seconds of stale audio (§65)
        if self.media.video.is_some() {
            self.kf = KeyframeLimiter::default(); // a stale decoder must get a fresh IDR (§64)
            self.request_keyframe(now);
        }
    }

    fn complete_resume(&mut self, now: u64, session: CallSessionId) {
        self.apply_new_session(now, session);
        if self.media.video.is_some() && self.video_local {
            self.media(MediaAction::ResumeVideo);
        }
        self.video_paused_since = None;
        self.state = self.resume_to;
        self.reconnect = ReconnectState::None;
        self.grace_deadline = None;
        self.last_alive = now;
        self.event(CallEvent::Resumed);
    }

    // ───────────────────────────────────────────────────── media events

    pub fn on_media(&mut self, ctx: &Ctx, ev: MediaEvent) {
        let now = ctx.now;
        match ev {
            MediaEvent::LocalReady => self.on_local_media_ready(ctx),
            MediaEvent::PacketReceived => self.alive(now),
            MediaEvent::PermissionDenied(Permission::Microphone) => match self.state {
                CallState::RingingIncoming => {
                    let _ = self.reject(ctx, CallRejectReason::PermissionDenied);
                }
                s if s.is_established() => {
                    if !self.muted {
                        self.muted = true;
                        self.bump();
                        self.media(MediaAction::SetMicMuted(true));
                        let peer = self.peer_device.expect("peer");
                        self.send(now, peer, CallBody::MuteChanged(true));
                    }
                    self.event(CallEvent::Failed(CallError::PermissionDenied));
                }
                _ => {}
            },
            MediaEvent::PermissionDenied(Permission::Camera) => {
                // Camera denied: the call continues as audio (§158–159).
                if self.state.is_established() && self.video_local {
                    self.video_local = false;
                    self.bump();
                    self.media(MediaAction::StopVideo);
                    let peer = self.peer_device.expect("peer");
                    self.send(now, peer, CallBody::VideoChanged(false));
                    self.event(CallEvent::MediaChanged);
                }
            }
            MediaEvent::PermissionDenied(Permission::ScreenCapture) => {
                if self.pending_proposal.as_ref().is_some_and(|(_, r, _)| *r == RenegotiateReason::ScreenShareAdded) {
                    self.pending_proposal = None;
                }
                if self.screen_local {
                    self.screen_local = false;
                    self.media(MediaAction::StopScreenShare);
                }
                self.event(CallEvent::Failed(CallError::PermissionDenied));
            }
            MediaEvent::VideoCodecFailed(c) => {
                if self.state.is_established() {
                    self.video_codec_failed(now, c);
                }
            }
            MediaEvent::AudioCodecFailed => {
                // Opus is the only audio codec: no alternative to switch to (§174)
                if self.state.is_established() {
                    self.end(ctx, CallEndReason::MediaFailure);
                }
            }
            MediaEvent::SurfaceLost => {
                if self.media.video.is_some() && self.state.is_established() {
                    self.media(MediaAction::PauseVideo);
                    self.video_paused_since.get_or_insert(now);
                }
            }
            MediaEvent::SurfaceRestored => {
                if self.media.video.is_some() && self.state.is_established() && self.state != CallState::Reconnecting {
                    self.media(MediaAction::ResumeVideo);
                    self.video_paused_since = None;
                    self.kf = KeyframeLimiter::default();
                    self.request_keyframe(now);
                }
            }
            MediaEvent::AudioRouteChanged(_) => {
                // no restart, no renegotiation, no new session (§74)
                if self.state.is_established() {
                    self.event(CallEvent::MediaChanged);
                }
            }
            MediaEvent::ResourceExhausted => {
                if self.state.is_established() {
                    if self.video_local {
                        self.video_local = false;
                        self.bump();
                        self.media(MediaAction::StopVideo);
                        let peer = self.peer_device.expect("peer");
                        self.send(now, peer, CallBody::VideoChanged(false));
                        self.event(CallEvent::Failed(CallError::ResourceUnavailable));
                    } else {
                        self.end(ctx, CallEndReason::ResourceLimit);
                    }
                }
            }
            MediaEvent::DecoderNeedsKeyframe => self.request_keyframe(now),
        }
    }
}
