use std::collections::HashMap;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use siar_call_coordinator::video::VideoPlane;
use siar_call_coordinator::{Coordinator, MediaIn, UiEvent};
use siar_call_core::*;
use siar_call_io::{CallLink, LinkEvent};
use siar_call_protocol::{CallId, CallKind, StreamKind, WireVideoCodec};
use siar_calls::scheduler::Class;
use siar_domain::{AccountId, DeviceId};
use siar_media_audio::opus_codec::{AudioChannels, OpusDecoder, OpusEncoder};
use siar_media_core::{AudioDecoder, AudioEncoder};
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio::time::{Duration, Instant};

use crate::{CodecProvider, MediaDevices};

#[derive(Debug, Clone)]
pub struct RuntimeConfig {
    pub tick_ms: u64,
    pub video_fps: u16,
    pub opus_bitrate_bps: i32,
    /// Capture size requested from the camera (the codec provider never exceeds the negotiated bound).
    pub camera: (u32, u32),
    /// Give up probing a path after this many 200 ms attempts.
    pub probe_attempts: u32,
}

impl Default for RuntimeConfig {
    fn default() -> Self {
        Self { tick_ms: 10, video_fps: 30, opus_bitrate_bps: 24_000, camera: (640, 360), probe_attempts: 100 }
    }
}

enum Cmd {
    Start { peer: AccountId, kind: CallKind, reply: oneshot::Sender<Result<CallId, CallError>> },
    Command { call: CallId, cmd: CallCommand, reply: oneshot::Sender<Result<(), CallError>> },
    AcceptWith { call: CallId, action: WaitingAction, reply: oneshot::Sender<Result<(), CallError>> },
    Snapshot { reply: oneshot::Sender<Vec<CallView>> },
    DeviceRevoked(DeviceId),
    /// The OS grants or withdraws permission to open audio devices (CallKit/Android audio focus).
    AudioAllowed(bool),
    MediaEvent(CallId, MediaEvent),
    Shutdown { reply: oneshot::Sender<()> },
}

enum Internal {
    TransportUp(CallId, usize),
}

/// Cheap to clone; the UI holds one.
#[derive(Clone)]
pub struct CallHandle {
    tx: mpsc::Sender<Cmd>,
    ui: broadcast::Sender<UiEvent>,
}

impl CallHandle {
    async fn ask<T>(&self, make: impl FnOnce(oneshot::Sender<T>) -> Cmd) -> Option<T> {
        let (r, rx) = oneshot::channel();
        self.tx.send(make(r)).await.ok()?;
        rx.await.ok()
    }
    pub async fn start_call(&self, peer: AccountId, kind: CallKind) -> Result<CallId, CallError> {
        self.ask(|reply| Cmd::Start { peer, kind, reply }).await.unwrap_or(Err(CallError::ResourceUnavailable))
    }
    pub async fn command(&self, call: CallId, cmd: CallCommand) -> Result<(), CallError> {
        self.ask(|reply| Cmd::Command { call, cmd, reply }).await.unwrap_or(Err(CallError::ResourceUnavailable))
    }
    pub async fn accept_with(&self, call: CallId, action: WaitingAction) -> Result<(), CallError> {
        self.ask(|reply| Cmd::AcceptWith { call, action, reply }).await.unwrap_or(Err(CallError::ResourceUnavailable))
    }
    pub async fn snapshot(&self) -> Vec<CallView> {
        self.ask(|reply| Cmd::Snapshot { reply }).await.unwrap_or_default()
    }
    pub async fn device_revoked(&self, device: DeviceId) {
        let _ = self.tx.send(Cmd::DeviceRevoked(device)).await;
    }
    /// Platform bridge: may the runtime open microphone and speaker right now?
    pub async fn set_audio_allowed(&self, allowed: bool) {
        let _ = self.tx.send(Cmd::AudioAllowed(allowed)).await;
    }
    /// Platform bridge: a permission or media condition the OS reported.
    pub async fn media_event(&self, call: CallId, ev: MediaEvent) {
        let _ = self.tx.send(Cmd::MediaEvent(call, ev)).await;
    }
    pub fn subscribe(&self) -> broadcast::Receiver<UiEvent> {
        self.ui.subscribe()
    }
    /// End every call and stop the runtime.
    pub async fn shutdown(&self) {
        let _ = self.ask(|reply| Cmd::Shutdown { reply }).await;
    }
}

struct CallMedia {
    enc: OpusEncoder,
    dec: OpusDecoder,
    video: Option<VideoPlane>,
    muted: bool,
    held: bool,
    audio_ts: u32,
    probing: bool,
}

