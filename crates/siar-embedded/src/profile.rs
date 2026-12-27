//! §3 roles aside (a deployment choice), §13–§19 resource profiles, §20–§23 constraints.
//!
//! The spec gives each profile's *target hardware* and *character* and only illustrative Tiny
//! numbers (§19), "tune from benchmarks". So the figures here are reasoned defaults, pinned by
//! tests for ordering and for passing the same validation every other profile must pass.

use siar_resource_limits::policy_layers::HardLimits;
use siar_resource_limits::profile::{split_memory, ConfigError, ResourceConfig, ResourceProfile};

const MIB: u64 = 1 << 20;
const GIB: u64 = 1 << 30;

/// §13.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum EmbeddedResourceProfile {
    Tiny,
    Small,
    Standard,
    EdgeServer,
}

/// What the node can tell about itself at start-up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HardwareFacts {
    pub ram_bytes: u64,
    /// SSD/NVMe-class storage rather than SD card or raw flash.
    pub fast_storage: bool,
    pub network_interfaces: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ProfileError {
    #[error("{ram} bytes of RAM is below the 256 MiB the smallest profile (Tiny) needs")]
    BelowMinimum { ram: u64 },
}

/// Things a node may run. §14 lists what Tiny enables and avoids; §15–§17 what the larger
/// profiles add; §22–§23 that video work is never on by default.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EmbeddedFeature {
    Identity,
    Iroh,
    Lan,
    BasicDtn,
    Diagnostics,
    ModerateDtn,
    Ble,
    Files,
    Gateway,
    LargeRelayCache,
    ConcurrentTransfers,
    RichDiagnostics,
    HighConcurrency,
    MultiTenant,
    /// Relaying *encrypted* media transport without understanding the codec (§23): always fine.
    MediaRelay,
    /// Encoding or decoding video: §23 "unless explicitly configured"; §14/§22 never on Tiny.
    SoftwareVideoCodec,
    HeavyIndexing,
}

impl EmbeddedResourceProfile {
    pub const ALL: [Self; 4] = [Self::Tiny, Self::Small, Self::Standard, Self::EdgeServer];

    /// Pick the profile the hardware supports (§14–§17 targets: 256–512 MiB, 1 GB, 2–4 GB,
    /// 4 GB+ with fast storage and several NICs). Boundaries sit between the targets, so a
    /// board that reports slightly less than its marketed RAM still lands on the right tier.
    pub fn select(h: &HardwareFacts) -> Result<Self, ProfileError> {
        if h.ram_bytes < 256 * MIB {
            return Err(ProfileError::BelowMinimum { ram: h.ram_bytes });
        }
        Ok(if h.ram_bytes >= 4 * GIB - 256 * MIB && h.fast_storage && h.network_interfaces >= 2 {
            Self::EdgeServer
        } else if h.ram_bytes >= 3 * GIB / 2 {
            Self::Standard
        } else if h.ram_bytes >= 3 * GIB / 4 {
            Self::Small
        } else {
            Self::Tiny
        })
    }

    /// Whether the profile *may* run `f` at all.
    #[must_use]
    pub fn allows(self, f: EmbeddedFeature) -> bool {
        use EmbeddedFeature::*;
        match f {
            Identity | Iroh | Lan | BasicDtn | Diagnostics | MediaRelay => true,
            ModerateDtn | Ble | Files | Gateway => self >= Self::Small,
            LargeRelayCache | ConcurrentTransfers | RichDiagnostics => self >= Self::Standard,
            HighConcurrency | MultiTenant => self == Self::EdgeServer,
            SoftwareVideoCodec | HeavyIndexing => self >= Self::Standard,
        }
    }

    /// Whether a default configuration turns `f` on. Video codec work and heavy indexing are
    /// opt-in even where allowed (§23, §22).
    #[must_use]
    pub fn enabled_by_default(self, f: EmbeddedFeature) -> bool {
        !matches!(f, EmbeddedFeature::SoftwareVideoCodec | EmbeddedFeature::HeavyIndexing)
            && self.allows(f)
    }

    /// The hard budgets (§18) for this profile.
    #[must_use]
    pub fn budgets(self) -> EmbeddedBudgets {
        EmbeddedBudgets::for_profile(self)
    }
}

/// §18: every resource an embedded node must bound. `resource` is the `siar-resource-limits`
/// configuration the rest of the node already consumes; the other fields are what that crate does
/// not model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EmbeddedBudgets {
    pub profile: EmbeddedResourceProfile,
    pub resource: ResourceConfig,
    pub open_files: u32,
    pub transfer_workers: u32,
    pub blob_cache_bytes: u64,
    pub event_queue_items: u32,
    /// Capacity of the diagnostic ring buffer (§19 "small ring buffer" on Tiny).
    pub diagnostic_history_entries: u32,
}

