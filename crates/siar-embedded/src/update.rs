//! §106–§113, §115: what makes an update acceptable.
//!
//! The rules, in the order they are applied: the manifest must be signed by a trusted release key
//! (§109: TLS alone is not enough, which is also what makes USB, LAN and preloaded updates safe,
//! §113); it must be for this target; it must be **newer** than what is installed (an old, validly
//! signed release is a downgrade attack, so it is refused as an update); and it must fit the
//! database (§112, from Part 09). The artifact is then checked against the signed digest, streamed
//! so a large image never has to sit in memory (§21).
//!
//! `min_schema`/`max_schema` are the oldest and newest database schema a release can open. The
//! spec's manifest names only `min_schema`; the upper bound is needed to decide whether a rollback
//! is safe at all (§112), so it is carried and signed too. `security_critical` is likewise signed:
//! it is what lets §115's "security-critical update may override" be honoured without letting
//! anyone who can edit an unsigned flag push an update through an emergency.

use std::fmt;
use std::str::FromStr;

use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};

const DOMAIN: &[u8] = b"siar/embedded-update-manifest/v1";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Version {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
}

impl Version {
    #[must_use]
    pub const fn new(major: u32, minor: u32, patch: u32) -> Self {
        Self { major, minor, patch }
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

impl FromStr for Version {
    type Err = UpdateError;
    /// Strictly `MAJOR.MINOR.PATCH` in decimal: no signs, whitespace, suffixes or leading zeros.
    fn from_str(s: &str) -> Result<Self, UpdateError> {
        let bad = || UpdateError::InvalidManifest("version must be MAJOR.MINOR.PATCH");
        let mut parts = s.split('.');
        let mut next = || -> Result<u32, UpdateError> {
            let p = parts.next().ok_or_else(bad)?;
            if p.is_empty() || (p.len() > 1 && p.starts_with('0')) || !p.bytes().all(|b| b.is_ascii_digit()) {
                return Err(bad());
            }
            p.parse().map_err(|_| bad())
        };
        let v = Self { major: next()?, minor: next()?, patch: next()? };
        if parts.next().is_some() {
            return Err(bad());
        }
        Ok(v)
    }
}

/// e.g. `aarch64-unknown-linux-gnu`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TargetTriple(String);

impl TargetTriple {
    pub fn new(s: impl Into<String>) -> Result<Self, UpdateError> {
        let s = s.into();
        let ok = !s.is_empty()
            && s.len() <= 64
            && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-' | b'.'));
        if ok {
            Ok(Self(s))
        } else {
            Err(UpdateError::InvalidManifest("target triple"))
        }
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// BLAKE3 of the artifact.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Digest(pub [u8; 32]);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateManifest {
    pub version: Version,
    pub target: TargetTriple,
    pub digest: Digest,
    pub min_schema: u32,
    pub max_schema: u32,
    pub security_critical: bool,
    /// 64 raw Ed25519 bytes over [`UpdateManifest::signing_bytes`].
    pub signature: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum UpdateError {
    #[error("malformed manifest: {0}")]
    InvalidManifest(&'static str),
    /// Deliberately one error for "unsigned", "wrong key" and "tampered": a verifier gives an
    /// attacker nothing to distinguish.
    #[error("the update is not signed by a trusted release key")]
    BadSignature,
    #[error("the update is for a different target")]
    WrongTarget,
    #[error("version {offered} is not newer than the installed {installed}")]
    NotNewer { installed: Version, offered: Version },
    #[error("the database (schema {db}) is older than this release can open (min {min})")]
    SchemaTooOld { db: u32, min: u32 },
    #[error("the database (schema {db}) is newer than this release understands (max {max})")]
    DbNewerThanRelease { db: u32, max: u32 },
    #[error("the downloaded artifact does not match the signed digest")]
    DigestMismatch,
    #[error("rolling back to the known-good release would not be able to open the database (schema {db}, it handles {min}..={max})")]
    RollbackWouldBreakDb { db: u32, min: u32, max: u32 },
    #[error("a release that already failed on this node is not retried automatically")]
    PreviouslyFailed,
    #[error("an update is already in progress")]
    Busy,
}

/// What this node is running now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledState {
    pub version: Version,
    pub target: TargetTriple,
    pub db_schema: u32,
}

/// The release keys this node trusts. More than one allows rotation: a new key is added, releases
/// move over, then the old one is dropped.
#[derive(Debug, Clone, Default)]
pub struct TrustedReleaseKeys {
    keys: Vec<VerifyingKey>,
}

impl TrustedReleaseKeys {
    /// Keys that are not valid curve points are skipped rather than trusted.
    #[must_use]
    pub fn new(public_keys: &[[u8; 32]]) -> Self {
        Self { keys: public_keys.iter().filter_map(|k| VerifyingKey::from_bytes(k).ok()).collect() }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }

    fn verify(&self, message: &[u8], signature: &[u8]) -> bool {
        let Ok(sig) = <[u8; 64]>::try_from(signature).map(|b| Signature::from_bytes(&b)) else {
            return false;
        };
        // `verify_strict` also refuses malleable encodings.
        self.keys.iter().any(|k| k.verify_strict(message, &sig).is_ok())
    }
}

/// Whether to install now (§115).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateDecision {
    Apply,
    /// Wait until the emergency is over.
    Defer,
}

/// A manifest whose signature, target, version and schema have been checked. Only this type can
/// ask for the emergency decision, so a flag nobody verified is never consulted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedUpdate(UpdateManifest);

impl VerifiedUpdate {
    #[must_use]
    pub fn manifest(&self) -> &UpdateManifest {
        &self.0
    }

    /// §115: critical emergency mode may defer a routine update; a signed security-critical one
    /// goes ahead regardless.
    #[must_use]
    pub fn emergency_decision(&self, emergency_active: bool) -> UpdateDecision {
        if emergency_active && !self.0.security_critical {
            UpdateDecision::Defer
        } else {
            UpdateDecision::Apply
        }
    }
}

impl UpdateManifest {
    /// The exact bytes that are signed: a domain tag, then every field except the signature.
    #[must_use]
    pub fn signing_bytes(&self) -> Vec<u8> {
        #[derive(Serialize)]
        struct Payload<'a> {
            domain: &'a [u8],
            version: Version,
            target: &'a TargetTriple,
            digest: Digest,
            min_schema: u32,
            max_schema: u32,
            security_critical: bool,
        }
        postcard::to_allocvec(&Payload {
            domain: DOMAIN,
            version: self.version,
            target: &self.target,
            digest: self.digest,
            min_schema: self.min_schema,
            max_schema: self.max_schema,
            security_critical: self.security_critical,
        })
        .expect("postcard encoding of a fixed-shape struct cannot fail")
    }

    /// Release tooling: build and sign a manifest for `artifact_digest`.
    #[must_use]
    pub fn sign(
        key: &SigningKey,
        version: Version,
        target: TargetTriple,
        artifact_digest: Digest,
        min_schema: u32,
        max_schema: u32,
        security_critical: bool,
    ) -> Self {
        let mut m = Self {
            version,
            target,
            digest: artifact_digest,
            min_schema,
            max_schema,
            security_critical,
            signature: Vec::new(),
        };
        m.signature = key.sign(&m.signing_bytes()).to_bytes().to_vec();
        m
    }

    /// All the checks that need no artifact. Cheapest and most decisive first, and the signature
    /// before anything in the manifest is believed.
    pub fn check(
        &self,
        trusted: &TrustedReleaseKeys,
        installed: &InstalledState,
    ) -> Result<VerifiedUpdate, UpdateError> {
        if self.min_schema > self.max_schema {
            return Err(UpdateError::InvalidManifest("min_schema above max_schema"));
        }
        if !trusted.verify(&self.signing_bytes(), &self.signature) {
            return Err(UpdateError::BadSignature);
        }
        if self.target != installed.target {
            return Err(UpdateError::WrongTarget);
        }
        if self.version <= installed.version {
            return Err(UpdateError::NotNewer { installed: installed.version, offered: self.version });
        }
        if installed.db_schema < self.min_schema {
            return Err(UpdateError::SchemaTooOld { db: installed.db_schema, min: self.min_schema });
        }
        if installed.db_schema > self.max_schema {
            return Err(UpdateError::DbNewerThanRelease { db: installed.db_schema, max: self.max_schema });
        }
        Ok(VerifiedUpdate(self.clone()))
    }

    /// §112: can this release (the one we would fall back to) still open a database at
    /// `db_schema`? Rollback is only an option if it can.
    pub fn can_open_db(&self, db_schema: u32) -> Result<(), UpdateError> {
        if (self.min_schema..=self.max_schema).contains(&db_schema) {
            Ok(())
        } else {
            Err(UpdateError::RollbackWouldBreakDb {
                db: db_schema,
                min: self.min_schema,
                max: self.max_schema,
            })
        }
    }

    /// Check a downloaded artifact held in memory (tests, small packages).
    pub fn verify_artifact(&self, bytes: &[u8]) -> Result<(), UpdateError> {
        let mut h = ArtifactHasher::new();
        h.update(bytes);
        h.finish(self)
    }
}

/// Streaming artifact hash: feed chunks as they arrive from the network or a USB stick.
pub struct ArtifactHasher(blake3::Hasher);

impl Default for ArtifactHasher {
    fn default() -> Self {
        Self::new()
    }
}

impl ArtifactHasher {
    #[must_use]
    pub fn new() -> Self {
        Self(blake3::Hasher::new())
    }

    pub fn update(&mut self, chunk: &[u8]) {
        self.0.update(chunk);
    }

    /// Compared in constant time against the signed digest.
    pub fn finish(self, manifest: &UpdateManifest) -> Result<(), UpdateError> {
        if self.0.finalize() == blake3::Hash::from_bytes(manifest.digest.0) {
            Ok(())
        } else {
            Err(UpdateError::DigestMismatch)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) fn key(seed: u8) -> SigningKey {
        SigningKey::from_bytes(&[seed; 32])
    }
    pub(crate) fn target() -> TargetTriple {
        TargetTriple::new("aarch64-unknown-linux-gnu").unwrap()
    }
    pub(crate) fn installed(v: (u32, u32, u32), db: u32) -> InstalledState {
        InstalledState { version: Version::new(v.0, v.1, v.2), target: target(), db_schema: db }
    }
    pub(crate) fn digest_of(bytes: &[u8]) -> Digest {
        Digest(*blake3::hash(bytes).as_bytes())
    }
    pub(crate) fn manifest(k: &SigningKey, v: (u32, u32, u32), min: u32, max: u32, critical: bool) -> UpdateManifest {
        UpdateManifest::sign(k, Version::new(v.0, v.1, v.2), target(), digest_of(b"artifact"), min, max, critical)
    }
    fn trusted(k: &SigningKey) -> TrustedReleaseKeys {
        TrustedReleaseKeys::new(&[k.verifying_key().to_bytes()])
    }

    #[test]
    fn a_correctly_signed_newer_update_is_accepted() {
        let k = key(1);
        let m = manifest(&k, (1, 3, 0), 4, 6, false);
        let v = m.check(&trusted(&k), &installed((1, 2, 9), 5)).unwrap();
        assert_eq!(v.manifest().version, Version::new(1, 3, 0));
        m.verify_artifact(b"artifact").unwrap();
    }

    #[test]
    fn every_signed_field_is_covered_by_the_signature() {
        let k = key(1);
        let good = manifest(&k, (1, 3, 0), 4, 6, false);
        let tr = trusted(&k);
        let inst = installed((1, 2, 9), 5);
        assert!(good.check(&tr, &inst).is_ok());
        type Tamper = Box<dyn Fn(&mut UpdateManifest)>;
        let tampers: [(&str, Tamper); 6] = [
            ("version", Box::new(|m| m.version = Version::new(9, 0, 0))),
            ("target", Box::new(|m| m.target = TargetTriple::new("x86_64-unknown-linux-gnu").unwrap())),
            ("digest", Box::new(|m| m.digest = digest_of(b"evil"))),
            ("min_schema", Box::new(|m| m.min_schema = 0)),
            ("max_schema", Box::new(|m| m.max_schema = 99)),
            ("security_critical", Box::new(|m| m.security_critical = true)),
        ];
        for (field, tamper) in tampers {
            let mut m = good.clone();
            tamper(&mut m);
            let mut i = inst.clone();
            if field == "target" {
                i.target = m.target.clone(); // so only the signature can be what rejects it
            }
            assert_eq!(m.check(&tr, &i), Err(UpdateError::BadSignature), "{field}");
        }
    }

    #[test]
    fn unsigned_wrong_key_and_garbage_signatures_all_look_the_same() {
        let (k, other) = (key(1), key(2));
        let tr = trusted(&k);
        let inst = installed((1, 2, 9), 5);
        let signed_by_other = manifest(&other, (1, 3, 0), 4, 6, false);
        let mut empty = manifest(&k, (1, 3, 0), 4, 6, false);
        empty.signature.clear();
        let mut short = empty.clone();
        short.signature = vec![7; 63];
        let mut flipped = manifest(&k, (1, 3, 0), 4, 6, false);
        flipped.signature[10] ^= 1;
        for m in [signed_by_other, empty, short, flipped] {
            assert_eq!(m.check(&tr, &inst), Err(UpdateError::BadSignature));
        }
        assert_eq!(
            manifest(&k, (1, 3, 0), 4, 6, false).check(&TrustedReleaseKeys::new(&[]), &inst),
            Err(UpdateError::BadSignature),
            "no trusted keys means nothing is trusted"
        );
    }

    #[test]
    fn key_rotation_trusts_either_key_until_the_old_one_is_dropped() {
        let (old, new) = (key(1), key(2));
        let both = TrustedReleaseKeys::new(&[old.verifying_key().to_bytes(), new.verifying_key().to_bytes()]);
        let inst = installed((1, 0, 0), 5);
        assert!(manifest(&old, (1, 1, 0), 4, 6, false).check(&both, &inst).is_ok());
        assert!(manifest(&new, (1, 1, 0), 4, 6, false).check(&both, &inst).is_ok());
        let only_new = trusted(&new);
        assert!(manifest(&old, (1, 1, 0), 4, 6, false).check(&only_new, &inst).is_err());
    }

    #[test]
    fn downgrades_and_replays_of_the_installed_version_are_refused_even_when_validly_signed() {
        let k = key(1);
        let tr = trusted(&k);
        let inst = installed((1, 2, 9), 5);
        for v in [(1, 2, 9), (1, 2, 8), (1, 0, 0), (0, 9, 9)] {
            let m = manifest(&k, v, 4, 6, false);
            assert!(matches!(m.check(&tr, &inst), Err(UpdateError::NotNewer { .. })), "{v:?}");
        }
        assert!(manifest(&k, (1, 2, 10), 4, 6, false).check(&tr, &inst).is_ok());
        assert!(manifest(&k, (2, 0, 0), 4, 6, false).check(&tr, &inst).is_ok());
    }

    #[test]
    fn wrong_target_is_refused() {
        let k = key(1);
        let mut inst = installed((1, 0, 0), 5);
        inst.target = TargetTriple::new("armv7-unknown-linux-gnueabihf").unwrap();
        assert_eq!(manifest(&k, (1, 1, 0), 4, 6, false).check(&trusted(&k), &inst), Err(UpdateError::WrongTarget));
    }

    #[test]
    fn the_database_must_be_within_what_the_release_can_open() {
        let k = key(1);
        let tr = trusted(&k);
        let m = manifest(&k, (2, 0, 0), 5, 7, false);
        assert!(m.check(&tr, &installed((1, 0, 0), 5)).is_ok());
        assert!(m.check(&tr, &installed((1, 0, 0), 7)).is_ok());
        assert_eq!(m.check(&tr, &installed((1, 0, 0), 4)), Err(UpdateError::SchemaTooOld { db: 4, min: 5 }));
        assert_eq!(m.check(&tr, &installed((1, 0, 0), 8)), Err(UpdateError::DbNewerThanRelease { db: 8, max: 7 }));
        let inverted = manifest(&k, (2, 0, 0), 9, 3, false);
        assert!(matches!(inverted.check(&tr, &installed((1, 0, 0), 5)), Err(UpdateError::InvalidManifest(_))));
    }

    #[test]
    fn rollback_is_only_possible_when_the_old_release_can_still_read_the_database() {
        let k = key(1);
        let previous = manifest(&k, (1, 2, 9), 3, 5, false);
        assert!(previous.can_open_db(5).is_ok());
        assert!(previous.can_open_db(3).is_ok());
        assert_eq!(
            previous.can_open_db(6),
            Err(UpdateError::RollbackWouldBreakDb { db: 6, min: 3, max: 5 }),
            "the new release migrated past what the old one reads"
        );
        assert!(previous.can_open_db(2).is_err());
    }

    #[test]
    fn the_artifact_must_match_the_signed_digest_even_when_streamed_in_odd_chunks() {
        let k = key(1);
        let payload: Vec<u8> = (0..100_000u32).flat_map(|i| i.to_le_bytes()).collect();
        let m = UpdateManifest::sign(&k, Version::new(1, 1, 0), target(), digest_of(&payload), 4, 6, false);
        let mut h = ArtifactHasher::new();
        for chunk in payload.chunks(4093) {
            h.update(chunk);
        }
        assert!(h.finish(&m).is_ok());
        let mut tampered = payload.clone();
        tampered[50_000] ^= 1;
        let mut h = ArtifactHasher::new();
        for chunk in tampered.chunks(777) {
            h.update(chunk);
        }
        assert_eq!(h.finish(&m), Err(UpdateError::DigestMismatch));
        assert_eq!(m.verify_artifact(&payload[..payload.len() - 1]), Err(UpdateError::DigestMismatch));
    }

    #[test]
    fn an_emergency_defers_routine_updates_but_never_a_signed_security_one() {
        let k = key(1);
        let tr = trusted(&k);
        let inst = installed((1, 0, 0), 5);
        let routine = manifest(&k, (1, 1, 0), 4, 6, false).check(&tr, &inst).unwrap();
        let critical = manifest(&k, (1, 1, 0), 4, 6, true).check(&tr, &inst).unwrap();
        assert_eq!(routine.emergency_decision(false), UpdateDecision::Apply);
        assert_eq!(routine.emergency_decision(true), UpdateDecision::Defer);
        assert_eq!(critical.emergency_decision(true), UpdateDecision::Apply);
        assert_eq!(critical.emergency_decision(false), UpdateDecision::Apply);
    }

    #[test]
    fn versions_parse_strictly_and_order_numerically() {
        assert_eq!("1.10.2".parse::<Version>().unwrap(), Version::new(1, 10, 2));
        assert!(Version::new(1, 10, 0) > Version::new(1, 9, 99), "numeric, not textual");
        for bad in ["", "1", "1.2", "1.2.3.4", "1.2.x", "01.2.3", "1.2.-3", " 1.2.3", "1.2.3-rc1", "+1.2.3", "1..3"] {
            assert!(bad.parse::<Version>().is_err(), "{bad:?}");
        }
        assert_eq!(Version::new(3, 0, 12).to_string(), "3.0.12");
        assert!(TargetTriple::new("").is_err());
        assert!(TargetTriple::new("Aarch64").is_err());
        assert!(TargetTriple::new("a b").is_err());
        assert!(TargetTriple::new("x".repeat(65)).is_err());
    }
}
