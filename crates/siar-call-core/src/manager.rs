//! The call controller (§265–269): owns every call of one local device and everything that
//! spans calls — glare, busy/call-waiting, offer admission, duplicate-offer memory, crash journal.

use std::sync::Arc;

use siar_call_protocol::*;
use siar_domain::{AccountId, DeviceId};

use crate::admission::{Admission, AdmissionControl, PeerClass};
use crate::call::{Call, Ctx};
use crate::policy::{BusyPolicy, CallPolicy};
use crate::security::CallSecurity;
use crate::types::*;

/// Who is who (Part 28's device directory and contact trust, as the controller needs it).
pub trait DeviceDirectory: Send + Sync {
    /// Active devices of `account`, in the order they should be offered the call.
    fn devices_of(&self, account: AccountId) -> Vec<DeviceId>;
    /// The authenticated account a device belongs to. Display identity comes from here, never
    /// from anything the peer wrote in a message (§211).
    fn account_of(&self, device: DeviceId) -> Option<AccountId>;
    fn class_of(&self, account: AccountId) -> PeerClass;
}

const RECENT_CAPACITY: usize = 512;
const RECENT_TTL_MS: u64 = 5 * 60_000;

#[derive(Debug, Clone, Copy, Default)]
pub struct ManagerStats {
    pub spoofed_from: u64,
    pub malformed: u64,
    pub duplicate_offers: u64,
    pub expired_offers: u64,
    pub stale_unknown_call: u64,
}

pub struct CallManager {
    local: DeviceId,
    policy: CallPolicy,
    caps: MediaCapabilitySet,
    security: Arc<dyn CallSecurity>,
    directory: Arc<dyn DeviceDirectory>,
    calls: Vec<Call>,
    recent: Vec<(CallId, u64)>,
    admission: AdmissionControl,
    effects: Vec<Effect>,
    last_now: u64,
    pub stats: ManagerStats,
}

impl CallManager {
    pub fn new(
        local: DeviceId,
        policy: CallPolicy,
        caps: MediaCapabilitySet,
        security: Arc<dyn CallSecurity>,
        directory: Arc<dyn DeviceDirectory>,
        now: u64,
    ) -> Self {
        let admission = AdmissionControl::new(policy.request, now);
        Self { local, policy, caps, security, directory, calls: Vec::new(), recent: Vec::new(), admission, effects: Vec::new(), last_now: now, stats: ManagerStats::default() }
    }

    pub fn admission_dropped(&self) -> u64 {
        self.admission.dropped
    }

    /// The clock never goes backwards for the controller: a wall-clock step cannot expire calls
    /// early or mint rate-limit tokens.
    fn clock(&mut self, now: u64) -> u64 {
        self.last_now = self.last_now.max(now);
        self.last_now
    }

