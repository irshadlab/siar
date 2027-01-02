//! The background half of the desktop app: owns `MessageService` and
//! `GroupService`, drains `AppCommand`s from the UI and pushes results
//! back through `StateHub`.
//!
//! Same architecture as the Dioxus shell (plan.md §52–55), with the toolkit
//! swapped underneath: `signal.write()` became `hub.update(..)`, and the
//! single global `ActivePeer` became a per-conversation `PeerRegistry`
//! (see `peers.rs`). Failures are now also *shown* (a toast through
//! `hub.notify`), not only logged.

use std::collections::HashSet;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use siar_domain::DeviceId;
use siar_domain::{AccountId, ConversationId, DeliveryState, MessageContent, MessageId};
use siar_messaging::{
    GroupService, InMemoryDeviceDirectory, IncomingEvent, MemberDevice, MessageService, PeerTicket,
};
use siar_protocol::v1::EnvelopeKind;
use siar_protocol::WireMessage;
use siar_storage::{ContactRepository, MessageRepository, SecurityEventRepository};
use siar_ui_model::{ContactSafety, NoticeLevel, StateHub, VerificationState};
use siar_ui_state::{
    AppCommand, ConversationKind, ConversationSummary, DeviceSecurityView, DeviceTrustState,
    GroupSummary, IdentityKeyHealth, NetworkState, OwnIdentityView, PendingInvite, SavedContact,
    SecurityDiagnosticDetail, SecurityEventAction, SecurityEventKind, PAGE_SIZE,
};
use tokio::sync::mpsc;

use crate::bootstrap::Bootstrapped;
use crate::peers::PeerRegistry;
use crate::power_gate::{
    mailbox_work, preload_work, preview_work, Admission, Parked, PowerGate, PreviewJob,
};
use crate::read_marks::{newest_incoming, unread_above, ReadMarks};
use crate::verification::{key_fingerprint, safety_number, VerificationStore};

pub struct Core {
    pub(crate) service: Arc<MessageService>,
    pub(crate) group_service: Arc<GroupService>,
    pub(crate) device_directory: Arc<InMemoryDeviceDirectory>,
    contact_repo: Arc<dyn ContactRepository + Send + Sync>,
    security_repo: Arc<dyn SecurityEventRepository + Send + Sync>,
    pub(crate) messages: Arc<dyn MessageRepository + Send + Sync>,
    pub(crate) local_account: AccountId,
    pub(crate) hub: Arc<StateHub>,
    /// Part 13: the one place the core asks "may I do this background work now?".
    /// Messages never go through it.
    power: Arc<PowerGate>,
    #[cfg(feature = "calls")]
    calls: std::sync::OnceLock<crate::calls::CallService>,
    #[cfg(feature = "calls")]
    voice_io: Arc<dyn crate::voice::VoiceIo>,
    #[cfg(feature = "calls")]
    voice: crate::voice::VoiceSlots,
    pub(crate) peers: Mutex<PeerRegistry>,
    /// This device's signing public key (half of every safety number).
    pub(crate) local_key: [u8; 32],
    pub(crate) my_device: siar_domain::DeviceId,
    pub(crate) audit: Option<crate::audit::Audit>,
    read_marks: Mutex<ReadMarks>,
    group_history: crate::group_history::GroupHistory,
    pub(crate) search_generation: std::sync::atomic::AtomicU64,
    group_unread: Mutex<crate::group_unread::GroupUnread>,
    /// Where every peer files its messages TO us (see `history.rs`).
    inbound_conversation: ConversationId,
    verification: Mutex<VerificationStore>,
    /// Senders we already told the user about, so a chatty unknown device
    /// produces one notice, not a toast storm.
    warned_unknown: Mutex<HashSet<iroh::EndpointId>>,
    /// Part 28 §60-§62: cheap admission checks before any decryption.
    ingress: siar_messaging::IngressGuard,
    /// Senders already told about a rate limit, so a flood is one notice.
    warned_throttled: Mutex<HashSet<iroh::EndpointId>>,
    /// Relays we just sent an anonymous mailbox check-in to. Only those, and
    /// only for a short while, may deliver token-mailbox items to us.
    /// Several contacts may check the same relay at once, so each relay keeps
    /// a list; a delivery is tried against each (decryption authenticates).
    mailbox_waits: Mutex<std::collections::HashMap<iroh::EndpointId, Vec<MailboxWait>>>,
    /// Relays collected from on a schedule (see [`Core::start_mailbox_polling`]).
    mailbox_relays: Mutex<Vec<PeerTicket>>,
    /// A scheduled poll is queued or running: never stack a second one.
    mailbox_poll_busy: std::sync::atomic::AtomicBool,
    /// Where the next poll starts in the contact list (fair rotation).
    mailbox_cursor: std::sync::atomic::AtomicUsize,
    /// Where this device's files live (root key, linked devices, account id).
    pub(crate) data_dir: std::path::PathBuf,
    /// Device linking: the open offer and the requests waiting for approval.
    pub(crate) link_offers: Mutex<crate::linking::LinkOffers>,
    /// Which endpoint each waiting request came from, to answer it.
    pub(crate) link_endpoints: Mutex<std::collections::HashMap<DeviceId, iroh::EndpointId>>,
    /// Set while this (new) device waits to be approved by another.
    pub(crate) link_join: Mutex<Option<crate::link_flow::JoinWait>>,
    /// The code and ticket of the open offer, for the window to show.
    pub(crate) link_shown: Mutex<Option<(String, String)>>,
    /// Extra devices of each contact (see `contact_devices`).
    pub(crate) contact_devices: Mutex<crate::contact_devices::ContactDevices>,
    /// Which per-device copies belong to which sent message (see `copy_tracking`).
    pub(crate) message_copies: Mutex<crate::copy_tracking::MessageCopies>,
    pub(crate) key_package_directory: Arc<siar_messaging::InMemoryKeyPackageDirectory>,
    /// The last key package spent on each linked device (a package is never used twice).
    pub(crate) group_packages_used: Mutex<std::collections::HashMap<DeviceId, Vec<u8>>>,
    /// Messages whose per-device info the window has open; refreshed by the delivery poller.
    pub(crate) watched_info: Mutex<std::collections::HashSet<MessageId>>,
}

/// At most this many contacts are checked per relay per poll; the rest follow
/// on the next ones. Bounds a poll's cost however many contacts exist.
const MAILBOX_POLL_MAX_CONTACTS: usize = 32;

/// A stable device id for a peer whose real one is not known yet.
fn stand_in_device(peer: &PeerTicket) -> DeviceId {
    let key = peer.endpoint_addr.id.as_bytes();
    let mut b = [0u8; 16];
    b.copy_from_slice(&key[16..]);
    DeviceId::from_uuid(uuid::Uuid::from_bytes(b))
}

/// How long after a check-in a relay's deliveries are accepted.
const MAILBOX_WAIT: Duration = Duration::from_secs(30);

/// What a pending anonymous check-in needs to decrypt what comes back.
struct MailboxWait {
    conversation: ConversationId,
    peer: PeerTicket,
    sender_device: DeviceId,
    until: std::time::Instant,
}

/// Boots the core into the UI and runs until the command channel closes
/// (app shutdown).
pub async fn run(boot: Bootstrapped, hub: Arc<StateHub>, commands: mpsc::Receiver<AppCommand>) {
    let core = start(boot, hub).await;
    command_loop(core, commands).await;
}

