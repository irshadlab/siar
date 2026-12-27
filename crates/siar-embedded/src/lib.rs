//! sys-arch **Part 20 — Embedded Linux Node**: the parts that are pure, decidable rules.
//!
//! * [`profile`] — §3, §13–§23: the four resource profiles (Tiny, Small, Standard, EdgeServer),
//!   choosing one from hardware, which features each may run, and its hard budgets, built on the
//!   `siar-resource-limits` types and validated against its hard limits.
//! * [`update`] — §106–§113, §115: the signed update manifest, trust, version and schema checks,
//!   rollback safety, and the emergency-deferral rule.
//! * [`rollout`] — §114: canary → small batch → full fleet staging.
//! * [`transaction`] — §106, §111: apply an update, confirm health, roll back on failure, safe
//!   across crashes and boot loops.
//!
//! None of it touches the network, the disk layout of a particular distribution, or a bootloader:
//! packaging (§99–§105), A/B partitions (§108) and secure boot (§123) stay deployment concerns,
//! and this crate gives them the decisions to act on.

pub mod profile;
pub mod rollout;
pub mod transaction;
pub mod update;

pub use profile::{EmbeddedBudgets, EmbeddedFeature, EmbeddedResourceProfile, HardwareFacts, ProfileError};
pub use rollout::{RolloutPlan, RolloutStage};
pub use transaction::{BootDecision, UpdateStore, UpdateTransaction};
pub use update::{
    ArtifactHasher, Digest, InstalledState, TargetTriple, TrustedReleaseKeys, UpdateDecision,
    UpdateError, UpdateManifest, Version,
};