struct Runner {
    cfg: RuntimeConfig,
    coord: Coordinator,
    link: Arc<dyn CallLink>,
    devices: Box<dyn MediaDevices>,
    codecs: Box<dyn CodecProvider>,
    media: HashMap<CallId, CallMedia>,
    sig_tx: mpsc::UnboundedSender<(DeviceId, Vec<u8>)>,
    media_tx: mpsc::UnboundedSender<(DeviceId, Vec<u8>)>,
    internal_tx: mpsc::UnboundedSender<Internal>,
    ui: broadcast::Sender<UiEvent>,
    t0: Instant,
    epoch0: u64,
    next_video_ms: u64,
    /// Until the OS says otherwise audio devices may be opened (desktop: always).
    audio_allowed: bool,
    /// Calls whose audio start is waiting for the OS to grant the audio session.
    audio_waiting: Vec<CallId>,
}

/// Start the runtime. `events`: the link's inbound stream. The coordinator must have
/// `auto_teardown = false` (the runner confirms teardown once devices are released).
pub fn spawn(
    cfg: RuntimeConfig,
    coord: Coordinator,
    link: Arc<dyn CallLink>,
    events: mpsc::Receiver<LinkEvent>,
    devices: Box<dyn MediaDevices>,
    codecs: Box<dyn CodecProvider>,
) -> CallHandle {
    let (cmd_tx, cmd_rx) = mpsc::channel(64);
    let (ui, _) = broadcast::channel(256);
    let (sig_tx, mut sig_rx) = mpsc::unbounded_channel::<(DeviceId, Vec<u8>)>();
    let (media_tx, mut media_rx) = mpsc::unbounded_channel::<(DeviceId, Vec<u8>)>();
    let (internal_tx, internal_rx) = mpsc::unbounded_channel();

    // Two egress tasks so a slow signalling dial can never hold up media datagrams.
    let l = link.clone();
    tokio::spawn(async move {
        while let Some((to, bytes)) = sig_rx.recv().await {
            if let Err(e) = l.send_signal(to, bytes).await {
                tracing::debug!(%e, "signalling send failed (the controller retransmits)");
            }
        }
    });
    let l = link.clone();
    tokio::spawn(async move {
        while let Some((to, d)) = media_rx.recv().await {
            let _ = l.send_media(to, d).await;
        }
    });

    let epoch0 = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
    let runner = Runner {
        cfg, coord, link, devices, codecs, media: HashMap::new(), sig_tx, media_tx, internal_tx, ui: ui.clone(),
        t0: Instant::now(), epoch0, next_video_ms: 0, audio_allowed: true, audio_waiting: Vec::new(),
    };
    tokio::spawn(runner.run(cmd_rx, events, internal_rx));
    CallHandle { tx: cmd_tx, ui }
}

impl Runner {
    fn now(&self) -> u64 {
        self.epoch0 + self.t0.elapsed().as_millis() as u64
    }