/// Seeds the UI from the freshly booted core and starts the background
/// tasks. Split from `run` so tests can keep the `Core` and drive its
/// internals (e.g. a simulated restart) directly.
pub async fn start(boot: Bootstrapped, hub: Arc<StateHub>) -> Arc<Core> {
    let Bootstrapped {
        service,
        group_service,
        my_ticket,
        incoming_rx,
        local_account,
        device_id,
        key_package_b64,
        device_directory,
        key_package_directory,
        contact_repo,
        security_repo,
        saved_contacts,
        messages,
        data_dir,
        identity_created_at_millis,
        restored_groups,
        group_history,
        #[cfg(feature = "calls")]
        calls,
        #[cfg(feature = "calls")]
        endpoint,
        ..
    } = boot;
    let local_key = my_ticket.ed25519_verifying;

    let power = PowerGate::new(siar_power::Deployment::Desktop);
    power.sample_system(); // first decisions use the real state, not defaults
    let core = Arc::new(Core {
        service,
        group_service,
        device_directory,
        contact_repo,
        security_repo,
        messages,
        local_account,
        hub: hub.clone(),
        power: power.clone(),
        #[cfg(feature = "calls")]
        calls: std::sync::OnceLock::new(),
        #[cfg(feature = "calls")]
        voice_io: calls.voice.clone(),
        #[cfg(feature = "calls")]
        voice: Default::default(),
        peers: Mutex::new(PeerRegistry::new()),
        local_key,
        my_device: device_id,
        audit: crate::audit::Audit::open(&data_dir),
        search_generation: Default::default(),
        group_history,
        read_marks: Mutex::new(ReadMarks::load(&data_dir.join("read-marks.txt"))),
        group_unread: Mutex::new(crate::group_unread::GroupUnread::load(
            &data_dir.join("group-unread.txt"),
        )),
        inbound_conversation: crate::peers::conversation_for(&my_ticket),
        verification: Mutex::new(VerificationStore::load(
            &data_dir.join("verified-contacts.txt"),
        )),
        warned_unknown: Mutex::new(HashSet::new()),
        ingress: siar_messaging::IngressGuard::new(siar_abuse::GateConfig::default()),
        warned_throttled: Mutex::new(HashSet::new()),
        mailbox_waits: Mutex::new(std::collections::HashMap::new()),
        mailbox_relays: Mutex::new(Vec::new()),
        mailbox_poll_busy: std::sync::atomic::AtomicBool::new(false),
        mailbox_cursor: std::sync::atomic::AtomicUsize::new(0),
        data_dir: data_dir.to_path_buf(),
        link_offers: Mutex::new(crate::linking::LinkOffers::new()),
        link_endpoints: Mutex::new(std::collections::HashMap::new()),
        link_join: Mutex::new(None),
        link_shown: Mutex::new(None),
        contact_devices: Mutex::new(crate::contact_devices::ContactDevices::load(&data_dir)),
        message_copies: Mutex::new(crate::copy_tracking::MessageCopies::load(&data_dir)),
        key_package_directory,
        group_packages_used: Mutex::new(std::collections::HashMap::new()),
        watched_info: Mutex::new(std::collections::HashSet::new()),
    });

    // ---- seed the UI -----------------------------------------------------------
    // Saved contacts become conversations right away, so a restart brings
    // back the chat list instead of an empty window.
    let mut seeded = Vec::new();
    for c in &saved_contacts {
        match PeerTicket::decode(&c.ticket_text) {
            Ok(ticket) => {
                let conversation = core.peers().register(ticket);
                seeded.push((conversation, c.display_name.clone()));
            }
            Err(e) => tracing::warn!(error = %e, "saved contact has an unparseable ticket"),
        }
    }
    // Contacts handed over when this device was linked (not saved contacts, so
    // they are remembered in their own small file).
    for text in crate::link_flow::load_imported(&data_dir) {
        if let Ok(ticket) = PeerTicket::decode(&text) {
            let conversation = core.peers().register(ticket.clone());
            seeded.push((
                conversation,
                ticket.endpoint_addr.id.fmt_short().to_string(),
            ));
        }
    }
    // The security log from earlier runs. Restored BEFORE the start-up
    // safety checks run, so a warning that is still standing is recognised
    // as already raised instead of being raised again.
    let restored_events: Vec<_> = match core.security_repo.list() {
        Ok(rows) => rows
            .iter()
            .filter_map(crate::security_log::from_stored)
            .collect(),
        Err(e) => {
            tracing::warn!(error = %e, "couldn’t read the saved security log");
            Vec::new()
        }
    };
    hub.update(|s| s.security_events.restore(restored_events));

    let (short_fp, full_fp) = key_fingerprint(&local_key);
    let seeded_safety: Vec<_> = saved_contacts
        .iter()
        .filter_map(|c| {
            let ticket = PeerTicket::decode(&c.ticket_text).ok()?;
            Some((
                c.device_id,
                c.account_id,
                core.safety_for(c.device_id, &ticket),
            ))
        })
        .collect();
    hub.update(|s| {
        s.own_identity = Some(OwnIdentityView {
            account: local_account,
            short_fingerprint: short_fp.clone(),
            full_fingerprint: full_fp,
            created_at_millis: identity_created_at_millis,
            key_health: IdentityKeyHealth::Healthy,
        });
        s.diagnostics = Some(SecurityDiagnosticDetail {
            key_id: short_fp,
            epoch_id: String::new(), // per-group, derived by the UI from the group list
            signature_status: "Messages are signed with this device’s Ed25519 key.".into(),
            transport_security_details: format!(
                "QUIC with TLS 1.3 (iroh) · endpoint {}",
                my_ticket.endpoint_addr.id.fmt_short()
            ),
        });
        // The one device that is certainly ours. Other devices of this account
        // appear here once device linking is wired into the core.
        s.devices.set_devices(crate::link_flow::device_list(
            DeviceSecurityView {
                id: device_id,
                display_name: crate::host::device_label(),
                kind: crate::host::device_kind(),
                status: DeviceTrustState::Trusted,
                added_at_millis: identity_created_at_millis,
                last_active_millis: None,
                current_device: true,
                security_flags: Vec::new(),
            },
            &crate::link_flow::load_linked(&data_dir),
        ));
        for (device, account, safety) in seeded_safety {
            core.apply_safety(s, device, account, safety, true);
        }
        s.identity.account = Some(local_account);
        s.identity.device = Some(device_id);
        s.identity.ticket = my_ticket.encode();
        s.identity.key_package = key_package_b64.unwrap_or_default();
        s.contacts.load(
            saved_contacts
                .iter()
                .map(|c| SavedContact {
                    device_id: c.device_id,
                    account_id: c.account_id,
                    display_name: c.display_name.clone(),
                    ticket_text: c.ticket_text.clone(),
                    key_package_b64: c.key_package_b64.clone(),
                })
                .collect(),
        );
        // Groups reopened from disk: put them back in the lists.
        for conversation in &restored_groups {
            match core.group_service.group_state(*conversation) {
                Ok(Some(g)) => core.apply_group_summary(s, &g),
                Ok(None) => {
                    tracing::warn!(?conversation, "restored MLS group has no bookkeeping row")
                }
                Err(e) => tracing::warn!(error = %e, "couldn’t read a restored group’s state"),
            }
        }
        for (conversation, name) in seeded {
            s.ensure_conversation(conversation, name, ConversationKind::Direct);
            s.sendable.insert(conversation);
        }
        // The transport endpoint is bound. This does not prove internet
        // reachability (relay/hole-punching can still fail), so the label
        // stays the generic "Online"; real reachability probing is future work.
        s.network.set_overall(NetworkState::Online);
        s.ready = true;
    });
    for conversation in hub.read(|s| {
        s.groups
            .ordered()
            .iter()
            .map(|g| g.conversation_id)
            .collect::<Vec<_>>()
    }) {
        let page = core.group_history.restore(conversation, core.my_device);
        if !page.is_empty() {
            hub.update(|s| {
                s.timelines
                    .entry(conversation)
                    .or_default()
                    .prepend_page(page);
            });
        }
    }
    {
        let saved: Vec<_> = core
            .group_unread
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entries()
            .collect();
        hub.update(|s| {
            for (conversation, count) in saved {
                s.conversations.set_unread(conversation, count);
            }
        });
    }

    // Bring back each saved contact's recent messages (and the chat-list
    // previews) after a restart, without delaying the window.
    // Speculative: gated. If it is held, opening a conversation loads its
    // history on demand, so nothing is lost by waiting.
    if core.power.admit(preload_work(), Parked::Preload) != Admission::Parked {
        let preload = core.clone();
        tokio::spawn(async move { preload.preload_history().await });
    }
    tokio::spawn(power_task(core.clone()));
    // A contact that was offline when a device was linked hears about it now.
    {
        let core = core.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(25)).await;
            core.announce_linked_devices().await;
        });
    }
    // An offer that expires (or a request that times out) changes what the
    // window should show without any event; look every few seconds.
    {
        let core = core.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_secs(5));
            loop {
                tick.tick().await;
                core.refresh_link_state();
            }
        });
    }

    // A removed device that was offline gets its removal notice again until it confirms.
    {
        let core = core.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_secs(60));
            loop {
                tick.tick().await;
                core.deliver_tombstones().await;
                core.sync_group_devices().await;
            }
        });
    }

    tokio::spawn(retry_scheduler(core.service.clone()));
    tokio::spawn(delivery_poller(core.clone()));
    tokio::spawn(incoming_loop(core.clone(), incoming_rx));
    #[cfg(feature = "calls")]
    {
        let service = crate::calls::CallService::start(
            calls,
            endpoint,
            device_id,
            local_account,
            hub,
            Arc::downgrade(&core),
        );
        let _ = core.calls.set(service);
    }
    core
}

impl Core {
    /// The toolkit-free state the core publishes to (whatever hosts it reads this).
    #[must_use]
    #[cfg(feature = "calls")]
    async fn call_command(&self, command: AppCommand) {
        let Some(calls) = self.calls.get() else {
            return;
        };
        // A call takes the audio devices over.
        if matches!(
            command,
            AppCommand::StartCall { .. }
                | AppCommand::StartVideoCall { .. }
                | AppCommand::AcceptCall { .. }
        ) {
            self.voice.stop_all();
        }
        let result = match command {
            AppCommand::StartCall { peer } => {
                calls
                    .start_call(peer, siar_call_protocol::CallKind::Audio)
                    .await
            }
            AppCommand::StartVideoCall { peer } => {
                calls
                    .start_call(peer, siar_call_protocol::CallKind::Video)
                    .await
            }
            AppCommand::SetCallCamera { call, on } => calls.set_camera(call, on).await,
            AppCommand::AcceptCall { call } => calls.accept(call).await,
            AppCommand::EndCall { call } => calls.end(call).await,
            AppCommand::SetCallMuted { call, muted } => calls.set_muted(call, muted).await,
            _ => Ok(()),
        };
        if let Err(why) = result {
            self.hub.notify(NoticeLevel::Warning, why);
        }
    }

    /// Send a reply or reaction in a direct chat.
    async fn send_to_chat(&self, conversation: ConversationId, content: MessageContent) {
        let Some(peer) = self.peers().ticket(conversation).cloned() else {
            self.hub.notify(
                NoticeLevel::Warning,
                "Replies and reactions work in direct chats only.",
            );
            return;
        };
        match self
            .service
            .send_content(conversation, &peer, content.clone())
            .await
        {
            Ok(message_id) => {
                self.fan_out_content(conversation, message_id, &content)
                    .await;
                // This account's other devices get the words of a reply.
                if let Some(text) = content.text() {
                    self.sync_sent_to_linked(conversation, message_id, text)
                        .await;
                }
                self.hub.update(|s| {
                    s.record_outgoing(conversation, message_id, content);
                });
                self.advance_read(conversation);
            }
            Err(e) => self.fail("That couldn’t be sent", e),
        }
    }

    /// Send a text to a direct chat and every device that should have it.
    pub(crate) async fn send_text_to(
        &self,
        conversation: ConversationId,
        peer: &PeerTicket,
        text: siar_domain::MessageText,
    ) -> bool {
        match self
            .service
            .send_text(conversation, peer, text.clone())
            .await
        {
            Ok(message_id) => {
                // The contact's other devices get their own copy, each with its
                // own outbox row, filed under a hidden conversation so it never
                // shows twice in this chat.
                self.fan_out_content(conversation, message_id, &MessageContent::Text(text.clone()))
                    .await;
                // This account's other devices keep a complete chat too.
                self.sync_sent_to_linked(conversation, message_id, &text)
                    .await;
                self.hub.update(|s| {
                    s.record_outgoing(conversation, message_id, MessageContent::Text(text));
                });
                self.advance_read(conversation); // replying means you read it
                true
            }
            Err(e) => {
                self.fail("Your message couldn’t be sent", e);
                false
            }
        }
    }

