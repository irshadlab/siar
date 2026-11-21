//! §55-58 storage quotas, critical reserve, per-peer quota and admission
//! control, wired to Part 08's global storage reservations (§49).
//!
//! An incoming bundle's size is known before its body arrives, so space is
//! **reserved first**, the body is received into that reservation, and the
//! reservation is committed when the bundle is stored or cancelled if the
//! transfer fails or the contact ends. Nothing is accepted that cannot be
//! stored, and a half-received bundle never leaks quota.
//!
//! Two layers, in this order:
//! 1. DTN's own limits (`StorageQuotas`, `PeerQuotaPolicy`): total bytes, bundle
//!    count, per-peer bytes by tier, and the critical reserve — bulk
//!    (`LocalOrigin`/`Relay`) stops short of `max_dtn_bytes − critical reserve`,
//!    only `CriticalEmergency`/`DeliveryReceipt` may use the rest (§56).
//! 2. Part 08's `StorageReservations`, with the critical-reserve entitlement
//!    passed **explicitly** (`reserve_as`): a bulk relay payload must not draw
//!    on the global critical reserve just because its owner is `Dtn`.
//!
//! Per-peer limits apply to every class, reserved ones included: otherwise a
//! flood of bundles claiming to be critical could consume the reserve.

use std::collections::HashMap;

use siar_resource_limits::admission::ResourceOwner;
use siar_resource_limits::storage::{ReservationId, StorageReservations};

use crate::admission::{
    admit_bundle, is_reserved_class, AdmissionChecks, AdmissionDenialReason, PeerQuotaPolicy,
    PeerQuotaTier, StorageQuotas,
};
use crate::eviction::EvictionTier;
use crate::types::{BundleId, RouteToken, StorageClass};

#[derive(Debug, Clone)]
pub struct IncomingRequest {
    pub size_bytes: u64,
    pub class: StorageClass,
    pub peer: RouteToken,
    pub tier: PeerQuotaTier,
}

#[derive(Debug, Clone)]
struct Pending {
    bytes: u64,
    peer: RouteToken,
}

#[derive(Debug)]
pub struct DtnStorageGate {
    quotas: StorageQuotas,
    peers: PeerQuotaPolicy,
    stored_bytes: u64,
    stored_bundles: u32,
    per_peer_stored: HashMap<RouteToken, u64>,
    pending: HashMap<ReservationId, Pending>,
}

impl DtnStorageGate {
    pub fn new(quotas: StorageQuotas, peers: PeerQuotaPolicy) -> Self {
        Self {
            quotas,
            peers,
            stored_bytes: 0,
            stored_bundles: 0,
            per_peer_stored: HashMap::new(),
            pending: HashMap::new(),
        }
    }

    pub fn stored_bytes(&self) -> u64 {
        self.stored_bytes
    }

    pub fn stored_bundles(&self) -> u32 {
        self.stored_bundles
    }

    pub fn pending_reservations(&self) -> usize {
        self.pending.len()
    }

    fn pending_bytes(&self) -> u64 {
        self.pending.values().map(|p| p.bytes).sum()
    }

    fn pending_for(&self, peer: &RouteToken) -> u64 {
        self.pending
            .values()
            .filter(|p| &p.peer == peer)
            .map(|p| p.bytes)
            .sum()
    }

    /// Would this request fit DTN's own limits right now? (§55-57)
    fn fits_dtn_quotas(&self, req: &IncomingRequest) -> bool {
        let cap = if is_reserved_class(req.class) {
            self.quotas.max_dtn_bytes
        } else {
            self.quotas
                .max_dtn_bytes
                .saturating_sub(self.quotas.max_critical_reserve_bytes)
        };
        let bytes_ok = self
            .stored_bytes
            .saturating_add(self.pending_bytes())
            .saturating_add(req.size_bytes)
            <= cap;
        // One more bundle must still fit under the limit: stored + in flight < max.
        let count_ok = u64::from(self.stored_bundles) + (self.pending.len() as u64)
            < u64::from(self.quotas.max_bundles);
        let peer_cap = self
            .peers
            .quota_for(req.tier)
            .min(self.quotas.max_per_peer_bytes);
        let peer_used = self
            .per_peer_stored
            .get(&req.peer)
            .copied()
            .unwrap_or(0)
            .saturating_add(self.pending_for(&req.peer));
        let peer_ok = peer_used.saturating_add(req.size_bytes) <= peer_cap;
        bytes_ok && count_ok && peer_ok
    }

