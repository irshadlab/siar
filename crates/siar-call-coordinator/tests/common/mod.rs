//! Deterministic whole-stack simulation: real identities, signed directory, handshake, keys,
//! encrypted storage and scheduler on both ends; only the clock and the network are simulated.
#![allow(dead_code)]

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use siar_call_adapters::{CallDirectory, CallStore};
use siar_call_coordinator::video::VideoPlane;
use siar_call_coordinator::{Coordinator, CoordinatorConfig, MediaIn, UiEvent};
use siar_call_core::testkit::caps_video;
use siar_call_core::*;
use siar_call_protocol::*;
use siar_call_security::{DeviceCallSecurity, HistoryVault};
use siar_calls::scheduler::{Class, SchedulerConfig};
use siar_crypto::{DeviceIdentity, PeerTrustState};
use siar_domain::{AccountId, DeviceId};
use siar_identity_multidevice::{DeviceCapabilitySet, DeviceCertificate, DeviceDirectory as SignedDirectory, DeviceDirectoryEntry, DeviceStatus, RootIdentityKey};
use siar_media_core::capability::Resolution;
use siar_media_core::{DecodeError, DecodedVideoFrame, EncodeError, EncodedVideoFrame, RawVideoFrame, VideoCodec, VideoDecoder, VideoEncoder};
use siar_storage::{CallRecordRepository, StoolapCallRecordRepository};

// ───────────────────────────────────────────────────────────────── fake codec

/// Frame = [n:u32][key:u8][padding]. A delta frame only decodes if the previous frame did, like a
/// real decoder with a missing reference.
pub struct FakeEnc {
    n: u32,
    force: bool,
    pub key_every: u32,
    pub key_bytes: usize,
    pub delta_bytes: usize,
}

impl FakeEnc {
    pub fn new(key_every: u32, key_bytes: usize, delta_bytes: usize) -> Self {
        Self { n: 0, force: false, key_every, key_bytes, delta_bytes }
    }
}

impl VideoEncoder for FakeEnc {
    fn codec(&self) -> VideoCodec {
        VideoCodec::Av1
    }
    fn encode(&mut self, f: &RawVideoFrame) -> Result<EncodedVideoFrame, EncodeError> {
        let key = std::mem::take(&mut self.force) || self.n == 0 || (self.key_every > 0 && self.n.is_multiple_of(self.key_every));
        let mut d = self.n.to_le_bytes().to_vec();
        d.push(u8::from(key));
        d.resize(if key { self.key_bytes } else { self.delta_bytes }, 0xAB);
        self.n += 1;
        Ok(EncodedVideoFrame { codec: VideoCodec::Av1, data: d, is_keyframe: key, timestamp_micros: f.timestamp_micros })
    }
    fn request_keyframe(&mut self) {
        self.force = true;
    }
}

#[derive(Default)]
pub struct FakeDec {
    last: Option<u32>,
}

impl VideoDecoder for FakeDec {
    fn codec(&self) -> VideoCodec {
        VideoCodec::Av1
    }
    fn decode(&mut self, f: &EncodedVideoFrame) -> Result<DecodedVideoFrame, DecodeError> {
        let n = u32::from_le_bytes(f.data[..4].try_into().unwrap());
        let key = f.data[4] == 1;
        if !key && self.last.is_none_or(|l| l + 1 != n) {
            return Err(DecodeError::MalformedBitstream("missing reference".into()));
        }
        self.last = Some(n);
        let (y, u, v) = RawVideoFrame::expected_plane_sizes(Resolution::new(16, 16));
        Ok(DecodedVideoFrame { frame: RawVideoFrame { resolution: Resolution::new(16, 16), y_plane: vec![(n % 250) as u8; y], u_plane: vec![128; u], v_plane: vec![128; v], timestamp_micros: u64::from(n) } })
    }
}

pub fn raw_frame(n: u64) -> RawVideoFrame {
    let (y, u, v) = RawVideoFrame::expected_plane_sizes(Resolution::new(16, 16));
    RawVideoFrame { resolution: Resolution::new(16, 16), y_plane: vec![(n % 250) as u8; y], u_plane: vec![128; u], v_plane: vec![128; v], timestamp_micros: n * 33_333 }
}

// ───────────────────────────────────────────────────────────────── identities