    /// Send bytes as an attachment to the conversation's peer and its devices.
    async fn send_bytes(
        &self,
        conversation: ConversationId,
        bytes: Vec<u8>,
        media_type: siar_domain::MediaType,
    ) {
        let Some(peer) = self.peers().ticket(conversation).cloned() else {
            self.hub.notify(
                NoticeLevel::Warning,
                "This conversation has no paired peer yet.",
            );
            return;
        };
        match self
            .service
            .send_attachment_detailed(conversation, &peer, bytes.clone(), media_type)
            .await
        {
            Ok((message_id, reference)) => {
                self.fan_out_attachment(conversation, message_id, bytes, media_type)
                    .await;
                self.hub.update(|s| {
                    s.record_outgoing(
                        conversation,
                        message_id,
                        MessageContent::Attachment(reference),
                    );
                });
                self.advance_read(conversation);
            }
            Err(e) => self.fail("Your file couldn’t be sent", e),
        }
    }

    #[cfg(feature = "calls")]
    fn audio_busy(&self) -> bool {
        let busy = self.hub.read(|s| !s.calls.live.is_empty());
        if busy {
            self.hub
                .notify(NoticeLevel::Warning, "Finish the call first.");
        }
        busy
    }

    #[cfg(feature = "calls")]
    async fn voice_command(self: &Arc<Self>, command: AppCommand) {
        use std::sync::atomic::Ordering;
        match command {
            AppCommand::PlayVoiceMessage {
                message_id,
                reference,
            } => {
                if self.audio_busy() {
                    return;
                }
                let peer = self
                    .hub
                    .read(|s| s.conversation_of_message(message_id))
                    .and_then(|c| self.peers().ticket(c).cloned());
                let Some(peer) = peer else {
                    self.hub.notify(
                        NoticeLevel::Warning,
                        "There’s no paired peer to fetch it from.",
                    );
                    return;
                };
                let stop = self.voice.begin_playback();
                self.hub.update(|s| {
                    s.voice.playback = Some(siar_ui_state::VoicePlayback {
                        message_id,
                        playing: false,
                        duration_millis: 0,
                        waveform: Vec::new(),
                    });
                });
                let core = self.clone();
                tokio::spawn(async move {
                    let result = core.play_voice(message_id, &peer, &reference, &stop).await;
                    // A newer playback, or Stop, owns the state now.
                    if stop.load(Ordering::Relaxed) {
                        return;
                    }
                    core.hub.update(|s| s.voice.playback = None);
                    if let Err(why) = result {
                        core.hub.notify(NoticeLevel::Warning, why);
                    }
                });
            }
            AppCommand::StopVoicePlayback => {
                self.voice.stop_playback();
                self.hub.update(|s| s.voice.playback = None);
            }
            AppCommand::StartVoiceRecording { conversation } => {
                if self.audio_busy() {
                    return;
                }
                let Some((stop, keep)) = self.voice.begin_recording() else {
                    return;
                };
                // Don’t record what the speaker is playing.
                self.voice.stop_playback();
                self.hub.update(|s| {
                    s.voice.playback = None;
                    s.voice.recording = Some(siar_ui_state::VoiceRecording {
                        conversation,
                        elapsed_millis: 0,
                    });
                });
                let core = self.clone();
                tokio::spawn(async move {
                    let io = core.voice_io.clone();
                    let hub = core.hub.clone();
                    let recorded = tokio::task::spawn_blocking(move || {
                        io.record(&stop, &|ms| {
                            hub.update(|s| {
                                if let Some(r) = s.voice.recording.as_mut() {
                                    r.elapsed_millis = ms;
                                }
                            });
                        })
                    })
                    .await;
                    core.hub.update(|s| s.voice.recording = None);
                    // Reaching the length limit ends it without a `Finish`.
                    let send = keep.load(Ordering::Relaxed);
                    core.voice.recording_ended();
                    match recorded {
                        Ok(Ok(bytes)) if send => {
                            core.send_bytes(conversation, bytes, siar_domain::MediaType::AudioOpus)
                                .await;
                        }
                        Ok(Ok(_)) => {}
                        Ok(Err(why)) => core
                            .hub
                            .notify(NoticeLevel::Warning, format!("Recording failed: {why}")),
                        Err(e) => core.fail("Recording failed", e),
                    }
                });
            }
            AppCommand::FinishVoiceRecording { send } => self.voice.finish_recording(send),
            _ => {}
        }
    }

