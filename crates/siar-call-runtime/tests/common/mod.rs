#![allow(dead_code)]
use std::sync::{Arc, Mutex};

use siar_call_adapters::{CallDirectory, CallStore};
use siar_call_coordinator::{Coordinator, CoordinatorConfig};
use siar_call_core::testkit::caps_video;
use siar_call_core::*;
use siar_call_io::{CallLink, LinkEvent};
use siar_call_runtime::{spawn, CallHandle, CodecProvider, DefaultCodecs, MediaDevices, RuntimeConfig};
use siar_call_security::{DeviceCallSecurity, HistoryVault};
use siar_calls::scheduler::SchedulerConfig;
use siar_crypto::{DeviceIdentity, PeerTrustState};
use siar_domain::{AccountId, DeviceId};
use siar_identity_multidevice::{DeviceCapabilitySet, DeviceCertificate, DeviceDirectory as SignedDirectory, DeviceDirectoryEntry, DeviceEndpoint, DeviceStatus, RootIdentityKey};
use siar_media_core::capability::Resolution;
use siar_media_core::{DecodedVideoFrame, RawVideoFrame};
use siar_storage::StoolapCallRecordRepository;
use tokio::sync::mpsc;
use tokio::time::{Duration, Instant};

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
    pub fn directory(&self, generation: u64, endpoints: Vec<Vec<u8>>) -> SignedDirectory {
        let cert = DeviceCertificate::issue(&self.root, self.account, self.device, self.ident.verifying_key().to_bytes(), 1_000, None, DeviceCapabilitySet::ALL, generation);
        SignedDirectory::sign(&self.root, self.account, generation, vec![DeviceDirectoryEntry {
            device_id: self.device, certificate: cert, status: DeviceStatus::Active, transport_endpoints: endpoints.into_iter().map(DeviceEndpoint).collect(),
        }])
    }
}

pub fn directory_for(ids: &[&Identity], endpoints: &[Vec<u8>]) -> Arc<CallDirectory> {
    let clock: Arc<dyn Fn() -> u64 + Send + Sync> = Arc::new(|| 5_000_000);
    let dir = Arc::new(CallDirectory::new(clock));
    for (i, id) in ids.iter().enumerate() {
        let ep = endpoints.get(i).cloned().map(|e| vec![e]).unwrap_or_default();
        dir.accept_directory(id.directory(1, ep), &id.root.root_public_key()).unwrap();
        dir.set_trust(id.account, PeerTrustState::Trusted);
    }
    dir
}

#[derive(Default)]
pub struct DevState {
    pub audio_open: bool,
    pub camera: Option<(u32, u32)>,
    pub played: Vec<i16>,
    pub rendered: u64,
    pub muted: bool,
    pub closed: u32,
    pub route: Option<AudioRoute>,
    phase: f32,
    next_audio: Option<Instant>,
    frame_no: u64,
}

pub struct FakeDevices {
    pub st: Arc<Mutex<DevState>>,
    tone_hz: f32,
}

impl FakeDevices {
    pub fn new(tone_hz: f32) -> (Self, Arc<Mutex<DevState>>) {
        let st = Arc::new(Mutex::new(DevState::default()));
        (Self { st: st.clone(), tone_hz }, st)
    }
}

impl MediaDevices for FakeDevices {
    fn start_audio(&mut self) {
        let mut s = self.st.lock().unwrap();
        s.audio_open = true;
        s.next_audio.get_or_insert_with(Instant::now);
    }
    fn pull_audio(&mut self) -> Option<Vec<i16>> {
        let mut s = self.st.lock().unwrap();
        if !s.audio_open || s.next_audio.is_none_or(|n| Instant::now() < n) {
            return None;
        }
        s.next_audio = s.next_audio.map(|n| n + Duration::from_millis(20));
        let step = std::f32::consts::TAU * self.tone_hz / 48_000.0;
        let mut ph = s.phase;
        let frame = (0..960).map(|_| { ph += step; (ph.sin() * 0.3 * 32767.0) as i16 }).collect();
        s.phase = ph % std::f32::consts::TAU;
        Some(frame)
    }
    fn push_audio(&mut self, pcm: &[i16]) {
        let mut s = self.st.lock().unwrap();
        s.played.extend_from_slice(pcm);
        let excess = s.played.len().saturating_sub(96_000);
        s.played.drain(..excess);
    }
    fn set_muted(&mut self, m: bool) {
        self.st.lock().unwrap().muted = m;
    }
    fn set_route(&mut self, r: AudioRoute) {
        self.st.lock().unwrap().route = Some(r);
    }
    fn start_camera(&mut self, w: u32, h: u32, _fps: u16) {
        self.st.lock().unwrap().camera = Some((w, h));
    }
    fn stop_camera(&mut self) {
        self.st.lock().unwrap().camera = None;
    }
    fn pull_video(&mut self) -> Option<RawVideoFrame> {
        let mut s = self.st.lock().unwrap();
        let (w, h) = s.camera?;
        s.frame_no += 1;
        let n = s.frame_no;
        let (y, u, v) = RawVideoFrame::expected_plane_sizes(Resolution::new(w, h));
        Some(RawVideoFrame {
            resolution: Resolution::new(w, h),
            y_plane: (0..y).map(|i| (((i % w as usize) as u64 * 3 + n * 5) % 200) as u8 + 20).collect(),
            u_plane: vec![128; u], v_plane: vec![128; v], timestamp_micros: n * 33_333,
        })
    }
    fn render(&mut self, _f: DecodedVideoFrame) {
        self.st.lock().unwrap().rendered += 1;
    }
    fn close(&mut self) {
        let mut s = self.st.lock().unwrap();
        s.closed += 1;
        s.audio_open = false;
        s.camera = None;
        s.next_audio = None;
    }
}