pub struct Identity {
    pub root: RootIdentityKey,
    pub account: AccountId,
    pub device: DeviceId,
    pub ident: Arc<DeviceIdentity>,
}

impl Identity {
    pub fn new() -> Self {
        Self { root: RootIdentityKey::generate(), account: AccountId::new(), device: DeviceId::new(), ident: Arc::new(DeviceIdentity::generate()) }
    }
    pub fn directory(&self, generation: u64, status: DeviceStatus) -> SignedDirectory {
        let cert = DeviceCertificate::issue(&self.root, self.account, self.device, self.ident.verifying_key().to_bytes(), 1_000, None, DeviceCapabilitySet::ALL, generation);
        SignedDirectory::sign(&self.root, self.account, generation, vec![DeviceDirectoryEntry { device_id: self.device, certificate: cert, status, transport_endpoints: vec![] }])
    }
}

/// A repository that can be made to fail, to prove nothing is lost during a storage outage.
pub struct Flaky {
    pub inner: Arc<StoolapCallRecordRepository>,
    pub fail: std::sync::atomic::AtomicBool,
}

impl CallRecordRepository for Flaky {
    fn put(&self, c: &str, k: &str, s: &str) -> Result<(), siar_storage::StorageError> {
        if self.fail.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(siar_storage::StorageError::Backend("disk full".into()));
        }
        self.inner.put(c, k, s)
    }
    fn list(&self, k: &str) -> Result<Vec<(String, String)>, siar_storage::StorageError> {
        self.inner.list(k)
    }
    fn delete(&self, c: &str, k: &str) -> Result<(), siar_storage::StorageError> {
        if self.fail.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(siar_storage::StorageError::Backend("disk full".into()));
        }
        self.inner.delete(c, k)
    }
    fn delete_call(&self, c: &str) -> Result<(), siar_storage::StorageError> {
        self.inner.delete_call(c)
    }
    fn delete_kind(&self, k: &str) -> Result<(), siar_storage::StorageError> {
        self.inner.delete_kind(k)
    }
}

// ───────────────────────────────────────────────────────────────── nodes and network

pub struct Node {
    pub id: Identity,
    pub coord: Coordinator,
    pub planes: HashMap<CallId, VideoPlane>,
    pub ui: Vec<UiEvent>,
    pub actions: Vec<(u64, CallId, MediaAction)>,
    pub audio_latency_ms: Vec<u64>,
    pub audio_sent: u64,
    pub repo: Arc<Flaky>,
    audio_on: HashSet<CallId>,
    audio_paused: HashSet<CallId>,
    pub send_video: bool,
    pub video_gen: Option<CodecFactory>,
    pub received_unknown: u64,
}

impl Node {
    pub fn store(&self) -> CallStore {
        CallStore::new(self.repo.clone(), HistoryVault::from_identity(&self.id.ident))
    }
}

#[derive(Clone, Copy)]
pub struct Uplink {
    pub rate_bps: Option<u64>,
    busy_until: u64,
}

pub struct Sim {
    pub now: u64,
    pub nodes: Vec<Node>,
    pub dir: Arc<CallDirectory>,
    pub prop_ms: u64,
    pub loss_pct: u64,
    pub blocked: bool,
    pub uplinks: Vec<Uplink>,
    sig: Vec<(u64, usize, DeviceId, Vec<u8>)>,
    media: Vec<(u64, usize, DeviceId, Vec<u8>)>,
    local: Vec<(u64, usize, CallId)>,
    rng: u64,
    last_capture: u64,
    last_audio: u64,
    frame_no: u64,
    pub media_dropped_by_link: u64,
}

pub type CodecPair = (Box<dyn VideoEncoder>, Box<dyn VideoDecoder>);
pub type CodecFactory = Box<dyn Fn() -> CodecPair>;

