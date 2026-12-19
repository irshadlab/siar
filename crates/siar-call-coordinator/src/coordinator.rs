use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;

use siar_call_adapters::CallStore;
use siar_call_core::*;
use siar_call_protocol::*;
use siar_call_security::{CallKeys, DeviceCallSecurity, DeviceKeyDirectory, KeyError};
use siar_calls::fragment::{fragment, Defragmenter, DEFAULT_MTU};
use siar_calls::scheduler::{Class, Enqueue, MediaScheduler, SchedulerConfig};
use siar_domain::{AccountId, DeviceId};

/// How long the previous key epoch stays readable after a rekey (§103): longer than any frame
/// can be in flight, short enough that forward secrecy is real.
const RETIRE_PREVIOUS_AFTER_MS: u64 = 10_000;
const MAX_PENDING_STORE: usize = 256;

#[derive(Debug, Clone, Default)]
pub struct CoordinatorConfig {
    pub policy: CallPolicy,
    pub scheduler: SchedulerConfig,
    /// Confirm teardown to the controller immediately after emitting `CloseMediaStreams`.
    /// Only for headless use and tests: a real media plane must release devices first.
    pub auto_teardown: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UiEvent {
    Incoming { call: CallId, from: AccountId, kind: CallKind, silent: bool, waiting: bool },
    StopRinging(CallId),
    Call(CallId, CallEvent),
    Missed(MissedCallEvent),
}

/// An authenticated, decrypted media frame, ready for the media plane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaIn {
    pub stream: StreamKind,
    pub seq: u64,
    pub timestamp: u32,
    pub payload: Vec<u8>,
}

#[derive(Debug, Default)]
pub struct Output {
    /// Signalling datagrams for the end-to-end encrypted control channel (Part 28).
    pub signals: Vec<(DeviceId, Vec<u8>)>,
    /// Sealed media, already prioritised and paced: put these on the wire.
    pub media: Vec<(DeviceId, Vec<u8>)>,
    /// Instructions for the media plane (start/stop codecs, mute, route, keyframes...).
    pub actions: Vec<(CallId, MediaAction)>,
    pub media_in: Vec<(CallId, MediaIn)>,
    pub ui: Vec<UiEvent>,
    /// Ordered teardown steps (§91). Confirm with [`Coordinator::teardown_complete`].
    pub teardown: Vec<(CallId, TeardownStep)>,
}

/// A frame that was sealed and queued: its sequence number and the exact bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sealed {
    pub seq: u64,
    pub wire: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SendError {
    #[error("no such call, or its keys are not ready")]
    NoKeys,
    #[error("the keys of this call were revoked or exhausted: {0}")]
    Key(KeyError),
    #[error("the egress queue for this class is full")]
    Backpressure,
    #[error("the frame is too large to send")]
    TooLarge,
}

enum StoreOp {
    History(CallHistoryEntry),
    Missed(MissedCallEvent),
    JournalUpsert(JournalEntry),
    JournalRemove(CallId),
}

#[derive(Debug, Default, Clone, Copy)]
pub struct CoordinatorStats {
    pub media_from_unknown_peer: u64,
    pub media_rejected: u64,
    pub store_failures: u64,
}

pub struct Coordinator {
    local: DeviceId,
    mgr: CallManager,
    security: Arc<DeviceCallSecurity>,
    directory: Arc<dyn DeviceKeyDirectory>,
    store: Option<CallStore>,
    keys: HashMap<CallId, CallKeys>,
    peer_of: HashMap<CallId, DeviceId>,
    call_of: HashMap<DeviceId, CallId>,
    retire_at: Vec<(CallId, u64)>,
    defrag: HashMap<CallId, Defragmenter>,
    next_frame_id: u32,
    mtu: usize,
    sched: MediaScheduler,
    out: Output,
    pending_store: VecDeque<StoreOp>,
    closing: HashSet<CallId>,
    auto_teardown: bool,
    pub stats: CoordinatorStats,
}

/// Until a real transport exports a channel binding, bind keys to the call id (§30 allows it:
/// the keys are independent of the route).
fn transport_binding(call: CallId) -> [u8; 32] {
    *blake3::hash(call.as_bytes()).as_bytes()
}

