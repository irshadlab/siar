//! Delegated device approval ("custody option C").
//!
//! Only the device that created an account holds the root key, so only it could approve new
//! devices. Handing the root key to another device would make that device a full takeover risk
//! and cannot be undone. Instead the root key stays where it is and signs a small, **expiring,
//! revocable** [`ApprovalDelegation`] naming one other device. That device may then issue
//! certificates with *its own* key, shipped together with the delegation as the chain.
//!
//! The limits are what make this safer than sharing the key:
//!
//! * **Depth one.** A delegate can mint ordinary devices only, never another approver (it cannot
//!   issue `LINK_NEW_DEVICE`, `REVOKE_DEVICE` or `ROTATE_ACCOUNT_STATE`), so authority cannot
//!   spread beyond what the root key holder granted.
//! * **No escalation.** What a delegate mints is capped at the Standard role's capabilities.
//! * **Expiry is mandatory** and bounded by [`MAX_DELEGATION_LIFETIME_MILLIS`]; the root renews it.
//! * **Revocable** by serial number, independent of the device list, for the emergency case.
//! * **Time-bound by issue time.** A certificate counts if it was issued inside the delegation's
//!   window, so devices a delegate linked honestly are not orphaned when the delegation lapses.
//!   (The trade-off: a *stolen* delegate can mint devices until the serial is revoked, which is
//!   why the lifetime is short and revocation exists.)
//!
//! Wire formats are untouched: [`DeviceCertificate`] is unchanged, and the delegation travels
//! beside it.

use serde::{Deserialize, Serialize};
use siar_domain::{AccountId, DeviceId};

use crate::capability::DeviceCapabilitySet;
use crate::certificate::DeviceCertificate;
use crate::linking_authority::DeviceRole;
use crate::root_key::{RootIdentityKey, RootPublicKey};

/// Longest a delegation may last. Short on purpose: the root key holder renews it while online.
pub const MAX_DELEGATION_LIFETIME_MILLIS: u64 = 30 * 24 * 60 * 60 * 1000;

/// Domain tag mixed into the signed bytes so a root signature over a delegation can never be
/// replayed as a signature over any other root-signed structure, and vice versa.
const DOMAIN: &[u8] = b"siar/approval-delegation/v1";