    async fn run(mut self, mut cmds: mpsc::Receiver<Cmd>, mut events: mpsc::Receiver<LinkEvent>, mut internal: mpsc::UnboundedReceiver<Internal>) {
        let mut tick = tokio::time::interval(Duration::from_millis(self.cfg.tick_ms));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                cmd = cmds.recv() => {
                    let Some(cmd) = cmd else { break };
                    if self.on_cmd(cmd) { break; }
                }
                ev = events.recv() => match ev {
                    Some(e) => self.on_link(e),
                    None => break,
                },
                Some(i) = internal.recv() => self.on_internal(i),
                _ = tick.tick() => self.on_tick(),
            }
            self.pump();
        }
    }

    fn on_cmd(&mut self, cmd: Cmd) -> bool {
        let now = self.now();
        match cmd {
            Cmd::Start { peer, kind, reply } => {
                let _ = reply.send(self.coord.start_call(now, peer, kind));
            }
            Cmd::Command { call, cmd, reply } => {
                let _ = reply.send(self.coord.command(now, call, cmd));
            }
            Cmd::AcceptWith { call, action, reply } => {
                let _ = reply.send(self.coord.accept_with(now, call, action));
            }
            Cmd::Snapshot { reply } => {
                let _ = reply.send(self.coord.snapshot());
            }
            Cmd::DeviceRevoked(d) => self.coord.device_revoked(now, d),
            Cmd::AudioAllowed(allowed) => {
                self.audio_allowed = allowed;
                if allowed {
                    for call in std::mem::take(&mut self.audio_waiting) {
                        self.start_audio(call); // the OS granted the session: now the devices may open
                    }
                }
            }
            Cmd::MediaEvent(call, ev) => self.coord.on_media_event(now, call, ev),
            Cmd::Shutdown { reply } => {
                self.coord.app_shutdown(now);
                self.pump();
                let _ = reply.send(());
                return true;
            }
        }
        false
    }

    fn on_link(&mut self, ev: LinkEvent) {
        let now = self.now();
        match ev {
            LinkEvent::Signal { from, bytes } => self.coord.on_signal(now, from, &bytes),
            LinkEvent::Media { from, datagram } => self.coord.on_media_packet(now, from, &datagram),
            LinkEvent::Lost(device) => {
                let calls: Vec<CallId> = self.coord.snapshot().into_iter().filter(|v| v.peer_device == Some(device) && v.state.is_established()).map(|v| v.call_id).collect();
                for c in calls {
                    self.coord.on_transport_event(now, c, TransportEvent::PathLost);
                    self.probe(c, device); // keep trying to get the path back: the grace window is the limit
                }
            }
        }
    }

    fn on_internal(&mut self, i: Internal) {
        let now = self.now();
        match i {
            Internal::TransportUp(call, mtu) => {
                if let Some(m) = self.media.get_mut(&call) {
                    m.probing = false;
                }
                self.coord.set_mtu(mtu);
                let reconnecting = self.coord.view(call).is_some_and(|v| v.state == CallState::Reconnecting);
                self.coord.on_transport_event(now, call, if reconnecting { TransportEvent::PathRestored } else { TransportEvent::Connected });
            }
        }
    }

    /// Dial/verify the path to `device` in the background and report when it is usable.
    fn probe(&mut self, call: CallId, device: DeviceId) {
        let Some(m) = self.media.get_mut(&call) else { return };
        if m.probing {
            return;
        }
        m.probing = true;
        let (link, tx, attempts) = (self.link.clone(), self.internal_tx.clone(), self.cfg.probe_attempts);
        tokio::spawn(async move {
            for _ in 0..attempts {
                if let Some(mtu) = link.max_datagram(device).await {
                    let _ = tx.send(Internal::TransportUp(call, mtu));
                    return;
                }
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        });
    }

    fn on_tick(&mut self) {
        let now = self.now();
        // audio: whatever the devices captured goes out as Opus, unless muted/held
        while let Some(pcm) = self.devices.pull_audio() {
            for (call, m) in self.media.iter_mut() {
                if m.muted || m.held || self.coord.view(*call).map(|v| v.state) != Some(CallState::Active) {
                    continue;
                }
                if let Ok(pkt) = m.enc.encode(&pcm) {
                    m.audio_ts = m.audio_ts.wrapping_add(1);
                    let _ = self.coord.send_media(now, *call, StreamKind::Audio, Class::Audio, m.audio_ts, &pkt.data);
                }
            }
        }
        // video at the capture rate
        if now >= self.next_video_ms {
            self.next_video_ms = now + 1000 / u64::from(self.cfg.video_fps.max(1));
            if self.media.values().any(|m| m.video.as_ref().is_some_and(VideoPlane::is_sending)) {
                if let Some(frame) = self.devices.pull_video() {
                    for (call, m) in self.media.iter_mut() {
                        if self.coord.view(*call).map(|v| v.state) == Some(CallState::Active) {
                            if let Some(p) = m.video.as_mut() {
                                p.capture(now, &frame, &mut self.coord);
                            }
                        }
                    }
                }
            }
        }
        for m in self.media.values_mut() {
            if let Some(p) = m.video.as_mut() {
                p.tick(now, &mut self.coord);
                for (_, f) in p.take_decoded() {
                    self.devices.render(f);
                }
            }
        }
        self.coord.poll(now);
    }

    /// Drain the coordinator's outputs and act on them, until quiet.
    fn pump(&mut self) {
        for _ in 0..16 {
            let out = self.coord.take_output();
            if out.signals.is_empty() && out.media.is_empty() && out.actions.is_empty() && out.media_in.is_empty() && out.ui.is_empty() && out.teardown.is_empty() {
                return;
            }
            for s in out.signals {
                let _ = self.sig_tx.send(s);
            }
            for m in out.media {
                let _ = self.media_tx.send(m);
            }
            for (call, action) in out.actions {
                self.apply(call, action);
            }
            for (call, m) in out.media_in {
                self.media_in(call, m);
            }
            for ev in out.ui {
                if let UiEvent::Call(call, CallEvent::Accepted) = &ev {
                    if let Some(d) = self.coord.view(*call).and_then(|v| v.peer_device) {
                        self.media.entry(*call).or_insert_with(|| new_media(self.cfg.opus_bitrate_bps));
                        self.probe(*call, d);
                    }
                }
                let _ = self.ui.send(ev);
            }
            let now = self.now();
            for (call, step) in out.teardown {
                if step == TeardownStep::CloseMediaStreams {
                    self.media.remove(&call);
                    self.audio_waiting.retain(|c| *c != call);
                    if self.media.is_empty() {
                        self.devices.close();
                    }
                    self.coord.teardown_complete(now, call);
                }
            }
        }
    }

    fn start_audio(&mut self, call: CallId) {
        let now = self.now();
        self.devices.start_audio();
        self.coord.on_media_event(now, call, MediaEvent::LocalReady);
    }

    fn apply(&mut self, call: CallId, action: MediaAction) {
        let now = self.now();
        let opus = self.cfg.opus_bitrate_bps;
        match &action {
            MediaAction::StartAudio(_) => {
                self.media.entry(call).or_insert_with(|| new_media(opus));
                if self.audio_allowed {
                    self.start_audio(call);
                } else {
                    self.audio_waiting.push(call); // wait for the OS audio session
                }
            }
            MediaAction::StartVideo(v) | MediaAction::SwitchVideoCodec(v) => {
                self.start_video(call, v.codec, v.max_width, v.max_height);
            }
            MediaAction::StartScreenShare(_) => {
                // No capture backend is wired on desktop yet: say so through the controller
                self.coord.on_media_event(now, call, MediaEvent::PermissionDenied(Permission::ScreenCapture));
            }
            MediaAction::SetMicMuted(b) => {
                if let Some(m) = self.media.get_mut(&call) {
                    m.muted = *b;
                }
                self.devices.set_muted(*b);
            }
            MediaAction::HoldMedia => {
                if let Some(m) = self.media.get_mut(&call) {
                    m.held = true;
                    if let Some(p) = m.video.as_mut() {
                        p.on_action(&action);
                    }
                }
            }
            MediaAction::ResumeMedia => {
                if let Some(m) = self.media.get_mut(&call) {
                    m.held = false;
                    if let Some(p) = m.video.as_mut() {
                        p.on_action(&action);
                    }
                }
            }
            MediaAction::SetAudioRoute(r) => self.devices.set_route(*r),
            MediaAction::RequestKeyframe => {
                if let Some(p) = self.media.get_mut(&call).and_then(|m| m.video.as_mut()) {
                    p.send_keyframe_request(now, &mut self.coord);
                }
            }
            MediaAction::StopVideo | MediaAction::PauseVideo | MediaAction::ResumeVideo | MediaAction::ResetJitter | MediaAction::NewSession(_) => {
                if let Some(p) = self.media.get_mut(&call).and_then(|m| m.video.as_mut()) {
                    p.on_action(&action);
                }
                if matches!(action, MediaAction::StopVideo) && !self.media.values().any(|m| m.video.as_ref().is_some_and(VideoPlane::is_sending)) {
                    self.devices.stop_camera();
                }
            }
            MediaAction::StopScreenShare => {}
        }
    }

    fn start_video(&mut self, call: CallId, codec: WireVideoCodec, w: u32, h: u32) {
        let now = self.now();
        match self.codecs.video(codec, w, h, self.cfg.video_fps) {
            Ok((enc, dec)) => {
                let mut plane = VideoPlane::new(call, enc, dec);
                plane.on_action(&MediaAction::ResumeVideo); // sending; the first frame is a keyframe
                if let Some(m) = self.media.get_mut(&call) {
                    m.video = Some(plane);
                }
                let (cw, ch) = (self.cfg.camera.0.min(w), self.cfg.camera.1.min(h));
                self.devices.start_camera(cw, ch, self.cfg.video_fps);
            }
            Err(e) => {
                tracing::warn!(error = %e, ?codec, "video codec could not be built; asking the controller to fall back");
                self.coord.on_media_event(now, call, MediaEvent::VideoCodecFailed(codec));
            }
        }
    }

    fn media_in(&mut self, call: CallId, m: MediaIn) {
        let now = self.now();
        match m.stream {
            StreamKind::Audio => {
                if let Some(cm) = self.media.get_mut(&call) {
                    if let Ok(pcm) = cm.dec.decode(&m.payload, false) {
                        self.devices.push_audio(&pcm);
                    }
                }
            }
            StreamKind::Video | StreamKind::Control => {
                if let Some(p) = self.media.get_mut(&call).and_then(|c| c.video.as_mut()) {
                    p.on_media_in(now, m, &mut self.coord);
                }
            }
            StreamKind::ScreenShare => {}
        }
    }
}

fn new_media(bitrate: i32) -> CallMedia {
    let mut enc = OpusEncoder::new(48_000, AudioChannels::Mono, bitrate).expect("opus encoder");
    let _ = enc.tune_for_call(5);
    CallMedia { enc, dec: OpusDecoder::new(48_000, AudioChannels::Mono).expect("opus decoder"), video: None, muted: false, held: false, audio_ts: 0, probing: false }
}