impl Sim {
    /// Two devices, each its own account, both certified and trusted; `sched`: the egress
    /// scheduler config for both (a huge rate turns the scheduler into a plain FIFO).
    pub fn new(seed: u64, sched: SchedulerConfig, uplink_bps: Option<u64>, codec: impl Fn() -> CodecFactory) -> Self {
        let now = 5_000_000;
        let clock: Arc<dyn Fn() -> u64 + Send + Sync> = Arc::new(|| 5_000_000);
        let dir = Arc::new(CallDirectory::new(clock));
        let mut nodes = Vec::new();
        let ids = [Identity::new(), Identity::new()];
        for id in &ids {
            dir.accept_directory(id.directory(1, DeviceStatus::Active), &id.root.root_public_key()).unwrap();
            dir.set_trust(id.account, PeerTrustState::Trusted);
        }
        for id in ids {
            let sec = Arc::new(DeviceCallSecurity::new(id.ident.clone(), id.device, dir.clone(), 1));
            let repo = Arc::new(Flaky { inner: Arc::new(StoolapCallRecordRepository::new(siar_storage::open_in_memory().unwrap())), fail: Default::default() });
            let store = CallStore::new(repo.clone(), HistoryVault::from_identity(&id.ident));
            let cfg = CoordinatorConfig { scheduler: sched.clone(), auto_teardown: true, ..Default::default() };
            let coord = Coordinator::new(id.device, cfg, caps_video(), sec, dir.clone(), dir.clone(), Some(store), now);
            nodes.push(Node {
                id, coord, planes: HashMap::new(), ui: vec![], actions: vec![], audio_latency_ms: vec![], audio_sent: 0, repo,
                audio_on: HashSet::new(), audio_paused: HashSet::new(), send_video: true, video_gen: Some(codec()), received_unknown: 0,
            });
        }
        Self {
            now, nodes, dir, prop_ms: 20, loss_pct: 0, blocked: false,
            uplinks: vec![Uplink { rate_bps: uplink_bps, busy_until: 0 }; 2],
            sig: vec![], media: vec![], local: vec![], rng: seed | 1, last_capture: now, last_audio: now, frame_no: 0, media_dropped_by_link: 0,
        }
    }

    fn rand(&mut self) -> u64 {
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 7;
        self.rng ^= self.rng << 17;
        self.rng
    }

    pub fn device(&self, n: usize) -> DeviceId {
        self.nodes[n].id.device
    }

    pub fn node_of(&self, d: DeviceId) -> Option<usize> {
        self.nodes.iter().position(|n| n.id.device == d)
    }

    pub fn call(&mut self, from: usize, to: usize, kind: CallKind) -> CallId {
        let peer = self.nodes[to].id.account;
        let now = self.now;
        let id = self.nodes[from].coord.start_call(now, peer, kind).unwrap();
        self.drain(from);
        id
    }

    pub fn answer(&mut self, who: usize) -> CallId {
        assert!(self.run_until(5_000, |s| s.nodes[who].coord.snapshot().iter().any(|v| v.state == CallState::RingingIncoming)), "callee never rang");
        let id = self.nodes[who].coord.snapshot().iter().find(|v| v.state == CallState::RingingIncoming).unwrap().call_id;
        let now = self.now;
        self.nodes[who].coord.command(now, id, CallCommand::Accept).unwrap();
        self.drain(who);
        id
    }

    pub fn connect(&mut self, a: usize, b: usize, kind: CallKind) -> CallId {
        let id = self.call(a, b, kind);
        self.answer(b);
        assert!(self.run_until(15_000, |s| s.state(a, id) == Some(CallState::Active) && s.state(b, id) == Some(CallState::Active)), "call never became Active: {:?} / {:?}", self.state(a, id), self.state(b, id));
        id
    }

    pub fn state(&self, n: usize, id: CallId) -> Option<CallState> {
        self.nodes[n].coord.view(id).map(|v| v.state)
    }

    pub fn cmd(&mut self, n: usize, id: CallId, c: CallCommand) -> Result<(), CallError> {
        let now = self.now;
        let r = self.nodes[n].coord.command(now, id, c);
        self.drain(n);
        r
    }

    pub fn run_until(&mut self, max_ms: u64, mut cond: impl FnMut(&Sim) -> bool) -> bool {
        let end = self.now + max_ms;
        while self.now < end {
            if cond(self) {
                return true;
            }
            self.run(10);
        }
        cond(self)
    }

    fn transmit(&mut self, from: usize, bytes: usize) -> Option<u64> {
        let now = self.now;
        let up = &mut self.uplinks[from];
        let Some(rate) = up.rate_bps else { return Some(now + self.prop_ms) };
        let start = up.busy_until.max(now);
        let ser = (bytes as u64 * 8 * 1000).div_ceil(rate.max(1));
        let done = start + ser;
        if done - now > 3_000 {
            return None; // bufferbloat limit: the queue in the network overflowed
        }
        up.busy_until = done;
        Some(done + self.prop_ms)
    }

