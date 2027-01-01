//! Durable identity audit trail (Part 04 §35): which devices joined or left
//! this account. A failure to write it never blocks the operation itself.

use std::path::Path;
use std::sync::Arc;

use siar_domain::{AccountId, DeviceId};
use siar_event_log::{EventStore, StoolapEventStore};
use siar_identity_audit_recorder::IdentityAuditRecorder;

pub(crate) struct Audit {
    store: Arc<dyn EventStore + Send + Sync>,
    recorder: IdentityAuditRecorder,
}

/// This app tracks linked devices by certificate, not by directory
/// generation, so no generation number is claimed.
const NO_GENERATION: u64 = 0;

impl Audit {
    pub(crate) fn open(data_dir: &Path) -> Option<Self> {
        match StoolapEventStore::open(&data_dir.join("audit.events").display().to_string()) {
            Ok(store) => {
                let store: Arc<dyn EventStore + Send + Sync> = Arc::new(store);
                Some(Self {
                    recorder: IdentityAuditRecorder::new(store.clone()),
                    store,
                })
            }
            Err(e) => {
                tracing::warn!(error = %e, "audit log unavailable");
                None
            }
        }
    }

    pub(crate) async fn linked(&self, account: AccountId, device: DeviceId) {
        if let Err(e) = self
            .recorder
            .record_device_linked(account, device, NO_GENERATION)
            .await
        {
            tracing::warn!(error = %e, "couldn’t record a linked device");
        }
    }

    pub(crate) async fn revoked(&self, account: AccountId, device: DeviceId) {
        if let Err(e) = self
            .recorder
            .record_device_revoked(account, device, NO_GENERATION)
            .await
        {
            tracing::warn!(error = %e, "couldn’t record a removed device");
        }
    }

    /// Shared with the emergency report log.
    pub(crate) fn store(&self) -> &Arc<dyn EventStore + Send + Sync> {
        &self.store
    }

    #[cfg(test)]
    pub(crate) async fn len(&self) -> usize {
        self.store
            .read_log(siar_event_log::LocalLogOffset(0), 1000)
            .await
            .map_or(0, |v| v.len())
    }
}
