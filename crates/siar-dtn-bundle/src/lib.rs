#![forbid(unsafe_code)]

//! siar-dtn-bundle: a first slice of "Part 06 — DTN Store-Carry-Forward
//! Architecture" (the sixth of the architecture documents supplied so
//! far). This workspace used to also have a differently-modeled,
//! "next.md"-era DTN crate, `siar-dtn` (`MeshBundle`, sync
//! `BundleStore`) — retired into this crate; see `MIGRATION.md`'s
//! routing/DTN reconciliation section for the disposition (this
//! crate's own [`dedup`] module is the one real gap that was ported
//! over; everything else was superseded by this crate's richer,
//! async, privacy-improved model).
//!
//! ## Scope: §189 "Implementation Phases" 1, plus real slices of 2-4
//!
//! - [`types`] — §5-6, §10-12, §17, §36: `BundleId`, `RouteToken`
//!   (§11's opaque, non-correlatable destination/source identifiers —
//!   a real privacy improvement over `siar-dtn::MeshBundle`'s plain
//!   `DeviceId` destination field), `DtnDestination`, `StorageClass`,
//!   `DtnPriority` with §22's own worked replication-budget numbers.
//! - [`payload`] — §7 `PayloadReference`, genuinely integrated with
//!   this same session's Part 04/05 crates (`siar_event_log::EventId`,
//!   `siar_blob_manifest::BlobId`) rather than parallel placeholder
//!   types, plus real inline-payload size validation.
//! - [`bundle`] — §6 `DtnBundle`, §8 `BundleIntegrity`, §13's
//!   immutability principle (enforced by only exposing hop-local
//!   mutation via `forwarded`/`consume_replication`, mirroring
//!   `siar-dtn::MeshBundle`'s own existing shape for the same two
//!   operations), §20-22 expiry/hop-limit/replication-budget mechanics.
//! - [`state`] — §18 `BundleState` as a real state machine (illegal
//!   transitions rejected, not just an enum), §19's forwarded-vs-
//!   delivered distinction made a real, hard-to-misuse check
//!   (`is_delivered`).
//! - [`store`] — §15-16 `BundleStore` trait (`async-trait`, matching
//!   `siar_event_log::EventStore`'s own reasoning) plus
//!   [`store::InMemoryBundleStore`], a real tested implementation. Adds
//!   `mark_eligible`, a method the spec's own §16 snippet doesn't show
//!   (elided with `...`) but which turned out to be load-bearing —
//!   without it, `Eligible` is unreachable and `list_candidates` can
//!   never return anything, a gap this crate's own test suite
//!   surfaced while exercising the trait for real, not a guess.
//! - [`dedup`] — bounded seen-bundle deduplication (next.md §31's
//!   original "mesh forwarding creates storms" reasoning, ported from
//!   the retired `siar-dtn::dedup::SeenBundles` per `MIGRATION.md`
//!   step 1 — this crate had no equivalent of its own before this
//!   pass).
//! - [`spray`] — §23 Spray-and-Wait, a real (binary-spray) allocation
//!   function — the spec names the strategy but not a concrete
//!   algorithm, so this is this crate's own reasonable choice, flagged
//!   as such.
//! - [`forwarding`] — §23/§25/§26, the piece that was previously
//!   listed below under "not attempted": `ForwardingClass` was a value
//!   a bundle carried; nothing read it. [`forwarding::decide_forwarding`]
//!   does now — §25 direct delivery checked first and always winning
//!   regardless of `forwarding_class` (even preempting `SprayAndWait`),
//!   §26 gateway preference with a documented, spec-silent fallback
//!   choice when no gateway is present, and §23 spray allocation
//!   actually calling [`spray::spray_allocation`] instead of that
//!   function sitting unused. Deliberately no `Epidemic` variant — §24
//!   rejects epidemic routing as the default outright; see
//!   [`forwarding::ForwardingDecision`]'s own doc comment for why that
//!   restriction isn't silently loosened here.
//!
//! Every module is covered by tests exercising real values — actual
//! expiry/hop/replication arithmetic, actual state-machine rejection of
//! illegal transitions, actual store behavior including the
//! eligible-but-expired edge case.
//!
//! ## What's explicitly NOT here
//!
//! - **No encounter protocol.** §189 Phase 3 (HELLO, inventory,
//!   request, transfer, relay ACK) and §27-31 (encounter identity,
//!   inventory summary, Bloom filters, reconciliation) — no peer
//!   connection abstraction exists yet for this to talk through (same
//!   gap `siar-dtn`'s own `lib.rs` doc comment already names for its
//!   own forwarding/custody modules).
//! - **No routing integration for gateway/route *selection*.** §189
//!   Phase 5 — [`routing_bridge::select_dtn_bundle_policy`] now bridges
//!   `siar-routing-policy`'s `DeliveryRequirements` into a concrete
//!   [`types::DtnPriority`]/[`types::ForwardingClass`] pair for
//!   constructing a bundle (the "select DTN bundle policy" step §23
//!   names), but nothing here calls `siar-routing-policy` for an actual
//!   *route plan* or gateway *path* — that still needs the encounter
//!   transport this crate doesn't have (see the point above).
//! - **No file/blob chunk carriage beyond the type-level reference**
//!   in [`payload::PayloadReference::Chunk`] — §189 Phase 6's actual
//!   thumbnail-first/chunk-carriage logic (§40-45) isn't implemented.
//! - **No emergency priority enforcement.** §189 Phase 7 — critical
//!   reserve, priority authorization, broadcast — `DtnPriority::Sos`
//!   exists as a value; nothing enforces a reserved capacity for it.
//! - **No wire/local bundle split.** §14 asks for a `WireBundle`
//!   distinct from a `LocalBundleRecord` (storage path, retry count,
//!   peer history, custody state kept off the wire); [`bundle::DtnBundle`]
//!   currently plays both roles in one struct — a real gap, caught and
//!   corrected in this crate's own doc comments rather than left
//!   implied as done.
//! - **No real durability** — [`store::InMemoryBundleStore`] is a
//!   `HashMap`, same honestly-scoped limitation as every other
//!   in-memory store this session's crates use.
//! - **§32-35 peer utility/destination likelihood/encounter history
//!   (deferred in the spec's own §188 "Initial Production Scope" list:
//!   "social routing, predictive routing"), and everything from
//!   roughly §46 onward except where named below** — still a large
//!   remaining slice of a 192-section document.
//!
//! ## Round 3: §14, §69, §91/§93-94
//!
//! - [`store::StoredBundle`] — §14 "Bundle Envelope vs Local Record",
//!   finally closed: [`store::WireBundle`] names the wire half
//!   ([`bundle::DtnBundle`] itself), and `StoredBundle` gained the
//!   three local-only fields the spec names (`storage_path`,
//!   `retry_count`, `peer_history`) alongside the pre-existing `state`
//!   (already local-only) — see that type's own doc comment for which
//!   field satisfies which of the spec's four named items.
//! - [`state::BundleState::is_cancellable`], [`cancel::BundleCancel`]
//!   — §69 "Cancel Bundle". Closing this section surfaced a real gap
//!   the same way `mark_eligible` did in an earlier round: `Forwarded`
//!   bundles couldn't legally be cancelled at all, contradicting the
//!   spec's own "still-undelivered" wording (§19 already establishes
//!   `Forwarded` as undelivered) — fixed in
//!   [`state::BundleState::transition`], not worked around.
//! - [`priority_authorization`] — §91 "Authority Alerts" ([`priority_authorization::AuthorityAlert`]),
//!   §93 "Priority Authorization"/§94 "Priority Downgrade"
//!   ([`priority_authorization::authorize_priority`], structurally
//!   unable to grant [`types::DtnPriority::Sos`] to an unauthorized
//!   claim). §92 "Spam Resistance" is named but deliberately given no
//!   type of its own here — see that module's own doc comment for why
//!   its six mechanisms belong to other crates (mostly Part 08,
//!   `siar-resource-limits`) or are already covered by §93's own work.
//!
//! ## Round 4: §54-61
//!
//! - [`eviction`] — §54 "Eviction": [`eviction::EvictionTier`], a
//!   real `Ord`-ranked seven-tier enum (declaration order IS eviction
//!   order) plus [`eviction::eviction_tier`] mapping a bundle's state
//!   and priority onto it — "never use FIFO blindly" enforced by there
//!   being no insertion-order field anywhere in the type.
//! - [`admission`] — §55 "Storage Quotas"
//!   ([`admission::StorageQuotas`]), §56 "Critical Reserve"
//!   ([`admission::is_reserved_class`], reusing
//!   [`types::StorageClass`]'s existing two reserved variants rather
//!   than adding a third), §57 "Per-Peer Quota"
//!   ([`admission::PeerQuotaTier`]/[`admission::PeerQuotaPolicy`],
//!   deliberately NOT reusing
//!   [`priority_authorization::PriorityClaim`]'s authorization bool —
//!   "authorization and quota are separate," per the section's own
//!   words), §58 "Admission Control"
//!   ([`admission::admit_bundle`], the seven-check gate in the
//!   spec's own listed order, structurally unable to admit on an
//!   all-false input).
//! - [`validation`] — §59 "Bundle Validation"
//!   ([`validation::validate_bundle`], covering every item this
//!   crate has a real field for — the two it doesn't, `version` and
//!   `header size`, are named honestly rather than faked with an
//!   always-passing check), §60 "Oversized Bundle" (checked against
//!   the bundle's own real `postcard`-serialized byte length, never a
//!   size field inside it), §61 "Malformed Metadata" (resolved by
//!   construction — see that module's own doc comment for why it
//!   needed no code). [`bundle::BundleIntegrity::verify_payload_hash`]
//!   is this round's other real addition — the "signature/integrity"
//!   half §59 asks for that this crate can actually check without
//!   `siar-crypto` (a relay never needs to decrypt a payload to
//!   confirm it's the bytes the origin hashed).
//!
//! ## Round 5: §29-31, §37-39, §71-72, §80-81, §107-108, §142-144, §154-156
//!
//! - [`bloom`], [`inventory`] — §29-31 summaries and reconciliation
//!   selection. Peer-supplied filters are validated on decode (an empty
//!   bit array would otherwise be a remote `% 0` panic).
//! - [`forward_history`] — §142-144; also bounds
//!   [`store::StoredBundle::peer_history`] (§143), which previously grew
//!   without limit.
//! - [`tombstone`] — §154-156, exact IDs only (never Bloom, §30).
//! - [`scheduler`] — §37-39/§80-81 strict-then-DRR encounter plan.
//! - [`ack`] — §107-108, exact ACK sets (no false-positive delivery).
//! - [`lifetime`] — §71-72 monotonic-age expiry with a capped lifetime.
//!
//! Defect fixes in this round: `decide_forwarding` truncated the peer
//! count with `as u8` (256 peers wrapped to 0 and silently held every
//! bundle); `retry_count` could overflow; payload-hash comparison is now
//! constant-time.
//!
//! `events.rs` is a separate matter — not this crate's own §1-192
//! numbering above, but `04-offline-event-log-architecture.md`'s §36
//! "DTN Events"/§79 "DTN Integration" (that spec's own Phase 3, the
//! fourth domain event catalog after identity/messaging/files — see
//! that module's own doc comment for the full picture, including why
//! it has no `siar_domain` dependency despite `EventOrigin` needing
//! one).