impl EmbeddedBudgets {
    #[must_use]
    pub fn for_profile(p: EmbeddedResourceProfile) -> Self {
        use EmbeddedResourceProfile::*;
        // Only Tiny is held to the `Embedded` ceilings (its 128 MiB DTN is exactly their limit);
        // Small and up have more RAM and storage than that tier allows, so they use the next one.
        // (base profile, memory pool, DTN bytes, active peers, transfers,
        //  open files, blob cache, event queue, diag entries)
        let (base, mem, dtn, peers, transfers, files, cache, events, diag) = match p {
            // §19's illustrative Tiny limits: 16 peers, 2 transfers, 128 MiB DTN, 32 MiB pool.
            Tiny => (ResourceProfile::Embedded, 32 * MIB, 128 * MIB, 16, 2, 128, 16 * MIB, 256, 256),
            Small => (ResourceProfile::Desktop, 64 * MIB, 512 * MIB, 32, 4, 256, 64 * MIB, 1_024, 1_024),
            Standard => (ResourceProfile::Desktop, 192 * MIB, 2 * GIB, 128, 8, 1_024, 256 * MIB, 4_096, 4_096),
            EdgeServer => (ResourceProfile::Server, GIB, 16 * GIB, 1_024, 32, 8_192, 2 * GIB, 32_768, 32_768),
        };
        let mut r = ResourceConfig::for_profile(base);
        // Everything sized in proportion to the memory pool (the queues pin memory) must move
        // with it, or the base profile's numbers no longer fit inside the new pool.
        let (num, den) = (u128::from(mem), u128::from(r.memory.global_bytes.max(1)));
        let scale = |v: usize| ((v as u128 * num / den).max(1)) as usize;
        let q = &mut r.queues;
        q.memory_budget_bytes = (u128::from(q.memory_budget_bytes) * num / den).max(1) as u64;
        q.capacities.critical = scale(q.capacities.critical);
        q.capacities.control = scale(q.capacities.control);
        q.capacities.interactive = scale(q.capacities.interactive);
        q.capacities.normal = scale(q.capacities.normal);
        q.capacities.bulk = scale(q.capacities.bulk);
        q.capacities.background = scale(q.capacities.background);
        r.memory.global_bytes = mem;
        r.memory.sub_budgets = split_memory(mem);
        r.storage.relay_quota_bytes = dtn;
        // The quota must cover the relay share plus the critical reserve.
        r.storage.quota_bytes = r.storage.quota_bytes.max(dtn + r.storage.critical_reserve_bytes);
        r.network.max_sessions = peers;
        r.network.max_transfers = transfers;
        r.peers.max_tracked_peers = peers.max(r.peers.max_tracked_peers.min(peers * 4));
        Self {
            profile: p,
            resource: r,
            open_files: files,
            transfer_workers: transfers,
            blob_cache_bytes: cache,
            event_queue_items: events,
            diagnostic_history_entries: diag,
        }
    }

    /// The Part 08 hard ceilings this profile is held to.
    #[must_use]
    pub fn hard_limits(&self) -> HardLimits {
        HardLimits::for_profile(match self.profile {
            EmbeddedResourceProfile::Tiny => ResourceProfile::Embedded,
            EmbeddedResourceProfile::Small | EmbeddedResourceProfile::Standard => ResourceProfile::Desktop,
            EmbeddedResourceProfile::EdgeServer => ResourceProfile::Server,
        })
    }

    /// §18/§20: the same validation every resource profile in the node must pass.
    pub fn validate(&self) -> Result<(), Vec<ConfigError>> {
        self.resource.validate(&self.hard_limits())
    }
}

#[cfg(test)]
impl EmbeddedFeature {
    const ALL_FOR_TESTS: [Self; 17] = {
        use EmbeddedFeature::*;
        [
            Identity, Iroh, Lan, BasicDtn, Diagnostics, ModerateDtn, Ble, Files, Gateway,
            LargeRelayCache, ConcurrentTransfers, RichDiagnostics, HighConcurrency, MultiTenant,
            MediaRelay, SoftwareVideoCodec, HeavyIndexing,
        ]
    };
}

#[cfg(test)]
mod tests {
    use super::*;
    use EmbeddedFeature::*;

    fn hw(ram_mib: u64, fast: bool, nics: u32) -> HardwareFacts {
        HardwareFacts { ram_bytes: ram_mib * MIB, fast_storage: fast, network_interfaces: nics }
    }