/// Fraction of the signal's power at `hz` (Goertzel).
pub fn tone_strength(pcm: &[i16], hz: f32) -> f64 {
    if pcm.len() < 960 {
        return 0.0;
    }
    let w = std::f64::consts::TAU * f64::from(hz) / 48_000.0;
    let (mut s1, mut s2) = (0.0f64, 0.0f64);
    let c = 2.0 * w.cos();
    for x in pcm {
        let s = f64::from(*x) + c * s1 - s2;
        s2 = s1;
        s1 = s;
    }
    let power = s1 * s1 + s2 * s2 - c * s1 * s2;
    let total: f64 = pcm.iter().map(|x| f64::from(*x).powi(2)).sum::<f64>() * pcm.len() as f64 / 2.0;
    if total == 0.0 { 0.0 } else { power / total }
}

pub struct NoVideoCodecs;
impl CodecProvider for NoVideoCodecs {
    fn video(&self, _: siar_call_protocol::WireVideoCodec, _: u32, _: u32, _: u16) -> Result<siar_call_runtime::CodecPair, String> {
        Err("no such codec on this machine".into())
    }
}

pub struct Peer {
    pub id: Identity,
    pub handle: CallHandle,
    pub dev: Arc<Mutex<DevState>>,
    pub repo: Arc<StoolapCallRecordRepository>,
}

impl Peer {
    pub fn store(&self) -> CallStore {
        CallStore::new(self.repo.clone(), HistoryVault::from_identity(&self.id.ident))
    }
}

pub fn make_peer(dir: &Arc<CallDirectory>, id: Identity, link: Arc<dyn CallLink>, rx: mpsc::Receiver<LinkEvent>, tone: f32, codecs: Option<Box<dyn CodecProvider>>) -> Peer {
    let sec = Arc::new(DeviceCallSecurity::new(id.ident.clone(), id.device, dir.clone(), 1));
    let repo = Arc::new(StoolapCallRecordRepository::new(siar_storage::open_in_memory().unwrap()));
    let store = CallStore::new(repo.clone(), HistoryVault::from_identity(&id.ident));
    let cfg = CoordinatorConfig { auto_teardown: false, scheduler: SchedulerConfig { rate_bps: 20_000_000, burst_bytes: 64 * 1024, ..Default::default() }, ..Default::default() };
    let coord = Coordinator::new(id.device, cfg, caps_video(), sec, dir.clone(), dir.clone(), Some(store), 5_000_000);
    let (devices, dev) = FakeDevices::new(tone);
    let codecs = codecs.unwrap_or_else(|| Box::new(DefaultCodecs::new(Arc::new(siar_media_hw::BackendRegistry::new()), 64, 64, 200_000)));
    let rt = RuntimeConfig { camera: (64, 64), ..Default::default() };
    let handle = spawn(rt, coord, link, rx, Box::new(devices), codecs);
    Peer { id, handle, dev, repo }
}

pub async fn is_state(h: &CallHandle, call: siar_call_protocol::CallId, s: CallState) -> bool {
    h.snapshot().await.iter().any(|v| v.call_id == call && v.state == s)
}

pub async fn wait_state(h: &CallHandle, call: siar_call_protocol::CallId, s: CallState, max_ms: u64) -> bool {
    for _ in 0..(max_ms / 50) {
        if is_state(h, call, s).await {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    false
}

pub async fn ring_and_accept(h: &CallHandle) -> siar_call_protocol::CallId {
    for _ in 0..200 {
        if let Some(v) = h.snapshot().await.into_iter().find(|v| v.state == CallState::RingingIncoming) {
            h.command(v.call_id, CallCommand::Accept).await.unwrap();
            return v.call_id;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("never rang");
}