    pub fn take_effects(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.effects)
    }

    fn idx(&self, id: CallId) -> Option<usize> {
        self.calls.iter().position(|c| c.id == id)
    }

    fn flush(&mut self, i: usize) {
        let e = self.calls[i].take_effects();
        self.effects.extend(e);
    }

    fn remember(&mut self, id: CallId, now: u64) {
        self.recent.retain(|(_, exp)| *exp > now);
        if self.recent.len() >= RECENT_CAPACITY {
            self.recent.remove(0);
        }
        self.recent.push((id, now + RECENT_TTL_MS));
    }

    fn knows(&self, id: CallId, now: u64) -> bool {
        self.recent.iter().any(|(c, exp)| *c == id && *exp > now)
    }

    fn busy_with_other(&self) -> bool {
        self.calls.iter().any(|c| !c.state.is_terminal() && c.state != CallState::Ending && c.state != CallState::RingingIncoming)
    }

    // ───────────────────────────────────────────────────────────── controller API (§265)

    pub fn start_call(&mut self, now: u64, peer: AccountId, kind: CallKind) -> Result<CallId, CallError> {
        let now = self.clock(now);
        if self.busy_with_other() {
            return Err(CallError::Busy);
        }
        if self.live_calls() >= self.policy.max_calls {
            return Err(CallError::ResourceUnavailable);
        }
        let devices: Vec<DeviceId> = self.directory.devices_of(peer).into_iter().filter(|d| *d != self.local).collect();
        let id = CallId::random();
        let ctx = Ctx { now, security: self.security.as_ref() };
        let call = Call::new_outgoing(&ctx, id, self.local, peer, kind, self.caps.clone(), devices, self.policy.clone())?;
        self.remember(id, now);
        self.calls.push(call);
        let i = self.calls.len() - 1;
        self.flush(i);
        Ok(id)
    }

    fn live_calls(&self) -> usize {
        self.calls.iter().filter(|c| !c.state.is_terminal()).count()
    }

    pub fn command(&mut self, now: u64, call: CallId, cmd: CallCommand) -> Result<(), CallError> {
        let now = self.clock(now);
        let Some(i) = self.idx(call) else {
            // Hanging up is idempotent (§85): a second press, or one racing the end of the call,
            // is not an error for a call this controller handled recently.
            if matches!(cmd, CallCommand::Hangup | CallCommand::Cancel) && self.knows(call, now) {
                return Ok(());
            }
            return Err(CallError::InvalidState);
        };
        if cmd == CallCommand::Accept && self.other_established(call) {
            return Err(CallError::Busy); // use accept_with() to choose what happens to the current call
        }
        let ctx = Ctx { now, security: self.security.as_ref() };
        let r = self.calls[i].command(&ctx, cmd);
        self.flush(i);
        r
    }

    fn other_established(&self, except: CallId) -> bool {
        self.calls.iter().any(|c| c.id != except && matches!(c.state, CallState::Negotiating | CallState::Connecting | CallState::Active | CallState::Reconnecting | CallState::Held))
    }

    /// Answer a waiting call (§23): hold or end whatever is in progress, then accept.
    pub fn accept_with(&mut self, now: u64, call: CallId, action: WaitingAction) -> Result<(), CallError> {
        let now = self.clock(now);
        let others: Vec<CallId> = self
            .calls
            .iter()
            .filter(|c| c.id != call && matches!(c.state, CallState::Negotiating | CallState::Connecting | CallState::Active | CallState::Reconnecting | CallState::Held))
            .map(|c| c.id)
            .collect();
        for o in others {
            let cmd = match action {
                WaitingAction::HoldCurrent => CallCommand::SetHold(true),
                WaitingAction::EndCurrent => CallCommand::Hangup,
            };
            let i = self.idx(o).expect("just listed");
            let ctx = Ctx { now, security: self.security.as_ref() };
            let _ = self.calls[i].command(&ctx, cmd);
            self.flush(i);
        }
        let Some(i) = self.idx(call) else { return Err(CallError::InvalidState) };
        let ctx = Ctx { now, security: self.security.as_ref() };
        let r = self.calls[i].command(&ctx, CallCommand::Accept);
        self.flush(i);
        r
    }

    pub fn media_event(&mut self, now: u64, call: CallId, ev: MediaEvent) {
        self.with_call(now, call, |c, ctx| c.on_media(ctx, ev));
    }
    pub fn transport_event(&mut self, now: u64, call: CallId, ev: TransportEvent) {
        self.with_call(now, call, |c, ctx| c.on_transport(ctx, ev));
    }
    pub fn security_event(&mut self, now: u64, call: CallId, ev: SecurityEvent) {
        self.with_call(now, call, |c, ctx| c.on_security(ctx, ev));
    }
    pub fn teardown_complete(&mut self, now: u64, call: CallId) {
        self.with_call(now, call, |c, ctx| c.teardown_complete(ctx));
    }

    fn with_call(&mut self, now: u64, call: CallId, f: impl FnOnce(&mut Call, &Ctx)) {
        let now = self.clock(now);
        if let Some(i) = self.idx(call) {
            let ctx = Ctx { now, security: self.security.as_ref() };
            f(&mut self.calls[i], &ctx);
            self.flush(i);
        }
    }

    /// A device was revoked (Part 28): every call touching it ends with a security reason (§102).
    pub fn device_revoked(&mut self, now: u64, device: DeviceId) {
        let ids: Vec<CallId> = self.calls.iter().filter(|c| !c.state.is_terminal()).map(|c| c.id).collect();
        for id in ids {
            self.security_event(now, id, SecurityEvent::DeviceRevoked(device));
        }
    }

    pub fn app_shutdown(&mut self, now: u64) {
        let ids: Vec<CallId> = self.calls.iter().filter(|c| !c.state.is_terminal()).map(|c| c.id).collect();
        for id in ids {
            self.with_call(now, id, |c, ctx| c.end(ctx, CallEndReason::AppShutdown));
        }
    }

    pub fn snapshot(&self) -> Vec<CallView> {
        self.calls.iter().filter(|c| c.state != CallState::Ended).map(Call::view).collect()
    }

    pub fn view(&self, id: CallId) -> Option<CallView> {
        self.calls.iter().find(|c| c.id == id).map(Call::view)
    }

    // ───────────────────────────────────────────────────────────── inbound signalling

    /// Decode and handle raw bytes from the signalling channel. `authenticated_from` is the
    /// device the channel proved the bytes came from.
    pub fn handle_bytes(&mut self, now: u64, authenticated_from: DeviceId, bytes: &[u8]) {
        match CallFrame::decode(bytes) {
            Ok(f) => self.handle_frame(now, authenticated_from, f),
            Err(_) => self.stats.malformed += 1,
        }
    }

    pub fn handle_frame(&mut self, now: u64, authenticated_from: DeviceId, frame: CallFrame) {
        let now = self.clock(now);
        if frame.from != authenticated_from {
            self.stats.spoofed_from += 1; // the channel says one device, the frame claims another (§211)
            return;
        }
        if frame.to != self.local {
            return;
        }
        let body = match frame.open() {
            Ok(Opened::Known(b)) => b,
            Ok(Opened::IgnoredOptional { .. }) => return,
            Err(OpenError::UnknownRequired(kind)) => {
                // typed error, no state: the peer learns it must not rely on this message (§84)
                self.send_stateless(now, &frame, CallBody::Error(ProtocolError::UnsupportedRequired(kind)));
                return;
            }
            Err(_) => {
                self.stats.malformed += 1;
                return;
            }
        };

        if let Some(i) = self.idx(frame.call_id) {
            if !matches!(body, CallBody::Offer(_)) {
                let ctx = Ctx { now, security: self.security.as_ref() };
                self.calls[i].on_frame(&ctx, authenticated_from, &frame, body);
                self.flush(i);
            } else {
                self.stats.duplicate_offers += 1; // same CallId again: never ring twice (§153)
            }
            return;
        }
        match body {
            CallBody::Offer(offer) => self.on_new_offer(now, authenticated_from, &frame, offer),
            CallBody::Accept(_) if self.knows(frame.call_id, now) => {
                // an accept for a call we already finished (we timed out or cancelled): tell
                // that device so it does not sit in Negotiating
                self.send_stateless(now, &frame, CallBody::Hangup(HangupReason::Normal));
            }
            other if self.knows(frame.call_id, now) && other.is_reliable() => {
                self.send_stateless(now, &frame, CallBody::Ack(frame.seq)); // stop a retransmit loop
            }
            _ => self.stats.stale_unknown_call += 1,
        }
    }

    fn send_stateless(&mut self, _now: u64, to_frame: &CallFrame, body: CallBody) {
        let f = CallFrame::new(to_frame.call_id, self.local, to_frame.from, CallControlSeq(0), CallRevision(0), &body);
        self.effects.push(Effect::Send(f));
    }

    fn on_new_offer(&mut self, now: u64, from: DeviceId, frame: &CallFrame, offer: CallOffer) {
        if offer.caller != from || offer.callee != self.local {
            self.stats.malformed += 1;
            return;
        }
        if self.knows(offer.call_id, now) {
            self.stats.duplicate_offers += 1;
            return;
        }
        // Wall-clock sanity: an offer far in the past or future is replayed or from a broken clock.
        let skew = self.policy.clock_skew_ms;
        if offer.created_at.0.saturating_add(skew) < now || offer.created_at.0 > now.saturating_add(skew) {
            self.stats.expired_offers += 1;
            return;
        }
        let Some(account) = self.directory.account_of(from) else { return }; // cannot attribute: drop
        let class = self.directory.class_of(account);
        let admission = self.admission.evaluate(now, true, class, account);
        if let Admission::Drop(_) = admission {
            return; // no state, no notification, no media, no wake-up
        }
        if !offer.kind.is_one_to_one() {
            self.reject_stateless(now, frame, CallRejectReason::Unsupported);
            return;
        }
        if self.security.verify_offer(&offer).is_err() || self.security.is_revoked(from) {
            self.reject_stateless(now, frame, CallRejectReason::SecurityPolicy);
            return;
        }
        if self.live_calls() >= self.policy.max_calls {
            self.reject_stateless(now, frame, CallRejectReason::ResourceUnavailable);
            return;
        }

        // Glare (§154–156): we are calling the very account that is calling us.
        if let Some(li) = self.calls.iter().position(|c| c.direction == CallDirection::Outgoing && c.state == CallState::RingingOutgoing && c.peer_account == account) {
            if !self.policy.merge_glare {
                self.reject_stateless(now, frame, CallRejectReason::Busy);
                return;
            }
            let ours = self.calls[li].id;
            if offer.call_id < ours {
                // their call wins on both sides (the order is total and symmetric): fold ours in
                let ctx = Ctx { now, security: self.security.as_ref() };
                self.calls[li].end(&ctx, CallEndReason::Merged);
                self.flush(li);
                self.remember(offer.call_id, now);
                self.push_incoming(now, offer, account, false, false);
                let i = self.calls.len() - 1;
                let id = self.calls[i].id;
                let ctx = Ctx { now, security: self.security.as_ref() };
                let _ = self.calls[i].accept(&ctx); // the user already wanted this conversation
                self.flush(i);
                let _ = id;
            } else {
                // our call wins; the peer's merge rule will drop theirs when ours reaches them
                self.remember(offer.call_id, now);
            }
            return;
        }

        let waiting = self.busy_with_other();
        if waiting && self.policy.busy == BusyPolicy::SingleActive {
            self.reject_stateless(now, frame, CallRejectReason::Busy);
            return;
        }
        self.remember(offer.call_id, now);
        self.push_incoming(now, offer, account, admission == Admission::Silent, waiting);
    }

    fn push_incoming(&mut self, now: u64, offer: CallOffer, account: AccountId, silent: bool, waiting: bool) {
        let ctx = Ctx { now, security: self.security.as_ref() };
        let call = Call::new_incoming(&ctx, offer, self.local, account, self.caps.clone(), silent, waiting, self.policy.clone());
        self.calls.push(call);
        let i = self.calls.len() - 1;
        self.flush(i);
    }

    fn reject_stateless(&mut self, _now: u64, offer_frame: &CallFrame, reason: CallRejectReason) {
        let f = CallFrame::new(offer_frame.call_id, self.local, offer_frame.from, CallControlSeq(0), CallRevision(0), &CallBody::Reject(reason));
        self.effects.push(Effect::Send(f));
    }

    // ───────────────────────────────────────────────────────────── time

    pub fn poll(&mut self, now: u64) {
        let now = self.clock(now);
        for i in 0..self.calls.len() {
            let ctx = Ctx { now, security: self.security.as_ref() };
            self.calls[i].tick(&ctx);
            self.flush(i);
        }
        // forget finished calls once their farewell has been acknowledged or given up
        self.calls.retain(|c| !(c.state == CallState::Ended && (c.outbox.is_empty() || now >= c.linger_until)));
    }

    pub fn next_deadline(&self) -> Option<u64> {
        self.calls.iter().filter_map(Call::next_deadline).min()
    }

    pub fn live_call_count(&self) -> usize {
        self.live_calls()
    }

    pub fn tracked_call_count(&self) -> usize {
        self.calls.len()
    }

    // ───────────────────────────────────────────────────────────── crash recovery (§97–98, §221–227)

    /// Calls found in the durable journal at startup were interrupted by a crash or kill. Their
    /// media is gone and is **not** resurrected (a snapshot is not authority, §227): record them
    /// as abnormally terminated, so history is honest, and clear the journal.
    pub fn reconcile_journal(now: u64, journal: &[JournalEntry]) -> Vec<Effect> {
        let mut out = Vec::new();
        for j in journal {
            out.push(Effect::History(CallHistoryEntry {
                call_id: j.call_id, peer: j.peer, direction: j.direction, kind: j.kind,
                started_at: j.started_at, connected_at: j.connected_at, ended_at: Timestamp(now),
                end_reason: CallEndReason::Abnormal,
            }));
            out.push(Effect::JournalRemove(j.call_id));
        }
        out
    }
}