//!
//! ## Round N+4 — §176-178
//!
//! - [`power_gate`] — §176: Part 25's `DtnPowerAdvice` turned into per-bundle
//!   answers. Critical traffic is never power-gated (not even with relaying
//!   `Off`); `Light` (saver) keeps critical, acks, text and small emergency
//!   media and *delays* voice, thumbnails and bulk (delay, not drop), and
//!   shrinks the encounter budget; `Normal`/`Heavy` relay everything. Tested
//!   against the real `PowerAdvisor`: low battery scans less *and* relays less.
//! - §177 lives in `siar-dtn-bundle-service`: a durable lifecycle event that
//!   cannot be logged is now an error (`NotDurable`) with the in-memory state
//!   rolled back, so a relay is never ACKed for a bundle that is not stored;
//!   `recover_from_log` rebuilds bundle states after a crash. Helpers here:
//!   `DtnEvent::resulting_state`, `events::is_dtn_event_type`.
//! - [`fuzz_entry`] — §178: one entry point for the cargo-fuzz target
//!   (`fuzz/dtn_wire`) and the in-tree tests, over the bundle header,
//!   inventory/ack summaries, cancel, broadcast descriptor and encounter
//!   messages, plus a session driver that asserts a peer is only ever granted
//!   what was offered (mutation-checked).
//!
//! ## Round N+3 — storage wiring, §170-175, 179-181
//!
//! - [`storage_gate`] — §55-58 wired to Part 08's global reservations (§49):
//!   space is reserved when a bundle's size is known, committed when it is
//!   stored, cancelled/expired when the transfer dies. DTN's own limits (bytes,
//!   count, per-peer by tier, bulk stops short of the critical reserve) come
//!   first, then the global reservation with the critical-reserve entitlement
//!   passed explicitly (`StorageReservations::reserve_as`): a bulk relay
//!   payload must not draw on the global critical reserve just because its
//!   owner is `Dtn`. `plan_eviction` is §175: cheapest tier first, an SOS never.
//! - `tests/simulation.rs` — §180 a deterministic network simulator (seeded
//!   RNG, virtual clock, snapshot-based encounters) over the crate's real
//!   forwarding/tombstone/bundle rules: §170 multi-hop with ACK return, §171
//!   partition and merge, §172 mobility, §174 expiry, §179 invariants (copies
//!   never exceed the origin budget, every forward spends exactly one hop,
//!   same id once per node, no infinite loop, delivery leaves a tombstone) over
//!   200 seeds, and §181 a strategy comparison. The invariants were
//!   mutation-checked: breaking the spray budget or the hop decrement fails them.
//!
//! ## Round N+2 — §27-28, 32-33
//!
//! - [`encounter`] — §27-28: a sans-IO session for one encounter
//!   (HELLO → capability exchange → inventory → request → transfer → stored).
//!   Out-of-order or malformed messages close the session; every peer-supplied
//!   size is bounded before use; a bundle may be sent only if it was
//!   *requested* and only once (the enforced form of "do not immediately dump
//!   all bundles"); sensitive bundles need an authenticated peer, opaque relay
//!   traffic reaches an unknown peer only if policy allows. §29-31's summary
//!   and selection already lived in [`inventory`]; the session adds an explicit
//!   `Offer` step (built by `plan_offer` from `select_missing` + the scheduler):
//!   a peer may only *request what was offered*, so requests cannot probe which
//!   bundles we hold, and a Bloom summary — which cannot list anything — still works.
//! - [`peer_utility`] — §32-33: the deterministic integer score
//!   (destination likelihood, gateway, usefulness from [`encounter_history`],
//!   storage, connectivity, energy, minus congestion) and a stable ranking
//!   whose output order decides who gets a limited spray budget.
//!
//! ## Round N+1 — §34-35, 74, 82, 123
//!
//! - [`capability_gate`] — §123 "routing chooses only common capabilities" and
//!   §74 "a gateway is a hint": each encountered peer arrives with its
//!   negotiated `dtn/1` plan (`siar_capability::fallback::DtnPlan`); peers that
//!   cannot take *this* bundle (blob chunks without blob relay, over the peer's
//!   negotiated size, a gateway claim without negotiated hand-off) are removed
//!   before the unchanged [`forwarding::decide_forwarding`] runs. "Nobody
//!   capable right now" is reported with its reasons, never as a silent hold.
//! - [`encounter_history`] — §34-35 bounded, coarse, local, retention-limited
//!   history (not serializable, redacted `Debug`) and §82's deliberately
//!   pessimistic contact-duration estimate feeding [`scheduler::EncounterCapacity`].
//!
pub mod ack;
pub mod admission;
pub mod bloom;
pub mod bundle;
pub mod cancel;
pub mod capability_gate;
pub mod dedup;
pub mod encounter;
pub mod encounter_history;
pub mod events;
pub mod eviction;
pub mod forward_history;
pub mod forwarding;
pub mod fuzz_entry;
pub mod inventory;
pub mod lifetime;
pub mod payload;
pub mod peer_utility;
pub mod power_gate;
pub mod priority_authorization;
pub mod routing_bridge;
pub mod scheduler;
pub mod spray;
pub mod state;
pub mod storage_gate;
pub mod store;
pub mod tombstone;
pub mod types;
pub mod validation;