    #[cfg(feature = "calls")]
    async fn play_voice(
        &self,
        message_id: MessageId,
        peer: &PeerTicket,
        reference: &siar_domain::AttachmentReference,
        stop: &Arc<std::sync::atomic::AtomicBool>,
    ) -> Result<(), String> {
        use siar_media_audio::voice_message::VoiceMessageDecode;
        let message = self.fetch_voice_message(peer, reference).await?;
        if stop.load(std::sync::atomic::Ordering::Relaxed) {
            return Ok(());
        }
        let duration_millis = message.duration_ms();
        let waveform = message.waveform.clone();
        self.hub.update(|s| {
            s.voice.playback = Some(siar_ui_state::VoicePlayback {
                message_id,
                playing: true,
                duration_millis,
                waveform,
            });
        });
        let io = self.voice_io.clone();
        let stop = stop.clone();
        tokio::task::spawn_blocking(move || {
            let pcm = message.decode_pcm().map_err(|e| e.to_string())?;
            io.play(pcm, &stop)
        })
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| format!("Couldn’t play it: {e}"))
    }

    #[cfg(not(feature = "calls"))]
    async fn voice_command(self: &Arc<Self>, _command: AppCommand) {
        self.hub
            .notify(NoticeLevel::Warning, "Audio isn’t included in this build.");
    }

    #[cfg(not(feature = "calls"))]
    async fn call_command(&self, _command: AppCommand) {
        self.hub
            .notify(NoticeLevel::Warning, "Calls aren’t included in this build.");
    }

    pub fn state(&self) -> Arc<StateHub> {
        self.hub.clone()
    }

    /// Leave the network politely (idempotent). Hosts that keep command
    /// senders alive past shutdown — a daemon — call this directly.
    /// Generate and persist a post-quantum key package so a peer can open a
    /// forward-secret 1:1 session with this device while it is offline.
    /// Returns `(this device's id, base64 key package)` — both are needed by
    /// the peer's [`Self::pairwise_open`].
    pub fn pairwise_publish(
        &self,
        profile: siar_crypto_mls::PairwiseProfile,
    ) -> Result<(DeviceId, String), String> {
        use base64::Engine as _;
        use siar_messaging::KeyPackageDirectory as _;
        let pw = self
            .service
            .pairwise()
            .ok_or("pairwise sessions are unavailable on this device")?;
        let dir = siar_messaging::InMemoryKeyPackageDirectory::new();
        pw.publish_key_package(profile, &dir)
            .map_err(|e| e.to_string())?;
        let kp = dir
            .take(self.my_device)
            .ok_or("key package was not produced")?;
        Ok((
            self.my_device,
            base64::engine::general_purpose::STANDARD.encode(kp),
        ))
    }

    /// Open a forward-secret 1:1 session for `conversation` with a peer, from
    /// the key package they gave us ([`Self::pairwise_publish`] on their side).
    /// `Ok(false)` means "no usable key package": the conversation keeps the
    /// static-key path. Safe to repeat.
    pub async fn pairwise_open(
        &self,
        conversation: ConversationId,
        peer_ticket: &str,
        peer_device: DeviceId,
        key_package_b64: &str,
        profile: siar_crypto_mls::PairwiseProfile,
    ) -> Result<bool, String> {
        use base64::Engine as _;
        use siar_messaging::KeyPackageDirectory as _;
        let kp = base64::engine::general_purpose::STANDARD
            .decode(key_package_b64.trim())
            .map_err(|e| format!("key package is not base64: {e}"))?;
        let peer = PeerTicket::decode(peer_ticket).map_err(|e| format!("bad ticket: {e}"))?;
        let dir = siar_messaging::InMemoryKeyPackageDirectory::new();
        dir.publish(peer_device, kp);
        self.service
            .open_pairwise_session(conversation, &peer, &dir, peer_device, profile)
            .await
            .map_err(|e| e.to_string())
    }

    pub async fn shutdown_transport(&self) {
        // Release the microphone and speaker.
        #[cfg(feature = "calls")]
        self.voice.stop_all();
        // Hang up first, while there is still a transport to say goodbye over.
        #[cfg(feature = "calls")]
        if let Some(calls) = self.calls.get() {
            if tokio::time::timeout(Duration::from_secs(2), calls.shutdown())
                .await
                .is_err()
            {
                tracing::warn!("call shutdown timed out");
            }
        }
        if tokio::time::timeout(Duration::from_secs(5), self.service.shutdown())
            .await
            .is_err()
        {
            tracing::warn!("transport shutdown timed out; exiting anyway");
        }
    }

    /// Part 13: the gate deferred background work waits behind.
    #[must_use]
    pub fn power_gate(&self) -> &Arc<PowerGate> {
        &self.power
    }

    pub(crate) fn peers(&self) -> std::sync::MutexGuard<'_, PeerRegistry> {
        self.peers.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn verification(&self) -> std::sync::MutexGuard<'_, VerificationStore> {
        self.verification
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Safety number + current verification state for one contact.
    /// How much the sender at `endpoint` is trusted, from state we already hold.
    /// Saved contacts and group members are in the device directory; a
    /// contact whose safety number was verified (and whose key is unchanged)
    /// is `Verified`; anyone else is a stranger.
    fn standing_of(&self, endpoint: &iroh::EndpointId) -> siar_abuse::Standing {
        use siar_abuse::Standing;
        // A relay we just asked for our mail is a known peer for now: its
        // answer can be many items, which the stranger budget would cut off.
        if self.waiting_on(endpoint) {
            return Standing::Contact;
        }
        if self
            .contact_devices
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .lookup_endpoint(endpoint)
            .is_some()
        {
            return Standing::Contact;
        }
        let Some((device, key)) = self.device_directory.device_at_endpoint(endpoint) else {
            // A paired peer that is not in the directory yet is still ours.
            let paired = self
                .peers
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .ticket_of_endpoint(endpoint)
                .is_some();
            return if paired {
                Standing::Contact
            } else {
                Standing::Unknown
            };
        };
        match self.verification().state(device, &key) {
            VerificationState::Verified => Standing::Verified,
            _ => Standing::Contact,
        }
    }

    /// A frame was refused by the admission gate. Logged quietly; the user is
    /// told at most once per sender, and only when it is a known contact being
    /// throttled (a stranger being limited is the gate working as intended).
    fn note_throttled(&self, endpoint: &iroh::EndpointId, reject: siar_messaging::IngressReject) {
        tracing::debug!(from = ?endpoint, %reject, "dropped a frame at admission");
        if self.standing_of(endpoint) == siar_abuse::Standing::Unknown {
            return;
        }
        let first_time = self
            .warned_throttled
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(*endpoint);
        if first_time {
            self.hub.notify(
                NoticeLevel::Warning,
                "A contact is sending faster than allowed; some messages were held back and will be retried.",
            );
        }
    }

    /// A relay ticket the user typed. Warns (never panics) on a bad one.
    fn decode_relay(&self, text: &str) -> Option<PeerTicket> {
        match PeerTicket::decode(text.trim()) {
            Ok(t) => Some(t),
            Err(_) => {
                self.hub
                    .notify(NoticeLevel::Warning, "That relay ticket isn’t valid.");
                None
            }
        }
    }

    /// Send `text` to each recorded extra device of `conversation`'s contact.
    /// Best effort per device: a failure is logged, never shown as a failed
    /// send, because the message did reach the contact's primary device.
    /// Send the file to each recorded extra device of the contact, as its own
    /// encrypted blob (same best-effort rules as [`Core::fan_out_text`]).
    async fn fan_out_attachment(
        &self,
        conversation: ConversationId,
        message: MessageId,
        bytes: Vec<u8>,
        media_type: siar_domain::MediaType,
    ) {
        let siblings = self
            .contact_devices
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .siblings_with_ids(conversation);
        let mut copies = Vec::new();
        for (device, sibling) in siblings {
            let hidden = crate::peers::conversation_for(&sibling);
            match self
                .service
                .send_attachment_detailed(hidden, &sibling, bytes.clone(), media_type)
                .await
            {
                Ok((copy, _)) => copies.push((device, copy)),
                Err(e) => {
                    tracing::debug!(error = %e, "couldn’t queue a file for a contact’s other device");
                }
            }
        }
        self.remember_copies(message, copies);
    }

    /// Remember which copy is whose, so each device's own delivery state can be shown.
    fn remember_copies(&self, message: MessageId, copies: Vec<(DeviceId, MessageId)>) {
        let mut tracked = self
            .message_copies
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        tracked.record(message, copies);
        if let Err(e) = tracked.save(&self.data_dir) {
            tracing::warn!(error = %e, "couldn’t save per-device delivery links");
        }
    }

    /// Fetch, decrypt and validate a received voice message. Refuses a reference that cannot be
    /// a voice message *before* any network traffic (wrong media type, or larger than the biggest
    /// legal container plus AEAD framing), and rejects bytes that are not a valid `SVM1`
    /// container after decryption. `Err` is a sentence for the user.
    pub async fn fetch_voice_message(
        &self,
        peer: &PeerTicket,
        reference: &siar_domain::AttachmentReference,
    ) -> Result<siar_voice_message::VoiceMessage, String> {
        /// 12-byte nonce + 16-byte Poly1305 tag around the container.
        const AEAD_OVERHEAD: u64 = 28;
        if reference.media_type != siar_domain::MediaType::AudioOpus {
            return Err("That isn’t a voice message.".into());
        }
        if reference.encrypted_size.bytes()
            > siar_voice_message::MAX_CONTAINER_BYTES as u64 + AEAD_OVERHEAD
        {
            return Err("That voice message is too long.".into());
        }
        let plaintext = self
            .service
            .fetch_attachment(peer, reference)
            .await
            .map_err(|e| {
                tracing::warn!(error = %e, "voice message fetch failed");
                "The sender couldn’t be reached.".to_owned()
            })?;
        crate::attach::validate_voice_message(&plaintext)
    }

    async fn fan_out_content(
        &self,
        conversation: ConversationId,
        message: MessageId,
        content: &MessageContent,
    ) {
        let siblings = self
            .contact_devices
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .siblings_with_ids(conversation);
        let mut copies = Vec::new();
        for (device, sibling) in siblings {
            let hidden = crate::peers::conversation_for(&sibling);
            match self.service
                .send_content(hidden, &sibling, content.clone())
                .await {
                Ok(copy) => copies.push((device, copy)),
                Err(e) => {
                    tracing::debug!(error = %e, "couldn’t queue a copy for a contact’s other device");
                }
            }
        }
        self.remember_copies(message, copies);
    }

    /// Recompute the breakdown of every message whose info is open, so the panel follows acks
    /// as they arrive. Cheap: the window opens one message at a time.
    pub(crate) fn refresh_message_info(&self) {
        let ids: Vec<MessageId> = self
            .watched_info
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .copied()
            .collect();
        for id in ids {
            let views: Vec<siar_ui_state::DeviceDeliveryView> = self
                .delivery_by_device(id)
                .into_iter()
                .map(|d| siar_ui_state::DeviceDeliveryView {
                    device: d.device,
                    state: d.state,
                })
                .collect();
            self.hub.update(|s| s.message_info.set(id, views));
        }
    }

    /// Where a sent message stands on each of the contact's devices: the first device, then any
    /// others it has. A message to a contact with one device has exactly one entry.
    #[must_use]
    pub fn delivery_by_device(
        &self,
        message: MessageId,
    ) -> Vec<crate::copy_tracking::DeviceDelivery> {
        use crate::copy_tracking::DeviceDelivery;
        let state_of = |id| {
            self.messages
                .get(id)
                .ok()
                .flatten()
                .map(|m| m.delivery_state)
        };
        let mut out = Vec::new();
        if let Some(state) = state_of(message) {
            out.push(DeviceDelivery {
                device: None,
                state,
            });
        }
        let copies = self
            .message_copies
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .copies_of(message);
        for (device, copy) in copies {
            if let Some(state) = state_of(copy) {
                out.push(DeviceDelivery {
                    device: Some(device),
                    state,
                });
            }
        }
        out
    }

    fn waiting_on(&self, relay: &iroh::EndpointId) -> bool {
        let now = std::time::Instant::now();
        self.mailbox_waits
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(relay)
            .is_some_and(|w| w.iter().any(|w| w.until > now))
    }

    /// Start waiting for a relay's answer to a check-in for `wait.conversation`.
    /// A second check-in for the same conversation replaces the first.
    fn expect_mailbox(&self, relay: iroh::EndpointId, wait: MailboxWait) {
        let mut waits = self
            .mailbox_waits
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let now = std::time::Instant::now();
        // Never grows without bound: expired entries go on every insert.
        waits.retain(|_, list| {
            list.retain(|w| w.until > now);
            !list.is_empty()
        });
        let list = waits.entry(relay).or_default();
        list.retain(|w| w.conversation != wait.conversation);
        list.push(wait);
    }

    /// A token-mailbox item from `relay`. Accepted only from a relay we are
    /// waiting on. Which contact it is for is not on the item, so it is tried
    /// against each contact we asked about; decryption is authenticated, so
    /// only the right one succeeds.
    fn accept_mailbox_item(
        &self,
        relay: &iroh::EndpointId,
        item: &siar_protocol::TokenMailboxEnvelope,
    ) {
        let candidates: Vec<(ConversationId, PeerTicket, DeviceId)> = {
            let now = std::time::Instant::now();
            self.mailbox_waits
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get(relay)
                .map(|list| {
                    list.iter()
                        .filter(|w| w.until > now)
                        .map(|w| (w.conversation, w.peer.clone(), w.sender_device))
                        .collect()
                })
                .unwrap_or_default()
        };
        if candidates.is_empty() {
            tracing::warn!(from = ?relay, "dropping an unsolicited mailbox delivery");
            return;
        }
        for (conversation, peer, sender_device) in candidates {
            match self.service.receive_token_mailbox_envelope(
                conversation,
                sender_device,
                &peer,
                item,
            ) {
                Ok(Some(content)) => {
                    self.hub.update(|s| {
                        s.sendable.insert(conversation);
                        s.record_incoming(conversation, item.id, item.created_at, content);
                    });
                    if self.hub.read(|s| s.selected) == Some(conversation) {
                        self.advance_read(conversation);
                    }
                    return;
                }
                Ok(None) => return, // already stored: a re-delivery, not a new message
                Err(_) => {}        // not this contact's; try the next
            }
        }
        tracing::debug!(from = ?relay, "a mailbox item matched none of the contacts asked about");
    }

    /// Collect from every configured relay, for a rotating slice of contacts.
    async fn poll_mailboxes(self: &Arc<Self>) {
        let relays = self
            .mailbox_relays
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let contacts = self.peers().all();
        if relays.is_empty() || contacts.is_empty() {
            return;
        }
        let take = contacts.len().min(MAILBOX_POLL_MAX_CONTACTS);
        let start = self
            .mailbox_cursor
            .fetch_add(take, std::sync::atomic::Ordering::Relaxed)
            % contacts.len();
        for relay in &relays {
            for i in 0..take {
                let (conversation, peer) = &contacts[(start + i) % contacts.len()];
                let sender_device = self
                    .device_directory
                    .device_at_endpoint(&peer.endpoint_addr.id)
                    .map_or_else(|| stand_in_device(peer), |(d, _)| d);
                self.expect_mailbox(
                    relay.endpoint_addr.id,
                    MailboxWait {
                        conversation: *conversation,
                        peer: peer.clone(),
                        sender_device,
                        until: std::time::Instant::now() + MAILBOX_WAIT,
                    },
                );
                if let Err(e) = self.service.send_anonymous_check_in(peer, relay).await {
                    // A relay that is down is routine, not something to show.
                    tracing::debug!(error = %e, "scheduled mailbox check-in failed");
                    break;
                }
                // Spread the requests out; a burst helps no one.
                tokio::time::sleep(Duration::from_millis(150)).await;
            }
        }
    }

    /// Ask the power gate whether a scheduled poll may run now.
    fn request_poll(self: &Arc<Self>) {
        use std::sync::atomic::Ordering::AcqRel;
        if self.mailbox_poll_busy.swap(true, AcqRel) {
            return; // one already queued or running
        }
        match self.power.admit(mailbox_work(), Parked::MailboxPoll) {
            Admission::Run | Admission::RunThrottled => self.run_poll(),
            Admission::Parked => {} // power_task resumes it; the flag stays set
        }
    }

    fn run_poll(self: &Arc<Self>) {
        let core = self.clone();
        tokio::spawn(async move {
            core.poll_mailboxes().await;
            core.mailbox_poll_busy
                .store(false, std::sync::atomic::Ordering::Release);
        });
    }

    /// Collect waiting relay-mailbox items on a schedule, from `relays`, every
    /// `interval` (first poll shortly after start). Power-gated like other
    /// background work: on low battery or saver a poll is deferred, never
    /// dropped, and at most one is ever queued. Replaces any earlier schedule's
    /// relay list; call it once at start-up.
    pub fn start_mailbox_polling(self: &Arc<Self>, relays: Vec<PeerTicket>, interval: Duration) {
        if relays.is_empty() {
            return;
        }
        *self
            .mailbox_relays
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = relays;
        let core = self.clone();
        tokio::spawn(async move {
            // Let the endpoint settle, then stay out of the start-up burst.
            tokio::time::sleep(Duration::from_secs(20)).await;
            let mut tick = tokio::time::interval(interval.max(Duration::from_secs(60)));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tick.tick().await;
                core.request_poll();
            }
        });
    }

    fn safety_for(&self, device: DeviceId, ticket: &PeerTicket) -> ContactSafety {
        ContactSafety {
            number: safety_number(&self.local_key, &ticket.ed25519_verifying),
            state: self.verification().state(device, &ticket.ed25519_verifying),
        }
    }

    /// Stores `safety` for the contact and, when a previously verified key
    /// has changed, raises a security event ONCE per transition into that
    /// state (not on every refresh).
    fn apply_safety(
        &self,
        s: &mut siar_ui_model::Slices,
        device: DeviceId,
        account: AccountId,
        safety: ContactSafety,
        at_startup: bool,
    ) {
        let was_changed = s
            .contact_safety
            .get(&device)
            .is_some_and(|c| c.state == VerificationState::KeyChanged);
        // Raise the warning once per transition INTO the changed state, and
        // not at all if the same warning from an earlier run is still open.
        if safety.state == VerificationState::KeyChanged
            && !was_changed
            && !if at_startup {
                // A standing condition the user already saw (even if they
                // resolved it) is not announced again at every launch.
                s.security_events
                    .has_any(SecurityEventKind::IdentityChanged, Some(account))
            } else {
                // During a session a NEW change warns again, unless the
                // same warning is still open.
                s.security_events
                    .has_unresolved(SecurityEventKind::IdentityChanged, Some(account))
            }
        {
            let id = s.security_events.push(
                SecurityEventKind::IdentityChanged,
                now_millis(),
                None,
                Some(account),
                vec![SecurityEventAction::Review],
            );
            if let Some(event) = s.security_events.events().into_iter().find(|e| e.id == id) {
                if let Err(e) = self
                    .security_repo
                    .upsert(&crate::security_log::to_stored(event))
                {
                    tracing::warn!(error = %e, "couldn’t save a security event");
                }
            }
        }
        s.contact_safety.insert(device, safety);
    }

    fn fail(&self, what: &str, e: impl std::fmt::Display) {
        tracing::warn!(error = %e, "{what}");
        self.hub.notify(
            NoticeLevel::Error,
            format!("{what}. Try again, and check the details in the log if it keeps happening."),
        );
    }

    /// Opens (creating if needed) the 1:1 conversation with `ticket`,
    /// makes it sendable and selects it.
    fn open_direct(&self, ticket: PeerTicket, name: Option<String>) {
        let conversation = self.peers().register(ticket.clone());
        let title = name.unwrap_or_else(|| ticket.endpoint_addr.id.fmt_short().to_string());
        self.hub.update(|s| {
            s.ensure_conversation(conversation, title, ConversationKind::Direct);
            s.sendable.insert(conversation);
            s.select(conversation);
        });
    }

    /// Loads one page of stored history, newest first from `before`.
    pub(crate) async fn load_history(
        self: &Arc<Self>,
        conversation: ConversationId,
        before: Option<u64>,
    ) -> Option<crate::history::Page> {
        let peer = self.peers().ticket(conversation).cloned()?;
        // A contact's extra devices wrote into the same shared inbound stream
        // with their own sessions: try each when opening a stored message.
        let mut openers = vec![peer];
        openers.extend(
            self.contact_devices
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .siblings_of(conversation),
        );
        let (repo, service) = (self.messages.clone(), self.service.clone());
        let (my_device, inbound) = (self.my_device, self.inbound_conversation);
        tokio::task::spawn_blocking(move || {
            crate::history::collect_page(
                &[conversation, inbound],
                before,
                PAGE_SIZE,
                my_device,
                |c, b, l| {
                    repo.timeline(c, b, l).unwrap_or_else(|e| {
                        tracing::warn!(error = %e, "couldn’t read stored messages");
                        Vec::new()
                    })
                },
                |payload| {
                    openers
                        .iter()
                        .find_map(|p| service.open_stored_payload(p, payload).ok())
                },
            )
        })
        .await
        .ok()
    }

    fn read_marks(&self) -> std::sync::MutexGuard<'_, ReadMarks> {
        self.read_marks
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// The user has seen everything in this chat up to now: persist it, so
    /// the same messages don't come back as unread after a restart.
    /// Persist a group message that just reached the timeline.
    fn remember_group_message(&self, conversation: ConversationId, message_id: MessageId) {
        let entry = self.hub.read(|s| {
            let t = s.timelines.get(&conversation)?;
            let found = t.visible().find(|e| e.message_id == message_id).cloned();
            found
        });
        if let Some(entry) = entry {
            self.group_history
                .remember(conversation, &entry, self.my_device);
        }
    }

    /// Write a group's current badge to disk; other chats are left alone.
    fn save_group_unread(&self, conversation: ConversationId) {
        let count = self.hub.read(|s| {
            s.groups.get(conversation)?;
            s.conversations
                .ordered()
                .iter()
                .find(|c| c.id == conversation)
                .map(|c| c.unread_count)
        });
        let Some(count) = count else {
            return;
        };
        let mut store = self
            .group_unread
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Err(e) = store.set(conversation, count) {
            tracing::warn!(error = %e, "couldn’t save group unread count");
        }
    }

    fn advance_read(&self, conversation: ConversationId) {
        self.save_group_unread(conversation);
        let newest = self.hub.read(|s| {
            s.timelines
                .get(&conversation)
                .and_then(|t| newest_incoming(t.visible()))
        });
        if let Some(n) = newest {
            if let Err(e) = self.read_marks().advance(conversation, n) {
                tracing::warn!(error = %e, "couldn’t save read state");
            }
        }
    }

    /// Start-up: bring back each saved chat's recent messages and its
    /// unread badge. A chat with no recorded mark is treated as already
    /// read (tracking starts now) — upgrading must not paint a wall of
    /// phantom unread badges over old history.
    pub(crate) async fn preload_history(self: &Arc<Self>) {
        let ids: Vec<ConversationId> = self.hub.read(|s| s.sendable.iter().copied().collect());
        for conversation in ids {
            self.ensure_history(conversation).await;
            let timeline_view = self.hub.read(|s| {
                s.timelines.get(&conversation).map(|t| {
                    (
                        newest_incoming(t.visible()),
                        t.visible().cloned().collect::<Vec<_>>(),
                    )
                })
            });
            let Some((newest, entries)) = timeline_view else {
                continue;
            };
            let mark = self.read_marks().get(conversation);
            match (mark, newest) {
                (None, Some(n)) => {
                    if let Err(e) = self.read_marks().advance(conversation, n) {
                        tracing::warn!(error = %e, "couldn’t save read state");
                    }
                }
                (Some(mark), _) => {
                    let unread = unread_above(entries.iter(), mark);
                    self.hub.update(|s| {
                        if s.selected != Some(conversation) {
                            s.conversations.set_unread(conversation, unread);
                        }
                    });
                }
                (None, None) => {}
            }
        }
    }

    /// First time a 1:1 chat is needed this session: pull its newest page.
    async fn ensure_history(self: &Arc<Self>, conversation: ConversationId) {
        if self
            .hub
            .read(|s| s.history.get(&conversation).is_some_and(|h| h.loaded))
        {
            return;
        }
        if let Some(page) = self.load_history(conversation, None).await {
            self.hub.update(|s| {
                s.apply_history_page(conversation, page.entries, page.next_before, page.exhausted)
            });
        }
    }

    fn rename_conversation(&self, conversation: ConversationId, name: &str) {
        self.hub.update(|s| {
            let existing = s
                .conversations
                .ordered()
                .iter()
                .find(|c| c.id == conversation)
                .cloned();
            if let Some(c) = existing {
                if c.display_name != name {
                    s.conversations.upsert(ConversationSummary {
                        display_name: name.to_string(),
                        ..c
                    });
                }
            }
        });
    }

    fn apply_group_summary(&self, s: &mut siar_ui_model::Slices, g: &siar_domain::GroupState) {
        s.groups.upsert(GroupSummary {
            conversation_id: g.conversation_id,
            display_label: format!("Group {}", g.conversation_id.fmt_short()),
            member_count: g.members().len(),
            members: g.members().iter().map(|m| m.account).collect(),
            is_admin: g.is_admin(self.local_account),
            epoch: g.epoch.number(),
        });
        s.ensure_conversation(
            g.conversation_id,
            format!("Group {}", g.conversation_id.fmt_short()),
            ConversationKind::Group,
        );
    }

    pub(crate) fn upsert_group_summary(&self, g: &siar_domain::GroupState) {
        self.hub.update(|s| self.apply_group_summary(s, g));
    }
}

