//! §27 Encounter Protocol, §28 Encounter Identity, §29-31 (the exchange that
//! carries [`crate::inventory`]'s summary and selection).
//!
//! ```text
//! HELLO → capability exchange → inventory summary → request useful bundles
//!       → transfer → acknowledge stored copies
//! ```
//!
//! "Do not immediately dump all bundles." This is a sans-IO state machine for
//! one encounter, seen from the local side: the transport feeds it what the
//! remote sent ([`EncounterSession::on_remote`]) and asks it before sending
//! anything ([`EncounterSession::authorize_send`]). It never touches a socket,
//! a clock or the store, so every rule below is directly testable.
//!
//! * messages must arrive in order, once each — an inventory before the
//!   capability exchange is a protocol error, not a shortcut;
//! * every peer-supplied size is bounded *before* it is used (§60): the
//!   capability list goes through `CapabilitySet::from_descriptors`, summaries
//!   through `validate`, requests are capped and duplicate-free;
//! * a bundle may be sent only if the remote **requested** it and it has not
//!   been sent already — that is the whole "no dumping" rule, enforced;
//! * §28: before sensitive bundles flow the session must be authenticated;
//!   opaque relay/emergency traffic may go to an unauthenticated peer only if
//!   the application policy says so;
//! * an acknowledgement may only name bundles we actually sent.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use siar_capability::descriptor::CapabilityDescriptor;
use siar_capability::fallback::{plan_dtn, DtnPlan};
use siar_capability::negotiate::negotiate;
use siar_capability::policy::CapabilityPolicy;
use siar_capability::registry::CapabilityRegistry;
use siar_capability::set::CapabilitySet;

use crate::inventory::{select_missing, InventorySummary, OfferCandidate, SummaryTooLarge};
use crate::scheduler::{
    plan_encounter, EncounterCapacity, SchedulableItem, SchedulerPolicy, TrafficClass,
};
use crate::types::BundleId;

pub const PROTOCOL_VERSION: u16 = 1;
/// A request names at most this many bundles; the remote asks again for more.
pub const MAX_REQUEST_IDS: usize = 256;
/// An offer names at most this many bundles.
pub const MAX_OFFER_IDS: usize = 256;

/// A bundle the local store could offer, with the scheduling class the caller
/// derived from its payload type (Part 06 §36-37).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OfferItem {
    pub candidate: OfferCandidate,
    pub class: TrafficClass,
}

/// What goes on the wire during the exchange itself (bundle bodies travel
/// separately, one per granted id).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum EncounterMessage {
    Hello {
        version: u16,
    },
    Capabilities {
        descriptors: Vec<CapabilityDescriptor>,
    },
    Inventory(InventorySummary),
    /// "These are available to you": what the sender is willing to send. A
    /// peer can only request what was offered, so requests cannot be used to
    /// probe which bundles the other side holds, and a Bloom summary (which
    /// cannot list anything) still works.
    Offer {
        ids: Vec<BundleId>,
    },
    Request {
        ids: Vec<BundleId>,
    },
    /// "I stored these": retires the sender's obligation (§53).
    Stored {
        ids: Vec<BundleId>,
    },
    Bye,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    AwaitHello,
    AwaitCapabilities,
    AwaitInventory,
    /// Requests, transfers and acknowledgements, in any interleaving, until `Bye`.
    Exchange,
    Closed,
}

