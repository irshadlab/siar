//! §106, §111, §112: apply an update, wait for proof it works, and fall back if it does not.
//!
//! A new release is *on trial* until the node reports itself healthy. Each boot of an unconfirmed
//! release is counted **before** it runs and the count is made durable first, so a release that
//! crashes the node before it can say anything still runs out of attempts and is rolled back
//! (a boot loop cannot strand the device). A release that was rolled back is remembered and not
//! retried on its own. Staging also refuses an update whose rollback target could no longer open
//! the database (§112), unless the operator has chosen an irreversible update on purpose.

use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::update::{Digest, UpdateError, UpdateManifest, VerifiedUpdate, Version};

/// A new release gets this many boots to be confirmed healthy before it is rolled back.
pub const MAX_UNCONFIRMED_BOOTS: u32 = 3;

/// What is needed to know about a release to run, replace or restore it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Release {
    pub version: Version,
    pub digest: Digest,
    pub min_schema: u32,
    pub max_schema: u32,
}

impl From<&UpdateManifest> for Release {
    fn from(m: &UpdateManifest) -> Self {
        Self { version: m.version, digest: m.digest, min_schema: m.min_schema, max_schema: m.max_schema }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Phase {
    /// Running the known-good release; nothing pending.
    Idle,
    /// A candidate is installed and has been booted `boots` times without being confirmed.
    Trial { boots: u32 },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BootDecision {
    RunKnownGood,
    RunCandidate,
    /// The candidate was given up on; restore this release.
    RollBack { to: Version, failed: Version },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateTransaction {
    pub known_good: Release,
    pub candidate: Option<Release>,
    pub phase: Phase,
    /// The last release that had to be rolled back; not retried automatically.
    pub last_failed: Option<Version>,
}

impl UpdateTransaction {
    #[must_use]
    pub fn new(known_good: Release) -> Self {
        Self { known_good, candidate: None, phase: Phase::Idle, last_failed: None }
    }

    /// Begin trying `update`. `db_schema` is the database's current schema version.
    /// `allow_irreversible` is the operator explicitly accepting that rollback may not be possible.
    pub fn stage(
        &mut self,
        update: &VerifiedUpdate,
        db_schema: u32,
        allow_irreversible: bool,
    ) -> Result<(), UpdateError> {
        if self.candidate.is_some() {
            return Err(UpdateError::Busy);
        }
        if self.last_failed == Some(update.manifest().version) {
            return Err(UpdateError::PreviouslyFailed);
        }
        let k = &self.known_good;
        if !(k.min_schema..=k.max_schema).contains(&db_schema) && !allow_irreversible {
            return Err(UpdateError::RollbackWouldBreakDb { db: db_schema, min: k.min_schema, max: k.max_schema });
        }
        self.candidate = Some(Release::from(update.manifest()));
        self.phase = Phase::Trial { boots: 0 };
        Ok(())
    }

    /// Called at the start of every boot, before anything of the release runs.
    pub fn on_boot(&mut self) -> BootDecision {
        match (&self.phase, &self.candidate) {
            (Phase::Trial { boots }, Some(_)) => {
                let boots = boots + 1;
                if boots > MAX_UNCONFIRMED_BOOTS {
                    return self.rollback();
                }
                self.phase = Phase::Trial { boots };
                BootDecision::RunCandidate
            }
            _ => BootDecision::RunKnownGood,
        }
    }

    /// The health check passed: the candidate is the new known-good.
    pub fn confirm_healthy(&mut self) -> bool {
        match (&self.phase, self.candidate.take()) {
            (Phase::Trial { .. }, Some(c)) => {
                self.known_good = c;
                self.phase = Phase::Idle;
                true
            }
            (_, c) => {
                self.candidate = c;
                false
            }
        }
    }

    /// The health check failed: give up on the candidate now rather than burning more boots.
    pub fn report_unhealthy(&mut self) -> BootDecision {
        if matches!(self.phase, Phase::Trial { .. }) && self.candidate.is_some() {
            self.rollback()
        } else {
            BootDecision::RunKnownGood
        }
    }

    fn rollback(&mut self) -> BootDecision {
        let failed = self.candidate.take().map(|c| c.version).unwrap_or(self.known_good.version);
        self.phase = Phase::Idle;
        self.last_failed = Some(failed);
        BootDecision::RollBack { to: self.known_good.version, failed }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("update state i/o: {0}")]
    Io(#[from] std::io::Error),
    /// The state file is unreadable. The safe response is to run the known-good release, which the
    /// caller must do; trusting a damaged record to pick a release would be the unsafe one.
    #[error("update state is damaged")]
    Corrupt,
}

/// Durable home of an [`UpdateTransaction`]. Writes are atomic and synced, so a power cut leaves
/// either the old record or the new one (§33).
pub struct UpdateStore {
    path: PathBuf,
}

impl UpdateStore {
    #[must_use]
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn load(&self) -> Result<UpdateTransaction, StoreError> {
        postcard::from_bytes(&std::fs::read(&self.path)?).map_err(|_| StoreError::Corrupt)
    }

    pub fn save(&self, tx: &UpdateTransaction) -> Result<(), StoreError> {
        let bytes = postcard::to_allocvec(tx).expect("plain data always serializes");
        let tmp = self.path.with_extension("tmp");
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(&bytes)?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, &self.path)?;
        if let Some(dir) = self.path.parent() {
            // Persist the rename itself.
            if let Ok(d) = std::fs::File::open(dir) {
                let _ = d.sync_all();
            }
        }
        Ok(())
    }

    /// The boot step to run first thing: count the attempt, **make it durable**, and only then say
    /// what to run.
    pub fn begin_boot(&self) -> Result<BootDecision, StoreError> {
        let mut tx = self.load()?;
        let decision = tx.on_boot();
        self.save(&tx)?;
        Ok(decision)
    }
}

#[cfg(test)]
mod tests {
    use ed25519_dalek::SigningKey;

    use super::*;
    use crate::update::{InstalledState, TargetTriple, TrustedReleaseKeys};

    fn key() -> SigningKey {
        SigningKey::from_bytes(&[1; 32])
    }
    fn target() -> TargetTriple {
        TargetTriple::new("aarch64-unknown-linux-gnu").unwrap()
    }
    fn known_good(v: (u32, u32, u32), min: u32, max: u32) -> Release {
        Release { version: Version::new(v.0, v.1, v.2), digest: Digest([v.2 as u8; 32]), min_schema: min, max_schema: max }
    }
    fn verified(v: (u32, u32, u32), min: u32, max: u32, installed: &Release, db: u32) -> VerifiedUpdate {
        let k = key();
        let m = UpdateManifest::sign(&k, Version::new(v.0, v.1, v.2), target(), Digest([9; 32]), min, max, false);
        m.check(
            &TrustedReleaseKeys::new(&[k.verifying_key().to_bytes()]),
            &InstalledState { version: installed.version, target: target(), db_schema: db },
        )
        .unwrap()
    }
    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("siar-embedded-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d.join("update.state")
    }

    fn staged() -> UpdateTransaction {
        let kg = known_good((1, 0, 0), 3, 5);
        let mut tx = UpdateTransaction::new(kg.clone());
        tx.stage(&verified((1, 1, 0), 3, 6, &kg, 5), 5, false).unwrap();
        tx
    }

    #[test]
    fn a_healthy_update_becomes_the_new_known_good() {
        let mut tx = staged();
        assert_eq!(tx.on_boot(), BootDecision::RunCandidate);
        assert!(tx.confirm_healthy());
        assert_eq!(tx.known_good.version, Version::new(1, 1, 0));
        assert_eq!((tx.candidate.clone(), tx.phase.clone()), (None, Phase::Idle));
        assert_eq!(tx.on_boot(), BootDecision::RunKnownGood);
        assert!(!tx.confirm_healthy(), "nothing left to confirm");
    }

    #[test]
    fn a_release_that_never_confirms_is_rolled_back_after_its_boots_run_out() {
        let mut tx = staged();
        for n in 1..=MAX_UNCONFIRMED_BOOTS {
            assert_eq!(tx.on_boot(), BootDecision::RunCandidate, "boot {n}");
        }
        assert_eq!(
            tx.on_boot(),
            BootDecision::RollBack { to: Version::new(1, 0, 0), failed: Version::new(1, 1, 0) }
        );
        assert_eq!(tx.known_good.version, Version::new(1, 0, 0));
        assert_eq!(tx.on_boot(), BootDecision::RunKnownGood);
        assert_eq!(tx.last_failed, Some(Version::new(1, 1, 0)));
    }

    #[test]
    fn a_failed_health_check_rolls_back_at_once() {
        let mut tx = staged();
        tx.on_boot();
        assert!(matches!(tx.report_unhealthy(), BootDecision::RollBack { .. }));
        assert_eq!(tx.report_unhealthy(), BootDecision::RunKnownGood, "nothing on trial any more");
    }

    #[test]
    fn confirming_late_but_in_time_still_counts() {
        let mut tx = staged();
        tx.on_boot();
        tx.on_boot();
        tx.on_boot();
        assert!(tx.confirm_healthy(), "the third boot may still confirm");
    }

    #[test]
    fn staging_refuses_when_the_known_good_release_could_no_longer_open_the_database() {
        let kg = known_good((1, 0, 0), 3, 5);
        let mut tx = UpdateTransaction::new(kg.clone());
        let u = verified((1, 1, 0), 3, 9, &kg, 6);
        assert_eq!(tx.stage(&u, 6, false), Err(UpdateError::RollbackWouldBreakDb { db: 6, min: 3, max: 5 }));
        assert!(tx.candidate.is_none());
        // The operator can knowingly accept an irreversible update.
        tx.stage(&u, 6, true).unwrap();
        assert!(tx.candidate.is_some());
    }

    #[test]
    fn one_update_at_a_time_and_a_failed_release_is_not_silently_retried() {
        let mut tx = staged();
        let kg = tx.known_good.clone();
        assert_eq!(tx.stage(&verified((1, 2, 0), 3, 6, &kg, 5), 5, false), Err(UpdateError::Busy));
        tx.on_boot();
        tx.report_unhealthy();
        assert_eq!(tx.stage(&verified((1, 1, 0), 3, 6, &kg, 5), 5, false), Err(UpdateError::PreviouslyFailed));
        tx.stage(&verified((1, 1, 1), 3, 6, &kg, 5), 5, false).unwrap();
    }

    #[test]
    fn the_boot_count_is_durable_before_the_candidate_runs_so_a_crash_loop_ends() {
        let store = UpdateStore::new(tmp("loop"));
        store.save(&staged()).unwrap();
        // Each boot "crashes" before it can confirm: only begin_boot ever runs.
        for _ in 0..MAX_UNCONFIRMED_BOOTS {
            assert_eq!(store.begin_boot().unwrap(), BootDecision::RunCandidate);
        }
        assert!(matches!(store.begin_boot().unwrap(), BootDecision::RollBack { .. }));
        assert_eq!(store.begin_boot().unwrap(), BootDecision::RunKnownGood);
        assert_eq!(store.load().unwrap().known_good.version, Version::new(1, 0, 0));
    }

    #[test]
    fn confirming_resets_the_trial_even_across_restarts() {
        let store = UpdateStore::new(tmp("confirm"));
        store.save(&staged()).unwrap();
        assert_eq!(store.begin_boot().unwrap(), BootDecision::RunCandidate);
        let mut tx = store.load().unwrap();
        assert_eq!(tx.phase, Phase::Trial { boots: 1 });
        assert!(tx.confirm_healthy());
        store.save(&tx).unwrap();
        assert_eq!(store.begin_boot().unwrap(), BootDecision::RunKnownGood);
        assert_eq!(store.load().unwrap().known_good.version, Version::new(1, 1, 0));
    }

    #[test]
    fn a_damaged_state_file_is_an_error_not_a_guess_and_a_missing_one_too() {
        let path = tmp("corrupt");
        let store = UpdateStore::new(&path);
        assert!(matches!(store.load(), Err(StoreError::Io(_))), "missing");
        std::fs::write(&path, b"\xff\xff\xffnot a record").unwrap();
        assert!(matches!(store.load(), Err(StoreError::Corrupt)));
        assert!(store.begin_boot().is_err(), "the caller must fall back to known-good itself");
    }

    #[test]
    fn saving_leaves_no_partial_file_behind() {
        let path = tmp("atomic");
        let store = UpdateStore::new(&path);
        store.save(&staged()).unwrap();
        store.save(&UpdateTransaction::new(known_good((2, 0, 0), 1, 9))).unwrap();
        assert!(!path.with_extension("tmp").exists());
        assert_eq!(store.load().unwrap().known_good.version, Version::new(2, 0, 0));
    }
}
