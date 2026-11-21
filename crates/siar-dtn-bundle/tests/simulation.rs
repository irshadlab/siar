//! Part 06 §170-§174, §179-§181: a deterministic network simulator driving the
//! crate's real forwarding, tombstone and bundle rules.
//!
//! Nothing here is random in the unseeded sense: a seeded xorshift picks who
//! meets whom, time is a virtual clock, and an encounter works on *snapshots*
//! of both stores taken when it starts — so a copy received in an encounter is
//! never re-offered in the same one, exactly as in the inventory-then-transfer
//! protocol of §27.
//!
//! Copy accounting follows the crate: a `Spray` hands one copy (budget 1) to
//! the peer and leaves the sender `retain`; a sender left with nothing has
//! handed over its last copy. So the *sum of budgets over live copies* of a
//! bundle can only go down.

use std::collections::{HashMap, HashSet};

use siar_dtn_bundle::bundle::{BundleIntegrity, DtnBundle};
use siar_dtn_bundle::forwarding::{decide_forwarding, EncounteredPeer, ForwardingDecision};
use siar_dtn_bundle::payload::PayloadReference;
use siar_dtn_bundle::tombstone::{ReintroductionVerdict, TombstoneReason, TombstoneTable};
use siar_dtn_bundle::types::{
    BundleId, DtnDestination, DtnPriority, DtnSource, ForwardingClass, PayloadTypeId, RouteToken,
};

const PAYLOAD_BYTES: u64 = 200;

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        // xorshift64*
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

struct Node {
    token: RouteToken,
    internet: bool,
    store: Vec<DtnBundle>,
    tombstones: TombstoneTable,
}

#[derive(Default)]
struct Metrics {
    data_tx: u64,
    ack_tx: u64,
    delivered_at: HashMap<BundleId, u64>,
    created_at: HashMap<BundleId, u64>,
    acked: HashSet<BundleId>,
}

struct Sim {
    nodes: Vec<Node>,
    now: u64,
    m: Metrics,
    origin_budget: HashMap<BundleId, u8>,
    origin_hops: HashMap<BundleId, u8>,
    ack_of: HashMap<BundleId, BundleId>, // ack bundle id → the data bundle it acknowledges
    tx_per_bundle: HashMap<BundleId, u64>,
}

fn token(i: usize) -> RouteToken {
    RouteToken(vec![i as u8])
}

impl Sim {
    fn new(n: usize, gateways: &[usize]) -> Self {
        Self {
            nodes: (0..n)
                .map(|i| Node {
                    token: token(i),
                    internet: gateways.contains(&i),
                    store: Vec::new(),
                    tombstones: TombstoneTable::new(u64::MAX / 4, 1024),
                })
                .collect(),
            now: 0,
            m: Metrics::default(),
            origin_budget: HashMap::new(),
            origin_hops: HashMap::new(),
            ack_of: HashMap::new(),
            tx_per_bundle: HashMap::new(),
        }
    }

    fn bundle(
        &self,
        src: RouteToken,
        dst: RouteToken,
        class: ForwardingClass,
        budget: u8,
        hops: u8,
        ttl: u64,
    ) -> DtnBundle {
        DtnBundle {
            bundle_id: BundleId::new(),
            source: DtnSource(src),
            destination: DtnDestination::DeviceOpaque(dst),
            payload_type: PayloadTypeId(1),
            created_at_millis: self.now,
            expires_at_millis: self.now + ttl,
            priority: DtnPriority::Normal,
            hop_limit: hops,
            replication_budget: budget,
            forwarding_class: class,
            payload_ref: PayloadReference::Inline(vec![0; PAYLOAD_BYTES as usize]),
            integrity: BundleIntegrity {
                payload_hash: [0; 32],
                origin_signature: None,
            },
        }
    }

    /// `dst` may be a token outside the mesh (e.g. an Internet-side recipient).
    fn create(
        &mut self,
        src: usize,
        dst: RouteToken,
        class: ForwardingClass,
        budget: u8,
        hops: u8,
        ttl: u64,
    ) -> BundleId {
        let b = self.bundle(token(src), dst, class, budget, hops, ttl);
        let id = b.bundle_id;
        self.origin_budget.insert(id, budget);
        self.origin_hops.insert(id, hops);
        self.m.created_at.insert(id, self.now);
        self.nodes[src].store.push(b);
        id
    }