/// plan.md §33's retry scheduler — identical cadence to `apps/cli`.
async fn retry_scheduler(service: Arc<MessageService>) {
    let mut interval = tokio::time::interval(Duration::from_secs(1));
    loop {
        interval.tick().await;
        if let Err(e) = service.retry_due().await {
            tracing::warn!(error = %e, "retry_due failed");
        }
    }
}

fn is_terminal(state: DeliveryState) -> bool {
    matches!(
        state,
        DeliveryState::Delivered
            | DeliveryState::Read
            | DeliveryState::Failed
            | DeliveryState::Expired
    )
}

/// Mirrors stored delivery state (Sent → Delivered on ACK, Failed…) into
/// the visible timelines. Before this, every sent message stayed on its
/// initial local state forever, because nothing read the repository back.
/// Only still-pending outgoing messages are polled, so the cost stays
/// proportional to what is actually in flight.
async fn delivery_poller(core: Arc<Core>) {
    let mut interval = tokio::time::interval(Duration::from_millis(1500));
    loop {
        interval.tick().await;
        core.refresh_message_info();
        let pending: Vec<(ConversationId, MessageId, DeliveryState)> = core.hub.read(|s| {
            s.timelines
                .iter()
                .flat_map(|(c, t)| {
                    t.visible()
                        .filter(|e| e.from_me && !is_terminal(e.delivery_state))
                        .map(move |e| (*c, e.message_id, e.delivery_state))
                })
                .collect()
        });
        if pending.is_empty() {
            continue;
        }
        let repo = core.messages.clone();
        // Snapshot the copy links now so the blocking task needs no lock on the core.
        let copies: Vec<Vec<(DeviceId, MessageId)>> = {
            let tracked = core
                .message_copies
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            pending
                .iter()
                .map(|(_, id, _)| tracked.copies_of(*id))
                .collect()
        };
        let changed = tokio::task::spawn_blocking(move || {
            pending
                .into_iter()
                .zip(copies)
                .filter_map(|((c, id, current), copies)| {
                    let own = repo.get(id).ok().flatten()?.delivery_state;
                    // Delivered once *any* of the contact's devices has it.
                    let copy_states: Vec<DeliveryState> = copies
                        .iter()
                        .filter_map(|(_, copy)| repo.get(*copy).ok().flatten())
                        .map(|m| m.delivery_state)
                        .collect();
                    let state = crate::copy_tracking::aggregate_state(own, &copy_states);
                    if state != own {
                        let _ = repo.update_delivery_state(id, state);
                    }
                    (state != current).then_some((c, id, state))
                })
                .collect::<Vec<_>>()
        })
        .await
        .unwrap_or_default();
        if !changed.is_empty() {
            core.hub.update(|s| {
                for (c, id, state) in changed {
                    s.timeline_mut(c).update_delivery_state(id, state);
                }
            });
        }
    }
}

