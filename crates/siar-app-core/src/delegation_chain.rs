//! Delegated device approval on the wire and on disk (custody option C; the rules themselves are
//! in `siar_identity_multidevice::delegation`).
//!
//! **Wire.** No message format changes. The opaque `certificate` bytes that `Approved` and
//! `DeviceAdded` already carry become `postcard(certificate) ++ postcard(delegation)` when a
//! delegate issued the certificate. A receiver reads the certificate and treats any remainder as
//! the chain. A device that predates this reads only the certificate, fails the root-signature
//! check (it was signed by the delegate) and ignores the announcement: it degrades safely rather
//! than trusting something it cannot verify.

use std::path::Path;

use serde::{Deserialize, Serialize};
use siar_domain::DeviceId;
use siar_identity_multidevice::certificate::DeviceCertificate;
use siar_identity_multidevice::delegation::{verify_delegated_certificate, ApprovalDelegation};
use siar_identity_multidevice::root_key::RootPublicKey;

const FILE: &str = "approval_delegation.bin";

/// A root-signed certificate, or a delegate-signed one with the delegation that backs it.
pub fn encode_chain(
    certificate: &DeviceCertificate,
    delegation: Option<&ApprovalDelegation>,
) -> Result<Vec<u8>, postcard::Error> {
    let mut bytes = postcard::to_allocvec(certificate)?;
    if let Some(d) = delegation {
        bytes.extend(postcard::to_allocvec(d)?);
    }
    Ok(bytes)
}

/// Inverse of [`encode_chain`]. `None` if the bytes are not a certificate, or the remainder is
/// not exactly one delegation.
#[must_use]
pub fn decode_chain(bytes: &[u8]) -> Option<(DeviceCertificate, Option<ApprovalDelegation>)> {
    let (certificate, rest) = postcard::take_from_bytes::<DeviceCertificate>(bytes).ok()?;
    if rest.is_empty() {
        return Some((certificate, None));
    }
    let delegation = postcard::from_bytes::<ApprovalDelegation>(rest).ok()?;
    Some((certificate, Some(delegation)))
}

/// Is `certificate` valid for the account whose root public key is `root`? Root-signed directly,
/// or issued by a delegate under an unrevoked delegation.
#[must_use]
pub fn chain_is_valid(
    root: [u8; 32],
    certificate: &DeviceCertificate,
    delegation: Option<&ApprovalDelegation>,
    revoked_serials: &[u64],
) -> bool {
    let root = RootPublicKey(root);
    match delegation {
        None => certificate.verify_signature(&root).is_ok(),
        Some(d) => verify_delegated_certificate(certificate, d, &root, revoked_serials).is_ok(),
    }
}

/// What this device remembers about delegation. A separate file so no existing file changes
/// shape.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct DelegationFile {
    /// On a delegate: the root-signed grant that lets it approve devices.
    pub mine: Option<ApprovalDelegation>,
    /// On the root holder: delegations it granted (device and serial).
    pub granted: Vec<(DeviceId, u64)>,
    /// On the root holder: serials it revoked, in case a delegate must be cut off.
    pub revoked: Vec<u64>,
    pub next_serial: u64,
}

impl DelegationFile {
    #[must_use]
    pub fn load(dir: &Path) -> Self {
        std::fs::read(dir.join(FILE))
            .ok()
            .and_then(|b| postcard::from_bytes(&b).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, dir: &Path) -> std::io::Result<()> {
        let bytes = postcard::to_allocvec(self).expect("plain data always serializes");
        let tmp = dir.join(format!("{FILE}.tmp"));
        std::fs::write(&tmp, bytes)?;
        std::fs::rename(tmp, dir.join(FILE))
    }
}

#[cfg(test)]
mod tests {
    use siar_crypto::DeviceIdentity;
    use siar_domain::AccountId;
    use siar_identity_multidevice::capability::DeviceCapabilitySet;
    use siar_identity_multidevice::delegation::issue_as_delegate;
    use siar_identity_multidevice::linking_authority::DeviceRole;
    use siar_identity_multidevice::root_key::RootIdentityKey;

    use super::*;

    const T0: u64 = 5_000_000;

