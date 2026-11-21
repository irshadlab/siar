//! §123 Capability Negotiation, §74 Gateway Capability, §60 Oversized Bundle
//! (as far as a *peer's* negotiated limit goes): "Routing chooses only common
//! capabilities."
//!
//! [`decide_forwarding`](crate::forwarding::decide_forwarding) knows nothing
//! about what a peer can carry. This gate sits in front of it: each encountered
//! peer comes with its negotiated `dtn/1` plan (from
//! `siar_capability::fallback::plan_dtn`), the gate removes the peers that
//! cannot take *this* bundle, and the existing decision then runs on the rest —
//! so spray allocation, direct-delivery precedence and the gateway preference
//! are all unchanged, only the candidate set is honest.
//!
//! Three things come out of the plan, nothing is invented:
//! * a blob chunk goes only to a peer that negotiated blob-chunk relay; a small
//!   inline bundle (text, SOS) is never held back for lack of it;
//! * a bundle over the peer's negotiated max size is not offered to that peer
//!   (the *peer's* limit — it says nothing about other peers);
//! * a peer is a gateway only if it also negotiated gateway hand-off: an
//!   `is_gateway` hint is not enough on its own (§74 "a hint, not identity").

use siar_capability::fallback::{BundleClass, BundleDecision, DtnPlan};

use crate::bundle::DtnBundle;
use crate::forwarding::{decide_forwarding, EncounteredPeer, ForwardingDecision};
use crate::payload::PayloadReference;

/// An encountered peer together with what it negotiated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapablePeer {
    pub peer: EncounteredPeer,
    pub dtn: DtnPlan,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CapabilityForwarding {
    /// The usual decision, taken over the peers that can carry this bundle.
    Decision(ForwardingDecision),
    /// Peers are present but none can take this bundle right now. Not a
    /// failure: DTN keeps it stored and carries it on to a peer that can.
    NoCapablePeer {
        /// Peers that did not negotiate what this bundle needs (e.g. blob chunks).
        lacking_capability: usize,
        /// Peers whose negotiated max bundle size is below this bundle's.
        too_large: usize,
    },
}

/// A chunk is the only payload that needs blob-chunk relay; a manifest
/// reference, an event reference and inline bytes are small bundles (§43
/// "manifest first").
pub fn class_of(payload: &PayloadReference) -> BundleClass {
    match payload {
        PayloadReference::Chunk { .. } => BundleClass::BlobChunk,
        PayloadReference::Inline(_) | PayloadReference::Blob(_) | PayloadReference::Event(_) => {
            BundleClass::Small
        }
    }
}