fn now_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn base64_decode(s: &str) -> Result<Vec<u8>, String> {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD
        .decode(s.trim())
        .map_err(|e| e.to_string())
}

pub async fn command_loop(core: Arc<Core>, mut commands: mpsc::Receiver<AppCommand>) {
    while let Some(command) = commands.recv().await {
        match command {
            AppCommand::PairWithTicket { ticket_text } => match PeerTicket::decode(&ticket_text) {
                Ok(ticket) => {
                    // A pasted ticket of someone already saved keeps their name.
                    let name = core.hub.read(|s| {
                        s.contacts
                            .ordered()
                            .iter()
                            .find(|c| c.ticket_text.trim() == ticket_text.trim())
                            .map(|c| c.display_name.clone())
                    });
                    let conversation = crate::peers::conversation_for(&ticket);
                    core.open_direct(ticket, name);
                    // A contact made after linking must reach the account's other devices.
                    core.push_contact_to_siblings(&ticket_text, None).await;
                    core.ensure_history(conversation).await;
                    core.advance_read(conversation);
                    core.hub.notify(NoticeLevel::Success, "Paired — say hello.");
                }
                Err(e) => core.fail("That ticket couldn’t be read", e),
            },
            AppCommand::ResolveSecurityEvent { event_id } => {
                match core.security_repo.set_resolved(event_id) {
                    // The daemon owns this state: mark it in the hub too, so a
                    // window that sent the command (rather than resolving its
                    // own copy) sees the change come back as a sync delta.
                    // Idempotent for a local UI that already did it.
                    Ok(()) => core.hub.update(|s| {
                        s.security_events
                            .resolve(siar_ui_state::SecurityEventId::from_raw(event_id));
                    }),
                    Err(e) => core.fail("That change couldn’t be saved", e),
                }
            }
            AppCommand::SetContactVerified {
                device_id,
                verified,
            } => {
                let contact = core.hub.read(|s| {
                    s.contacts
                        .ordered()
                        .iter()
                        .find(|c| c.device_id == device_id)
                        .cloned()
                });
                let ticket = contact
                    .as_ref()
                    .and_then(|c| PeerTicket::decode(&c.ticket_text).ok());
                let (Some(contact), Some(ticket)) = (contact, ticket) else {
                    core.hub.notify(
                        NoticeLevel::Error,
                        "That contact’s details couldn’t be read.",
                    );
                    continue;
                };
                let result = if verified {
                    core.verification()
                        .mark(device_id, &ticket.ed25519_verifying)
                } else {
                    core.verification().unmark(device_id)
                };
                match result {
                    Ok(()) => {
                        let safety = core.safety_for(device_id, &ticket);
                        core.hub.update(|s| {
                            core.apply_safety(s, device_id, contact.account_id, safety, false)
                        });
                        core.hub.notify(
                            NoticeLevel::Success,
                            if verified {
                                "Marked as verified."
                            } else {
                                "Verification removed."
                            },
                        );
                    }
                    Err(e) => core.fail("Your choice couldn’t be saved", e),
                }
            }
            AppCommand::UseContact { device_id } => {
                let contact = core.hub.read(|s| {
                    s.contacts
                        .ordered()
                        .iter()
                        .find(|c| c.device_id == device_id)
                        .cloned()
                });
                match contact {
                    Some(c) => match PeerTicket::decode(&c.ticket_text) {
                        Ok(ticket) => {
                            let conversation = crate::peers::conversation_for(&ticket);
                            core.open_direct(ticket, Some(c.display_name.clone()));
                            core.hub.update(|s| s.open_content = true);
                            core.ensure_history(conversation).await;
                            core.advance_read(conversation);
                        }
                        Err(e) => core.fail("That contact’s ticket couldn’t be read", e),
                    },
                    None => tracing::warn!(?device_id, "UseContact for an unknown contact"),
                }
            }
            AppCommand::SendMessage { conversation, text } => {
                let Some(peer) = core.peers().ticket(conversation).cloned() else {
                    core.hub.notify(
                        NoticeLevel::Warning,
                        "This conversation has no paired peer yet.",
                    );
                    continue;
                };
                core.send_text_to(conversation, &peer, text).await;
            }
            AppCommand::SearchMessages { query } => core.search(query),
            AppCommand::SendReply {
                conversation,
                to,
                text,
            } => {
                core.send_to_chat(conversation, MessageContent::Reply { to, text })
                    .await;
            }
            AppCommand::React {
                conversation,
                target,
                kind,
                remove,
            } => {
                if usize::from(kind) < siar_domain::REACTIONS.len() {
                    let content = MessageContent::Reaction {
                        target,
                        kind,
                        remove,
                    };
                    core.send_to_chat(conversation, content).await;
                }
            }
            AppCommand::SendEmergencyAlert {
                kind,
                note,
                location,
            } => core.send_emergency(kind, note, location).await,
            AppCommand::LinkOpenOffer => {
                if let Err(why) = core.link_open_offer() {
                    core.hub.notify(NoticeLevel::Warning, why);
                }
            }
            AppCommand::LinkApprove {
                device,
                share_contacts,
            } => match core.link_approve(device, share_contacts).await {
                Ok(()) => core
                    .hub
                    .notify(NoticeLevel::Info, "Device approved and linked."),
                Err(why) => core.hub.notify(NoticeLevel::Warning, why),
            },
            AppCommand::LinkRevoke { device } => {
                if let Err(why) = core.link_revoke(device).await {
                    core.hub.notify(NoticeLevel::Warning, why);
                }
            }
            AppCommand::LoadMessageInfo { message_id } => {
                core.watched_info
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .insert(message_id);
                core.refresh_message_info();
            }
            AppCommand::CloseMessageInfo { message_id } => {
                core.watched_info
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(&message_id);
                core.hub.update(|s| s.message_info.forget(message_id));
            }
            command @ (AppCommand::PlayVoiceMessage { .. }
            | AppCommand::StopVoicePlayback
            | AppCommand::StartVoiceRecording { .. }
            | AppCommand::FinishVoiceRecording { .. }) => core.voice_command(command).await,
            command @ (AppCommand::StartCall { .. }
            | AppCommand::StartVideoCall { .. }
            | AppCommand::SetCallCamera { .. }
            | AppCommand::AcceptCall { .. }
            | AppCommand::EndCall { .. }
            | AppCommand::SetCallMuted { .. }) => core.call_command(command).await,
            AppCommand::RemoveGroupMember {
                conversation,
                member,
            } => match core
                .group_service
                .remove_account_mls(conversation, member)
                .await
            {
                Ok(_) => {
                    if let Ok(Some(state)) = core.group_service.group_state(conversation) {
                        core.upsert_group_summary(&state);
                    }
                    core.hub.notify(NoticeLevel::Success, "Member removed.");
                }
                Err(e) => {
                    // Some devices may already be out: show the real roster.
                    if let Ok(Some(state)) = core.group_service.group_state(conversation) {
                        core.upsert_group_summary(&state);
                    }
                    core.fail("That member couldn’t be removed", e);
                }
            },
            AppCommand::LinkGrantApproval { device } => {
                if let Err(why) = core.link_grant_approval(device).await {
                    core.hub.notify(NoticeLevel::Warning, why);
                }
            }
            AppCommand::LinkRevokeApproval { device } => {
                if let Err(why) = core.link_revoke_approval(device).await {
                    core.hub.notify(NoticeLevel::Warning, why);
                }
            }
            AppCommand::LinkReject { device } => {
                core.link_reject(device).await;
            }
            AppCommand::LinkJoin { ticket_text, code } => {
                match core.link_join(&ticket_text, &code).await {
                    Ok(()) => core.hub.notify(
                        NoticeLevel::Info,
                        "Request sent. Approve it on your other device.",
                    ),
                    Err(why) => core.hub.notify(NoticeLevel::Warning, why),
                }
            }
            AppCommand::SendAttachment { conversation, path } => {
                match crate::attach::read_for_sending(&path).await {
                    Err(why) => core.hub.notify(NoticeLevel::Warning, &why),
                    Ok((bytes, media_type)) => {
                        core.send_bytes(conversation, bytes, media_type).await;
                    }
                }
            }
            AppCommand::SendViaRelay {
                conversation,
                relay_ticket_text,
                text,
            } => {
                let (Some(peer), Some(relay)) = (
                    core.peers().ticket(conversation).cloned(),
                    core.decode_relay(&relay_ticket_text),
                ) else {
                    continue;
                };
                match core
                    .service
                    .send_text_via_relay(conversation, &peer, &relay, text.clone())
                    .await
                {
                    Ok(message_id) => {
                        core.hub.update(|s| {
                            s.record_outgoing(conversation, message_id, MessageContent::Text(text));
                        });
                    }
                    Err(e) => core.fail("Your message couldn’t be left at the relay", e),
                }
            }
            AppCommand::CheckRelayMailbox {
                conversation,
                relay_ticket_text,
            } => {
                let (Some(peer), Some(relay)) = (
                    core.peers().ticket(conversation).cloned(),
                    core.decode_relay(&relay_ticket_text),
                ) else {
                    continue;
                };
                // A ticket carries no device id (it is learned from the peer's
                // first envelope), so an unpaired-by-message contact gets a
                // stable stand-in derived from its transport key. It only
                // labels the stored row; nothing is authenticated by it.
                let sender_device = core
                    .device_directory
                    .device_at_endpoint(&peer.endpoint_addr.id)
                    .map_or_else(|| stand_in_device(&peer), |(d, _)| d);
                // Expect the answer BEFORE asking, or a fast relay could win the race.
                core.expect_mailbox(
                    relay.endpoint_addr.id,
                    MailboxWait {
                        conversation,
                        peer: peer.clone(),
                        sender_device,
                        until: std::time::Instant::now() + MAILBOX_WAIT,
                    },
                );
                if let Err(e) = core.service.send_anonymous_check_in(&peer, &relay).await {
                    core.fail("The relay couldn’t be reached", e);
                }
            }
            AppCommand::OpenConversation(conversation) => {
                core.hub.update(|s| s.conversations.mark_read(conversation));
                core.ensure_history(conversation).await;
                core.advance_read(conversation);
            }
            AppCommand::LoadEarlierMessages { conversation } => {
                let cursor = core.hub.read(|s| s.history.get(&conversation).copied());
                match cursor {
                    Some(h) if h.loaded && !h.exhausted => {
                        if let Some(page) = core.load_history(conversation, h.next_before).await {
                            core.hub.update(|s| {
                                s.apply_history_page(
                                    conversation,
                                    page.entries,
                                    page.next_before,
                                    page.exhausted,
                                )
                            });
                        }
                    }
                    _ => core.ensure_history(conversation).await,
                }
            }
            AppCommand::MarkRead { conversation, .. } => {
                core.hub.update(|s| s.conversations.mark_read(conversation));
                core.advance_read(conversation);
            }
            AppCommand::CreateGroup { founder } => {
                match core
                    .group_service
                    .create_group_mls(ConversationId::new(), founder)
                {
                    Ok(group_state) => {
                        core.upsert_group_summary(&group_state);
                        core.hub.update(|s| {
                            s.selected_group = Some(group_state.conversation_id);
                            s.open_content = true;
                        });
                        core.hub
                            .notify(NoticeLevel::Success, "Group created. Add members below.");
                    }
                    Err(e) => core.fail("The group couldn’t be created", e),
                }
            }
            AppCommand::AddGroupMember {
                conversation,
                new_member,
                input,
            } => {
                let peer_ticket = match PeerTicket::decode(&input.peer_ticket_text) {
                    Ok(t) => t,
                    Err(e) => {
                        core.fail("That ticket couldn’t be read", e);
                        continue;
                    }
                };
                core.device_directory.register(
                    new_member,
                    MemberDevice {
                        device_id: input.peer_device,
                        ticket: peer_ticket,
                    },
                );
                match core
                    .group_service
                    .add_member_mls(
                        conversation,
                        new_member,
                        input.peer_device,
                        &input.key_package_bytes,
                    )
                    .await
                {
                    Ok(()) => {
                        match core.group_service.group_state(conversation) {
                            Ok(Some(g)) => core.upsert_group_summary(&g),
                            Ok(None) => tracing::warn!(
                                "add_member_mls succeeded but group_state is empty — bug"
                            ),
                            Err(e) => tracing::warn!(error = %e, "couldn’t refresh group state"),
                        }
                        core.hub.notify(NoticeLevel::Success, "Member added.");
                    }
                    Err(e) => core.fail("The member couldn’t be added", e),
                }
            }
            AppCommand::SendGroupMessage { conversation, text } => {
                match core
                    .group_service
                    .send_text_mls(conversation, text.clone())
                    .await
                {
                    Ok(message_id) => {
                        core.hub.update(|s| {
                            s.record_outgoing(conversation, message_id, MessageContent::Text(text));
                        });
                        core.remember_group_message(conversation, message_id);
                    }
                    Err(e) => core.fail("Your group message couldn’t be sent", e),
                }
            }
            AppCommand::AcceptGroupInvite { conversation } => {
                let Some(invite) = core.hub.update(|s| s.pending_invites.remove(conversation))
                else {
                    tracing::warn!(?conversation, "AcceptGroupInvite with no pending invite");
                    continue;
                };
                if invite.carries_state {
                    // The invite brought the roster/admin record with it.
                    match core
                        .group_service
                        .join_group_from_invite(conversation, &invite.welcome_bytes)
                    {
                        Ok(group_state) => {
                            core.upsert_group_summary(&group_state);
                            core.hub
                                .notify(NoticeLevel::Success, "You joined the group.");
                        }
                        Err(e) => {
                            // Keep it listed: a transient failure shouldn’t destroy the invite.
                            core.hub.update(|s| s.pending_invites.add(invite));
                            core.fail("Joining the group failed", e);
                        }
                    }
                    continue;
                }
                let parsed: Result<siar_domain::GroupState, String> =
                    base64_decode(&invite.state_input)
                        .and_then(|b| postcard::from_bytes(&b).map_err(|e| e.to_string()));
                let group_state = match parsed {
                    Ok(g) => g,
                    Err(e) => {
                        // Put the invite back so the user can fix the paste and retry.
                        core.hub.update(|s| s.pending_invites.add(invite));
                        core.fail(
                            "That group state couldn’t be read — copy it again in full",
                            e,
                        );
                        continue;
                    }
                };
                match core.group_service.join_group_mls(
                    conversation,
                    &invite.welcome_bytes,
                    group_state.clone(),
                ) {
                    Ok(()) => {
                        core.upsert_group_summary(&group_state);
                        core.hub
                            .notify(NoticeLevel::Success, "You joined the group.");
                    }
                    Err(e) => core.fail("Joining the group failed", e),
                }
            }
            AppCommand::DeclineGroupInvite { conversation } => {
                core.hub.update(|s| {
                    s.pending_invites.remove(conversation);
                });
            }
            AppCommand::SaveContact {
                device_id,
                account_id,
                display_name,
                ticket_text,
                key_package_b64,
            } => {
                // Validate before persisting: an undecodable saved ticket would
                // silently fail every future start-up registration.
                let ticket = match PeerTicket::decode(&ticket_text) {
                    Ok(t) => t,
                    Err(e) => {
                        core.fail("That ticket couldn’t be read", e);
                        continue;
                    }
                };
                let stored = siar_storage::StoredContact {
                    device_id,
                    account_id,
                    display_name: display_name.clone(),
                    ticket_text: ticket_text.clone(),
                    key_package_b64: key_package_b64.clone(),
                    added_at_millis: now_millis(),
                };
                match core.contact_repo.upsert(&stored) {
                    Ok(()) => {
                        core.device_directory.register(
                            account_id,
                            MemberDevice {
                                device_id,
                                ticket: ticket.clone(),
                            },
                        );
                        let safety = core.safety_for(device_id, &ticket);
                        let conversation = core.peers().register(ticket);
                        core.hub.update(|s| {
                            core.apply_safety(s, device_id, account_id, safety, false);
                            s.contacts.upsert(SavedContact {
                                device_id,
                                account_id,
                                display_name: display_name.clone(),
                                ticket_text,
                                key_package_b64,
                            });
                            s.ensure_conversation(
                                conversation,
                                display_name.clone(),
                                ConversationKind::Direct,
                            );
                            s.sendable.insert(conversation);
                            s.selected_contact = Some(device_id);
                        });
                        core.rename_conversation(conversation, &display_name);
                        core.hub
                            .notify(NoticeLevel::Success, format!("Saved {display_name}."));
                    }
                    Err(e) => core.fail("The contact couldn’t be saved", e),
                }
            }
            AppCommand::RemoveContact { device_id } => match core.contact_repo.remove(device_id) {
                Ok(()) => core.hub.update(|s| s.contacts.remove(device_id)),
                Err(e) => core.fail("The contact couldn’t be removed", e),
            },
            AppCommand::LoadAttachmentPreview {
                message_id,
                reference,
            } => {
                let peer = core
                    .hub
                    .read(|s| s.conversation_of_message(message_id))
                    .and_then(|c| core.peers().ticket(c).cloned());
                let Some(peer) = peer else {
                    core.hub.update(|s| {
                        s.attachment_previews
                            .set_failed(message_id, "no paired peer to fetch it from".into())
                    });
                    continue;
                };
                // Part 13: user-initiated, so saver never blocks it; only
                // hard safety (very hot / critically low battery for a big
                // blob) holds it, and it resumes by itself.
                let admission = core.power.admit(
                    preview_work(&reference),
                    Parked::Preview(Box::new(PreviewJob {
                        peer: peer.clone(),
                        message_id,
                        reference: reference.clone(),
                    })),
                );
                if admission == Admission::Parked {
                    core.hub.update(|s| {
                        s.attachment_previews.set_failed(
                            message_id,
                            "waiting for the device to cool down or charge — it will load by itself"
                                .into(),
                        )
                    });
                    continue;
                }
                // Spawned: fetch may hit the network (plan.md §22) and must
                // not stall sends queued behind it.
                spawn_preview(core.clone(), admission, peer, message_id, reference);
            }
        }
    }
    // The UI (or daemon) is done with us: leave the network politely so peers
    // see an orderly close rather than waiting out a timeout.
    if tokio::time::timeout(Duration::from_secs(5), core.service.shutdown())
        .await
        .is_err()
    {
        tracing::warn!("transport shutdown timed out; exiting anyway");
    }
}

