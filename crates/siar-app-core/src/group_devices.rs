//! Putting a person's other devices into the MLS groups the person is already in.
//!
//! Linking a second device used to leave it outside every group. An MLS key package is
//! single-use and a device holds one pending identity at a time, so this runs **one group per
//! fresh package**, driven by the device that already is in the groups:
//!
//! ```text
//!  A (in the groups)                         B (the newly linked device)
//!   |-- KeyPackageRequest ------------------->|  (only once B has restarted into the account)
//!   |<----------------------- OwnKeyPackage --|  B's current, unused package
//!   |  add_own_device_mls(group 1, package)   |
//!   |-- MLS Welcome ------------------------->|  B joins automatically (same account)
//!   |<----------------------- OwnKeyPackage --|  B publishes a *fresh* package after each join
//!   |  ...next group, until none are missing  |
//! ```
//!
//! A package is never used twice: reusing one would add a leaf to the group that B can never
//! join. Everything between the devices is accepted only from a device linked to this account.

use std::path::Path;

use serde::{Deserialize, Serialize};
use siar_domain::{ConversationId, DeviceId};
use siar_messaging::{KeyPackageDirectory, MemberDevice, WelcomeBundle};
use siar_protocol::link::LinkMessage;
use siar_protocol::WireMessage;

use crate::core::Core;
use siar_ui_model::NoticeLevel;

const FILE: &str = "group_devices.bin";

/// Which groups each linked device has already been added to.
#[derive(Debug, Default, Serialize, Deserialize)]
struct GroupDevicesFile {
    done: Vec<(ConversationId, DeviceId)>,
}

fn load(dir: &Path) -> GroupDevicesFile {
    std::fs::read(dir.join(FILE))
        .ok()
        .and_then(|b| postcard::from_bytes(&b).ok())
        .unwrap_or_default()
}

fn save(dir: &Path, file: &GroupDevicesFile) -> std::io::Result<()> {
    let bytes = postcard::to_allocvec(file).expect("plain data always serializes");
    let tmp = dir.join(format!("{FILE}.tmp"));
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(tmp, dir.join(FILE))
}

impl Core {
    async fn send_link(&self, to: iroh::EndpointAddr, msg: LinkMessage) {
        if let Err(e) = self.service.send_wire(to, &WireMessage::Link(msg)).await {
            tracing::debug!(error = %e, "couldn’t reach a linked device about groups");
        }
    }

    /// Ask each linked device that is missing from one of our groups for a key package. Cheap and
    /// repeatable; run periodically, so a device that was offline or not yet restarted is picked
    /// up later.
    pub(crate) async fn sync_group_devices(&self) {
        if self.link_restart_needed() {
            return; // not settled into the account yet
        }
        let groups = self.group_service.mls_conversations();
        if groups.is_empty() {
            return;
        }
        let done = load(&self.data_dir).done;
        for (device, ticket) in self.sibling_tickets() {
            if groups.iter().any(|c| !done.contains(&(*c, device))) {
                self.send_link(ticket.endpoint_addr.clone(), LinkMessage::KeyPackageRequest)
                    .await;
            }
        }
    }

    /// A linked device asked for a key package: answer with the current, unused one. Not before
    /// this device has restarted into the account, or the Welcome that follows would be lost.
    pub(crate) async fn handle_key_package_request(&self, from: iroh::EndpointId) {
        use base64::Engine as _;
        if self.link_restart_needed() {
            return;
        }
        let Some((_, ticket)) = self
            .sibling_tickets()
            .into_iter()
            .find(|(_, t)| t.endpoint_addr.id == from)
        else {
            tracing::warn!(
                ?from,
                "ignoring a key-package request from a device that is not linked"
            );
            return;
        };
        let b64 = self.hub.read(|s| s.identity.key_package.clone());
        let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(b64.trim()) else {
            return;
        };
        if bytes.is_empty() {
            return;
        }
        self.send_link(
            ticket.endpoint_addr,
            LinkMessage::OwnKeyPackage { key_package: bytes },
        )
        .await;
    }

