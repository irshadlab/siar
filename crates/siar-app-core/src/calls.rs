//! Voice calls: connects `siar-call-runtime` to saved contacts and the UI state.
//!
//! Who may call: **saved contacts only**, in both directions. The contact record
//! (device id, account id, ticket) is what pairing already trusts for messages,
//! and the ticket's signing key is what the call handshake verifies against.
//! An endpoint that matches no contact is dropped before it reaches a decoder.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, PoisonError, RwLock, Weak};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ed25519_dalek::VerifyingKey;
use iroh::{EndpointAddr, EndpointId};
use siar_call_adapters::CallStore;
use siar_call_coordinator::{Coordinator, CoordinatorConfig, UiEvent};
use siar_call_core::{
    AudioRoute, CallCommand, CallState, CallView, DeviceDirectory, HoldState, PeerClass,
    WaitingAction,
};
use siar_call_io::{iroh_sink, EndpointDirectory, IrohCallLink, LinkEvent};
use siar_call_protocol::{
    AudioCaps, CallDirection, CallId, CallKind, CallRejectReason, MediaCapabilitySet,
    VideoCodecCaps, WireVideoCodec,
};
use siar_call_runtime::{
    spawn, CallHandle, DefaultCodecs, DesktopDevices, MediaDevices, RuntimeConfig,
};
use siar_call_security::{DeviceCallSecurity, DeviceKeyDirectory, HistoryVault};
use siar_crypto::DeviceIdentity;
use siar_domain::{AccountId, ConversationId, DeviceId};
use siar_media_core::{DecodedVideoFrame, RawVideoFrame};
use siar_messaging::PeerTicket;
use siar_storage::{Database, StoolapCallRecordRepository};
use siar_transport::{CallsSink, SiarEndpoint};
use siar_ui_model::video_frames::FrameWriter;
use siar_ui_model::{NoticeLevel, StateHub};
use siar_ui_state::{CallKey, CallLogEntry, CallPhase, CallSummary};
use tokio::sync::{broadcast::error::RecvError, mpsc};

const EPOCH: u64 = 1;
const MAX_RECENT: usize = 100;
const EVENT_QUEUE: usize = 4096;

struct Known {
    account: AccountId,
    key: [u8; 32],
    addr: EndpointAddr,
    name: String,
    ticket_text: String,
    conversation: ConversationId,
}

/// The saved contacts, indexed for the two hot lookups. Tickets are decoded
/// once when a contact changes, never per media datagram.
#[derive(Default)]
pub struct ContactDirectory {
    inner: RwLock<Index>,
    /// This device. Call security checks its own side too; it is never an
    /// endpoint to accept from or a device to dial.
    local: std::sync::OnceLock<Local>,
}

struct Local {
    device: DeviceId,
    account: AccountId,
    key: [u8; 32],
}

#[derive(Default)]
struct Index {
    by_device: HashMap<DeviceId, Known>,
    by_endpoint: HashMap<EndpointId, DeviceId>,
}

impl ContactDirectory {
    fn read<R>(&self, f: impl FnOnce(&Index) -> R) -> R {
        f(&self.inner.read().unwrap_or_else(PoisonError::into_inner))
    }

    fn local(&self, device: DeviceId) -> Option<&Local> {
        self.local.get().filter(|l| l.device == device)
    }