    /// Route one node's outputs and run what depends on them.
    pub fn drain(&mut self, n: usize) {
        for _ in 0..8 {
            let out = self.nodes[n].coord.take_output();
            if out.signals.is_empty() && out.media.is_empty() && out.actions.is_empty() && out.media_in.is_empty() && out.ui.is_empty() && out.teardown.is_empty() {
                break;
            }
            let now = self.now;
            for (to, bytes) in out.signals {
                if let Some(t) = self.node_of(to) {
                    if !self.blocked {
                        self.sig.push((now + 10, t, self.nodes[n].id.device, bytes));
                    }
                }
            }
            for (to, bytes) in out.media {
                let Some(t) = self.node_of(to) else { continue };
                let lost = self.rand() % 100 < self.loss_pct;
                match self.transmit(n, bytes.len()) {
                    Some(at) if !self.blocked && !lost => self.media.push((at, t, self.nodes[n].id.device, bytes)),
                    Some(_) => {}
                    None => self.media_dropped_by_link += 1,
                }
            }
            for (c, a) in out.actions {
                self.nodes[n].actions.push((now, c, a.clone()));
                self.on_action(n, c, &a);
            }
            for (c, m) in out.media_in {
                self.on_media_in(n, c, m);
            }
            self.nodes[n].ui.extend(out.ui);
        }
    }

    fn plane(&mut self, n: usize, c: CallId) -> &mut VideoPlane {
        let node = &mut self.nodes[n];
        let gen = node.video_gen.as_ref().expect("codec factory");
        node.planes.entry(c).or_insert_with(|| {
            let (e, d) = gen();
            VideoPlane::new(c, e, d)
        })
    }

    fn on_action(&mut self, n: usize, c: CallId, a: &MediaAction) {
        let now = self.now;
        match a {
            MediaAction::StartAudio(_) => {
                self.nodes[n].audio_on.insert(c);
                self.local.push((now + 20, n, c));
            }
            MediaAction::SetMicMuted(true) | MediaAction::HoldMedia => {
                self.nodes[n].audio_paused.insert(c);
            }
            MediaAction::SetMicMuted(false) | MediaAction::ResumeMedia => {
                self.nodes[n].audio_paused.remove(&c);
            }
            MediaAction::RequestKeyframe => {
                if self.nodes[n].planes.contains_key(&c) {
                    self.with_plane(n, c, |p, co, now| p.send_keyframe_request(now, co));
                }
                return;
            }
            _ => {}
        }
        if matches!(a, MediaAction::StartVideo(_) | MediaAction::ResumeVideo | MediaAction::StopVideo | MediaAction::PauseVideo | MediaAction::HoldMedia | MediaAction::ResumeMedia | MediaAction::ResetJitter | MediaAction::NewSession(_) | MediaAction::SwitchVideoCodec(_)) {
            self.plane(n, c).on_action(a);
        }
    }

    fn with_plane(&mut self, n: usize, c: CallId, f: impl FnOnce(&mut VideoPlane, &mut Coordinator, u64)) {
        let now = self.now;
        let node = &mut self.nodes[n];
        if let Some(p) = node.planes.get_mut(&c) {
            f(p, &mut node.coord, now);
        }
    }

    fn on_media_in(&mut self, n: usize, c: CallId, m: MediaIn) {
        let now = self.now;
        match m.stream {
            StreamKind::Audio => {
                let sent = u64::from_le_bytes(m.payload[..8].try_into().unwrap());
                self.nodes[n].audio_latency_ms.push(now - sent);
            }
            StreamKind::Video | StreamKind::Control => {
                self.plane(n, c);
                let node = &mut self.nodes[n];
                let p = node.planes.get_mut(&c).unwrap();
                p.on_media_in(now, m, &mut node.coord);
            }
            StreamKind::ScreenShare => {}
        }
    }