/// §28: what the transport established about the peer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeerAuth {
    Authenticated,
    /// Only an ephemeral nearby-discovery id.
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sensitivity {
    /// Addressed content: only to an authenticated peer.
    Sensitive,
    /// Opaque emergency/relay traffic.
    Opaque,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EncounterPolicy {
    /// §28: "Unknown relays may still be eligible for opaque emergency/relay
    /// traffic according to application policy."
    pub allow_opaque_to_unknown: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EncounterError {
    #[error("message arrived out of order (session is in {0:?})")]
    OutOfOrder(Phase),
    #[error("unsupported encounter protocol version {0}")]
    UnsupportedVersion(u16),
    #[error("the peer's capability list is invalid")]
    BadCapabilities,
    #[error("the peer does not do DTN delivery with us")]
    NoDtn,
    #[error(transparent)]
    SummaryTooLarge(#[from] SummaryTooLarge),
    #[error("a request names more than {MAX_REQUEST_IDS} bundles")]
    RequestTooLarge,
    #[error("a request names the same bundle twice")]
    DuplicateRequest,
    #[error("an offer names more than {MAX_OFFER_IDS} bundles")]
    OfferTooLarge,
    #[error("an offer names the same bundle twice")]
    DuplicateOffer,
    #[error("asked for a bundle that was not offered")]
    NotOffered,
    #[error("the exchange has not reached the offer/request phase")]
    NotInExchange,
    #[error("acknowledged a bundle that was never sent to the peer")]
    UnexpectedStored,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SendRefused {
    #[error("the exchange has not reached the transfer phase")]
    NotReady,
    #[error("the peer did not request this bundle (or it was already sent)")]
    NotRequested,
    #[error("sensitive bundles need an authenticated peer")]
    NotAuthenticated,
    #[error("policy does not allow relay traffic to an unknown peer")]
    UnknownPeerNotAllowed,
}

/// What a remote message changed, for the caller to act on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    Greeted,
    /// The capability exchange succeeded: what this peer can carry.
    Negotiated(DtnPlan),
    /// Their summary is in; build our offer with [`EncounterSession::plan_offer`].
    InventoryReceived,
    /// They offered these; pick what is useful and call [`EncounterSession::request`].
    Offered(Vec<BundleId>),
    /// They asked for these bundles; each may now be sent once.
    Requested(Vec<BundleId>),
    /// They stored these of ours: retire the copies' obligations.
    StoredByPeer(Vec<BundleId>),
    Finished,
}

#[derive(Debug)]
pub struct EncounterSession {
    phase: Phase,
    auth: PeerAuth,
    policy: EncounterPolicy,
    local_capabilities: CapabilitySet,
    registry: CapabilityRegistry,
    remote_plan: Option<DtnPlan>,
    remote_summary: Option<InventorySummary>,
    offered_by_us: HashSet<BundleId>,
    offered_to_us: HashSet<BundleId>,
    granted: HashSet<BundleId>,
    sent: HashSet<BundleId>,
}

impl EncounterSession {
    pub fn new(
        local_capabilities: CapabilitySet,
        registry: CapabilityRegistry,
        auth: PeerAuth,
        policy: EncounterPolicy,
    ) -> Self {
        Self {
            phase: Phase::AwaitHello,
            auth,
            policy,
            local_capabilities,
            registry,
            remote_plan: None,
            remote_summary: None,
            offered_by_us: HashSet::new(),
            offered_to_us: HashSet::new(),
            granted: HashSet::new(),
            sent: HashSet::new(),
        }
    }

    pub fn phase(&self) -> Phase {
        self.phase
    }

    pub fn remote_plan(&self) -> Option<&DtnPlan> {
        self.remote_plan.as_ref()
    }

    pub fn remote_summary(&self) -> Option<&InventorySummary> {
        self.remote_summary.as_ref()
    }

    /// Feed one message from the remote. On error the session is closed: a
    /// peer that breaks the protocol gets nothing further.
    pub fn on_remote(&mut self, msg: EncounterMessage) -> Result<Event, EncounterError> {
        let result = self.step(msg);
        if result.is_err() {
            self.phase = Phase::Closed;
        }
        result
    }

    fn step(&mut self, msg: EncounterMessage) -> Result<Event, EncounterError> {
        use EncounterMessage as M;
        match (self.phase, msg) {
            (Phase::Closed, _) => Err(EncounterError::OutOfOrder(Phase::Closed)),
            (_, M::Bye) => {
                self.phase = Phase::Closed;
                Ok(Event::Finished)
            }
            (Phase::AwaitHello, M::Hello { version }) => {
                if version != PROTOCOL_VERSION {
                    return Err(EncounterError::UnsupportedVersion(version));
                }
                self.phase = Phase::AwaitCapabilities;
                Ok(Event::Greeted)
            }
            (Phase::AwaitCapabilities, M::Capabilities { descriptors }) => {
                let remote = CapabilitySet::from_descriptors(descriptors)
                    .map_err(|_| EncounterError::BadCapabilities)?;
                let agreed = negotiate(
                    &self.local_capabilities,
                    &remote,
                    &self.registry,
                    &CapabilityPolicy::new(),
                )
                .map_err(|_| EncounterError::BadCapabilities)?;
                let plan = plan_dtn(&agreed).ok_or(EncounterError::NoDtn)?;
                self.remote_plan = Some(plan);
                self.phase = Phase::AwaitInventory;
                Ok(Event::Negotiated(plan))
            }
            (Phase::AwaitInventory, M::Inventory(summary)) => {
                summary.validate()?;
                self.remote_summary = Some(summary);
                self.phase = Phase::Exchange;
                Ok(Event::InventoryReceived)
            }
            (Phase::Exchange, M::Offer { ids }) => {
                if ids.len() > MAX_OFFER_IDS {
                    return Err(EncounterError::OfferTooLarge);
                }
                let unique: HashSet<_> = ids.iter().copied().collect();
                if unique.len() != ids.len() {
                    return Err(EncounterError::DuplicateOffer);
                }
                self.offered_to_us.extend(ids.iter().copied());
                Ok(Event::Offered(ids))
            }
            (Phase::Exchange, M::Request { ids }) => {
                if ids.len() > MAX_REQUEST_IDS {
                    return Err(EncounterError::RequestTooLarge);
                }
                let unique: HashSet<_> = ids.iter().copied().collect();
                if unique.len() != ids.len() {
                    return Err(EncounterError::DuplicateRequest);
                }
                // Only what we offered can be asked for: a request for anything
                // else would tell the peer whether we hold it.
                if ids.iter().any(|i| !self.offered_by_us.contains(i)) {
                    return Err(EncounterError::NotOffered);
                }
                // Re-requesting something already sent grants nothing new.
                let fresh: Vec<BundleId> =
                    ids.into_iter().filter(|i| !self.sent.contains(i)).collect();
                self.granted.extend(fresh.iter().copied());
                Ok(Event::Requested(fresh))
            }
            (Phase::Exchange, M::Stored { ids }) => {
                if ids.iter().any(|i| !self.sent.contains(i)) {
                    return Err(EncounterError::UnexpectedStored);
                }
                Ok(Event::StoredByPeer(ids))
            }
            (phase, _) => Err(EncounterError::OutOfOrder(phase)),
        }
    }

    /// Offers `ids` to the peer (only in the exchange phase) and returns the
    /// message to send. Sending a request later grants only offered bundles.
    pub fn offer(&mut self, ids: Vec<BundleId>) -> Result<EncounterMessage, EncounterError> {
        if self.phase != Phase::Exchange {
            return Err(EncounterError::NotInExchange);
        }
        if ids.len() > MAX_OFFER_IDS {
            return Err(EncounterError::OfferTooLarge);
        }
        let unique: HashSet<_> = ids.iter().copied().collect();
        if unique.len() != ids.len() {
            return Err(EncounterError::DuplicateOffer);
        }
        self.offered_by_us.extend(ids.iter().copied());
        Ok(EncounterMessage::Offer { ids })
    }

    /// §31 selection + §37-38 scheduling for the offer: what the peer's summary
    /// says it lacks ([`select_missing`]), cut down to what this contact can
    /// carry ([`plan_encounter`]: strict classes first, short contacts shrink
    /// the eligible size), at most [`MAX_OFFER_IDS`]. The input order is the
    /// caller's priority order within a class.
    pub fn plan_offer(
        &mut self,
        candidates: &[OfferItem],
        now_millis: u64,
        capacity: &EncounterCapacity,
        policy: &SchedulerPolicy,
    ) -> Result<EncounterMessage, EncounterError> {
        if self.phase != Phase::Exchange {
            return Err(EncounterError::NotInExchange);
        }
        let Some(summary) = self.remote_summary.as_ref() else {
            return Err(EncounterError::NotInExchange);
        };
        let plain: Vec<OfferCandidate> = candidates.iter().map(|c| c.candidate.clone()).collect();
        let class_of: std::collections::HashMap<BundleId, TrafficClass> = candidates
            .iter()
            .map(|c| (c.candidate.id, c.class))
            .collect();
        let items: Vec<SchedulableItem> = select_missing(&plain, summary, now_millis)
            .into_iter()
            .map(|c| SchedulableItem {
                id: c.id,
                class: class_of[&c.id],
                size_bytes: u64::from(c.size_bytes),
            })
            .collect();
        let mut ids = plan_encounter(&items, capacity, policy);
        ids.truncate(MAX_OFFER_IDS);
        self.offer(ids)
    }

    /// Asks for some of what the peer offered; returns the message to send.
    /// Anything not offered is refused here, before it can reach the wire.
    pub fn request(&mut self, wanted: Vec<BundleId>) -> Result<EncounterMessage, EncounterError> {
        if self.phase != Phase::Exchange {
            return Err(EncounterError::NotInExchange);
        }
        if wanted.len() > MAX_REQUEST_IDS {
            return Err(EncounterError::RequestTooLarge);
        }
        let unique: HashSet<_> = wanted.iter().copied().collect();
        if unique.len() != wanted.len() {
            return Err(EncounterError::DuplicateRequest);
        }
        if wanted.iter().any(|i| !self.offered_to_us.contains(i)) {
            return Err(EncounterError::NotOffered);
        }
        Ok(EncounterMessage::Request { ids: wanted })
    }

    /// Ask before every bundle send. Success consumes the grant: a bundle goes
    /// out once per request, never in a dump.
    pub fn authorize_send(&mut self, id: &BundleId, kind: Sensitivity) -> Result<(), SendRefused> {
        if self.phase != Phase::Exchange {
            return Err(SendRefused::NotReady);
        }
        if !self.granted.contains(id) {
            return Err(SendRefused::NotRequested);
        }
        match (kind, self.auth) {
            (Sensitivity::Sensitive, PeerAuth::Unknown) => {
                return Err(SendRefused::NotAuthenticated)
            }
            (Sensitivity::Opaque, PeerAuth::Unknown) if !self.policy.allow_opaque_to_unknown => {
                return Err(SendRefused::UnknownPeerNotAllowed)
            }
            _ => {}
        }
        self.granted.remove(id);
        self.sent.insert(*id);
        Ok(())
    }

    /// Bundles requested but not yet sent (e.g. the contact is ending: they stay stored).
    pub fn outstanding_requests(&self) -> usize {
        self.granted.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use siar_capability::descriptor::{CapabilityParameters as P, CapabilityRequirement as R};
    use siar_capability::dtn_extension as dtn;
    use siar_capability::id::{CapabilityId, CapabilityNamespace as N};
    use siar_capability::version::CapabilityVersion;

    fn d(code: u32, req: R, p: P) -> CapabilityDescriptor {
        CapabilityDescriptor::new(
            CapabilityId::new(N::Dtn, code),
            CapabilityVersion::new(1, 0),
            req,
            p,
        )
    }

    fn caps(blob: bool) -> Vec<CapabilityDescriptor> {
        let mut v = vec![
            d(dtn::DIRECT_ONLY, R::Optional, P::None),
            d(dtn::MAX_BUNDLE_SIZE, R::Optional, P::U32(1 << 20)),
        ];
        if blob {
            v.push(d(dtn::BLOB_CHUNK, R::Optional, P::None));
        }
        v
    }

    fn session(auth: PeerAuth, allow_opaque: bool) -> EncounterSession {
        EncounterSession::new(
            CapabilitySet::from_descriptors(caps(true)).unwrap(),
            CapabilityRegistry::new(),
            auth,
            EncounterPolicy {
                allow_opaque_to_unknown: allow_opaque,
            },
        )
    }

    fn to_exchange(s: &mut EncounterSession) {
        s.on_remote(EncounterMessage::Hello {
            version: PROTOCOL_VERSION,
        })
        .unwrap();
        s.on_remote(EncounterMessage::Capabilities {
            descriptors: caps(false),
        })
        .unwrap();
        s.on_remote(EncounterMessage::Inventory(InventorySummary::RecentIds(
            vec![],
        )))
        .unwrap();
        assert_eq!(s.phase(), Phase::Exchange);
    }

    #[test]
    fn the_happy_path_follows_the_spec_order_and_negotiates_only_common_capabilities() {
        let mut s = session(PeerAuth::Authenticated, false);
        assert_eq!(
            s.on_remote(EncounterMessage::Hello { version: 1 }),
            Ok(Event::Greeted)
        );
        let ev = s
            .on_remote(EncounterMessage::Capabilities {
                descriptors: caps(false),
            })
            .unwrap();
        let Event::Negotiated(plan) = ev else {
            panic!("{ev:?}")
        };
        assert!(
            !plan.blob_chunks,
            "we offer blob chunks, the peer does not: not common"
        );
        assert!(matches!(
            s.on_remote(EncounterMessage::Inventory(InventorySummary::RecentIds(
                vec![]
            ))),
            Ok(Event::InventoryReceived)
        ));
        let id = BundleId::new();
        s.offer(vec![id]).unwrap();
        assert_eq!(
            s.on_remote(EncounterMessage::Request { ids: vec![id] }),
            Ok(Event::Requested(vec![id]))
        );
        assert_eq!(s.authorize_send(&id, Sensitivity::Sensitive), Ok(()));
        assert_eq!(
            s.on_remote(EncounterMessage::Stored { ids: vec![id] }),
            Ok(Event::StoredByPeer(vec![id]))
        );
        assert_eq!(s.on_remote(EncounterMessage::Bye), Ok(Event::Finished));
        assert_eq!(s.phase(), Phase::Closed);
    }

    #[test]
    fn skipping_a_step_is_a_protocol_error_that_closes_the_session() {
        let mut s = session(PeerAuth::Authenticated, false);
        assert_eq!(
            s.on_remote(EncounterMessage::Inventory(InventorySummary::RecentIds(
                vec![]
            ))),
            Err(EncounterError::OutOfOrder(Phase::AwaitHello))
        );
        assert_eq!(s.phase(), Phase::Closed);
        assert!(
            s.on_remote(EncounterMessage::Hello { version: 1 }).is_err(),
            "nothing further is accepted"
        );

        let mut s = session(PeerAuth::Authenticated, false);
        s.on_remote(EncounterMessage::Hello { version: 1 }).unwrap();
        assert!(
            s.on_remote(EncounterMessage::Hello { version: 1 }).is_err(),
            "no second hello"
        );
    }

    #[test]
    fn version_and_capability_problems_are_refused_before_anything_is_used() {
        let mut s = session(PeerAuth::Authenticated, false);
        assert_eq!(
            s.on_remote(EncounterMessage::Hello { version: 9 }),
            Err(EncounterError::UnsupportedVersion(9))
        );

        // duplicate descriptors in the wire list
        let mut s = session(PeerAuth::Authenticated, false);
        s.on_remote(EncounterMessage::Hello { version: 1 }).unwrap();
        let mut dup = caps(false);
        dup.push(dup[0].clone());
        assert_eq!(
            s.on_remote(EncounterMessage::Capabilities { descriptors: dup }),
            Err(EncounterError::BadCapabilities)
        );

        // a peer with no direct DTN delivery has nothing to exchange with us
        let mut s = session(PeerAuth::Authenticated, false);
        s.on_remote(EncounterMessage::Hello { version: 1 }).unwrap();
        assert_eq!(
            s.on_remote(EncounterMessage::Capabilities {
                descriptors: vec![]
            }),
            Err(EncounterError::NoDtn)
        );
    }

    #[test]
    fn oversized_summaries_and_requests_are_rejected() {
        let mut s = session(PeerAuth::Authenticated, false);
        s.on_remote(EncounterMessage::Hello { version: 1 }).unwrap();
        s.on_remote(EncounterMessage::Capabilities {
            descriptors: caps(false),
        })
        .unwrap();
        let too_many = (0..=crate::inventory::MAX_RECENT_IDS)
            .map(|_| BundleId::new())
            .collect();
        assert!(matches!(
            s.on_remote(EncounterMessage::Inventory(InventorySummary::RecentIds(
                too_many
            ))),
            Err(EncounterError::SummaryTooLarge(_))
        ));

        let mut s = session(PeerAuth::Authenticated, false);
        to_exchange(&mut s);
        let ids: Vec<_> = (0..=MAX_REQUEST_IDS).map(|_| BundleId::new()).collect();
        assert_eq!(
            s.on_remote(EncounterMessage::Request { ids }),
            Err(EncounterError::RequestTooLarge)
        );

        let mut s = session(PeerAuth::Authenticated, false);
        to_exchange(&mut s);
        let id = BundleId::new();
        assert_eq!(
            s.on_remote(EncounterMessage::Request { ids: vec![id, id] }),
            Err(EncounterError::DuplicateRequest)
        );
    }

    #[test]
    fn only_requested_bundles_may_be_sent_and_only_once_no_dumping() {
        let mut s = session(PeerAuth::Authenticated, false);
        to_exchange(&mut s);
        let (wanted, unwanted) = (BundleId::new(), BundleId::new());
        assert_eq!(
            s.authorize_send(&wanted, Sensitivity::Sensitive),
            Err(SendRefused::NotRequested)
        );
        s.offer(vec![wanted]).unwrap();
        s.on_remote(EncounterMessage::Request { ids: vec![wanted] })
            .unwrap();
        assert_eq!(
            s.authorize_send(&unwanted, Sensitivity::Opaque),
            Err(SendRefused::NotRequested)
        );
        assert_eq!(s.outstanding_requests(), 1);
        assert_eq!(s.authorize_send(&wanted, Sensitivity::Sensitive), Ok(()));
        assert_eq!(
            s.authorize_send(&wanted, Sensitivity::Sensitive),
            Err(SendRefused::NotRequested)
        );
        // Asking again for something already sent grants nothing.
        assert_eq!(
            s.on_remote(EncounterMessage::Request { ids: vec![wanted] }),
            Ok(Event::Requested(vec![]))
        );
        assert_eq!(s.outstanding_requests(), 0);
    }

    #[test]
    fn nothing_is_sent_before_the_exchange_phase() {
        let mut s = session(PeerAuth::Authenticated, false);
        s.on_remote(EncounterMessage::Hello { version: 1 }).unwrap();
        assert_eq!(
            s.authorize_send(&BundleId::new(), Sensitivity::Opaque),
            Err(SendRefused::NotReady)
        );
    }

    #[test]
    fn identity_gates_sensitive_bundles_and_policy_gates_opaque_relay_traffic() {
        let id = BundleId::new();
        for (allow, sensitive, opaque) in [
            (
                false,
                Err(SendRefused::NotAuthenticated),
                Err(SendRefused::UnknownPeerNotAllowed),
            ),
            (true, Err(SendRefused::NotAuthenticated), Ok(())),
        ] {
            let mut s = session(PeerAuth::Unknown, allow);
            to_exchange(&mut s);
            s.offer(vec![id]).unwrap();
            s.on_remote(EncounterMessage::Request { ids: vec![id] })
                .unwrap();
            assert_eq!(s.authorize_send(&id, Sensitivity::Sensitive), sensitive);
            assert_eq!(s.authorize_send(&id, Sensitivity::Opaque), opaque);
        }
        // A refused send does not consume the grant: the request stays outstanding.
        let mut s = session(PeerAuth::Unknown, false);
        to_exchange(&mut s);
        s.offer(vec![id]).unwrap();
        s.on_remote(EncounterMessage::Request { ids: vec![id] })
            .unwrap();
        let _ = s.authorize_send(&id, Sensitivity::Sensitive);
        assert_eq!(s.outstanding_requests(), 1);
    }

    #[test]
    fn an_acknowledgement_for_something_we_never_sent_is_a_protocol_error() {
        let mut s = session(PeerAuth::Authenticated, false);
        to_exchange(&mut s);
        let id = BundleId::new();
        s.offer(vec![id]).unwrap();
        s.on_remote(EncounterMessage::Request { ids: vec![id] })
            .unwrap();
        // Requested but not yet sent: acknowledging it is already wrong.
        assert_eq!(
            s.on_remote(EncounterMessage::Stored { ids: vec![id] }),
            Err(EncounterError::UnexpectedStored)
        );
    }

    #[test]
    fn messages_round_trip_through_postcard() {
        let m = EncounterMessage::Request {
            ids: vec![BundleId::new(), BundleId::new()],
        };
        let bytes = postcard::to_allocvec(&m).unwrap();
        assert_eq!(postcard::from_bytes::<EncounterMessage>(&bytes).unwrap(), m);
        assert!(postcard::from_bytes::<EncounterMessage>(&[0xff, 0xff, 0xff]).is_err());
    }

    #[test]
    fn a_request_for_something_never_offered_is_refused_so_it_cannot_probe_the_store() {
        let mut s = session(PeerAuth::Authenticated, false);
        to_exchange(&mut s);
        let offered = BundleId::new();
        s.offer(vec![offered]).unwrap();
        // Asking for a bundle we did not offer: the same answer whether or not we hold it.
        assert_eq!(
            s.on_remote(EncounterMessage::Request {
                ids: vec![BundleId::new()]
            }),
            Err(EncounterError::NotOffered)
        );
        assert_eq!(s.phase(), Phase::Closed);
    }

    #[test]
    fn we_can_only_request_what_the_peer_offered_and_offers_are_bounded() {
        let mut s = session(PeerAuth::Authenticated, false);
        to_exchange(&mut s);
        let (a, b) = (BundleId::new(), BundleId::new());
        assert_eq!(
            s.on_remote(EncounterMessage::Offer { ids: vec![a] }),
            Ok(Event::Offered(vec![a]))
        );
        assert_eq!(s.request(vec![b]), Err(EncounterError::NotOffered));
        assert_eq!(
            s.request(vec![a]),
            Ok(EncounterMessage::Request { ids: vec![a] })
        );
        assert_eq!(s.request(vec![a, a]), Err(EncounterError::DuplicateRequest));

        let mut s = session(PeerAuth::Authenticated, false);
        to_exchange(&mut s);
        let many: Vec<_> = (0..=MAX_OFFER_IDS).map(|_| BundleId::new()).collect();
        assert_eq!(
            s.on_remote(EncounterMessage::Offer { ids: many }),
            Err(EncounterError::OfferTooLarge)
        );

        let mut s = session(PeerAuth::Authenticated, false);
        assert_eq!(
            s.offer(vec![]),
            Err(EncounterError::NotInExchange),
            "no offers before the exchange"
        );
    }

    fn item(priority: crate::types::DtnPriority, size: u32, class: TrafficClass) -> OfferItem {
        OfferItem {
            candidate: OfferCandidate {
                id: BundleId::new(),
                priority,
                expires_at_millis: 1_000_000,
                replication_budget: 4,
                size_bytes: size,
            },
            class,
        }
    }

    #[test]
    fn the_offer_is_what_the_peer_lacks_shaped_by_the_contact_small_critical_first() {
        use crate::scheduler::BandwidthClass;
        use crate::types::DtnPriority;
        use std::time::Duration;

        let sos = item(DtnPriority::Sos, 300, TrafficClass::Critical);
        let text = item(DtnPriority::Normal, 900, TrafficClass::Text);
        let giant = item(DtnPriority::Normal, 3 << 20, TrafficClass::BulkChunk);
        let already_there = item(DtnPriority::Normal, 500, TrafficClass::Text);

        let mut s = session(PeerAuth::Authenticated, false);
        s.on_remote(EncounterMessage::Hello { version: 1 }).unwrap();
        s.on_remote(EncounterMessage::Capabilities {
            descriptors: caps(false),
        })
        .unwrap();
        s.on_remote(EncounterMessage::Inventory(InventorySummary::RecentIds(
            vec![already_there.candidate.id],
        )))
        .unwrap();

        let all = [
            giant.clone(),
            text.clone(),
            already_there.clone(),
            sos.clone(),
        ];
        // A seconds-long contact on a slow link: only small things, critical before text,
        // nothing the peer already has, and the giant file never starts.
        let brief = EncounterCapacity {
            max_bytes: 10 << 20,
            estimated_duration: Some(Duration::from_secs(5)),
            bandwidth_class: BandwidthClass::Low,
        };
        let msg = s
            .plan_offer(&all, 0, &brief, &SchedulerPolicy::default())
            .unwrap();
        assert_eq!(
            msg,
            EncounterMessage::Offer {
                ids: vec![sos.candidate.id, text.candidate.id]
            }
        );
        // The offer is registered: the peer may now request those, and only those.
        assert!(s
            .on_remote(EncounterMessage::Request {
                ids: vec![sos.candidate.id]
            })
            .is_ok());
        assert_eq!(
            s.on_remote(EncounterMessage::Request {
                ids: vec![giant.candidate.id]
            }),
            Err(EncounterError::NotOffered)
        );
    }
}