    /// Bring the index in line with the contact list. Returns devices that are
    /// gone or changed key, so live calls with them can be torn down.
    pub fn sync(&self, hub: &StateHub) -> Vec<DeviceId> {
        let contacts: Vec<_> = hub.read(|s| {
            s.contacts
                .ordered()
                .iter()
                .map(|c| {
                    (
                        c.device_id,
                        c.account_id,
                        c.display_name.clone(),
                        c.ticket_text.clone(),
                    )
                })
                .collect()
        });
        let mut g = self.inner.write().unwrap_or_else(PoisonError::into_inner);
        let mut next = HashMap::with_capacity(contacts.len());
        let mut dropped = Vec::new();
        for (device, account, name, ticket_text) in contacts {
            let old = g.by_device.remove(&device);
            let known = match old {
                Some(mut k) if k.ticket_text == ticket_text && k.account == account => {
                    k.name = name;
                    k
                }
                old => {
                    let Ok(t) = PeerTicket::decode(&ticket_text) else {
                        continue;
                    };
                    if old.is_some_and(|k| k.key != t.ed25519_verifying) {
                        dropped.push(device);
                    }
                    Known {
                        conversation: crate::peers::conversation_for(&t),
                        account,
                        key: t.ed25519_verifying,
                        addr: t.endpoint_addr,
                        name,
                        ticket_text,
                    }
                }
            };
            next.insert(device, known);
        }
        dropped.extend(g.by_device.keys().copied());
        g.by_endpoint = next.iter().map(|(d, k)| (k.addr.id, *d)).collect();
        g.by_device = next;
        dropped
    }

    fn callable(&self) -> Vec<(ConversationId, AccountId)> {
        let mut v = self.read(|i| {
            i.by_device
                .values()
                .map(|k| (k.conversation, k.account))
                .collect::<Vec<_>>()
        });
        v.sort_by_key(|(c, _)| c.to_string());
        v
    }

    fn name_of(&self, account: AccountId) -> String {
        self.read(|i| {
            i.by_device
                .values()
                .find(|k| k.account == account)
                .map(|k| k.name.clone())
        })
        .unwrap_or_else(|| "Unknown caller".to_owned())
    }
}

impl DeviceDirectory for ContactDirectory {
    fn devices_of(&self, account: AccountId) -> Vec<DeviceId> {
        self.read(|i| {
            let mut v: Vec<_> = i
                .by_device
                .iter()
                .filter(|(_, k)| k.account == account)
                .map(|(d, _)| *d)
                .collect();
            v.sort_by_key(|d| d.as_uuid());
            v
        })
    }
    fn account_of(&self, device: DeviceId) -> Option<AccountId> {
        match self.local(device) {
            Some(l) => Some(l.account),
            None => self.read(|i| i.by_device.get(&device).map(|k| k.account)),
        }
    }
    fn class_of(&self, account: AccountId) -> PeerClass {
        if self.devices_of(account).is_empty() {
            PeerClass::Unknown
        } else {
            PeerClass::Contact
        }
    }
}

impl DeviceKeyDirectory for ContactDirectory {
    fn verifying_key(&self, device: DeviceId) -> Option<VerifyingKey> {
        if let Some(l) = self.local(device) {
            return VerifyingKey::from_bytes(&l.key).ok();
        }
        self.read(|i| {
            i.by_device
                .get(&device)
                .and_then(|k| VerifyingKey::from_bytes(&k.key).ok())
        })
    }
    fn is_revoked(&self, device: DeviceId) -> bool {
        self.local(device).is_none() && self.read(|i| !i.by_device.contains_key(&device))
    }
}

impl EndpointDirectory for ContactDirectory {
    fn device_of(&self, endpoint: EndpointId) -> Option<DeviceId> {
        self.read(|i| i.by_endpoint.get(&endpoint).copied())
    }
    fn addr_of(&self, device: DeviceId) -> Option<EndpointAddr> {
        self.read(|i| i.by_device.get(&device).map(|k| k.addr.clone()))
    }
}

/// Everything that must exist before the endpoint is bound.
pub struct CallsBoot {
    pub directory: Arc<ContactDirectory>,
    pub events: mpsc::Receiver<LinkEvent>,
    pub identity: Arc<DeviceIdentity>,
    pub db: Arc<Database>,
    /// Replaceable so tests (and other platforms) can supply their own audio.
    pub devices: Box<dyn MediaDevices>,
    /// Voice message record/playback hardware.
    pub voice: Arc<dyn crate::voice::VoiceIo>,
    /// Remote video frames are published here.
    pub frames: PathBuf,
}

pub fn prepare() -> (
    Arc<ContactDirectory>,
    Arc<dyn CallsSink>,
    mpsc::Receiver<LinkEvent>,
) {
    let directory = Arc::new(ContactDirectory::default());
    let (sink, events, _stats) = iroh_sink(directory.clone(), EVENT_QUEUE);
    (directory, sink, events)
}