impl Coordinator {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        local: DeviceId,
        cfg: CoordinatorConfig,
        caps: MediaCapabilitySet,
        security: Arc<DeviceCallSecurity>,
        directory: Arc<dyn DeviceKeyDirectory>,
        call_directory: Arc<dyn DeviceDirectory>,
        store: Option<CallStore>,
        now: u64,
    ) -> Self {
        let mgr = CallManager::new(local, cfg.policy, caps, security.clone(), call_directory, now);
        Self {
            local, mgr, security, directory, store,
            keys: HashMap::new(), peer_of: HashMap::new(), call_of: HashMap::new(), retire_at: Vec::new(), defrag: HashMap::new(), next_frame_id: 0, mtu: DEFAULT_MTU,
            sched: MediaScheduler::new(cfg.scheduler, now), out: Output::default(),
            pending_store: VecDeque::new(), closing: HashSet::new(), auto_teardown: cfg.auto_teardown,
            stats: CoordinatorStats::default(),
        }
    }

    /// The largest datagram the path carries (from the transport). Never above the default.
    pub fn set_mtu(&mut self, datagram_bytes: usize) {
        self.mtu = datagram_bytes.clamp(64, DEFAULT_MTU);
    }

    pub fn mtu(&self) -> usize {
        self.mtu
    }

    pub fn local_device(&self) -> DeviceId {
        self.local
    }

    pub fn snapshot(&self) -> Vec<CallView> {
        self.mgr.snapshot()
    }

    pub fn view(&self, id: CallId) -> Option<CallView> {
        self.mgr.view(id)
    }

    pub fn take_output(&mut self) -> Output {
        std::mem::take(&mut self.out)
    }

    pub fn scheduler(&mut self) -> &mut MediaScheduler {
        &mut self.sched
    }

    pub fn has_keys(&self, call: CallId) -> bool {
        self.keys.contains_key(&call)
    }

    pub fn key_epoch(&self, call: CallId) -> Option<u64> {
        self.keys.get(&call).map(CallKeys::epoch)
    }

    // ───────────────────────────────────────────────────────────── controller API

    pub fn start_call(&mut self, now: u64, peer: AccountId, kind: CallKind) -> Result<CallId, CallError> {
        let r = self.mgr.start_call(now, peer, kind);
        self.process(now);
        r
    }

    pub fn command(&mut self, now: u64, call: CallId, cmd: CallCommand) -> Result<(), CallError> {
        let r = self.mgr.command(now, call, cmd);
        self.process(now);
        r
    }

    pub fn accept_with(&mut self, now: u64, call: CallId, action: WaitingAction) -> Result<(), CallError> {
        let r = self.mgr.accept_with(now, call, action);
        self.process(now);
        r
    }

    pub fn on_signal(&mut self, now: u64, from: DeviceId, bytes: &[u8]) {
        self.mgr.handle_bytes(now, from, bytes);
        self.process(now);
    }

    pub fn on_media_event(&mut self, now: u64, call: CallId, ev: MediaEvent) {
        self.mgr.media_event(now, call, ev);
        self.process(now);
    }

    pub fn on_transport_event(&mut self, now: u64, call: CallId, ev: TransportEvent) {
        self.mgr.transport_event(now, call, ev);
        self.process(now);
    }

    /// The application confirms media, devices and surfaces are released (§91).
    pub fn teardown_complete(&mut self, now: u64, call: CallId) {
        self.mgr.teardown_complete(now, call);
        self.process(now);
    }

    /// Part 28 revoked a device: calls with it end with a security reason and its keys die now.
    pub fn device_revoked(&mut self, now: u64, device: DeviceId) {
        for (call, peer) in &self.peer_of {
            if *peer == device || device == self.local {
                if let Some(k) = self.keys.get_mut(call) {
                    k.revoke();
                }
            }
        }
        self.mgr.device_revoked(now, device);
        self.process(now);
    }

    pub fn app_shutdown(&mut self, now: u64) {
        self.mgr.app_shutdown(now);
        self.process(now);
    }

    /// Startup: calls found in the durable journal were interrupted by a crash (§97–98). They
    /// are recorded as abnormally terminated and the journal is cleared; nothing is resumed.
    pub fn recover(&mut self, now: u64) -> usize {
        let Some(store) = &self.store else { return 0 };
        let journal = match store.journal() {
            Ok(j) => j,
            Err(e) => {
                tracing::warn!(%e, "could not read the call journal");
                return 0;
            }
        };
        let n = journal.len();
        for e in CallManager::reconcile_journal(now, &journal) {
            match e {
                Effect::History(h) => self.persist(StoreOp::History(h)),
                Effect::JournalRemove(c) => self.persist(StoreOp::JournalRemove(c)),
                _ => {}
            }
        }
        n
    }

    // ───────────────────────────────────────────────────────────── media

    /// Seal `payload` and queue it by priority. The media plane calls this; the coordinator
    /// decides when it actually leaves ([`Output::media`], filled by [`Self::poll`]).
    pub fn send_media(&mut self, now: u64, call: CallId, stream: StreamKind, class: Class, timestamp: u32, payload: &[u8]) -> Result<Sealed, SendError> {
        let to = *self.peer_of.get(&call).ok_or(SendError::NoKeys)?;
        let keys = self.keys.get_mut(&call).ok_or(SendError::NoKeys)?;
        let wire = keys.seal(stream, timestamp, payload).map_err(SendError::Key)?;
        let seq = u64::from_be_bytes(wire[10..18].try_into().expect("header has 8 seq bytes"));
        self.enqueue_frame(now, class, to, &wire)?;
        Ok(Sealed { seq, wire })
    }

    /// Send bytes that were already sealed (a retransmission): the receiver's replay window has
    /// not seen this sequence number yet, so it authenticates exactly like the original.
    pub fn resend_sealed(&mut self, now: u64, call: CallId, wire: &[u8]) -> Result<(), SendError> {
        let to = *self.peer_of.get(&call).ok_or(SendError::NoKeys)?;
        self.enqueue_frame(now, Class::Retransmit, to, wire)
    }

    /// Other traffic sharing this uplink (file transfer, sync): scheduled behind all call media
    /// and never allowed to delay it. Split into datagram-sized chunks so it cannot occupy the
    /// link for longer than one chunk at a time.
    pub fn enqueue_background(&mut self, now: u64, to: DeviceId, bytes: &[u8]) -> Result<(), SendError> {
        let chunks: Vec<&[u8]> = bytes.chunks(self.mtu).collect();
        let total: usize = chunks.iter().map(|c| c.len() + 16).sum();
        if self.sched.room(Class::Bulk) < total {
            return Err(SendError::Backpressure);
        }
        for c in chunks {
            self.push_item(now, Class::Bulk, to, c)?;
        }
        self.flush(now);
        Ok(())
    }

    /// Fragment a sealed frame to MTU-sized datagrams and queue *all* of them or none.
    fn enqueue_frame(&mut self, now: u64, class: Class, to: DeviceId, wire: &[u8]) -> Result<(), SendError> {
        let id = self.next_frame_id;
        self.next_frame_id = self.next_frame_id.wrapping_add(1);
        let frags = fragment(id, wire, self.mtu).ok_or(SendError::TooLarge)?;
        let total: usize = frags.iter().map(|f| f.len() + 16).sum();
        if self.sched.room(class) < total {
            return Err(SendError::Backpressure);
        }
        for f in &frags {
            self.push_item(now, class, to, f)?;
        }
        self.flush(now);
        Ok(())
    }

    fn push_item(&mut self, now: u64, class: Class, to: DeviceId, datagram: &[u8]) -> Result<(), SendError> {
        let mut item = Vec::with_capacity(16 + datagram.len());
        item.extend_from_slice(to.as_uuid().as_bytes());
        item.extend_from_slice(datagram);
        match self.sched.enqueue(class, item, now) {
            Enqueue::Queued => Ok(()),
            Enqueue::Full => Err(SendError::Backpressure),
        }
    }

    /// A media packet arrived from `from`. Authenticated frames go to [`Output::media_in`];
    /// everything else is dropped and counted, never decoded.
    pub fn on_media_packet(&mut self, now: u64, from: DeviceId, datagram: &[u8]) {
        let Some(call) = self.call_of.get(&from).copied() else {
            self.stats.media_from_unknown_peer += 1;
            return;
        };
        // datagram → (maybe) whole sealed frame; nothing is opened until it is complete
        let d = self.defrag.entry(call).or_insert_with(|| Defragmenter::new(1_000));
        let malformed_before = d.stats.malformed;
        let complete = d.push(datagram, now);
        if d.stats.malformed > malformed_before {
            self.stats.media_rejected += 1;
        }
        let Some(wire) = complete else {
            return;
        };
        let wire = wire.as_slice();
        let Some(keys) = self.keys.get_mut(&call) else {
            self.stats.media_rejected += 1;
            return;
        };
        match keys.open(wire) {
            Ok(f) => {
                self.out.media_in.push((call, MediaIn { stream: f.stream, seq: f.seq, timestamp: f.timestamp, payload: f.plaintext }));
                self.mgr.media_event(now, call, MediaEvent::PacketReceived); // liveness evidence
                self.process(now);
            }
            Err(_) => self.stats.media_rejected += 1,
        }
    }

    fn flush(&mut self, now: u64) {
        for o in self.sched.poll(now) {
            if o.bytes.len() <= 16 {
                continue;
            }
            let to = DeviceId::from_uuid(uuid_from(&o.bytes[..16]));
            self.out.media.push((to, o.bytes[16..].to_vec()));
        }
    }

    // ───────────────────────────────────────────────────────────── time

    pub fn poll(&mut self, now: u64) {
        self.mgr.poll(now);
        self.process(now);
        for d in self.defrag.values_mut() {
            d.poll(now);
        }
        let due: Vec<CallId> = self.retire_at.iter().filter(|(_, t)| *t <= now).map(|(c, _)| *c).collect();
        self.retire_at.retain(|(_, t)| *t > now);
        for c in due {
            if let Some(k) = self.keys.get_mut(&c) {
                k.retire_previous();
            }
        }
        self.flush(now);
        self.retry_store();
    }

    pub fn next_deadline(&self) -> Option<u64> {
        let r = self.retire_at.iter().map(|(_, t)| *t).min();
        match (self.mgr.next_deadline(), r) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    // ───────────────────────────────────────────────────────────── effect processing

    fn refresh_peers(&mut self) {
        for v in self.mgr.snapshot() {
            if let Some(p) = v.peer_device {
                if v.state.is_established() {
                    self.peer_of.insert(v.call_id, p);
                    self.call_of.insert(p, v.call_id);
                }
            }
        }
    }

    fn process(&mut self, now: u64) {
        // Handling an effect can produce more (a revalidation answer, an ending): loop to quiescence.
        for _ in 0..64 {
            self.refresh_peers();
            let effects = self.mgr.take_effects();
            if effects.is_empty() {
                break;
            }
            for e in effects {
                self.handle(now, e);
            }
        }
        self.refresh_peers();
    }

    fn handle(&mut self, now: u64, e: Effect) {
        match e {
            Effect::Send(frame) => {
                if let Ok(bytes) = frame.encode() {
                    self.out.signals.push((frame.to, bytes));
                }
            }
            Effect::Event(c, ev) => self.out.ui.push(UiEvent::Call(c, ev)),
            Effect::RingIncoming { call, from, kind, silent, waiting } => self.out.ui.push(UiEvent::Incoming { call, from, kind, silent, waiting }),
            Effect::StopRinging(c) => self.out.ui.push(UiEvent::StopRinging(c)),
            Effect::Media(c, a) => self.out.actions.push((c, a)),
            Effect::Security(c, a) => self.security_action(now, c, a),
            Effect::Teardown(c, step) => {
                self.out.teardown.push((c, step));
                match step {
                    TeardownStep::CloseMediaStreams => {
                        self.closing.insert(c);
                        if self.auto_teardown {
                            self.mgr.teardown_complete(now, c);
                        }
                    }
                    TeardownStep::ReleaseTransport => self.release(c),
                    _ => {}
                }
            }
            Effect::History(h) => self.persist(StoreOp::History(h)),
            Effect::Missed(m) => {
                self.out.ui.push(UiEvent::Missed(m.clone()));
                self.persist(StoreOp::Missed(m));
            }
            Effect::JournalUpsert(j) => self.persist(StoreOp::JournalUpsert(j)),
            Effect::JournalRemove(c) => self.persist(StoreOp::JournalRemove(c)),
        }
    }

    fn security_action(&mut self, now: u64, call: CallId, action: SecurityAction) {
        let peer = self.mgr.view(call).and_then(|v| v.peer_device);
        match action {
            SecurityAction::DeriveKeys { session } => {
                if let Some(k) = self.keys.get_mut(&call) {
                    k.rebind(session, transport_binding(call)); // reconnect: same master, fresh keys
                } else if let Some(peer) = peer {
                    match self.security.derive_keys(call, peer, session, transport_binding(call)) {
                        Ok(k) => {
                            self.keys.insert(call, k);
                        }
                        Err(_) => self.mgr.security_event(now, call, SecurityEvent::IdentityMismatch),
                    }
                } else {
                    self.mgr.security_event(now, call, SecurityEvent::IdentityMismatch);
                }
            }
            SecurityAction::Rekey { epoch } => match self.keys.get_mut(&call) {
                Some(k) => match k.ratchet_to(epoch) {
                    Ok(()) => self.retire_at.push((call, now + RETIRE_PREVIOUS_AFTER_MS)),
                    Err(_) => self.mgr.security_event(now, call, SecurityEvent::RekeyFailed),
                },
                None => self.mgr.security_event(now, call, SecurityEvent::RekeyFailed),
            },
            SecurityAction::Revalidate => {
                let bad = peer.is_none_or(|p| self.directory.is_revoked(p)) || self.directory.is_revoked(self.local);
                self.mgr.security_event(now, call, if bad { SecurityEvent::RevalidationFailed } else { SecurityEvent::Revalidated });
            }
        }
    }

    fn release(&mut self, call: CallId) {
        self.keys.remove(&call); // CallKeys zeroizes on drop
        self.defrag.remove(&call);
        self.security.forget_call(call);
        if let Some(p) = self.peer_of.remove(&call) {
            self.call_of.remove(&p);
        }
        self.retire_at.retain(|(c, _)| *c != call);
        self.closing.remove(&call);
    }

    // ───────────────────────────────────────────────────────────── persistence

    fn persist(&mut self, op: StoreOp) {
        if self.pending_store.is_empty() && self.apply(&op).is_ok() {
            return;
        }
        if self.pending_store.len() >= MAX_PENDING_STORE {
            self.pending_store.pop_front();
            tracing::warn!("call store backlog full: dropping the oldest pending record");
        }
        self.pending_store.push_back(op);
    }

    fn apply(&mut self, op: &StoreOp) -> Result<(), ()> {
        let Some(store) = &self.store else { return Ok(()) };
        let r = match op {
            StoreOp::History(h) => store.record_history(h),
            StoreOp::Missed(m) => store.record_missed(m),
            StoreOp::JournalUpsert(j) => store.journal_upsert(j),
            StoreOp::JournalRemove(c) => store.journal_remove(*c),
        };
        r.map_err(|e| {
            self.stats.store_failures += 1;
            tracing::warn!(%e, "call store write failed; will retry");
        })
    }

    fn retry_store(&mut self) {
        while let Some(op) = self.pending_store.pop_front() {
            if self.apply(&op).is_err() {
                self.pending_store.push_front(op);
                break;
            }
        }
    }

    /// Fragments received for frames that never completed, per call (loss the frame-level repair sees).
    pub fn incomplete_frames_dropped(&self, call: CallId) -> u64 {
        self.defrag.get(&call).map_or(0, |d| d.stats.timed_out)
    }

    pub fn pending_store_len(&self) -> usize {
        self.pending_store.len()
    }
}

fn uuid_from(b: &[u8]) -> uuid::Uuid {
    let mut a = [0u8; 16];
    a.copy_from_slice(b);
    uuid::Uuid::from_bytes(a)
}