    fn tx(&mut self, id: BundleId) {
        assert!(
            !self.is_expired_anywhere(id),
            "an expired bundle must never be transmitted"
        );
        *self.tx_per_bundle.entry(id).or_default() += 1;
        if self.ack_of.contains_key(&id) {
            self.m.ack_tx += 1;
        } else {
            self.m.data_tx += 1;
        }
    }

    fn is_expired_anywhere(&self, id: BundleId) -> bool {
        self.nodes
            .iter()
            .flat_map(|n| n.store.iter())
            .any(|b| b.bundle_id == id && b.is_expired(self.now))
    }

    /// One encounter at virtual time `at`: purge, snapshot, decide both ways, apply.
    fn encounter(&mut self, a: usize, b: usize, at: u64) {
        assert!(at >= self.now, "time never runs backwards");
        self.now = at;
        for i in [a, b] {
            let now = self.now;
            self.nodes[i].store.retain(|x| !x.is_expired(now)); // §20: expired bundles are removed
        }
        let (snap_a, snap_b) = (self.nodes[a].store.clone(), self.nodes[b].store.clone());
        let plans_ab = self.plan(a, b, &snap_a);
        let plans_ba = self.plan(b, a, &snap_b);
        for (from, to, bundle, decision) in plans_ab.into_iter().chain(plans_ba) {
            self.apply(from, to, bundle, decision);
        }
    }

    fn plan(
        &self,
        from: usize,
        to: usize,
        offers: &[DtnBundle],
    ) -> Vec<(usize, usize, DtnBundle, ForwardingDecision)> {
        let peer = [EncounteredPeer {
            route_token: self.nodes[to].token.clone(),
            is_gateway: self.nodes[to].internet,
        }];
        offers
            .iter()
            // Inventory step: never send what the peer already holds.
            .filter(|b| {
                !self.nodes[to]
                    .store
                    .iter()
                    .any(|x| x.bundle_id == b.bundle_id)
            })
            .map(|b| (from, to, b.clone(), decide_forwarding(b, &peer, self.now)))
            .filter(|(_, _, _, d)| *d != ForwardingDecision::Hold)
            .collect()
    }

    fn apply(&mut self, from: usize, to: usize, bundle: DtnBundle, decision: ForwardingDecision) {
        let id = bundle.bundle_id;
        // The sender may have changed its copy during this very encounter.
        let Some(pos) = self.nodes[from]
            .store
            .iter()
            .position(|x| x.bundle_id == id)
        else {
            return;
        };
        // §156: a tombstoned bundle is refused, and the sender retires its stale copy.
        if let ReintroductionVerdict::Reject { .. } =
            self.nodes[to].tombstones.screen_incoming(&id, self.now)
        {
            self.nodes[from].store.remove(pos);
            self.nodes[from]
                .tombstones
                .insert(id, TombstoneReason::Delivered, self.now);
            return;
        }
        let Some(mut copy) = bundle.clone().forwarded() else {
            return; // §21: no hops left, treated as dropped
        };
        assert_eq!(
            copy.hop_limit + 1,
            bundle.hop_limit,
            "every forward spends exactly one hop"
        );
        match decision {
            ForwardingDecision::DeliverDirect { .. } => {
                self.tx(id);
                self.nodes[from].store.remove(pos);
                self.deliver(to, copy);
            }
            ForwardingDecision::ForwardToGateway { .. } => {
                self.tx(id);
                self.nodes[from].store.remove(pos);
                assert!(
                    self.nodes[to].internet,
                    "only a gateway can take a gateway hand-off"
                );
                // The gateway reaches the destination over the Internet.
                self.deliver_via_internet(to, copy);
            }
            ForwardingDecision::Spray { retain, .. } => {
                self.tx(id);
                copy.replication_budget = 1;
                self.nodes[to].store.push(copy);
                if retain == 0 {
                    self.nodes[from].store.remove(pos);
                } else {
                    self.nodes[from].store[pos].replication_budget = retain;
                }
            }
            ForwardingDecision::Hold => {}
        }
    }