/// Where remote frames are published for the window: memory-backed when the
/// session provides a private runtime directory, else beside the app’s data.
pub fn frames_path(data_dir: &Path, device: DeviceId) -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| data_dir.to_path_buf())
        .join(format!("siar-video-{}.frame", device.as_uuid()))
}

/// Where your own camera preview is published, beside the remote frames.
pub fn preview_path(frames: &Path) -> PathBuf {
    frames.with_extension("self")
}

/// Publishes what the camera captured, for the window's self-view, on the way
/// to the encoder.
struct SelfView {
    inner: Box<dyn MediaDevices>,
    writer: FrameWriter,
}

impl MediaDevices for SelfView {
    fn pull_video(&mut self) -> Option<RawVideoFrame> {
        let f = self.inner.pull_video()?;
        if let Err(e) = self.writer.write(
            f.resolution.width,
            f.resolution.height,
            [&f.y_plane, &f.u_plane, &f.v_plane],
        ) {
            tracing::debug!(error = %e, "couldn’t publish the self-view");
        }
        Some(f)
    }
    fn start_audio(&mut self) {
        self.inner.start_audio();
    }
    fn pull_audio(&mut self) -> Option<Vec<i16>> {
        self.inner.pull_audio()
    }
    fn push_audio(&mut self, pcm: &[i16]) {
        self.inner.push_audio(pcm);
    }
    fn set_muted(&mut self, muted: bool) {
        self.inner.set_muted(muted);
    }
    fn set_route(&mut self, route: AudioRoute) {
        self.inner.set_route(route);
    }
    fn start_camera(&mut self, width: u32, height: u32, fps: u16) {
        self.inner.start_camera(width, height, fps);
    }
    fn stop_camera(&mut self) {
        self.inner.stop_camera();
    }
    fn render(&mut self, frame: DecodedVideoFrame) {
        self.inner.render(frame);
    }
    fn close(&mut self) {
        self.inner.close();
    }
}

pub fn desktop_devices(frames: &Path) -> Box<dyn MediaDevices> {
    let mut writer = FrameWriter::new(frames);
    Box::new(DesktopDevices::new(move |decoded| {
        let f = decoded.frame;
        if let Err(e) = writer.write(
            f.resolution.width,
            f.resolution.height,
            [&f.y_plane, &f.u_plane, &f.v_plane],
        ) {
            tracing::debug!(error = %e, "couldn’t publish a video frame");
        }
    }))
}

#[derive(Clone)]
pub(crate) struct CallService {
    handle: CallHandle,
    directory: Arc<ContactDirectory>,
    frames: PathBuf,
}

fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

fn summary(v: &CallView, directory: &ContactDirectory) -> Option<CallSummary> {
    let incoming = v.direction == CallDirection::Incoming;
    let phase = match v.state {
        CallState::RingingIncoming => CallPhase::Ringing,
        CallState::Creating | CallState::RingingOutgoing => CallPhase::Calling,
        CallState::Negotiating | CallState::Connecting => CallPhase::Connecting,
        CallState::Active if v.hold == HoldState::Active => CallPhase::Active,
        CallState::Active | CallState::Held => CallPhase::OnHold,
        CallState::Reconnecting => CallPhase::Reconnecting,
        CallState::Ending => CallPhase::Ending,
        CallState::Idle | CallState::Ended | CallState::Failed => return None,
    };
    Some(CallSummary {
        call: *v.call_id.as_bytes(),
        peer: v.peer,
        peer_name: directory.name_of(v.peer),
        phase,
        incoming,
        muted: v.muted,
        remote_muted: v.remote_muted,
        video_call: v.kind == CallKind::Video,
        camera_on: v.video_enabled,
        remote_camera_on: v.remote_video_enabled,
        connected_at_millis: v.connected_at.map(|t| t.0),
    })
}