    /// A linked device offered a key package: spend it on the next group it is missing from.
    pub(crate) async fn handle_own_key_package(
        &self,
        from: iroh::EndpointId,
        key_package: Vec<u8>,
    ) {
        let Some((device, ticket)) = self
            .sibling_tickets()
            .into_iter()
            .find(|(_, t)| t.endpoint_addr.id == from)
        else {
            tracing::warn!(
                ?from,
                "ignoring a key package from a device that is not linked"
            );
            return;
        };
        // Single-use: never spend the same package twice.
        {
            let used = self
                .group_packages_used
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if used.get(&device) == Some(&key_package) {
                return;
            }
        }
        let mut file = load(&self.data_dir);
        let Some(conversation) = self
            .group_service
            .mls_conversations()
            .into_iter()
            .find(|c| !file.done.contains(&(*c, device)))
        else {
            return; // already in every group
        };
        // It is addressed through the directory (this account's devices), so register it.
        self.device_directory.register(
            self.local_account,
            MemberDevice {
                device_id: device,
                ticket,
            },
        );
        match self
            .group_service
            .add_own_device_mls(conversation, device, &key_package)
            .await
        {
            Ok(()) => {
                self.group_packages_used
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .insert(device, key_package);
                file.done.push((conversation, device));
                if let Err(e) = save(&self.data_dir, &file) {
                    tracing::warn!(error = %e, "couldn’t save which groups the device is in");
                }
            }
            Err(e) => tracing::warn!(error = %e, "couldn’t add the linked device to a group"),
        }
    }

    /// If `envelope` is a Welcome for a group **this account** is already in, from one of its own
    /// devices, join it without asking (the person already chose to be in it). Returns whether it
    /// was handled; otherwise the caller shows it as an ordinary invite.
    pub(crate) async fn try_auto_join_welcome(
        &self,
        envelope: &siar_protocol::v1::Envelope,
    ) -> bool {
        let Some(bundle) = WelcomeBundle::decode(&envelope.payload) else {
            return false;
        };
        if !bundle.state.is_member(self.local_account)
            || !self
                .sibling_tickets()
                .iter()
                .any(|(d, _)| *d == envelope.sender)
        {
            return false;
        }
        match self
            .group_service
            .join_group_from_invite(envelope.conversation_id, &envelope.payload)
        {
            Ok(state) => {
                self.upsert_group_summary(&state);
                self.hub.notify(
                    NoticeLevel::Info,
                    "A group from your other device is now on this one too.",
                );
                self.offer_fresh_key_package().await;
                true
            }
            Err(e) => {
                tracing::warn!(error = %e, "couldn’t join a group from our own device automatically");
                false
            }
        }
    }

    /// The package that was just consumed is gone: make a new one, show it as this device's key
    /// package, and offer it to the linked devices so the next group can follow.
    async fn offer_fresh_key_package(&self) {
        use base64::Engine as _;
        if self
            .group_service
            .publish_key_package(&*self.key_package_directory)
            .is_err()
        {
            return;
        }
        let Some(bytes) = self.key_package_directory.take(self.my_device) else {
            return;
        };
        let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
        self.hub.update(|s| s.identity.key_package = b64);
        for (_, ticket) in self.sibling_tickets() {
            self.send_link(
                ticket.endpoint_addr,
                LinkMessage::OwnKeyPackage {
                    key_package: bytes.clone(),
                },
            )
            .await;
        }
    }

    /// A device was unlinked: take it out of every group it was added to.
    pub(crate) async fn remove_device_from_groups(&self, device: DeviceId) {
        let mut file = load(&self.data_dir);
        let groups: Vec<ConversationId> = file
            .done
            .iter()
            .filter(|(_, d)| *d == device)
            .map(|(c, _)| *c)
            .collect();
        for conversation in groups {
            if let Err(e) = self
                .group_service
                .remove_own_device_mls(conversation, device)
                .await
            {
                tracing::warn!(error = %e, "couldn’t remove an unlinked device from a group");
            }
        }
        file.done.retain(|(_, d)| *d != device);
        if let Err(e) = save(&self.data_dir, &file) {
            tracing::warn!(error = %e, "couldn’t save the group list");
        }
    }

    /// Groups a linked device has been added to (tests only).
    #[cfg(test)]
    pub(crate) fn groups_added_for(&self, device: DeviceId) -> usize {
        load(&self.data_dir)
            .done
            .iter()
            .filter(|(_, d)| *d == device)
            .count()
    }
}