pub use ack::{AckSummary, Nack, NackReason, RetryAdvice, MAX_ACKS_PER_SUMMARY};
pub use admission::{
    admit_bundle, is_reserved_class, AdmissionChecks, AdmissionDenialReason, PeerQuotaPolicy,
    PeerQuotaTier, StorageQuotas,
};
pub use bloom::{BloomError, BundleBloom};
pub use bundle::{BundleIntegrity, DtnBundle};
pub use cancel::BundleCancel;
pub use dedup::SeenBundles;
pub use events::{
    bundle_stream_id, decode_dtn_event, DtnEvent, DtnEventDecodeError,
    CURRENT_DTN_EVENT_SCHEMA_VERSION, EVENT_TYPE_BUNDLE_ACKNOWLEDGED, EVENT_TYPE_BUNDLE_CANCELLED,
    EVENT_TYPE_BUNDLE_COMPLETED, EVENT_TYPE_BUNDLE_CREATED, EVENT_TYPE_BUNDLE_DESTINATION_REACHED,
    EVENT_TYPE_BUNDLE_EVICTED, EVENT_TYPE_BUNDLE_EXPIRED, EVENT_TYPE_BUNDLE_FORWARDED,
    EVENT_TYPE_BUNDLE_STORED,
};
pub use eviction::{eviction_tier, EvictionTier};
pub use forward_history::{
    decide_forwarding_with_history, ForwardDirection, ForwardHistory, ForwardRecord, ForwardResult,
};
pub use forwarding::{decide_forwarding, EncounteredPeer, ForwardingDecision};
pub use inventory::{select_missing, InventorySummary, OfferCandidate, MAX_RECENT_IDS};
pub use lifetime::{LifetimeRecord, MAX_BUNDLE_LIFETIME_MILLIS};
pub use payload::{InlinePayloadTooLarge, PayloadReference, MAX_INLINE_PAYLOAD_BYTES};
pub use priority_authorization::{
    authorize_priority, AuthorityAlert, PriorityClaim, PriorityDecision, UnauthorizedPriorityPolicy,
};
pub use routing_bridge::{select_dtn_bundle_policy, DtnBundlePolicy, DEFAULT_BUNDLE_TTL_MILLIS};
pub use scheduler::{
    plan_encounter, BandwidthClass, EncounterCapacity, SchedulableItem, SchedulerPolicy, SizeClass,
    TrafficClass,
};
pub use spray::spray_allocation;
pub use state::{decide, BundleEvent, BundleState, InvalidBundleTransition};
pub use store::{
    BundleStore, DtnStoreError, ForwardQuery, InMemoryBundleStore, StoredBundle, WireBundle,
};
pub use tombstone::{ReintroductionVerdict, TombstoneReason, TombstoneTable};
pub use types::{
    BroadcastScope, BundleId, DtnDestination, DtnPriority, DtnSource, ForwardingClass,
    PayloadTypeId, RouteToken, StorageClass,
};
pub use validation::{validate_bundle, BundleValidationError, BundleValidationLimits};