/// `payload_bytes` is the real size of what would be sent (the inline length,
/// or the chunk length): a reference alone does not carry it, and a remote's
/// own size field must never be trusted (§60), so the caller supplies it.
pub fn decide_with_capabilities(
    bundle: &DtnBundle,
    peers: &[CapablePeer],
    payload_bytes: u64,
    now_millis: u64,
) -> CapabilityForwarding {
    let class = class_of(&bundle.payload_ref);
    let (mut lacking, mut too_large) = (0usize, 0usize);
    let mut eligible = Vec::with_capacity(peers.len());
    for p in peers {
        match p.dtn.decide(class, payload_bytes) {
            BundleDecision::Send => eligible.push(EncounteredPeer {
                route_token: p.peer.route_token.clone(),
                is_gateway: p.peer.is_gateway && p.dtn.gateway_handoff,
            }),
            BundleDecision::Defer => lacking += 1,
            BundleDecision::Refuse(_) => too_large += 1,
        }
    }
    if eligible.is_empty() && !peers.is_empty() {
        return CapabilityForwarding::NoCapablePeer {
            lacking_capability: lacking,
            too_large,
        };
    }
    CapabilityForwarding::Decision(decide_forwarding(bundle, &eligible, now_millis))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bundle::BundleIntegrity;
    use crate::types::{
        BundleId, DtnDestination, DtnPriority, DtnSource, ForwardingClass, PayloadTypeId,
        RouteToken,
    };
    use siar_blob_manifest::BlobId;

    fn bundle(payload_ref: PayloadReference, class: ForwardingClass, dest: u8) -> DtnBundle {
        DtnBundle {
            bundle_id: BundleId::new(),
            source: DtnSource(RouteToken(vec![0])),
            destination: DtnDestination::DeviceOpaque(RouteToken(vec![dest])),
            payload_type: PayloadTypeId(1),
            created_at_millis: 0,
            expires_at_millis: 1_000_000,
            priority: DtnPriority::Normal,
            hop_limit: 4,
            replication_budget: 8,
            forwarding_class: class,
            payload_ref,
            integrity: BundleIntegrity {
                payload_hash: [0; 32],
                origin_signature: None,
            },
        }
    }

    fn plan(blob: bool, gateway: bool, max: Option<u32>) -> DtnPlan {
        DtnPlan {
            blob_chunks: blob,
            gateway_handoff: gateway,
            relay_ack: false,
            spray_wait: true,
            local_broadcast: false,
            max_bundle_size: max,
        }
    }

    fn peer(token: u8, is_gateway: bool, dtn: DtnPlan) -> CapablePeer {
        CapablePeer {
            peer: EncounteredPeer {
                route_token: RouteToken(vec![token]),
                is_gateway,
            },
            dtn,
        }
    }

    fn chunk() -> PayloadReference {
        PayloadReference::Chunk {
            blob: BlobId::from_ciphertext(b"x"),
            chunk_index: 0,
        }
    }

    #[test]
    fn a_chunk_goes_only_to_peers_that_negotiated_blob_chunk_relay() {
        let b = bundle(chunk(), ForwardingClass::SprayAndWait, 99);
        let peers = [
            peer(1, false, plan(false, false, None)),
            peer(2, false, plan(true, false, None)),
        ];
        match decide_with_capabilities(&b, &peers, 4096, 0) {
            CapabilityForwarding::Decision(ForwardingDecision::Spray { targets, .. }) => {
                assert_eq!(targets, vec![RouteToken(vec![2])]);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn small_bundles_are_never_held_back_for_lack_of_blob_support() {
        // §116: an SOS-sized inline bundle goes to the same peer that cannot take chunks.
        let b = bundle(
            PayloadReference::Inline(vec![1; 200]),
            ForwardingClass::SprayAndWait,
            99,
        );
        let peers = [peer(1, false, plan(false, false, Some(1 << 20)))];
        assert!(matches!(
            decide_with_capabilities(&b, &peers, 200, 0),
            CapabilityForwarding::Decision(ForwardingDecision::Spray { .. })
        ));
    }

    #[test]
    fn no_capable_peer_is_reported_with_the_reasons_not_as_a_silent_hold() {
        let b = bundle(chunk(), ForwardingClass::SprayAndWait, 99);
        let peers = [
            peer(1, false, plan(false, false, None)), // no blob relay
            peer(2, false, plan(true, false, Some(1024))), // too small a limit
            peer(3, false, plan(true, false, Some(2048))), // too small a limit
        ];
        assert_eq!(
            decide_with_capabilities(&b, &peers, 4096, 0),
            CapabilityForwarding::NoCapablePeer {
                lacking_capability: 1,
                too_large: 2
            }
        );
        // No peers at all is the ordinary "nothing to do", not a capability problem.
        assert_eq!(
            decide_with_capabilities(&b, &[], 4096, 0),
            CapabilityForwarding::Decision(ForwardingDecision::Hold)
        );
    }

    #[test]
    fn a_peer_that_cannot_take_the_bundle_is_not_a_direct_destination_either() {
        // The destination is right here, but it never negotiated blob chunks.
        let b = bundle(chunk(), ForwardingClass::DirectOnly, 5);
        let peers = [peer(5, false, plan(false, false, None))];
        assert_eq!(
            decide_with_capabilities(&b, &peers, 10, 0),
            CapabilityForwarding::NoCapablePeer {
                lacking_capability: 1,
                too_large: 0
            }
        );
        // With the capability, the existing direct-delivery rule applies unchanged.
        let peers = [peer(5, false, plan(true, false, None))];
        assert_eq!(
            decide_with_capabilities(&b, &peers, 10, 0),
            CapabilityForwarding::Decision(ForwardingDecision::DeliverDirect {
                to: RouteToken(vec![5])
            })
        );
    }

    #[test]
    fn a_gateway_hint_counts_only_with_negotiated_gateway_handoff() {
        let b = bundle(
            PayloadReference::Inline(vec![1]),
            ForwardingClass::GatewayPreferred,
            99,
        );
        // Claims to be a gateway but did not negotiate hand-off: treated as an ordinary relay.
        let hint_only = [peer(1, true, plan(false, false, None))];
        assert!(matches!(
            decide_with_capabilities(&b, &hint_only, 1, 0),
            CapabilityForwarding::Decision(ForwardingDecision::Spray { .. })
        ));
        let real = [peer(1, true, plan(false, true, None))];
        assert_eq!(
            decide_with_capabilities(&b, &real, 1, 0),
            CapabilityForwarding::Decision(ForwardingDecision::ForwardToGateway {
                to: RouteToken(vec![1])
            })
        );
    }

    #[test]
    fn classification_only_treats_chunks_as_needing_blob_relay() {
        assert_eq!(class_of(&chunk()), BundleClass::BlobChunk);
        assert_eq!(
            class_of(&PayloadReference::Inline(vec![])),
            BundleClass::Small
        );
        assert_eq!(
            class_of(&PayloadReference::Blob(BlobId::from_ciphertext(b"m"))),
            BundleClass::Small
        );
    }
}