/// What the root key signs: "`delegate_device_id` (with this key) may approve devices for
/// `account_id` between `issued_at_millis` and `expires_at_millis`."
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalDelegation {
    pub account_id: AccountId,
    pub delegate_device_id: DeviceId,
    pub delegate_public_key: [u8; 32],
    /// Distinguishes this delegation from any other for revocation; chosen by the root holder.
    pub serial: u64,
    pub issued_at_millis: u64,
    pub expires_at_millis: u64,
    /// 64 raw signature bytes (as in [`DeviceCertificate::signature`]).
    pub signature: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum DelegationError {
    #[error("the delegation's signature is not the account root's")]
    BadDelegationSignature,
    #[error("the delegation is malformed (empty or over-long validity)")]
    BadValidity,
    #[error("the certificate was issued outside the delegation's validity window")]
    OutsideWindow,
    #[error("the delegation has been revoked")]
    Revoked,
    #[error("the delegation and certificate are for different accounts")]
    AccountMismatch,
    #[error("the certificate is not signed by the delegate's device key")]
    BadCertificateSignature,
    #[error("a delegate may only issue ordinary devices, not approvers or administrators")]
    OverBroadCapabilities,
}

impl ApprovalDelegation {
    fn payload(&self) -> Vec<u8> {
        #[derive(Serialize)]
        struct Payload<'a> {
            domain: &'a [u8],
            account_id: AccountId,
            delegate_device_id: DeviceId,
            delegate_public_key: [u8; 32],
            serial: u64,
            issued_at_millis: u64,
            expires_at_millis: u64,
        }
        postcard::to_allocvec(&Payload {
            domain: DOMAIN,
            account_id: self.account_id,
            delegate_device_id: self.delegate_device_id,
            delegate_public_key: self.delegate_public_key,
            serial: self.serial,
            issued_at_millis: self.issued_at_millis,
            expires_at_millis: self.expires_at_millis,
        })
        .expect("postcard encoding of a fixed-shape struct cannot fail")
    }

    /// Issued by the root key holder. `expires_at_millis` is clamped to
    /// [`MAX_DELEGATION_LIFETIME_MILLIS`] after `issued_at_millis`.
    #[must_use]
    pub fn issue(
        root: &RootIdentityKey,
        account_id: AccountId,
        delegate_device_id: DeviceId,
        delegate_public_key: [u8; 32],
        serial: u64,
        issued_at_millis: u64,
        expires_at_millis: u64,
    ) -> Self {
        let expires_at_millis = expires_at_millis
            .min(issued_at_millis.saturating_add(MAX_DELEGATION_LIFETIME_MILLIS));
        let mut d = Self {
            account_id,
            delegate_device_id,
            delegate_public_key,
            serial,
            issued_at_millis,
            expires_at_millis,
            signature: Vec::new(),
        };
        d.signature = root.sign(&d.payload()).to_vec();
        d
    }

    /// Signature and shape only; time and revocation are judged against a certificate in
    /// [`verify_delegated_certificate`].
    pub fn verify_signature(&self, root: &RootPublicKey) -> Result<(), DelegationError> {
        if self.expires_at_millis <= self.issued_at_millis
            || self.expires_at_millis - self.issued_at_millis > MAX_DELEGATION_LIFETIME_MILLIS
        {
            return Err(DelegationError::BadValidity);
        }
        let sig: [u8; 64] = self
            .signature
            .as_slice()
            .try_into()
            .map_err(|_| DelegationError::BadDelegationSignature)?;
        root.verify(&self.payload(), &sig)
            .map_err(|_| DelegationError::BadDelegationSignature)
    }

    /// Whether the delegation is in force at `now_millis` (used by the delegate itself to know
    /// when it needs renewing; contacts judge a certificate by its issue time instead).
    #[must_use]
    pub fn is_active(&self, now_millis: u64) -> bool {
        (self.issued_at_millis..self.expires_at_millis).contains(&now_millis)
    }
}

/// The most a delegate may put in a certificate it issues: an ordinary device.
#[must_use]
pub fn delegate_capability_ceiling() -> DeviceCapabilitySet {
    DeviceRole::Standard.default_capabilities()
}

/// Issue a certificate as a delegate, signing with the delegate device's own key.
/// Refuses anything above the delegate ceiling, so a buggy caller cannot mint an approver.
#[allow(clippy::too_many_arguments)]
pub fn issue_as_delegate(
    sign_with_device_key: impl FnOnce(&[u8]) -> [u8; 64],
    delegation: &ApprovalDelegation,
    device_id: DeviceId,
    device_public_key: [u8; 32],
    issued_at_millis: u64,
    capabilities: DeviceCapabilitySet,
    generation: u64,
) -> Result<DeviceCertificate, DelegationError> {
    if !delegate_capability_ceiling().contains(capabilities) {
        return Err(DelegationError::OverBroadCapabilities);
    }
    if !delegation.is_active(issued_at_millis) {
        return Err(DelegationError::OutsideWindow);
    }
    Ok(DeviceCertificate::issue_with(
        sign_with_device_key,
        delegation.account_id,
        device_id,
        device_public_key,
        issued_at_millis,
        None,
        capabilities,
        generation,
    ))
}