    #[test]
    fn hardware_lands_on_the_profile_its_target_names() {
        let pick = |h| EmbeddedResourceProfile::select(&h).unwrap();
        assert_eq!(pick(hw(256, false, 1)), EmbeddedResourceProfile::Tiny);
        assert_eq!(pick(hw(512, false, 1)), EmbeddedResourceProfile::Tiny);
        assert_eq!(pick(hw(1024, false, 1)), EmbeddedResourceProfile::Small);
        assert_eq!(pick(hw(2048, false, 1)), EmbeddedResourceProfile::Standard);
        assert_eq!(pick(hw(4096, false, 1)), EmbeddedResourceProfile::Standard, "4 GB but slow storage");
        assert_eq!(pick(hw(4096, true, 1)), EmbeddedResourceProfile::Standard, "4 GB, fast, one NIC");
        assert_eq!(pick(hw(4096, true, 2)), EmbeddedResourceProfile::EdgeServer);
        assert_eq!(pick(hw(16384, true, 4)), EmbeddedResourceProfile::EdgeServer);
        // A "4 GB" board that reports a little under still counts.
        assert_eq!(pick(hw(3900, true, 2)), EmbeddedResourceProfile::EdgeServer);
        assert!(EmbeddedResourceProfile::select(&hw(128, true, 4)).is_err());
    }

    #[test]
    fn tiny_enables_only_what_the_spec_lists_and_avoids_what_it_names() {
        let t = EmbeddedResourceProfile::Tiny;
        for f in [Identity, Iroh, Lan, BasicDtn, Diagnostics] {
            assert!(t.enabled_by_default(f), "{f:?}");
        }
        for f in [SoftwareVideoCodec, HeavyIndexing, ConcurrentTransfers, ModerateDtn, Gateway, Ble] {
            assert!(!t.allows(f), "{f:?} must not run on Tiny");
        }
        assert!(t.allows(MediaRelay), "relaying encrypted media never needs a codec (§23)");
    }

    #[test]
    fn each_profile_adds_to_the_one_below_and_codec_work_is_always_opt_in() {
        let all = EmbeddedFeature::ALL_FOR_TESTS;
        for w in EmbeddedResourceProfile::ALL.windows(2) {
            for f in all {
                assert!(!w[0].allows(f) || w[1].allows(f), "{:?} lost {f:?}", w[1]);
            }
        }
        for p in EmbeddedResourceProfile::ALL {
            assert!(!p.enabled_by_default(SoftwareVideoCodec), "{p:?}");
            assert!(!p.enabled_by_default(HeavyIndexing), "{p:?}");
        }
        assert!(EmbeddedResourceProfile::Standard.allows(SoftwareVideoCodec));
        assert!(EmbeddedResourceProfile::EdgeServer.allows(MultiTenant));
        assert!(!EmbeddedResourceProfile::Standard.allows(MultiTenant));
    }

    #[test]
    fn tiny_budgets_match_the_specs_illustrative_limits() {
        let b = EmbeddedResourceProfile::Tiny.budgets();
        assert_eq!(b.resource.network.max_sessions, 16, "active peers");
        assert_eq!(b.resource.network.max_transfers, 2, "active file transfers");
        assert_eq!(b.resource.storage.relay_quota_bytes, 128 * MIB, "DTN storage");
        assert_eq!(b.resource.memory.global_bytes, 32 * MIB, "memory pool");
        assert!(b.diagnostic_history_entries <= 512, "a small ring buffer");
    }

    #[test]
    fn every_profile_passes_the_validation_the_rest_of_the_node_uses() {
        for p in EmbeddedResourceProfile::ALL {
            let b = p.budgets();
            assert_eq!(b.validate(), Ok(()), "{p:?}");
            let parts: u64 = b.resource.memory.sub_budgets.iter().sum();
            assert_eq!(parts, b.resource.memory.global_bytes, "{p:?}: guarantees sum to the pool");
        }
    }

    #[test]
    fn budgets_grow_with_the_profile_and_nothing_is_unbounded() {
        let b: Vec<_> = EmbeddedResourceProfile::ALL.iter().map(|p| p.budgets()).collect();
        for w in b.windows(2) {
            assert!(w[0].resource.memory.global_bytes < w[1].resource.memory.global_bytes);
            assert!(w[0].resource.storage.relay_quota_bytes < w[1].resource.storage.relay_quota_bytes);
            assert!(w[0].resource.network.max_sessions < w[1].resource.network.max_sessions);
            assert!(w[0].resource.network.max_transfers < w[1].resource.network.max_transfers);
            assert!(w[0].open_files < w[1].open_files);
            assert!(w[0].blob_cache_bytes < w[1].blob_cache_bytes);
            assert!(w[0].event_queue_items < w[1].event_queue_items);
            assert!(w[0].diagnostic_history_entries < w[1].diagnostic_history_entries);
        }
        for x in &b {
            // §18/§20: every one of the listed resources has a finite, non-zero bound.
            assert!(x.open_files > 0 && x.transfer_workers > 0 && x.blob_cache_bytes > 0);
            assert!(x.event_queue_items > 0 && x.diagnostic_history_entries > 0);
            assert_eq!(x.transfer_workers, x.resource.network.max_transfers);
        }
    }
}
