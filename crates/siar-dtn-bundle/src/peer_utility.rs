//! §32 Peer Utility Score and §33 Destination Likelihood.
//!
//! ```text
//! score = destination likelihood + gateway probability + recent encounter usefulness
//!       + available storage + connectivity quality + energy capacity − congestion
//! ```
//!
//! "Use deterministic heuristics initially" (and §182: no ML): integer points
//! only, no floats, no clock, no randomness — the same signals always give the
//! same score, so two nodes and the tests agree. §33 hints are used as given
//! ("recently saw the destination", "is the destination's own device", "known
//! gateway", "same local group") and need no global social graph.
//!
//! The weights are this crate's own starting numbers, kept in one struct so
//! tuning is explicit and testable; the spec fixes the ingredients, not the numbers.

use crate::encounter_history::EncounterHistory;
use crate::types::RouteToken;

/// 0..=1000, a fraction of the whole (permille): integer so scores are exact.
pub type Permille = u16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnergyState {
    Charging,
    High,
    Medium,
    Low,
}

/// Everything the score looks at, all of it local knowledge about *this* peer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PeerSignals {
    // §33
    pub is_destination_device: bool,
    pub recently_saw_destination: bool,
    pub same_local_group: bool,
    pub is_gateway: bool,
    // §34 history
    pub successful_forwards: u32,
    pub encounter_frequency: u32,
    // peer-reported or observed
    pub storage_free: Permille,
    pub connectivity: Permille,
    pub energy: EnergyState,
    pub congestion: Permille,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UtilityWeights {
    pub own_device: i32,
    pub saw_destination: i32,
    pub same_group: i32,
    pub gateway: i32,
    pub per_forward_success: i32,
    pub max_forward_successes: u32,
    pub per_encounter: i32,
    pub max_encounters: u32,
    pub storage: i32,
    pub connectivity: i32,
    pub charging: i32,
    pub energy_high: i32,
    pub energy_medium: i32,
    pub congestion: i32,
}

impl Default for UtilityWeights {
    fn default() -> Self {
        Self {
            own_device: 1000,
            saw_destination: 400,
            same_group: 200,
            gateway: 300,
            per_forward_success: 40,
            max_forward_successes: 5,
            per_encounter: 10,
            max_encounters: 10,
            storage: 150,
            connectivity: 150,
            charging: 100,
            energy_high: 60,
            energy_medium: 20,
            congestion: 200,
        }
    }
}

fn frac(weight: i32, p: Permille) -> i32 {
    weight * i32::from(p.min(1000)) / 1000
}

/// §33: the destination's own device is the best possible next hop and
/// outranks every softer hint; otherwise the hints add up.
pub fn destination_likelihood(s: &PeerSignals, w: &UtilityWeights) -> i32 {
    if s.is_destination_device {
        return w.own_device;
    }
    i32::from(s.recently_saw_destination) * w.saw_destination
        + i32::from(s.same_local_group) * w.same_group
}

pub fn utility_score(s: &PeerSignals, w: &UtilityWeights) -> i32 {
    let usefulness = w.per_forward_success
        * s.successful_forwards.min(w.max_forward_successes) as i32
        + w.per_encounter * s.encounter_frequency.min(w.max_encounters) as i32;
    let energy = match s.energy {
        EnergyState::Charging => w.charging,
        EnergyState::High => w.energy_high,
        EnergyState::Medium => w.energy_medium,
        EnergyState::Low => 0,
    };
    destination_likelihood(s, w)
        + i32::from(s.is_gateway) * w.gateway
        + usefulness
        + frac(w.storage, s.storage_free)
        + frac(w.connectivity, s.connectivity)
        + energy
        - frac(w.congestion, s.congestion)
}

/// What the local encounter history contributes (§34): gateway status and the
/// usefulness counters. The other signals come from the live encounter.
pub fn history_signals(h: &EncounterHistory, peer: &RouteToken) -> (bool, u32, u32) {
    (
        h.gateway_seen(peer),
        h.successful_forwards(peer),
        h.frequency(peer),
    )
}

