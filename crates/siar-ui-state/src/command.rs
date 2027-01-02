//! `AppCommand`/`AppEvent` (plan.md §54): the boundary between the UI and
//! the messaging core. UI components only ever construct `AppCommand`s
//! and react to `AppEvent`s — never call `MessageService` methods
//! directly, which is what keeps `siar-messaging`/`siar-transport` out of
//! `apps/desktop`'s component code (plan.md §86).
//!
//! Scoped to what's actually implemented through Phase 3 — plan.md §54's
//! fuller list (`AddContact`, `DownloadAttachment`, `StartCall`, ...)
//! grows this enum as those features land, not before; an unused variant
//! that nothing can act on yet is just dead weight in the match arms.

use crate::group_list::AddMemberInput;
use siar_domain::{
    AccountId, AttachmentReference, ConversationId, DeviceId, MessageContent, MessageId,
    MessageText,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmergencyKind {
    Sos,
    Safe,
    Medical,
    Trapped,
    Food,
    Water,
    Shelter,
    Evacuate,
    Hazard,
}

#[derive(Debug, Clone)]
pub enum AppCommand {
    SendMessage {
        conversation: ConversationId,
        text: MessageText,
    },
    OpenConversation(ConversationId),
    /// Send a local file to a direct conversation. `path` is read by the
    /// process that owns the core (the daemon), so it must be absolute.
    SendAttachment {
        conversation: ConversationId,
        path: String,
    },
    /// Open a one-time offer to add another device to this account.
    LinkOpenOffer,
    /// A person approved a waiting device (after comparing its fingerprint).
    LinkApprove {
        device: DeviceId,
        /// Also give the new device this device's contacts.
        share_contacts: bool,
    },
    LinkReject {
        device: DeviceId,
    },
    /// Remove a linked device from this account.
    LinkRevoke {
        device: DeviceId,
    },
    /// Show where one sent message stands on each of the contact's devices.
    LoadMessageInfo {
        message_id: MessageId,
    },
    /// The info panel was closed.
    CloseMessageInfo {
        message_id: MessageId,
    },
    /// Let a linked device approve new devices too (the account key stays on this device).
    LinkGrantApproval {
        device: DeviceId,
    },
    /// Take that permission back.
    LinkRevokeApproval {
        device: DeviceId,
    },
    /// Join an account from this (fresh) device with an offer's ticket + code.
    LinkJoin {
        ticket_text: String,
        code: String,
    },
    /// Send text through a relay's anonymous token mailbox instead of
    /// directly (the peer collects it later with `CheckRelayMailbox`).
    SendViaRelay {
        conversation: ConversationId,
        relay_ticket_text: String,
        text: MessageText,
    },
    /// Ask a relay for anonymous mailbox items from this conversation's peer.
    /// Items arrive over the next few seconds as ordinary new messages.
    CheckRelayMailbox {
        conversation: ConversationId,
        relay_ticket_text: String,
    },
    MarkRead {
        conversation: ConversationId,
        through_sequence: u64,
    },
    /// plan.md §27 group creation, MLS path (`GroupService::
    /// create_group_mls`) — the only path this UI wires up; the
    /// original static-key path stays CLI/test-only for now, matching
    /// `group_service.rs`'s own note that a caller picks one path per
    /// conversation.
    CreateGroup {
        founder: AccountId,
    },
    /// Mirrors `apps/cli`'s `group-add-member` exactly — see
    /// `AddMemberInput`'s doc comment for why the four raw fields are
    /// pre-parsed before this command is ever constructed.
    AddGroupMember {
        conversation: ConversationId,
        new_member: AccountId,
        input: AddMemberInput,
    },
    /// Search message text; an empty query clears the results.
    SearchMessages {
        query: String,
    },
    SendReply {
        conversation: ConversationId,
        to: MessageId,
        text: MessageText,
    },
    /// Direct chats only: groups don't record who sent what.
    React {
        conversation: ConversationId,
        target: MessageId,
        kind: u8,
        remove: bool,
    },
    /// Alert every saved contact.
    SendEmergencyAlert {
        kind: EmergencyKind,
        note: String,
        /// (latitude, longitude) in millionths of a degree, only if the
        /// person chose to share it.
        location: Option<(i32, i32)>,
    },
    /// Fetch and play a received voice message.
    PlayVoiceMessage {
        message_id: MessageId,
        reference: AttachmentReference,
    },
    StopVoicePlayback,
    StartVoiceRecording {
        conversation: ConversationId,
    },
    /// Stop recording; send it, or throw it away.
    FinishVoiceRecording {
        send: bool,
    },
    /// Ring a saved contact (voice).
    StartCall {
        peer: AccountId,
    },
    /// Ring a saved contact with video.
    StartVideoCall {
        peer: AccountId,
    },
    SetCallCamera {
        call: crate::CallKey,
        on: bool,
    },
    AcceptCall {
        call: crate::CallKey,
    },
    /// Decline, cancel or hang up, whichever fits the call’s state.
    EndCall {
        call: crate::CallKey,
    },
    SetCallMuted {
        call: crate::CallKey,
        muted: bool,
    },
    /// Admin only: remove an account (all of its devices) from a group.
    RemoveGroupMember {
        conversation: ConversationId,
        member: AccountId,
    },
    SendGroupMessage {
        conversation: ConversationId,
        text: MessageText,
    },
    /// Accepts a `PendingInvite` — `state_input` is read from
    /// `PendingInviteState` by the component dispatching this, not
    /// carried on the command itself, since `GroupService::
    /// join_group_mls` needs the *decoded* `GroupState`, and decoding
    /// happens in `apps/desktop`'s command loop (the one place that's
    /// allowed to call `siar-messaging` directly — see `app.rs`'s
    /// module doc).
    AcceptGroupInvite {
        conversation: ConversationId,
    },
    DeclineGroupInvite {
        conversation: ConversationId,
    },
    /// Persists a contact (see `siar-storage`'s `ContactRepository`) —
    /// dispatched either from the "save as contact" step next to
    /// pairing, or from the add-member form's own save action.
    SaveContact {
        device_id: siar_domain::DeviceId,
        account_id: AccountId,
        display_name: String,
        ticket_text: String,
        key_package_b64: Option<String>,
    },
    RemoveContact {
        device_id: siar_domain::DeviceId,
    },
    /// Dispatched by `MessageTimeline` the first time it renders an
    /// image attachment it hasn't requested yet (see
    /// `AttachmentPreviewState`'s doc comment for why this is on-demand
    /// rather than automatic). Only meaningful for `MessageContent::
    /// Attachment` entries whose `MediaType` is one of the still-image
    /// kinds `siar-media-image` can actually decode — the component
    /// dispatching this is what checks that, so this command doesn't
    /// need its own `MediaType` match to stay a thin data carrier.
    LoadAttachmentPreview {
        message_id: MessageId,
        reference: AttachmentReference,
    },
    /// Pair with a peer from a pasted ticket: opens (or reuses) the
    /// direct conversation with that peer and selects it. The UI has
    /// already run the host's ticket validator, so a failure here is a
    /// genuine runtime failure, reported back as a notice.
    PairWithTicket {
        ticket_text: String,
    },
    /// Record (or clear) that the user compared this contact's safety
    /// number out of band. The core remembers the contact's key at that
    /// moment, so a later key change is detected as "identity changed".
    SetContactVerified {
        device_id: siar_domain::DeviceId,
        verified: bool,
    },
    /// The user resolved a security event: persist that, so it stays
    /// resolved after a restart. (The in-memory log is already updated.)
    ResolveSecurityEvent {
        event_id: u64,
    },
    /// Load the next page of older messages for a 1:1 conversation.
    LoadEarlierMessages {
        conversation: siar_domain::ConversationId,
    },
    /// Start/open the direct conversation with a saved contact.
    UseContact {
        device_id: siar_domain::DeviceId,
    },
}

#[derive(Debug, Clone)]
pub enum AppEvent {
    MessageAdded {
        conversation: ConversationId,
        message_id: MessageId,
        content: MessageContent,
    },
    MessageSent {
        message_id: MessageId,
    },
    MessageDelivered {
        message_id: MessageId,
    },
    NetworkChanged(crate::NetworkState),
    /// Part 28 §42: a background task translates a real security event
    /// (a verified `DeviceRevocation`, a `SecurityEpoch` advance from a
    /// root-key rotation, a new `DeviceCertificate`) into
    /// `crate::SecurityEventKind` before ever constructing this
    /// variant — see `security_event.rs`'s own top doc comment for why
    /// that translation, not a `siar-crypto` dependency here, is what
    /// keeps this crate's boundary rule intact.
    SecurityEventRaised(crate::SecurityEventKind),
}