fn recent(store: &CallStore, directory: &ContactDirectory) -> Vec<CallLogEntry> {
    let Ok((entries, unreadable)) = store.history() else {
        tracing::warn!("call history could not be read");
        return Vec::new();
    };
    if unreadable > 0 {
        tracing::warn!(unreadable, "skipped damaged call history rows");
    }
    entries
        .into_iter()
        .take(MAX_RECENT)
        .map(|e| {
            let incoming = e.direction == CallDirection::Incoming;
            CallLogEntry {
                call: *e.call_id.as_bytes(),
                peer: e.peer,
                peer_name: directory.name_of(e.peer),
                incoming,
                missed: incoming && e.connected_at.is_none(),
                ended_at_millis: e.ended_at.0,
                duration_millis: e.duration_ms(),
            }
        })
        .collect()
}

impl CallService {
    pub(crate) fn start(
        boot: CallsBoot,
        endpoint: Arc<SiarEndpoint>,
        device: DeviceId,
        account: AccountId,
        hub: Arc<StateHub>,
        core: Weak<crate::core::Core>,
    ) -> Self {
        let CallsBoot {
            directory,
            events,
            identity,
            db,
            devices,
            voice: _,
            frames,
        } = boot;
        let _ = directory.local.set(Local {
            device,
            account,
            key: identity.verifying_key().to_bytes(),
        });
        directory.sync(&hub);
        let repo = Arc::new(StoolapCallRecordRepository::new(db));
        let store = || CallStore::new(repo.clone(), HistoryVault::from_identity(&identity));
        let security = Arc::new(DeviceCallSecurity::new(
            identity.clone(),
            device,
            directory.clone(),
            EPOCH,
        ));
        let frames_text = frames.display().to_string();
        let preview = preview_path(&frames);
        let preview_text = preview.display().to_string();
        let devices: Box<dyn MediaDevices> = Box::new(SelfView {
            inner: devices,
            writer: FrameWriter::new(&preview),
        });
        let config = CoordinatorConfig {
            auto_teardown: false,
            ..Default::default()
        };
        let caps = MediaCapabilitySet {
            audio: AudioCaps::opus(),
            video: vec![VideoCodecCaps {
                codec: WireVideoCodec::Av1,
                profiles: Vec::new(),
                max_width: 640,
                max_height: 360,
                max_fps: 15,
            }],
            screen_share: false,
        };
        let coordinator = Coordinator::new(
            device,
            config,
            caps,
            security,
            directory.clone(),
            directory.clone(),
            Some(store()),
            now_millis(),
        );
        let link = Arc::new(IrohCallLink::new(endpoint, directory.clone()));
        let codecs = Box::new(DefaultCodecs::new(
            Arc::new(siar_media_hw::BackendRegistry::new()),
            640,
            360,
            800_000,
        ));
        let handle = spawn(
            RuntimeConfig::default(),
            coordinator,
            link,
            events,
            devices,
            codecs,
        );

        let history = store();
        let initial = recent(&history, &directory);
        hub.update(|s| {
            s.calls.available = true;
            s.calls.remote_frames_path = Some(frames_text);
            s.calls.local_frames_path = Some(preview_text);
            s.calls.recent = initial;
        });
        let service = Self {
            handle,
            directory,
            frames,
        };
        tokio::spawn(publish(service.clone(), history, hub, core));
        service
    }

    pub(crate) async fn set_camera(&self, key: CallKey, on: bool) -> Result<(), String> {
        let (v, _) = self.find(key).await.ok_or("That call has already ended.")?;
        self.command(v.call_id, CallCommand::SetVideo(on))
            .await
            .map_err(|e| format!("The camera couldn’t be switched: {e:?}"))
    }

    pub(crate) async fn start_call(&self, peer: AccountId, kind: CallKind) -> Result<(), String> {
        if self.directory.devices_of(peer).is_empty() {
            return Err("Save this person as a contact before calling.".to_owned());
        }
        self.handle
            .start_call(peer, kind)
            .await
            .map(drop)
            .map_err(|e| format!("The call couldn’t be started: {e:?}"))
    }

    async fn find(&self, key: CallKey) -> Option<(CallView, bool)> {
        let views = self.handle.snapshot().await;
        let id = |v: &CallView| *v.call_id.as_bytes();
        let busy = views.iter().any(|v| {
            id(v) != key && matches!(v.state, CallState::Active | CallState::Reconnecting)
        });
        views.into_iter().find(|v| id(v) == key).map(|v| (v, busy))
    }

