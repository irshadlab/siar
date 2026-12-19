//! Who may make this device ring (§137–139, §208–211).
//!
//! Order of checks, cheapest first, *before any per-call state exists* so a flood costs a table
//! lookup and nothing else: authenticated → blocklist → rate limit → call policy. Nothing in here
//! can activate a camera, a microphone or a hardware codec (§208): admission only returns a
//! decision; the controller never emits media actions before the user accepts.

use std::collections::HashMap;

use siar_domain::AccountId;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeerClass {
    Contact,
    Unknown,
    Blocked,
}

/// §138–139.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestPolicy {
    /// Contacts ring; unknown callers ring too (display says "unknown caller", §210).
    RingAnyone,
    /// Contacts ring; unknown callers are listed silently (no ring, no wake-up).
    UnknownSilent,
    /// Only trusted contacts can ring at all; everyone else is dropped.
    ContactsOnly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Admission {
    Ring,
    Silent,
    Drop(DropReason),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropReason {
    Unauthenticated,
    Blocked,
    RateLimited,
    PolicyContactsOnly,
}

#[derive(Debug, Clone, Copy)]
struct Bucket {
    credit_milli: u64,
    last_ms: u64,
}

/// Token bucket in integer milli-tokens (no floating point, no time-of-day dependence).
#[derive(Debug, Clone, Copy)]
pub struct BucketSpec {
    pub burst: u64,
    /// One token every this many milliseconds.
    pub refill_every_ms: u64,
}

impl Bucket {
    fn new(spec: BucketSpec, now: u64) -> Self {
        Self { credit_milli: spec.burst * 1000, last_ms: now }
    }
    fn take(&mut self, spec: BucketSpec, now: u64) -> bool {
        let elapsed = now.saturating_sub(self.last_ms);
        self.last_ms = now.max(self.last_ms);
        self.credit_milli = (self.credit_milli + elapsed * 1000 / spec.refill_every_ms.max(1)).min(spec.burst * 1000);
        if self.credit_milli >= 1000 {
            self.credit_milli -= 1000;
            true
        } else {
            false
        }
    }
}

pub struct AdmissionControl {
    pub per_peer: BucketSpec,
    /// Shared by *all* unknown callers: a botnet of fresh accounts still shares one budget.
    pub all_unknown: BucketSpec,
    pub policy: RequestPolicy,
    max_tracked: usize,
    peers: HashMap<AccountId, Bucket>,
    unknown: Bucket,
    pub dropped: u64,
}

impl AdmissionControl {
    pub fn new(policy: RequestPolicy, now: u64) -> Self {
        let per_peer = BucketSpec { burst: 3, refill_every_ms: 20_000 };
        let all_unknown = BucketSpec { burst: 10, refill_every_ms: 6_000 };
        Self { per_peer, all_unknown, policy, max_tracked: 1_024, peers: HashMap::new(), unknown: Bucket::new(all_unknown, now), dropped: 0 }
    }

    pub fn tracked_peers(&self) -> usize {
        self.peers.len()
    }

    pub fn evaluate(&mut self, now: u64, authenticated: bool, class: PeerClass, peer: AccountId) -> Admission {
        let verdict = self.evaluate_inner(now, authenticated, class, peer);
        if matches!(verdict, Admission::Drop(_)) {
            self.dropped += 1;
        }
        verdict
    }

    fn evaluate_inner(&mut self, now: u64, authenticated: bool, class: PeerClass, peer: AccountId) -> Admission {
        if !authenticated {
            return Admission::Drop(DropReason::Unauthenticated);
        }
        if class == PeerClass::Blocked {
            return Admission::Drop(DropReason::Blocked);
        }
        if class == PeerClass::Unknown && self.policy == RequestPolicy::ContactsOnly {
            return Admission::Drop(DropReason::PolicyContactsOnly);
        }
        // Rate limits apply to contacts too (a compromised contact can flood), but the shared
        // unknown-caller bucket only to unknowns.
        if class == PeerClass::Unknown && !self.unknown.take(self.all_unknown, now) {
            return Admission::Drop(DropReason::RateLimited);
        }
        let spec = self.per_peer;
        if !self.peer_bucket(now, peer).take(spec, now) {
            return Admission::Drop(DropReason::RateLimited);
        }
        match (class, self.policy) {
            (PeerClass::Unknown, RequestPolicy::UnknownSilent) => Admission::Silent,
            _ => Admission::Ring,
        }
    }

    fn peer_bucket(&mut self, now: u64, peer: AccountId) -> &mut Bucket {
        if !self.peers.contains_key(&peer) && self.peers.len() >= self.max_tracked {
            // bounded memory: forget the peer that has been quiet the longest. A flood of fresh
            // ids cannot grow the table; at worst it evicts old entries, which only refill.
            if let Some(oldest) = self.peers.iter().min_by_key(|(_, b)| b.last_ms).map(|(k, _)| *k) {
                self.peers.remove(&oldest);
            }
        }
        let spec = self.per_peer;
        self.peers.entry(peer).or_insert_with(|| Bucket::new(spec, now))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unauthenticated_and_blocked_are_dropped_before_anything_else() {
        let mut a = AdmissionControl::new(RequestPolicy::RingAnyone, 0);
        let p = AccountId::new();
        assert_eq!(a.evaluate(0, false, PeerClass::Contact, p), Admission::Drop(DropReason::Unauthenticated));
        assert_eq!(a.evaluate(0, true, PeerClass::Blocked, p), Admission::Drop(DropReason::Blocked));
        assert_eq!(a.tracked_peers(), 0, "dropped offers must not allocate per-peer state");
    }

    #[test]
    fn one_peer_is_rate_limited_then_recovers() {
        let mut a = AdmissionControl::new(RequestPolicy::RingAnyone, 0);
        let p = AccountId::new();
        let ok = (0..3).filter(|_| a.evaluate(0, true, PeerClass::Contact, p) == Admission::Ring).count();
        assert_eq!(ok, 3);
        assert_eq!(a.evaluate(0, true, PeerClass::Contact, p), Admission::Drop(DropReason::RateLimited));
        assert_eq!(a.evaluate(10_000, true, PeerClass::Contact, p), Admission::Drop(DropReason::RateLimited));
        assert_eq!(a.evaluate(20_000, true, PeerClass::Contact, p), Admission::Ring, "one token per 20 s");
    }

    #[test]
    fn hundreds_of_offers_from_unknown_peers_share_one_budget_and_bounded_memory() {
        let mut a = AdmissionControl::new(RequestPolicy::RingAnyone, 0);
        let rung = (0..500).filter(|_| a.evaluate(0, true, PeerClass::Unknown, AccountId::new()) == Admission::Ring).count();
        assert_eq!(rung, 10, "the all-unknown burst is the ceiling no matter how many accounts");
        assert_eq!(a.dropped, 490);
        // fresh ids across a long time cannot grow the table without bound
        let mut a = AdmissionControl::new(RequestPolicy::RingAnyone, 0);
        for i in 0..5_000u64 {
            a.evaluate(i * 10_000, true, PeerClass::Unknown, AccountId::new());
        }
        assert!(a.tracked_peers() <= 1_024);
    }

    #[test]
    fn policies_decide_ring_silent_or_drop() {
        let p = AccountId::new();
        let mut a = AdmissionControl::new(RequestPolicy::UnknownSilent, 0);
        assert_eq!(a.evaluate(0, true, PeerClass::Unknown, p), Admission::Silent);
        assert_eq!(a.evaluate(0, true, PeerClass::Contact, AccountId::new()), Admission::Ring);
        let mut c = AdmissionControl::new(RequestPolicy::ContactsOnly, 0);
        assert_eq!(c.evaluate(0, true, PeerClass::Unknown, p), Admission::Drop(DropReason::PolicyContactsOnly));
        assert_eq!(c.evaluate(0, true, PeerClass::Contact, p), Admission::Ring);
    }

    #[test]
    fn a_clock_that_goes_backwards_never_mints_tokens() {
        let mut a = AdmissionControl::new(RequestPolicy::RingAnyone, 100_000);
        let p = AccountId::new();
        for _ in 0..3 {
            a.evaluate(100_000, true, PeerClass::Contact, p);
        }
        assert_eq!(a.evaluate(0, true, PeerClass::Contact, p), Admission::Drop(DropReason::RateLimited));
    }
}