    /// §58 admission with the space actually held. The cheap, content-level
    /// checks run first (`checks.quota_available` is filled in here), so a bad
    /// bundle never reserves anything; then DTN's quotas; then Part 08's global
    /// reservation. On success the returned id must be committed or cancelled.
    pub fn admit_and_reserve(
        &mut self,
        reservations: &mut StorageReservations,
        mut checks: AdmissionChecks,
        req: &IncomingRequest,
        ttl_millis: u64,
        now_millis: u64,
    ) -> Result<ReservationId, AdmissionDenialReason> {
        checks.quota_available = self.fits_dtn_quotas(req);
        admit_bundle(checks)?;
        let id = reservations
            .reserve_as(
                req.size_bytes,
                ResourceOwner::Dtn,
                is_reserved_class(req.class),
                ttl_millis,
                now_millis,
                // A relay copy is not something the device owes anyone: if it
                // does not fit, drop it rather than queue it for later.
                false,
            )
            .map_err(|_| AdmissionDenialReason::QuotaExceeded)?;
        self.pending.insert(
            id,
            Pending {
                bytes: req.size_bytes,
                peer: req.peer.clone(),
            },
        );
        Ok(id)
    }

    /// The body arrived and the bundle is stored.
    pub fn commit(&mut self, reservations: &mut StorageReservations, id: ReservationId) -> bool {
        let Some(p) = self.pending.remove(&id) else {
            return false;
        };
        reservations.commit(id);
        self.stored_bytes = self.stored_bytes.saturating_add(p.bytes);
        self.stored_bundles = self.stored_bundles.saturating_add(1);
        *self.per_peer_stored.entry(p.peer).or_default() += p.bytes;
        true
    }

    /// The transfer failed or the contact ended: give the space back.
    pub fn cancel(&mut self, reservations: &mut StorageReservations, id: ReservationId) {
        self.pending.remove(&id);
        reservations.cancel(id);
    }

    /// Reservations nobody committed or cancelled in time (a peer that vanished
    /// mid-transfer) are released on both sides.
    pub fn expire_stale(
        &mut self,
        reservations: &mut StorageReservations,
        now_millis: u64,
    ) -> usize {
        let gone = reservations.expire_stale(now_millis);
        for r in &gone {
            self.pending.remove(&r.id);
        }
        gone.len()
    }

    /// A stored bundle left the store (delivered, expired, cancelled, evicted).
    pub fn release(&mut self, peer: &RouteToken, size_bytes: u64) {
        self.stored_bytes = self.stored_bytes.saturating_sub(size_bytes);
        self.stored_bundles = self.stored_bundles.saturating_sub(1);
        if let Some(v) = self.per_peer_stored.get_mut(peer) {
            *v = v.saturating_sub(size_bytes);
            if *v == 0 {
                self.per_peer_stored.remove(peer);
            }
        }
    }
}

/// A stored bundle as the eviction planner sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StoredEntry {
    pub id: BundleId,
    pub tier: EvictionTier,
    pub size_bytes: u64,
}