    fn deliver_via_internet(&mut self, gateway: usize, copy: DtnBundle) {
        let id = copy.bundle_id;
        self.m.delivered_at.entry(id).or_insert(self.now);
        self.nodes[gateway]
            .tombstones
            .insert(id, TombstoneReason::Delivered, self.now);
        self.send_ack(gateway, &copy);
    }

    fn deliver(&mut self, at: usize, copy: DtnBundle) {
        let id = copy.bundle_id;
        if let Some(orig) = self.ack_of.get(&id).copied() {
            // An acknowledgement reached the original sender: retire its copy.
            self.m.acked.insert(orig);
            self.nodes[at].store.retain(|x| x.bundle_id != orig);
            self.nodes[at]
                .tombstones
                .insert(orig, TombstoneReason::Delivered, self.now);
            return;
        }
        self.m.delivered_at.entry(id).or_insert(self.now);
        self.nodes[at]
            .tombstones
            .insert(id, TombstoneReason::Delivered, self.now);
        self.send_ack(at, &copy);
    }

    /// The acknowledgement is itself a bundle, addressed to the sender, that
    /// travels back through the same network.
    fn send_ack(&mut self, at: usize, delivered: &DtnBundle) {
        let DtnSource(src) = &delivered.source;
        let ack = self.bundle(
            self.nodes[at].token.clone(),
            src.clone(),
            ForwardingClass::SprayAndWait,
            8,
            16,
            1_000_000,
        );
        self.origin_budget.insert(ack.bundle_id, 8);
        self.origin_hops.insert(ack.bundle_id, 16);
        self.ack_of.insert(ack.bundle_id, delivered.bundle_id);
        self.nodes[at].store.push(ack);
    }

    /// The invariants of §179, checked after every encounter.
    fn check_invariants(&self) {
        let mut budget_sum: HashMap<BundleId, u32> = HashMap::new();
        for n in &self.nodes {
            let mut seen = HashSet::new();
            for b in &n.store {
                assert!(
                    seen.insert(b.bundle_id),
                    "the same BundleId is stored once per node"
                );
                *budget_sum.entry(b.bundle_id).or_default() += u32::from(b.replication_budget);
                assert!(
                    b.hop_limit <= self.origin_hops[&b.bundle_id],
                    "hop budget never increases"
                );
            }
        }
        for (id, sum) in budget_sum {
            assert!(
                sum <= u32::from(self.origin_budget[&id]),
                "copies ({sum}) never exceed the origin budget ({})",
                self.origin_budget[&id]
            );
        }
        for (id, n) in &self.tx_per_bundle {
            let bound = u64::from(self.origin_budget[id]) * (u64::from(self.origin_hops[id]) + 1);
            assert!(*n <= bound, "no infinite loop: {n} transmissions > {bound}");
        }
    }

    fn stored_copies(&self) -> usize {
        self.nodes.iter().map(|n| n.store.len()).sum()
    }
}

// ---------------------------------------------------------------- §170

#[test]
fn multi_hop_a_b_c_d_only_d_has_internet_and_the_ack_comes_back() {
    let (a, b, c, d) = (0, 1, 2, 3);
    let mut sim = Sim::new(4, &[d]);
    let outside = token(99);
    let id = sim.create(
        a,
        outside,
        ForwardingClass::GatewayPreferred,
        4,
        8,
        1_000_000,
    );

    sim.encounter(a, b, 10); // A hands a copy to B
    assert!(
        sim.nodes[b].store.iter().any(|x| x.bundle_id == id),
        "B stores"
    );
    sim.encounter(b, c, 20);
    assert!(
        sim.nodes[c].store.iter().any(|x| x.bundle_id == id),
        "C stores"
    );
    assert!(
        !sim.nodes[b].store.iter().any(|x| x.bundle_id == id),
        "B handed its single copy on"
    );
    assert!(!sim.m.delivered_at.contains_key(&id));

    sim.encounter(c, d, 30); // D forwards via the Internet
    assert_eq!(sim.m.delivered_at.get(&id), Some(&30));
    assert!(
        !sim.m.acked.contains(&id),
        "the ACK has not travelled back yet"
    );

    sim.encounter(d, c, 40); // the ACK walks back D → C → B → A
    sim.encounter(c, b, 50);
    sim.encounter(b, a, 60);
    assert!(sim.m.acked.contains(&id), "ACK eventually returns");
    assert!(
        !sim.nodes[a].store.iter().any(|x| x.bundle_id == id),
        "the ACK retires the sender's retained copy"
    );
    sim.check_invariants();
}