    #[test]
    fn root_and_delegated_chains_round_trip_and_verify() {
        let root = RootIdentityKey::generate();
        let account = AccountId::new();
        let key = DeviceIdentity::generate();
        let d = ApprovalDelegation::issue(
            &root,
            account,
            DeviceId::new(),
            key.verifying_key().to_bytes(),
            1,
            T0,
            T0 + 1000,
        );
        let caps = DeviceRole::Standard.default_capabilities();

        let direct =
            DeviceCertificate::issue(&root, account, DeviceId::new(), [1; 32], T0, None, caps, 1);
        let bytes = encode_chain(&direct, None).unwrap();
        let (c, none) = decode_chain(&bytes).unwrap();
        assert!(none.is_none() && chain_is_valid(root.root_public_key().0, &c, None, &[]));

        let via = issue_as_delegate(
            |m| key.sign(m).to_bytes(),
            &d,
            DeviceId::new(),
            [2; 32],
            T0 + 1,
            caps,
            1,
        )
        .unwrap();
        let bytes = encode_chain(&via, Some(&d)).unwrap();
        let (c, dd) = decode_chain(&bytes).unwrap();
        let dd = dd.expect("delegation travels with the certificate");
        let pk = root.root_public_key().0;
        assert!(chain_is_valid(pk, &c, Some(&dd), &[]));
        assert!(!chain_is_valid(pk, &c, Some(&dd), &[1]), "revoked");
        assert!(
            !chain_is_valid(pk, &c, None, &[]),
            "a delegate-signed certificate is not root-signed"
        );
        assert!(!chain_is_valid(
            RootIdentityKey::generate().root_public_key().0,
            &c,
            Some(&dd),
            &[]
        ));
    }

    #[test]
    fn a_joining_device_accepts_only_a_valid_chain_for_itself() {
        use crate::linking::accept_certificate_chain;
        let root = RootIdentityKey::generate();
        let account = AccountId::new();
        let approver = DeviceIdentity::generate();
        let d = ApprovalDelegation::issue(
            &root,
            account,
            DeviceId::new(),
            approver.verifying_key().to_bytes(),
            1,
            T0,
            T0 + 1000,
        );
        let (me, my_key) = (DeviceId::new(), [6u8; 32]);
        let caps = DeviceRole::Standard.default_capabilities();
        let cert = issue_as_delegate(
            |m| approver.sign(m).to_bytes(),
            &d,
            me,
            my_key,
            T0 + 1,
            caps,
            1,
        )
        .unwrap();
        let pk = root.root_public_key();
        accept_certificate_chain(&pk, &cert, Some(&d), me, &my_key, T0 + 2).unwrap();
        // No chain, a chain under another root, a certificate for another device: all refused.
        assert!(accept_certificate_chain(&pk, &cert, None, me, &my_key, T0 + 2).is_err());
        let other = RootIdentityKey::generate().root_public_key();
        assert!(accept_certificate_chain(&other, &cert, Some(&d), me, &my_key, T0 + 2).is_err());
        assert!(
            accept_certificate_chain(&pk, &cert, Some(&d), DeviceId::new(), &my_key, T0 + 2)
                .is_err()
        );
    }

    #[test]
    fn garbage_and_trailing_junk_are_not_a_chain() {
        let root = RootIdentityKey::generate();
        let cert = DeviceCertificate::issue(
            &root,
            AccountId::new(),
            DeviceId::new(),
            [1; 32],
            T0,
            None,
            DeviceCapabilitySet::SEND_MESSAGE,
            1,
        );
        let mut bytes = encode_chain(&cert, None).unwrap();
        assert!(decode_chain(&[1, 2, 3]).is_none());
        bytes.extend([9, 9, 9]); // remainder that is not a delegation
        assert!(decode_chain(&bytes).is_none());
    }

    #[test]
    fn the_file_round_trips_and_a_damaged_one_is_empty() {
        let dir = std::env::temp_dir().join(format!("siar-deleg-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut f = DelegationFile::default();
        f.revoked.push(7);
        f.next_serial = 3;
        f.save(&dir).unwrap();
        let g = DelegationFile::load(&dir);
        assert_eq!((g.revoked, g.next_serial), (vec![7], 3));
        std::fs::write(dir.join(FILE), b"\xff junk").unwrap();
        assert!(DelegationFile::load(&dir).mine.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