    /// Advance virtual time by `ms` in 10 ms slices.
    pub fn run(&mut self, ms: u64) {
        let end = self.now + ms;
        while self.now < end {
            self.now += 10;
            let now = self.now;
            // network deliveries
            let mut due: Vec<(u64, usize, DeviceId, Vec<u8>)> = Vec::new();
            self.sig.retain(|i| if i.0 <= now { due.push(i.clone()); false } else { true });
            due.sort_by_key(|d| d.0);
            for (_, to, from, bytes) in due {
                self.nodes[to].coord.on_signal(now, from, &bytes);
                self.drain(to);
            }
            let mut due: Vec<(u64, usize, DeviceId, Vec<u8>)> = Vec::new();
            self.media.retain(|i| if i.0 <= now { due.push(i.clone()); false } else { true });
            due.sort_by_key(|d| d.0);
            for (_, to, from, bytes) in due {
                self.nodes[to].coord.on_media_packet(now, from, &bytes);
                self.drain(to);
            }
            // media layer: local readiness after StartAudio
            let ready: Vec<_> = self.local.iter().filter(|l| l.0 <= now).cloned().collect();
            self.local.retain(|l| l.0 > now);
            for (_, n, c) in ready {
                self.nodes[n].coord.on_media_event(now, c, MediaEvent::LocalReady);
                self.nodes[n].coord.on_transport_event(now, c, TransportEvent::Connected);
                self.drain(n);
            }
            // capture and audio
            if now >= self.last_audio + 20 {
                self.last_audio += 20;
                self.send_audio();
            }
            if now >= self.last_capture + 33 {
                self.last_capture += 33;
                self.frame_no += 1;
                self.capture();
            }
            for n in 0..self.nodes.len() {
                let calls: Vec<CallId> = self.nodes[n].planes.keys().copied().collect();
                for c in calls {
                    self.with_plane(n, c, |p, co, now| p.tick(now, co));
                }
                self.nodes[n].coord.poll(now);
                self.drain(n);
            }
        }
    }

    fn send_audio(&mut self) {
        let now = self.now;
        for n in 0..self.nodes.len() {
            let calls: Vec<CallId> = self.nodes[n].audio_on.iter().copied().collect();
            for c in calls {
                let active = matches!(self.nodes[n].coord.view(c).map(|v| v.state), Some(CallState::Active));
                if !active || self.nodes[n].audio_paused.contains(&c) {
                    continue;
                }
                let mut payload = now.to_le_bytes().to_vec();
                payload.resize(68, 0x55);
                if self.nodes[n].coord.send_media(now, c, StreamKind::Audio, Class::Audio, (now / 20) as u32, &payload).is_ok() {
                    self.nodes[n].audio_sent += 1;
                }
                self.drain(n);
            }
        }
    }

    fn capture(&mut self) {
        let f = raw_frame(self.frame_no);
        for n in 0..self.nodes.len() {
            if !self.nodes[n].send_video {
                continue;
            }
            let calls: Vec<CallId> = self.nodes[n].planes.keys().copied().collect();
            for c in calls {
                let active = matches!(self.nodes[n].coord.view(c).map(|v| v.state), Some(CallState::Active));
                if active {
                    self.with_plane(n, c, |p, co, now| p.capture(now, &f, co));
                    self.drain(n);
                }
            }
        }
    }

    /// Simulate a crash and restart of device `n`: the old coordinator is dropped *without ending
    /// its calls*; a new one is built over the same durable store, as the app would at startup.
    pub fn restart(&mut self, n: usize) {
        let id = &self.nodes[n].id;
        let sec = Arc::new(DeviceCallSecurity::new(id.ident.clone(), id.device, self.dir.clone(), 1));
        let store = CallStore::new(self.nodes[n].repo.clone(), HistoryVault::from_identity(&id.ident));
        let cfg = CoordinatorConfig { auto_teardown: true, ..Default::default() };
        let coord = Coordinator::new(id.device, cfg, caps_video(), sec, self.dir.clone(), self.dir.clone(), Some(store), self.now);
        self.nodes[n].coord = coord;
        self.nodes[n].planes.clear();
        self.nodes[n].audio_on.clear();
        self.nodes[n].audio_paused.clear();
    }

    pub fn audio_p99(&self, n: usize) -> u64 {
        let mut v = self.nodes[n].audio_latency_ms.clone();
        v.sort_unstable();
        v.get(v.len().saturating_sub(1).min(v.len() * 99 / 100)).copied().unwrap_or(0)
    }

    pub fn ended(&self, n: usize, id: CallId) -> Option<CallEndReason> {
        self.nodes[n].ui.iter().find_map(|e| match e {
            UiEvent::Call(c, CallEvent::Ended(r)) if *c == id => Some(*r),
            _ => None,
        })
    }
}