/// Everything a verifier must check for a certificate issued under a delegation.
/// `revoked_serials` are the delegations the account has revoked.
pub fn verify_delegated_certificate(
    certificate: &DeviceCertificate,
    delegation: &ApprovalDelegation,
    root: &RootPublicKey,
    revoked_serials: &[u64],
) -> Result<(), DelegationError> {
    delegation.verify_signature(root)?;
    if revoked_serials.contains(&delegation.serial) {
        return Err(DelegationError::Revoked);
    }
    if certificate.account_id != delegation.account_id {
        return Err(DelegationError::AccountMismatch);
    }
    if !delegation.is_active(certificate.issued_at_millis) {
        return Err(DelegationError::OutsideWindow);
    }
    if !delegate_capability_ceiling().contains(certificate.capabilities) {
        return Err(DelegationError::OverBroadCapabilities);
    }
    certificate
        .verify_signature(&RootPublicKey(delegation.delegate_public_key))
        .map_err(|_| DelegationError::BadCertificateSignature)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};

    const T0: u64 = 1_000_000;
    const DAY: u64 = 24 * 60 * 60 * 1000;

    struct World {
        root: RootIdentityKey,
        account: AccountId,
        delegate_key: SigningKey,
        delegate_device: DeviceId,
        delegation: ApprovalDelegation,
    }

    fn world() -> World {
        let root = RootIdentityKey::generate();
        let account = AccountId::new();
        let delegate_key = SigningKey::from_bytes(&[9u8; 32]);
        let delegate_device = DeviceId::new();
        let delegation = ApprovalDelegation::issue(
            &root,
            account,
            delegate_device,
            delegate_key.verifying_key().to_bytes(),
            1,
            T0,
            T0 + 10 * DAY,
        );
        World { root, account, delegate_key, delegate_device, delegation }
    }

    fn delegated_cert(w: &World, at: u64, caps: DeviceCapabilitySet) -> Result<DeviceCertificate, DelegationError> {
        issue_as_delegate(
            |m| w.delegate_key.sign(m).to_bytes(),
            &w.delegation,
            DeviceId::new(),
            [5u8; 32],
            at,
            caps,
            1,
        )
    }

    #[test]
    fn a_delegate_can_approve_a_standard_device_and_everyone_can_verify_the_chain() {
        let w = world();
        let cert = delegated_cert(&w, T0 + DAY, DeviceRole::Standard.default_capabilities()).unwrap();
        let root_pk = w.root.root_public_key();
        verify_delegated_certificate(&cert, &w.delegation, &root_pk, &[]).unwrap();
        // It is *not* a root-signed certificate: the plain check must refuse it.
        assert!(cert.verify_signature(&root_pk).is_err());
        let _ = w.delegate_device;
    }

    #[test]
    fn a_delegate_can_never_mint_an_approver_or_an_administrator() {
        let w = world();
        for caps in [
            DeviceCapabilitySet::ALL,
            DeviceCapabilitySet::LINK_NEW_DEVICE,
            DeviceCapabilitySet::REVOKE_DEVICE,
            DeviceCapabilitySet::ROTATE_ACCOUNT_STATE,
            DeviceRole::Standard.default_capabilities().union(DeviceCapabilitySet::LINK_NEW_DEVICE),
        ] {
            assert_eq!(delegated_cert(&w, T0 + DAY, caps).unwrap_err(), DelegationError::OverBroadCapabilities);
        }
        // Even a hand-forged over-broad certificate signed by the delegate is refused by verifiers.
        let forged = DeviceCertificate::issue_with(
            |m| w.delegate_key.sign(m).to_bytes(),
            w.account,
            DeviceId::new(),
            [5u8; 32],
            T0 + DAY,
            None,
            DeviceCapabilitySet::ALL,
            1,
        );
        assert_eq!(
            verify_delegated_certificate(&forged, &w.delegation, &w.root.root_public_key(), &[]).unwrap_err(),
            DelegationError::OverBroadCapabilities
        );
    }

    #[test]
    fn the_validity_window_and_revocation_are_enforced() {
        let w = world();
        let std_caps = DeviceRole::Standard.default_capabilities();
        let pk = w.root.root_public_key();
        // Issued while valid: accepted, and stays accepted after the delegation lapses.
        let cert = delegated_cert(&w, T0 + DAY, std_caps).unwrap();
        verify_delegated_certificate(&cert, &w.delegation, &pk, &[]).unwrap();
        // The delegate refuses to issue outside its window...
        assert_eq!(delegated_cert(&w, T0 - 1, std_caps).unwrap_err(), DelegationError::OutsideWindow);
        assert_eq!(delegated_cert(&w, T0 + 10 * DAY, std_caps).unwrap_err(), DelegationError::OutsideWindow);
        // ...and a verifier refuses a certificate back-dated or forward-dated outside it.
        let late = DeviceCertificate::issue_with(
            |m| w.delegate_key.sign(m).to_bytes(),
            w.account, DeviceId::new(), [5u8; 32], T0 + 11 * DAY, None, std_caps, 1,
        );
        assert_eq!(verify_delegated_certificate(&late, &w.delegation, &pk, &[]).unwrap_err(), DelegationError::OutsideWindow);
        // Revoking the serial kills every certificate under it, including earlier ones.
        assert_eq!(
            verify_delegated_certificate(&cert, &w.delegation, &pk, &[7, 1]).unwrap_err(),
            DelegationError::Revoked
        );
        verify_delegated_certificate(&cert, &w.delegation, &pk, &[7]).unwrap();
    }

    #[test]
    fn forgeries_are_rejected() {
        let w = world();
        let std_caps = DeviceRole::Standard.default_capabilities();
        let pk = w.root.root_public_key();
        let cert = delegated_cert(&w, T0 + DAY, std_caps).unwrap();

        // A delegation not signed by the account's root (an attacker names themselves delegate).
        let attacker = RootIdentityKey::generate();
        let fake = ApprovalDelegation::issue(&attacker, w.account, w.delegate_device,
            w.delegate_key.verifying_key().to_bytes(), 1, T0, T0 + DAY);
        assert_eq!(verify_delegated_certificate(&cert, &fake, &pk, &[]).unwrap_err(), DelegationError::BadDelegationSignature);

        // Tampering with any delegation field invalidates it (here: extend its life).
        let mut longer = w.delegation.clone();
        longer.expires_at_millis += DAY;
        assert_eq!(verify_delegated_certificate(&cert, &longer, &pk, &[]).unwrap_err(), DelegationError::BadDelegationSignature);

        // A certificate signed by some other key than the delegate's.
        let other = SigningKey::from_bytes(&[3u8; 32]);
        let stranger = DeviceCertificate::issue_with(
            |m| other.sign(m).to_bytes(),
            w.account, DeviceId::new(), [5u8; 32], T0 + DAY, None, std_caps, 1,
        );
        assert_eq!(verify_delegated_certificate(&stranger, &w.delegation, &pk, &[]).unwrap_err(), DelegationError::BadCertificateSignature);

        // A certificate for a different account.
        let elsewhere = DeviceCertificate::issue_with(
            |m| w.delegate_key.sign(m).to_bytes(),
            AccountId::new(), DeviceId::new(), [5u8; 32], T0 + DAY, None, std_caps, 1,
        );
        assert_eq!(verify_delegated_certificate(&elsewhere, &w.delegation, &pk, &[]).unwrap_err(), DelegationError::AccountMismatch);
    }

    #[test]
    fn a_delegation_signature_is_not_a_certificate_signature_and_lifetime_is_capped() {
        let w = world();
        // Domain separation: the delegation's signed bytes differ from any certificate payload, so
        // a root signature on one cannot verify as the other.
        let root_pk = w.root.root_public_key();
        let as_cert = DeviceCertificate {
            account_id: w.account,
            device_id: w.delegate_device,
            device_public_key: w.delegation.delegate_public_key,
            issued_at_millis: T0,
            expires_at_millis: Some(T0 + 10 * DAY),
            capabilities: DeviceCapabilitySet::ALL,
            generation: 1,
            signature: w.delegation.signature.clone(),
        };
        assert!(as_cert.verify_signature(&root_pk).is_err());
        // A year-long request is clamped to the maximum.
        let long = ApprovalDelegation::issue(&w.root, w.account, w.delegate_device,
            w.delegation.delegate_public_key, 2, T0, T0 + 365 * DAY);
        assert_eq!(long.expires_at_millis, T0 + MAX_DELEGATION_LIFETIME_MILLIS);
        long.verify_signature(&root_pk).unwrap();
        // One that claims more than the maximum (hand-built) is refused.
        let mut absurd = long.clone();
        absurd.expires_at_millis = T0 + 365 * DAY;
        assert_eq!(absurd.verify_signature(&root_pk).unwrap_err(), DelegationError::BadValidity);
    }
}