/// §175 "bulk evicted before critical, critical reserve preserved": which
/// bundles to drop to free `need_bytes`, lowest tier first (expired, delivered,
/// cancelled, bulk, …). `CriticalLast` is never selected — if only critical
/// bundles remain the answer is "not enough can be freed", not "evict an SOS".
/// Within a tier, larger bundles go first so fewer bundles are lost.
pub fn plan_eviction(stored: &[StoredEntry], need_bytes: u64) -> Option<Vec<BundleId>> {
    let mut candidates: Vec<&StoredEntry> = stored
        .iter()
        .filter(|e| e.tier != EvictionTier::CriticalLast)
        .collect();
    candidates.sort_by(|a, b| a.tier.cmp(&b.tier).then(b.size_bytes.cmp(&a.size_bytes)));
    let (mut freed, mut out) = (0u64, Vec::new());
    for e in candidates {
        if freed >= need_bytes {
            break;
        }
        freed = freed.saturating_add(e.size_bytes);
        out.push(e.id);
    }
    (freed >= need_bytes).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use siar_resource_limits::storage::CriticalStorageReserve;

    const QUOTAS: StorageQuotas = StorageQuotas {
        max_dtn_bytes: 1000,
        max_bundles: 6,
        max_per_peer_bytes: 600,
        max_critical_reserve_bytes: 200,
    };
    const PEERS: PeerQuotaPolicy = PeerQuotaPolicy {
        unknown_bytes: 300,
        verified_contact_bytes: 500,
        trusted_authority_bytes: 600,
    };

    fn ok_checks() -> AdmissionChecks {
        AdmissionChecks {
            size_ok: true,
            envelope_verified: true,
            not_expired: true,
            replication_budget_positive: true,
            quota_available: false, // filled in by the gate
            forwarding_policy_allows: true,
            not_duplicate: true,
        }
    }

    fn peer(n: u8) -> RouteToken {
        RouteToken(vec![n])
    }

    fn req(size: u64, class: StorageClass, p: u8, tier: PeerQuotaTier) -> IncomingRequest {
        IncomingRequest {
            size_bytes: size,
            class,
            peer: peer(p),
            tier,
        }
    }

    fn setup() -> (DtnStorageGate, StorageReservations) {
        (
            DtnStorageGate::new(QUOTAS, PEERS),
            StorageReservations::new(
                10_000,
                CriticalStorageReserve {
                    reserved_bytes: 1_000,
                },
            ),
        )
    }

    fn take(
        g: &mut DtnStorageGate,
        r: &mut StorageReservations,
        q: &IncomingRequest,
    ) -> Result<(), AdmissionDenialReason> {
        let id = g.admit_and_reserve(r, ok_checks(), q, 60_000, 0)?;
        assert!(g.commit(r, id));
        Ok(())
    }

    #[test]
    fn reserve_then_commit_moves_the_bytes_from_pending_to_stored() {
        let (mut g, mut r) = setup();
        let q = req(100, StorageClass::Relay, 1, PeerQuotaTier::VerifiedContact);
        let id = g
            .admit_and_reserve(&mut r, ok_checks(), &q, 60_000, 0)
            .unwrap();
        assert_eq!(
            (
                g.pending_reservations(),
                g.stored_bytes(),
                r.reserved_bytes()
            ),
            (1, 0, 100)
        );
        assert!(g.commit(&mut r, id));
        assert_eq!(
            (
                g.pending_reservations(),
                g.stored_bytes(),
                g.stored_bundles(),
                r.reserved_bytes()
            ),
            (0, 100, 1, 0)
        );
        assert!(!g.commit(&mut r, id), "a reservation commits once");
    }

    #[test]
    fn bulk_stops_short_of_the_critical_reserve_which_only_critical_classes_may_use() {
        let (mut g, mut r) = setup();
        // Spread over verified contacts so the per-peer cap is not what stops us.
        for p in 1..=4u8 {
            take(
                &mut g,
                &mut r,
                &req(200, StorageClass::Relay, p, PeerQuotaTier::VerifiedContact),
            )
            .unwrap();
        }
        assert_eq!(g.stored_bytes(), 800);
        // 800 = max_dtn_bytes − critical reserve: one more bulk byte is refused…
        assert_eq!(
            take(
                &mut g,
                &mut r,
                &req(1, StorageClass::Relay, 5, PeerQuotaTier::VerifiedContact)
            ),
            Err(AdmissionDenialReason::QuotaExceeded)
        );
        // …while critical traffic still gets in, up to the hard cap.
        // Even critical traffic stops at the hard cap: 800 + 201 > 1000.
        assert_eq!(
            take(
                &mut g,
                &mut r,
                &req(
                    201,
                    StorageClass::CriticalEmergency,
                    6,
                    PeerQuotaTier::Unknown
                )
            ),
            Err(AdmissionDenialReason::QuotaExceeded)
        );
        take(
            &mut g,
            &mut r,
            &req(
                150,
                StorageClass::CriticalEmergency,
                6,
                PeerQuotaTier::Unknown,
            ),
        )
        .unwrap();
        take(
            &mut g,
            &mut r,
            &req(50, StorageClass::DeliveryReceipt, 7, PeerQuotaTier::Unknown),
        )
        .unwrap();
        assert_eq!(g.stored_bytes(), 1000);
        assert_eq!(
            take(
                &mut g,
                &mut r,
                &req(
                    1,
                    StorageClass::CriticalEmergency,
                    8,
                    PeerQuotaTier::Unknown
                )
            ),
            Err(AdmissionDenialReason::QuotaExceeded)
        );
    }

    #[test]
    fn per_peer_quota_follows_the_tier_and_applies_even_to_critical_claims() {
        let (mut g, mut r) = setup();
        take(
            &mut g,
            &mut r,
            &req(300, StorageClass::Relay, 1, PeerQuotaTier::Unknown),
        )
        .unwrap();
        assert!(take(
            &mut g,
            &mut r,
            &req(1, StorageClass::Relay, 1, PeerQuotaTier::Unknown)
        )
        .is_err());
        // A verified contact gets more; the same peer id with a higher tier has room.
        take(
            &mut g,
            &mut r,
            &req(200, StorageClass::Relay, 1, PeerQuotaTier::VerifiedContact),
        )
        .unwrap();
        // An unknown peer cannot fill the reserve by calling its bundles critical.
        assert!(take(
            &mut g,
            &mut r,
            &req(
                1,
                StorageClass::CriticalEmergency,
                2,
                PeerQuotaTier::Unknown
            )
        )
        .is_ok());
        assert!(take(
            &mut g,
            &mut r,
            &req(
                300,
                StorageClass::CriticalEmergency,
                2,
                PeerQuotaTier::Unknown
            )
        )
        .is_err());
    }

    #[test]
    fn the_bundle_count_limit_applies_and_pending_transfers_count_against_it() {
        let (mut g, mut r) = setup();
        let mut ids = Vec::new();
        for p in 1..=6u8 {
            ids.push(
                g.admit_and_reserve(
                    &mut r,
                    ok_checks(),
                    &req(10, StorageClass::Relay, p, PeerQuotaTier::VerifiedContact),
                    60_000,
                    0,
                )
                .unwrap(),
            );
        }
        assert_eq!(
            g.admit_and_reserve(
                &mut r,
                ok_checks(),
                &req(10, StorageClass::Relay, 9, PeerQuotaTier::VerifiedContact),
                60_000,
                0
            ),
            Err(AdmissionDenialReason::QuotaExceeded),
            "six transfers in flight already fill the six slots"
        );
        g.cancel(&mut r, ids.pop().unwrap());
        assert!(g
            .admit_and_reserve(
                &mut r,
                ok_checks(),
                &req(10, StorageClass::Relay, 9, PeerQuotaTier::VerifiedContact),
                60_000,
                0
            )
            .is_ok());
    }

    #[test]
    fn a_bad_bundle_is_refused_for_its_own_reason_and_reserves_nothing() {
        let (mut g, mut r) = setup();
        let q = req(100, StorageClass::Relay, 1, PeerQuotaTier::VerifiedContact);
        for (checks, reason) in [
            (
                AdmissionChecks {
                    envelope_verified: false,
                    ..ok_checks()
                },
                AdmissionDenialReason::EnvelopeInvalid,
            ),
            (
                AdmissionChecks {
                    not_expired: false,
                    ..ok_checks()
                },
                AdmissionDenialReason::Expired,
            ),
            (
                AdmissionChecks {
                    not_duplicate: false,
                    ..ok_checks()
                },
                AdmissionDenialReason::DuplicateBundle,
            ),
        ] {
            assert_eq!(
                g.admit_and_reserve(&mut r, checks, &q, 60_000, 0),
                Err(reason)
            );
        }
        assert_eq!((g.pending_reservations(), r.reserved_bytes()), (0, 0));
    }

    #[test]
    fn a_vanished_peer_cannot_hold_space_forever() {
        let (mut g, mut r) = setup();
        let id = g
            .admit_and_reserve(
                &mut r,
                ok_checks(),
                &req(400, StorageClass::Relay, 1, PeerQuotaTier::VerifiedContact),
                5_000,
                0,
            )
            .unwrap();
        // The transfer never finishes. Until it expires the space is held…
        assert!(g
            .admit_and_reserve(
                &mut r,
                ok_checks(),
                &req(300, StorageClass::Relay, 1, PeerQuotaTier::VerifiedContact),
                5_000,
                1
            )
            .is_err());
        // …afterwards both layers release it.
        assert_eq!(g.expire_stale(&mut r, 5_001), 1);
        assert_eq!((g.pending_reservations(), r.reserved_bytes()), (0, 0));
        assert!(
            !g.commit(&mut r, id),
            "an expired reservation cannot be committed late"
        );
        assert!(g
            .admit_and_reserve(
                &mut r,
                ok_checks(),
                &req(300, StorageClass::Relay, 1, PeerQuotaTier::VerifiedContact),
                5_000,
                5_002
            )
            .is_ok());
    }

    #[test]
    fn releasing_a_stored_bundle_frees_its_quota() {
        let (mut g, mut r) = setup();
        take(
            &mut g,
            &mut r,
            &req(300, StorageClass::Relay, 1, PeerQuotaTier::Unknown),
        )
        .unwrap();
        assert!(take(
            &mut g,
            &mut r,
            &req(1, StorageClass::Relay, 1, PeerQuotaTier::Unknown)
        )
        .is_err());
        g.release(&peer(1), 300);
        assert_eq!((g.stored_bytes(), g.stored_bundles()), (0, 0));
        assert!(take(
            &mut g,
            &mut r,
            &req(300, StorageClass::Relay, 1, PeerQuotaTier::Unknown)
        )
        .is_ok());
    }

    #[test]
    fn global_storage_pressure_keeps_the_global_critical_reserve_for_critical_bundles() {
        // The device is nearly full of other things: 9 000 of 10 000 used, 1 000 reserved for critical.
        let (mut g, _) = setup();
        let mut r = StorageReservations::new(
            10_000,
            CriticalStorageReserve {
                reserved_bytes: 1_000,
            },
        );
        r.set_used_bytes(8_950);
        // `Dtn` as an owner is entitled to the reserve — but a bulk relay payload must not use it.
        assert_eq!(
            g.admit_and_reserve(
                &mut r,
                ok_checks(),
                &req(100, StorageClass::Relay, 1, PeerQuotaTier::VerifiedContact),
                60_000,
                0
            ),
            Err(AdmissionDenialReason::QuotaExceeded)
        );
        // An SOS of the same size may.
        assert!(g
            .admit_and_reserve(
                &mut r,
                ok_checks(),
                &req(
                    100,
                    StorageClass::CriticalEmergency,
                    1,
                    PeerQuotaTier::VerifiedContact
                ),
                60_000,
                0
            )
            .is_ok());
    }

    fn entry(tier: EvictionTier, size: u64) -> StoredEntry {
        StoredEntry {
            id: BundleId::new(),
            tier,
            size_bytes: size,
        }
    }

    #[test]
    fn storage_pressure_evicts_the_cheapest_tiers_first_and_never_an_sos() {
        let sos = entry(EvictionTier::CriticalLast, 500);
        let important = entry(EvictionTier::High, 100);
        let normal = entry(EvictionTier::OldNormal, 100);
        let bulk_small = entry(EvictionTier::BulkLowPriority, 50);
        let bulk_big = entry(EvictionTier::BulkLowPriority, 400);
        let delivered = entry(EvictionTier::Delivered, 30);
        let all = [sos, important, normal, bulk_small, bulk_big, delivered];

        // Needing 100 bytes: the delivered copy, then the biggest bulk one — nothing more.
        assert_eq!(
            plan_eviction(&all, 100),
            Some(vec![delivered.id, bulk_big.id])
        );
        // Needing a lot: bulk, then normal, then important — still never the SOS.
        let plan = plan_eviction(&all, 650).unwrap();
        assert_eq!(
            plan,
            vec![
                delivered.id,
                bulk_big.id,
                bulk_small.id,
                normal.id,
                important.id
            ]
        );
        assert!(!plan.contains(&sos.id));
        // More than everything-but-critical can free: say so instead of touching the SOS.
        assert_eq!(plan_eviction(&all, 700), None);
        assert_eq!(plan_eviction(&all, 0), Some(vec![]));
    }

    #[test]
    fn a_full_relay_store_admits_a_critical_bundle_after_evicting_bulk() {
        let (mut g, mut r) = setup();
        let mut stored = Vec::new();
        for p in 1..=4u8 {
            let id = g
                .admit_and_reserve(
                    &mut r,
                    ok_checks(),
                    &req(200, StorageClass::Relay, p, PeerQuotaTier::VerifiedContact),
                    60_000,
                    0,
                )
                .unwrap();
            g.commit(&mut r, id);
            stored.push((
                StoredEntry {
                    id: BundleId::new(),
                    tier: EvictionTier::BulkLowPriority,
                    size_bytes: 200,
                },
                peer(p),
            ));
        }
        take(
            &mut g,
            &mut r,
            &req(
                150,
                StorageClass::CriticalEmergency,
                8,
                PeerQuotaTier::Unknown,
            ),
        )
        .unwrap();
        // 950 stored. Another 100-byte critical bundle does not fit the 1 000 cap…
        let sos = req(
            100,
            StorageClass::CriticalEmergency,
            9,
            PeerQuotaTier::Unknown,
        );
        assert_eq!(
            g.admit_and_reserve(&mut r, ok_checks(), &sos, 60_000, 0),
            Err(AdmissionDenialReason::QuotaExceeded)
        );
        // …so bulk goes first, and then it does.
        let entries: Vec<_> = stored.iter().map(|(e, _)| *e).collect();
        let victims = plan_eviction(&entries, 50).unwrap();
        assert_eq!(victims.len(), 1);
        let (victim, victim_peer) = stored.iter().find(|(e, _)| e.id == victims[0]).unwrap();
        g.release(victim_peer, victim.size_bytes);
        assert!(g
            .admit_and_reserve(&mut r, ok_checks(), &sos, 60_000, 0)
            .is_ok());
    }
}