/// Run a preview, one-at-a-time when the power policy asks for throttling.
fn spawn_preview(
    core: Arc<Core>,
    admission: Admission,
    peer: PeerTicket,
    message_id: MessageId,
    reference: siar_domain::AttachmentReference,
) {
    tokio::spawn(async move {
        let _permit = if admission == Admission::RunThrottled {
            core.power.throttle().acquire_owned().await.ok()
        } else {
            None
        };
        load_attachment_preview(core, peer, message_id, reference).await
    });
}

/// Samples the OS power state, mirrors it into the Settings card (only when
/// it changed — no redraw churn), and resumes parked work when allowed.
async fn power_task(core: Arc<Core>) {
    let mut tick = tokio::time::interval(Duration::from_secs(5));
    let mut n: u32 = 0;
    loop {
        tick.tick().await;
        if n.is_multiple_of(6) {
            core.power.sample_system();
        }
        n = n.wrapping_add(1);
        let status = core.power.status();
        if core.hub.read(|s| s.power.as_ref() != Some(&status)) {
            core.hub.update(|s| s.power = Some(status));
        }
        for (what, admission) in core.power.release_due() {
            match what {
                Parked::Preview(job) => {
                    let PreviewJob {
                        peer,
                        message_id,
                        reference,
                    } = *job;
                    core.hub
                        .update(|s| s.attachment_previews.set_loading(message_id));
                    spawn_preview(core.clone(), admission, peer, message_id, reference);
                }
                Parked::Preload => {
                    let c = core.clone();
                    tokio::spawn(async move { c.preload_history().await });
                }
                Parked::MailboxPoll => core.run_poll(),
            }
        }
    }
}