// ---------------------------------------------------------------- §171

#[test]
fn two_partitioned_clusters_reconcile_when_c_meets_d() {
    // Cluster 1: 0-1-2, cluster 2: 3-4-5. The bundle goes from 0 to 5.
    let mut sim = Sim::new(6, &[]);
    let id = sim.create(
        0,
        token(5),
        ForwardingClass::SprayAndWait,
        8,
        32,
        10_000_000,
    );

    let mut t = 0;
    for _ in 0..4 {
        for (x, y) in [(0, 1), (1, 2), (3, 4), (4, 5)] {
            t += 10;
            sim.encounter(x, y, t);
        }
    }
    assert!(
        !sim.m.delivered_at.contains_key(&id),
        "no path between the clusters yet"
    );
    assert!(
        sim.nodes[3..]
            .iter()
            .all(|n| n.store.iter().all(|x| x.bundle_id != id)),
        "nothing crossed the partition"
    );

    // Later, C meets D, and the clusters reconcile.
    for (x, y) in [(2, 3), (3, 4), (4, 5)] {
        t += 10;
        sim.encounter(x, y, t);
    }
    assert!(
        sim.m.delivered_at.contains_key(&id),
        "relevant bundles continue after the merge"
    );
    sim.check_invariants();
}

// ---------------------------------------------------------------- §174

#[test]
fn a_bundle_that_expires_while_offline_is_not_forwarded_and_is_removed() {
    let mut sim = Sim::new(3, &[]);
    let id = sim.create(0, token(2), ForwardingClass::SprayAndWait, 8, 8, 1_000);
    // Offline until long after expiry; then it meets a peer.
    sim.encounter(0, 1, 5_000);
    assert_eq!(sim.m.data_tx, 0, "never forwarded");
    assert!(
        sim.nodes
            .iter()
            .all(|n| n.store.iter().all(|x| x.bundle_id != id)),
        "and removed"
    );
}

// ---------------------------------------------------------------- §179 / §172

fn random_run(seed: u64, class_of: impl Fn(u64) -> ForwardingClass) -> Sim {
    const N: usize = 10;
    let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let mut sim = Sim::new(N, &[0, 1]);
    for k in 0..8 {
        let src = 2 + rng.below(8) as usize;
        let mut dst = 2 + rng.below(8) as usize;
        if dst == src {
            dst = 2 + (dst - 1) % 8;
        }
        // Some bundles are short-lived so expiry happens mid-run.
        let ttl = if k % 3 == 0 { 2_000 } else { 1_000_000 };
        sim.create(src, token(dst), class_of(k), 8, 12, ttl);
    }
    let mut t = 0;
    for _ in 0..300 {
        t += 1 + rng.below(50);
        let a = rng.below(N as u64) as usize;
        let mut b = rng.below(N as u64) as usize;
        if a == b {
            b = (b + 1) % N;
        }
        sim.encounter(a, b, t);
        sim.check_invariants();
    }
    sim
}

#[test]
fn mobility_random_encounters_keep_every_invariant_across_many_seeds() {
    for seed in 0..200 {
        let sim = random_run(seed, |k| match k % 3 {
            0 => ForwardingClass::SprayAndWait,
            1 => ForwardingClass::GatewayPreferred,
            _ => ForwardingClass::DirectOnly,
        });
        // Delivered once, never resurrected: a delivered bundle has a tombstone somewhere.
        for id in sim.m.delivered_at.keys() {
            assert!(
                sim.nodes.iter().any(|n| matches!(
                    n.tombstones.screen_incoming(id, sim.now),
                    ReintroductionVerdict::Reject { .. }
                )),
                "seed {seed}: delivery leaves a tombstone"
            );
        }
    }
}

