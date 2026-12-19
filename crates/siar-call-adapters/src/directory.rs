use std::collections::HashMap;
use std::sync::{Arc, RwLock, RwLockReadGuard};

use ed25519_dalek::VerifyingKey;
use siar_call_core::{DeviceDirectory as CallDeviceDirectory, PeerClass};
use siar_call_security::DeviceKeyDirectory;
use siar_crypto::PeerTrustState;
use siar_domain::{AccountId, DeviceId};
use siar_identity_multidevice::{
    DeviceCapabilitySet, DeviceDirectory, DeviceDirectoryEntry, DeviceStatus, IdentityError, RootPublicKey, TrustedAccountStore,
};

#[derive(Default)]
struct Inner {
    store: TrustedAccountStore,
    /// Accounts whose directory was accepted (the store has no iterator).
    accounts: Vec<AccountId>,
    trust: HashMap<AccountId, PeerTrustState>,
}

/// A device can take part in a call only if the account's *signed* directory says it is active,
/// its certificate has not expired, and it is certified for realtime media: a headless relay or
/// a notification-only device is never offered a call and its signatures are never believed.
pub struct CallDirectory {
    inner: RwLock<Inner>,
    clock: Arc<dyn Fn() -> u64 + Send + Sync>,
}

impl CallDirectory {
    /// `clock`: unix milliseconds (certificate expiry is checked against it at every lookup).
    pub fn new(clock: Arc<dyn Fn() -> u64 + Send + Sync>) -> Self {
        Self { inner: RwLock::new(Inner::default()), clock }
    }

    fn read(&self) -> RwLockReadGuard<'_, Inner> {
        self.inner.read().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Accept a signed directory for an account whose root key we already trust. Errors are the
    /// identity layer's: bad signature, rollback, or a fork at the same generation.
    pub fn accept_directory(&self, directory: DeviceDirectory, root: &RootPublicKey) -> Result<(), IdentityError> {
        let account = directory.account_id;
        let mut g = self.inner.write().unwrap_or_else(std::sync::PoisonError::into_inner);
        g.store.accept(directory, root)?;
        if !g.accounts.contains(&account) {
            g.accounts.push(account);
        }
        Ok(())
    }

    pub fn set_trust(&self, account: AccountId, state: PeerTrustState) {
        self.inner.write().unwrap_or_else(std::sync::PoisonError::into_inner).trust.insert(account, state);
    }

    fn usable(&self, e: &DeviceDirectoryEntry) -> bool {
        let now = (self.clock)();
        e.status == DeviceStatus::Active
            && e.certificate.expires_at_millis.is_none_or(|x| x > now)
            && e.certificate.capabilities.contains(DeviceCapabilitySet::REALTIME_MEDIA)
    }

    fn find<R>(&self, device: DeviceId, f: impl FnOnce(AccountId, &DeviceDirectoryEntry) -> R) -> Option<R> {
        let g = self.read();
        for account in &g.accounts {
            if let Some(entry) = g.store.directory_for(*account)?.devices.iter().find(|d| d.device_id == device) {
                return Some(f(*account, entry));
            }
        }
        None
    }
}

impl CallDirectory {
    /// The transport endpoint records the account's signed directory lists for `device`
    /// (opaque to identity; `siar-call-io` defines what a call endpoint record contains).
    pub fn endpoints_of(&self, device: DeviceId) -> Vec<Vec<u8>> {
        self.find(device, |_, e| if self.usable(e) { e.transport_endpoints.iter().map(|x| x.0.clone()).collect() } else { Vec::new() }).unwrap_or_default()
    }

    /// Which device does this endpoint record belong to? Only usable devices answer: a revoked
    /// or expired device's endpoint is unknown, so its connections are not attributed to it.
    pub fn device_by_endpoint(&self, endpoint: &[u8]) -> Option<DeviceId> {
        let g = self.read();
        for account in &g.accounts {
            let dir = g.store.directory_for(*account)?;
            if let Some(e) = dir.devices.iter().find(|e| self.usable(e) && e.transport_endpoints.iter().any(|x| x.0 == endpoint)) {
                return Some(e.device_id);
            }
        }
        None
    }
}

impl CallDeviceDirectory for CallDirectory {
    fn devices_of(&self, account: AccountId) -> Vec<DeviceId> {
        let g = self.read();
        g.store
            .directory_for(account)
            .map(|d| d.active_devices().filter(|e| self.usable(e)).map(|e| e.device_id).collect())
            .unwrap_or_default()
    }

    fn account_of(&self, device: DeviceId) -> Option<AccountId> {
        self.find(device, |a, _| a)
    }

    fn class_of(&self, account: AccountId) -> PeerClass {
        match self.read().trust.get(&account).copied().unwrap_or(PeerTrustState::Unknown) {
            PeerTrustState::Verified | PeerTrustState::Trusted => PeerClass::Contact,
            PeerTrustState::Unknown | PeerTrustState::Seen => PeerClass::Unknown,
            PeerTrustState::Revoked | PeerTrustState::Blocked => PeerClass::Blocked,
        }
    }
}

impl DeviceKeyDirectory for CallDirectory {
    fn verifying_key(&self, device: DeviceId) -> Option<VerifyingKey> {
        self.find(device, |_, e| self.usable(e).then(|| VerifyingKey::from_bytes(&e.certificate.device_public_key).ok()).flatten())?
    }

    /// Anything not positively usable counts as revoked: unknown device, revoked, expired, or
    /// not certified for realtime media. Absence is not trust (§26).
    fn is_revoked(&self, device: DeviceId) -> bool {
        !self.find(device, |_, e| self.usable(e)).unwrap_or(false)
    }
}