/// Best first. Ties break on the token bytes so the order never depends on
/// arrival order or a hash seed — two runs always agree.
pub fn sort_by_utility<T>(
    items: &mut [T],
    weights: &UtilityWeights,
    key: impl Fn(&T) -> (&RouteToken, &PeerSignals),
) {
    items.sort_by(|a, b| {
        let (ta, sa) = key(a);
        let (tb, sb) = key(b);
        utility_score(sb, weights)
            .cmp(&utility_score(sa, weights))
            .then_with(|| ta.0.cmp(&tb.0))
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bundle::{BundleIntegrity, DtnBundle};
    use crate::encounter_history::HistoryLimits;
    use crate::forwarding::{decide_forwarding, EncounteredPeer, ForwardingDecision};
    use crate::payload::PayloadReference;
    use crate::types::{
        BundleId, DtnDestination, DtnPriority, DtnSource, ForwardingClass, PayloadTypeId,
    };
    use std::time::Duration;

    fn base() -> PeerSignals {
        PeerSignals {
            is_destination_device: false,
            recently_saw_destination: false,
            same_local_group: false,
            is_gateway: false,
            successful_forwards: 0,
            encounter_frequency: 0,
            storage_free: 500,
            connectivity: 500,
            energy: EnergyState::Medium,
            congestion: 0,
        }
    }

    const W: UtilityWeights = UtilityWeights {
        own_device: 1000,
        saw_destination: 400,
        same_group: 200,
        gateway: 300,
        per_forward_success: 40,
        max_forward_successes: 5,
        per_encounter: 10,
        max_encounters: 10,
        storage: 150,
        connectivity: 150,
        charging: 100,
        energy_high: 60,
        energy_medium: 20,
        congestion: 200,
    };

    #[test]
    fn the_destinations_own_device_outranks_every_softer_hint() {
        let own = PeerSignals {
            is_destination_device: true,
            ..base()
        };
        let everything_else = PeerSignals {
            recently_saw_destination: true,
            same_local_group: true,
            is_gateway: true,
            successful_forwards: 99,
            encounter_frequency: 99,
            energy: EnergyState::Charging,
            storage_free: 1000,
            connectivity: 1000,
            ..base()
        };
        assert_eq!(destination_likelihood(&own, &W), 1000);
        assert_eq!(
            destination_likelihood(&everything_else, &W),
            600,
            "soft hints add, but stay below own-device"
        );
    }

    #[test]
    fn each_ingredient_moves_the_score_the_right_way() {
        let s = |f: &dyn Fn(&mut PeerSignals)| {
            let mut x = base();
            f(&mut x);
            utility_score(&x, &W)
        };
        let b = utility_score(&base(), &W);
        assert!(s(&|x| x.recently_saw_destination = true) > b);
        assert!(s(&|x| x.same_local_group = true) > b);
        assert!(s(&|x| x.is_gateway = true) > b);
        assert!(s(&|x| x.successful_forwards = 3) > b);
        assert!(s(&|x| x.storage_free = 900) > b);
        assert!(s(&|x| x.connectivity = 900) > b);
        assert!(s(&|x| x.energy = EnergyState::Charging) > b);
        assert!(s(&|x| x.energy = EnergyState::Low) < b);
        assert!(s(&|x| x.congestion = 800) < b, "congestion is subtracted");
    }

    #[test]
    fn usefulness_is_capped_so_a_chatty_peer_cannot_buy_its_way_up() {
        let at_cap = PeerSignals {
            successful_forwards: 5,
            encounter_frequency: 10,
            ..base()
        };
        let way_over = PeerSignals {
            successful_forwards: 5000,
            encounter_frequency: 5000,
            ..base()
        };
        assert_eq!(utility_score(&at_cap, &W), utility_score(&way_over, &W));
    }

    #[test]
    fn out_of_range_permille_inputs_are_clamped_not_amplified() {
        let wild = PeerSignals {
            storage_free: u16::MAX,
            connectivity: u16::MAX,
            congestion: u16::MAX,
            ..base()
        };
        let max = PeerSignals {
            storage_free: 1000,
            connectivity: 1000,
            congestion: 1000,
            ..base()
        };
        assert_eq!(utility_score(&wild, &W), utility_score(&max, &W));
    }

    #[test]
    fn ranking_is_deterministic_and_independent_of_arrival_order() {
        let a = (
            RouteToken(vec![1]),
            PeerSignals {
                is_gateway: true,
                ..base()
            },
        );
        let b = (RouteToken(vec![2]), base());
        let c = (RouteToken(vec![3]), base()); // ties with b: token order decides
        let mut one = vec![c.clone(), b.clone(), a.clone()];
        let mut two = vec![b.clone(), a.clone(), c.clone()];
        sort_by_utility(&mut one, &W, |x| (&x.0, &x.1));
        sort_by_utility(&mut two, &W, |x| (&x.0, &x.1));
        assert_eq!(one, two);
        assert_eq!(one.iter().map(|x| x.0 .0[0]).collect::<Vec<_>>(), [1, 2, 3]);
    }

    #[test]
    fn history_supplies_the_gateway_and_usefulness_signals() {
        let mut h = EncounterHistory::new(HistoryLimits::default());
        let t = RouteToken(vec![7]);
        h.record_encounter(&t, 0, Some(Duration::from_secs(10)), true);
        h.record_encounter(&t, 0, None, false);
        h.record_successful_forward(&t);
        assert_eq!(history_signals(&h, &t), (true, 1, 2));
        assert_eq!(history_signals(&h, &RouteToken(vec![8])), (false, 0, 0));
    }

    #[test]
    fn sorting_before_the_spray_decision_puts_the_best_peers_in_the_spray_set() {
        let bundle = DtnBundle {
            bundle_id: BundleId::new(),
            source: DtnSource(RouteToken(vec![0])),
            destination: DtnDestination::DeviceOpaque(RouteToken(vec![99])),
            payload_type: PayloadTypeId(1),
            created_at_millis: 0,
            expires_at_millis: 1_000_000,
            priority: DtnPriority::Normal,
            hop_limit: 4,
            replication_budget: 2,
            forwarding_class: ForwardingClass::SprayAndWait,
            payload_ref: PayloadReference::Inline(vec![1]),
            integrity: BundleIntegrity {
                payload_hash: [0; 32],
                origin_signature: None,
            },
        };
        // The best peer arrives last: without ranking it is the one left out.
        let mut peers = vec![
            (RouteToken(vec![1]), base()),
            (RouteToken(vec![2]), base()),
            (
                RouteToken(vec![3]),
                PeerSignals {
                    recently_saw_destination: true,
                    ..base()
                },
            ),
        ];
        let targets = |peers: &[(RouteToken, PeerSignals)]| {
            let enc: Vec<_> = peers
                .iter()
                .map(|(t, _)| EncounteredPeer {
                    route_token: t.clone(),
                    is_gateway: false,
                })
                .collect();
            match decide_forwarding(&bundle, &enc, 0) {
                ForwardingDecision::Spray { targets, .. } => targets,
                other => panic!("{other:?}"),
            }
        };
        let best = RouteToken(vec![3]);
        let before = targets(&peers);
        assert!(
            before.len() < peers.len(),
            "the budget cannot cover everyone: {before:?}"
        );
        assert!(!before.contains(&best), "unranked, arrival order decides");
        sort_by_utility(&mut peers, &W, |x| (&x.0, &x.1));
        assert!(targets(&peers).contains(&best));
    }
}