    pub(crate) async fn accept(&self, key: CallKey) -> Result<(), String> {
        let (v, busy) = self.find(key).await.ok_or("That call has already ended.")?;
        let result = if busy {
            self.handle
                .accept_with(v.call_id, WaitingAction::HoldCurrent)
                .await
        } else {
            self.command(v.call_id, CallCommand::Accept).await
        };
        result.map_err(|e| format!("The call couldn’t be answered: {e:?}"))
    }

    async fn command(
        &self,
        call: CallId,
        command: CallCommand,
    ) -> Result<(), siar_call_core::CallError> {
        self.handle.command(call, command).await
    }

    pub(crate) async fn end(&self, key: CallKey) -> Result<(), String> {
        let Some((v, _)) = self.find(key).await else {
            return Ok(()); // already over: what the person asked for
        };
        let command = match v.state {
            CallState::RingingIncoming => CallCommand::Reject(CallRejectReason::UserDeclined),
            CallState::Creating | CallState::RingingOutgoing => CallCommand::Cancel,
            _ => CallCommand::Hangup,
        };
        self.command(v.call_id, command)
            .await
            .map_err(|e| format!("The call couldn’t be ended: {e:?}"))
    }

    pub(crate) async fn set_muted(&self, key: CallKey, muted: bool) -> Result<(), String> {
        let (v, _) = self.find(key).await.ok_or("That call has already ended.")?;
        self.command(v.call_id, CallCommand::SetMuted(muted))
            .await
            .map_err(|e| format!("Mute couldn’t be changed: {e:?}"))
    }

    /// Tear down calls with anyone no longer in the contact list.
    pub(crate) async fn contacts_changed(&self, hub: &StateHub) {
        for device in self.directory.sync(hub) {
            self.handle.device_revoked(device).await;
        }
    }

    pub(crate) async fn shutdown(&self) {
        self.handle.shutdown().await;
    }
}

/// Mirrors runtime state into the hub until the core goes away.
async fn publish(
    service: CallService,
    history: CallStore,
    hub: Arc<StateHub>,
    core: Weak<crate::core::Core>,
) {
    let mut events = service.handle.subscribe();
    let mut tick = tokio::time::interval(Duration::from_millis(250));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        let event = tokio::select! {
            e = events.recv() => match e {
                Ok(e) => Some(e),
                Err(RecvError::Lagged(_)) => None,
                Err(RecvError::Closed) => return,
            },
            _ = tick.tick() => None,
        };
        if core.strong_count() == 0 {
            return;
        }
        service.contacts_changed(&hub).await;
        let callable = service.directory.callable();
        if hub.read(|s| s.calls.callable != callable) {
            hub.update(|s| s.calls.callable = callable);
        }
        match event {
            Some(UiEvent::Incoming {
                from,
                silent: false,
                ..
            }) => {
                let name = service.directory.name_of(from);
                hub.notify(NoticeLevel::Info, format!("Incoming call from {name}"));
            }
            Some(UiEvent::Missed(m)) => {
                let name = service.directory.name_of(m.caller);
                hub.notify(NoticeLevel::Warning, format!("Missed call from {name}"));
            }
            _ => {}
        }
        let live: Vec<_> = service
            .handle
            .snapshot()
            .await
            .iter()
            .filter_map(|v| summary(v, &service.directory))
            .collect();
        if live.iter().all(|c| !c.remote_camera_on) {
            let _ = std::fs::remove_file(&service.frames);
        }
        // Nor your own picture once the camera is off.
        if live.iter().all(|c| !c.camera_on) {
            let _ = std::fs::remove_file(preview_path(&service.frames));
        }
        let changed = hub.read(|s| s.calls.live != live);
        if changed {
            // The history only grows when a call leaves the live set.
            let log = recent(&history, &service.directory);
            hub.update(|s| {
                s.calls.live = live;
                s.calls.recent = log;
            });
        }
    }
}