/// fetch → decrypt → decode → downscale for one image attachment.
async fn load_attachment_preview(
    core: Arc<Core>,
    peer: PeerTicket,
    message_id: MessageId,
    reference: siar_domain::AttachmentReference,
) {
    let fail = |why: String| {
        core.hub
            .update(|s| s.attachment_previews.set_failed(message_id, why));
    };
    let plaintext = match core.service.fetch_attachment(&peer, &reference).await {
        Ok(b) => b,
        Err(e) => {
            tracing::warn!(error = %e, "attachment fetch failed");
            return fail("the sender couldn’t be reached".into());
        }
    };
    // CPU-bound and I/O-free (see siar-media-image): keep it off the
    // async executor threads.
    let result = tokio::task::spawn_blocking(move || {
        let decoded = siar_media_image::decode_image(&plaintext)?;
        siar_media_image::generate_preview(&decoded)
    })
    .await;
    match result {
        Ok(Ok(encoded)) => core.hub.update(|s| {
            s.attachment_previews.set_ready(
                message_id,
                encoded.jpeg_bytes,
                encoded.width,
                encoded.height,
            );
        }),
        Ok(Err(e)) => {
            tracing::warn!(error = %e, "attachment decode failed");
            fail("the image couldn’t be decoded".into());
        }
        Err(e) => {
            tracing::error!(error = %e, "decode task panicked");
            fail("the image couldn’t be decoded".into());
        }
    }
}

/// plan.md §112's receive flow, feeding the UI hub.
async fn incoming_loop(
    core: Arc<Core>,
    mut incoming: mpsc::Receiver<siar_transport::IncomingFrame>,
) {
    while let Some(frame) = incoming.recv().await {
        // Part 28 §61: admission BEFORE any decryption, storage or ACK, keyed on
        // the transport-authenticated sender (never `envelope.sender`). Every
        // wire kind is rationed, not just chat envelopes.
        let standing = core.standing_of(&frame.from);
        if let Err(reject) =
            core.ingress
                .admit_wire(frame.from.as_bytes(), standing, &frame.message)
        {
            core.note_throttled(&frame.from, reject);
            continue;
        }
        let envelope = match frame.message {
            WireMessage::V1(envelope) => envelope,
            // The answer to an anonymous check-in we sent.
            WireMessage::TokenMailboxDeposit(item) => {
                core.accept_mailbox_item(&frame.from, &item);
                continue;
            }
            WireMessage::Link(message) => {
                core.handle_link_message(frame.from, message).await;
                continue;
            }
            // Relay-only traffic: not an ordinary chat client's job.
            WireMessage::Mesh(_)
            | WireMessage::MailboxCheckIn(_)
            | WireMessage::AnonymousMailboxCheckIn(_)
            | WireMessage::RouteAdvertisement(_) => {
                tracing::warn!(from = ?frame.from, "dropping a relay-only frame — this app isn't a relay");
                continue;
            }
        };

        if matches!(
            envelope.kind,
            EnvelopeKind::GroupEvent
                | EnvelopeKind::GroupMlsCommit
                | EnvelopeKind::GroupMlsWelcome
                | EnvelopeKind::GroupMlsApplication
        ) {
            match envelope.kind {
                EnvelopeKind::GroupMlsWelcome if core.try_auto_join_welcome(&envelope).await => {}
                EnvelopeKind::GroupMlsWelcome => {
                    // Does the invite carry the group record itself (this
                    // version), or is it a bare welcome from an older client?
                    let carries_state =
                        siar_messaging::WelcomeBundle::decode(&envelope.payload).is_some();
                    core.hub.update(|s| {
                        s.pending_invites.add(PendingInvite {
                            conversation_id: envelope.conversation_id,
                            from_device: envelope.sender,
                            welcome_bytes: envelope.payload,
                            state_input: String::new(),
                            carries_state,
                        });
                    });
                    core.hub.notify(
                        NoticeLevel::Info,
                        "You were invited to a group — see Groups.",
                    );
                }
                _ => match core
                    .group_service
                    .handle_incoming_mls(envelope.conversation_id, &envelope)
                {
                    Ok(Some(content)) => {
                        core.hub.update(|s| {
                            s.record_incoming(
                                envelope.conversation_id,
                                envelope.message_id,
                                envelope.sequence,
                                content,
                            );
                        });
                        core.remember_group_message(envelope.conversation_id, envelope.message_id);
                        core.save_group_unread(envelope.conversation_id);
                    }
                    Ok(None) => {
                        // A commit may have changed the roster (someone was
                        // added): show the new member count and epoch.
                        if let Ok(Some(g)) =
                            core.group_service.group_state(envelope.conversation_id)
                        {
                            core.upsert_group_summary(&g);
                        }
                    }
                    Err(e) => tracing::warn!(error = %e, "failed to handle incoming group frame"),
                },
            }
            continue;
        }

        // 1:1: route by WHO SENT IT, not by whoever is selected. A contact's
        // extra device is the same contact: its frames land in the same chat.
        let routed = match core.peers().ticket_of_endpoint(&frame.from).cloned() {
            Some(t) => {
                let c = crate::peers::conversation_for(&t);
                Some((t, c))
            }
            None => core
                .contact_devices
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .lookup_endpoint(&frame.from)
                .map(|(c, t)| (t, c)),
        };
        let Some((peer, conversation)) = routed else {
            let first_time = core
                .warned_unknown
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(frame.from);
            tracing::warn!(from = ?frame.from, "dropping a frame from an unpaired device");
            if first_time {
                core.hub.notify(
                    NoticeLevel::Warning,
                    "A device you haven’t paired with tried to message you. It was ignored.",
                );
            }
            continue;
        };
        let (message_id, sequence) = (envelope.message_id, envelope.sequence);
        match core.service.handle_incoming(&peer, envelope).await {
            Ok(Some(IncomingEvent::Content(content))) => {
                let title = frame.from.fmt_short().to_string();
                core.hub.update(|s| {
                    s.ensure_conversation(conversation, title, ConversationKind::Direct);
                    s.sendable.insert(conversation);
                    s.record_incoming(conversation, message_id, sequence, content);
                });
                // Arrived while this chat is on screen: it is read.
                if core.hub.read(|s| s.selected) == Some(conversation) {
                    core.advance_read(conversation);
                }
            }
            Ok(_) => {} // ACKs and call signals are not timeline content
            Err(e) => tracing::warn!(error = %e, "failed to handle incoming frame"),
        }
    }
}