#[test]
fn a_delivered_tombstone_prevents_the_bundle_from_being_resurrected() {
    let mut sim = Sim::new(3, &[2]);
    let id = sim.create(
        0,
        token(99),
        ForwardingClass::GatewayPreferred,
        2,
        8,
        1_000_000,
    );
    sim.encounter(0, 2, 10); // gateway delivers
    assert!(sim.m.delivered_at.contains_key(&id));
    // A stale copy that somehow reaches the gateway again is refused.
    assert!(matches!(
        sim.nodes[2].tombstones.screen_incoming(&id, sim.now),
        ReintroductionVerdict::Reject {
            reason: TombstoneReason::Delivered,
            send_delivery_summary: true
        }
    ));
}

// ---------------------------------------------------------------- §181

#[derive(Debug)]
struct Summary {
    delivery_rate: f64,
    mean_delay: f64,
    data_tx: u64,
    bytes: u64,
    stored_copies: usize,
}

fn summarize(sim: &Sim) -> Summary {
    let data_ids: Vec<_> = sim
        .m
        .created_at
        .keys()
        .filter(|k| !sim.ack_of.contains_key(k))
        .collect();
    let delivered: Vec<_> = data_ids
        .iter()
        .filter_map(|k| sim.m.delivered_at.get(k).map(|d| d - sim.m.created_at[k]))
        .collect();
    Summary {
        delivery_rate: delivered.len() as f64 / data_ids.len() as f64,
        mean_delay: if delivered.is_empty() {
            0.0
        } else {
            delivered.iter().sum::<u64>() as f64 / delivered.len() as f64
        },
        data_tx: sim.m.data_tx,
        bytes: sim.m.data_tx * PAYLOAD_BYTES,
        stored_copies: sim.stored_copies(),
    }
}

#[test]
fn strategy_comparison_harness_reports_the_five_metrics_and_the_expected_shape() {
    let strategies = [
        ("DirectOnly", ForwardingClass::DirectOnly),
        ("SprayAndWait", ForwardingClass::SprayAndWait),
        ("GatewayPreferred", ForwardingClass::GatewayPreferred),
    ];
    let seeds = 60;
    let mut mean_rate = HashMap::new();
    for (name, class) in strategies {
        let (mut rate, mut tx, mut copies, mut bytes) = (0.0, 0u64, 0usize, 0u64);
        for seed in 0..seeds {
            let sim = random_run(seed, |_| class);
            let s = summarize(&sim);
            assert!((0.0..=1.0).contains(&s.delivery_rate) && s.mean_delay >= 0.0);
            rate += s.delivery_rate;
            tx += s.data_tx;
            copies += s.stored_copies;
            bytes += s.bytes;
            if class == ForwardingClass::DirectOnly {
                // DirectOnly never relays: every data transmission is a final delivery.
                let deliveries = sim
                    .m
                    .delivered_at
                    .keys()
                    .filter(|k| !sim.ack_of.contains_key(k))
                    .count() as u64;
                assert_eq!(s.data_tx, deliveries, "seed {seed}");
            }
        }
        eprintln!(
            "{name:>17}: delivery {:.2}  data tx {tx:>5}  bytes {bytes:>7}  stored copies {copies:>4}",
            rate / seeds as f64
        );
        mean_rate.insert(name, (rate / seeds as f64, tx, copies));
    }
    let (direct, spray, gateway) = (
        mean_rate["DirectOnly"],
        mean_rate["SprayAndWait"],
        mean_rate["GatewayPreferred"],
    );
    // Relaying costs: more transmissions and more stored copies than direct delivery.
    assert!(spray.1 > direct.1 && spray.2 >= direct.2);
    // With two gateways in the mesh, preferring them delivers more than waiting to meet the destination.
    assert!(
        gateway.0 > direct.0,
        "gateway {:.2} vs direct {:.2}",
        gateway.0,
        direct.0
    );
}
