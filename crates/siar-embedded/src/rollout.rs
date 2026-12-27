//! §114: canary nodes, then a small batch, then everyone.
//!
//! Membership is a deterministic function of the node and the *release*, so a node is in the same
//! cohort every time it asks, and a different set of nodes serves as canaries for each release
//! instead of the same unlucky few every time. No coordination between nodes is needed.

use crate::update::Digest;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum RolloutStage {
    Canary,
    SmallBatch,
    Full,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RolloutPlan {
    /// Percent of the fleet that is a canary.
    pub canary_percent: u8,
    /// Percent more (on top of the canaries) in the small batch.
    pub batch_percent: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum RolloutError {
    #[error("canary and batch percentages must be above zero and together at most 100")]
    InvalidPlan,
}

impl RolloutPlan {
    pub fn new(canary_percent: u8, batch_percent: u8) -> Result<Self, RolloutError> {
        if canary_percent == 0 || batch_percent == 0 || u16::from(canary_percent) + u16::from(batch_percent) > 100 {
            return Err(RolloutError::InvalidPlan);
        }
        Ok(Self { canary_percent, batch_percent })
    }

    /// A node's place in `0..100` for this release.
    #[must_use]
    pub fn bucket(node_id: &[u8], release: &Digest) -> u8 {
        let mut h = blake3::Hasher::new_derive_key("siar/embedded-rollout-bucket/v1");
        h.update(&release.0);
        h.update(node_id);
        let first = u64::from_le_bytes(h.finalize().as_bytes()[..8].try_into().expect("8 bytes"));
        (first % 100) as u8
    }

    /// May this node install this release at the stage the operator has reached? Stages nest: a
    /// canary is also in the small batch, and everyone is in `Full`.
    #[must_use]
    pub fn eligible(&self, stage: RolloutStage, node_id: &[u8], release: &Digest) -> bool {
        let b = u16::from(Self::bucket(node_id, release));
        match stage {
            RolloutStage::Canary => b < u16::from(self.canary_percent),
            RolloutStage::SmallBatch => b < u16::from(self.canary_percent) + u16::from(self.batch_percent),
            RolloutStage::Full => true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nodes(n: u32) -> impl Iterator<Item = [u8; 4]> {
        (0..n).map(u32::to_le_bytes)
    }

    #[test]
    fn plans_are_validated() {
        assert!(RolloutPlan::new(5, 20).is_ok());
        assert!(RolloutPlan::new(0, 20).is_err());
        assert!(RolloutPlan::new(5, 0).is_err());
        assert!(RolloutPlan::new(60, 41).is_err());
        assert!(RolloutPlan::new(60, 40).is_ok());
    }

    #[test]
    fn stages_nest_and_full_includes_everyone() {
        let plan = RolloutPlan::new(5, 20).unwrap();
        let release = Digest([7; 32]);
        for n in nodes(2_000) {
            let c = plan.eligible(RolloutStage::Canary, &n, &release);
            let s = plan.eligible(RolloutStage::SmallBatch, &n, &release);
            assert!(!c || s, "a canary must also be in the batch");
            assert!(plan.eligible(RolloutStage::Full, &n, &release));
        }
    }

    #[test]
    fn cohort_sizes_track_the_requested_percentages() {
        let plan = RolloutPlan::new(5, 20).unwrap();
        let release = Digest([1; 32]);
        let count = |stage| nodes(20_000).filter(|n| plan.eligible(stage, n, &release)).count() as f64 / 200.0;
        let (canary, batch) = (count(RolloutStage::Canary), count(RolloutStage::SmallBatch));
        assert!((canary - 5.0).abs() < 1.0, "canary {canary}%");
        assert!((batch - 25.0).abs() < 1.5, "batch {batch}%");
    }

    #[test]
    fn membership_is_stable_per_release_and_different_between_releases() {
        let plan = RolloutPlan::new(10, 10).unwrap();
        let (a, b) = (Digest([1; 32]), Digest([2; 32]));
        let set = |r: &Digest| -> Vec<bool> { nodes(2_000).map(|n| plan.eligible(RolloutStage::Canary, &n, r)).collect() };
        assert_eq!(set(&a), set(&a), "deterministic");
        let overlap = set(&a).iter().zip(set(&b)).filter(|(x, y)| **x && *y).count();
        let size = set(&a).iter().filter(|x| **x).count();
        assert!(overlap < size / 2, "canaries should differ between releases ({overlap} of {size} repeat)");
    }
}
