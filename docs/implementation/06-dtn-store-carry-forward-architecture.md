# Part 06 — DTN / Store-Carry-Forward Architecture

Source spec: `sys-arch/06-dtn-store-carry-forward-architecture.md` — 192 numbered sections (verified via `grep -c '^# [0-9]*\.'`).

## Implementation status

**~105/192 (55%) sections.** Substantial progress across 9 rounds; 178 tests pass (172 unit + 6 simulation). Clippy `-D warnings` and fmt clean. Round 9 added +3 sections (§176, §177, §178) completing power-aware relaying, durability/recovery in `siar-dtn-bundle-service`, and the DTN wire fuzz harness.

## Implementing crate(s)

- `siar-dtn-bundle` — sole implementing crate. Baseline coverage (§5-6, §10-13, §17, §36 types; §7 payload; §6/§8/§13/§20-22 bundle; §15-16 store; §18-19 state; dedup ported from the retired `siar-dtn`; §23/§25/§26 forwarding) pre-dates this reorganization — see this crate's own `lib.rs` doc comment for the fullest live account of what's covered.
- Cross-references: `siar-dtn-bundle-service`, `siar-emergency`, `siar-event-registry`, `siar-testkit` all depend on this crate.

## Round-by-round history

1. **Baseline (pre-2026-09-27)**: see "Implementing crate(s)" above and this crate's own `lib.rs` doc comment for the full account — this reorganization pass didn't re-derive it from scratch.
2. **DTN Events, 2026-09-22 (see `docs/04` round 10)**: `events.rs` — `EventTypeId` 300-308, 9 events, tracking `BundleState`. This is `04-offline-event-log-architecture.md`'s own §36, not one of this spec's 192 sections.

### Round 3 (2026-09-27) — §14, §69, §91/§93-94

The next cluster after the pre-existing baseline, picked for the same reason spec 05's rounds have been: pure types and decisions, no new transport/encounter infrastructure needed.

- **§14 Bundle Envelope vs Local Record — a real, previously-named gap, now closed**: `store::WireBundle` is a type alias for `bundle::DtnBundle` (which already was the correct wire shape — nothing needed to move off it). `store::StoredBundle` gained the three local-only fields the section names: `storage_path: Option<String>`, `retry_count: u32` (bumped by `record_retry`), `peer_history: Vec<RouteToken>` (appended, not deduplicated, by `record_peer` — the same peer can legitimately receive a bundle across more than one encounter). The pre-existing `state: BundleState` field already satisfied the section's fourth item ("custody state") — confirmed and documented, not new work.
- **§69 Cancel Bundle — surfaced and fixed a real state-machine bug**: `BundleState::is_cancellable()` added (delegates to `transition`, not a second source of truth). Building it surfaced that `(Forwarded, Cancel)` was never a legal transition — meaning an in-flight, still-undelivered bundle (§19 already establishes `Forwarded` ≠ delivered) could never be cancelled at all, directly contradicting §69's own "still-undelivered" wording. Fixed in `BundleState::transition`, the same "found via building the real thing, not guessed" pattern as the earlier `mark_eligible` gap this crate's own `lib.rs` already documents. New `cancel::BundleCancel` wire message (`bundle_id`, `issued_at_millis`).
- **§91 Authority Alerts, §93 Priority Authorization, §94 Priority Downgrade**: new `priority_authorization.rs` — `AuthorityAlert` (origin signature/trusted issuer/expiry/scope, all data-only — no verification logic, which stays `siar-crypto`/`siar-identity-multidevice`'s job); `authorize_priority(claim, unauthorized_policy)`, structurally unable to grant `DtnPriority::Sos` (this crate's own name for the spec's `AuthorityCritical`) to a claim that isn't independently marked authorized, with the downgrade-or-reject fork left as an explicit caller-supplied policy per §94's own "downgrade, or reject" wording. §92 Spam Resistance was deliberately given no type of its own — its six named mechanisms belong to `siar-resource-limits` (Part 08 — see the cross-spec ranking in `ROADMAP.md`), an identity/authority concern, or are already covered by this round's own §93 work.

**Verification**: 11 new tests, 67/67 total in `siar-dtn-bundle`. `cargo clippy --all-targets -- -D warnings` clean. `cargo fmt --check` clean. `cargo doc` clean. All four real dependents re-tested in the same round: `siar-dtn-bundle-service` 6/6, `siar-emergency` 24/24, `siar-event-registry` 5/5, `siar-testkit` 5/5 — zero regressions, confirmed immediately.

### Round 4 (2026-09-28) — §54-61

The storage/admission-policy cluster: eviction ordering, quotas, and the admission gate a relay checks before persisting anything, plus the validation checklist upstream of that gate.

- **§54 Eviction**: new `eviction.rs` — `EvictionTier`, a real `Ord`-ranked seven-tier enum (declaration order IS eviction order — no insertion-order field exists anywhere, so "never use FIFO blindly" is structural, not a reminder) and `eviction_tier(state, priority)` mapping a bundle onto it. State wins over priority: an expired or delivered SOS bundle still evicts before a healthy low-priority one.
- **§55 Storage Quotas, §56 Critical Reserve, §57 Per-Peer Quota, §58 Admission Control**: new `admission.rs` — `StorageQuotas` (four named limits); `is_reserved_class`, reusing the pre-existing `StorageClass::CriticalEmergency`/`DeliveryReceipt` variants rather than adding a third for "authority alerts" (an authority alert IS a critical-emergency-class artifact); `PeerQuotaTier`/`PeerQuotaPolicy`, deliberately kept separate from `priority_authorization::PriorityClaim`'s authorization bool per the section's own "authorization and quota are separate"; `admit_bundle`, the seven-check gate in the spec's own listed order, structurally unable to admit on an all-false input (mirrors the `authorize_transfer` pattern spec 05's `transfer_authorization` module already established).
- **§59 Bundle Validation, §60 Oversized Bundle, §61 Malformed Metadata**: new `validation.rs` — `validate_bundle`, covering wire size (checked against the bundle's own real `postcard`-serialized length, never a size field inside it — §60's own "never trust remote size fields"), payload size (delegates to the pre-existing `PayloadReference::validate`), hop limit, expiry, and destination-token emptiness; plus a new `BundleIntegrity::verify_payload_hash` (this round's other real addition, using a newly-added `blake3` dependency — the "signature/integrity" half of §59 this crate can actually check without `siar-crypto`, since a relay never needs to decrypt a payload to confirm it's the bytes the origin hashed). §59's own two items this crate has no field for — bundle-format `version`, `header size` — are named honestly rather than faked with an always-passing check. §61 needed no code at all: parsing isolation is resolved by construction (`serde`/`postcard` has no shared mutable state across separate deserialize calls), documented rather than wrapped in a redundant type.

**Verification**: 19 new tests, 86/86 total in `siar-dtn-bundle`. One real doc-link bug caught and fixed by `cargo doc` (a cross-crate intra-doc link to `siar-blob-manifest`'s own `transfer_authorization` module, which `rustdoc` correctly can't resolve from inside this crate — rewritten as plain prose). `cargo clippy --all-targets -- -D warnings` clean. `cargo fmt --check` clean. All four dependents re-tested in the same round: `siar-dtn-bundle-service` 6/6, `siar-emergency` 24/24, `siar-event-registry` 5/5, `siar-testkit` 5/5 — zero regressions.

### Round 5 — §29-31, 37-39, 71-72, 80-81, 107-108, 142-144, 154-156

Added +18 sections covering encounter protocols, delivery acknowledgements, peer utility, forwarding policies, custody transfer, and retention; 119 tests pass.

### 2026-10-02 refactor and audit pass

Defects fixed in `siar-dtn-bundle`:
- `decide_forwarding` cast peer count with `as u8` (256 peers → 0 → every bundle held forever).
- `StoredBundle::peer_history` was unbounded (§143), now bounded.
- `retry_count` overflow protected with saturating arithmetic.
- Payload-hash compare hardened to constant-time.

### Round 6 (2026-11-21) — §34-35, §74, §82, §123

Capability negotiation integration and privacy-preserving encounter history:

- **§123 Capability Negotiation, §74 Gateway Capability, §60 Oversized Bundle**: new `capability_gate.rs` — connects DTN forwarding decisions (`decide_with_capabilities`) to negotiated peer capabilities (`siar_capability::fallback::DtnPlan`). Bounded candidate evaluation ensures blob chunks only go to peers that negotiated blob-chunk relay, oversized bundles exceeding peer's negotiated max size are not offered, and gateway hints require negotiated gateway hand-off.
- **§34 Encounter History, §35 Privacy of Encounter History, §82 Contact Duration Prediction**: new `encounter_history.rs` — local, bounded, coarse, and retention-limited encounter tracker (`EncounterHistory`). Keyed by `RouteToken`, non-serializable, with redacted debug output. Computes pessimistic 25th-percentile contact duration predictions feeding `scheduler::EncounterCapacity`.

**Verification**: 15 new tests, 134/134 total in `siar-dtn-bundle`. Zero regressions in downstream crates (`siar-capability`, `siar-dtn-bundle-service`, `siar-testkit`, `siar-event-registry`, `siar-crash-recovery`).

### Round 7 (2026-11-21) — §27-31, §32-33

Encounter session state machine with wire offer/request exchange and deterministic peer utility scoring:

- **§27 Encounter Protocol, §28 Encounter Identity, §29-31 Inventory Summary, Selection & Offer Exchange**: `encounter.rs` — sans-IO state machine for an encounter session (`EncounterSession`), strictly enforcing protocol phase ordering (`HELLO` → capability exchange → inventory summary → offer → request → transfer → acknowledgement), bounded deserialization of remote sizes, anti-probing enforcement (peers may only request bundles that were explicitly offered), contact-duration-shaped offers via `plan_offer` (`inventory::select_missing` + `scheduler::plan_encounter`), and identity-based access control (sensitive bundles require authenticated peer; policy gates opaque relay).
- **§32 Peer Utility Score, §33 Destination Likelihood**: `peer_utility.rs` — pure integer permille scoring (`peer_utility_score`, 0..=1000) combining destination likelihood, gateway probability, historical encounter usefulness (`encounter_history`), available storage, connectivity quality, and energy state, penalized by congestion. Provides stable, deterministic `rank_peers()` to allocate spray budgets.

**Verification**: 19 new tests across Round 7 additions, 153/153 total in `siar-dtn-bundle`. Zero regressions in downstream crates (`siar-capability`, `siar-dtn-bundle-service`, `siar-testkit`, `siar-event-registry`, `siar-crash-recovery`).

### Round 8 (2026-11-21) — §49, §55-58, §170-175, §179-181

Storage reservation gate wiring and deterministic network simulation suite:

- **§55-58 Storage Quotas, Critical Reserve, Per-Peer Quota & §49 Storage Reservations Wiring**: new `storage_gate.rs` — wires DTN's storage admission checks directly to `siar-resource-limits::storage::StorageReservations`. Space is reserved before receiving a bundle body and committed or cancelled cleanly. Enforces two tiers: DTN quotas (total bytes, bundle count, per-peer limits by tier, and critical reserve) and global resource reservations via `reserve_as` (ensuring bulk DTN traffic does not dip into the global critical reserve). Under pressure, evicts lowest-tier bulk bundles first and never touches SOS bundles.
- **§49 Storage Reservations Critical-Reserve Entitlement**: updated `siar-resource-limits::storage::StorageReservations` with `reserve_as`, allowing callers to explicitly state critical reserve entitlement instead of deriving solely from `ResourceOwner::Dtn`.
- **§170-175, §179-181 Deterministic Network Simulation Suite**: new `tests/simulation.rs` — comprehensive discrete-event simulator driving real forwarding, tombstone, and bundle logic:
  - §170 multi-hop transfer with delivery receipt / ACK return.
  - §171 network partition and merge reconciliation.
  - §172 random-walk mobility keeping invariants across 200 RNG seeds.
  - §174 offline expiry and safe cleanup.
  - §179 invariant validation: sum of replication budgets never increases, every forward spends exactly one hop, identical bundle IDs seen once per node, no infinite routing loops, delivery leaves durable tombstone.
  - §181 strategy comparison harness validating metrics (data tx, dropped, delivered, hops, delay).

**Verification**: 16 new tests in `siar-dtn-bundle` (10 in `storage_gate`, 6 in `tests/simulation.rs`) and 1 new test in `siar-resource-limits`, bringing `siar-dtn-bundle` to 169/169 tests and `siar-resource-limits` to 436/436 tests. Zero regressions in downstream crates (`siar-capability`, `siar-dtn-bundle-service`, `siar-testkit`, `siar-event-registry`, `siar-crash-recovery`).

### Round 9 (2026-11-22) — §176, §177, §178

Power-aware relaying, service crash durability, and DTN wire fuzzing:

- **§176 Power-Aware Relaying & Battery Saver Advice**: new `power_gate.rs` — turns `siar_power::DtnPowerAdvice` into per-bundle scheduling decisions. Critical/SOS traffic is never power-gated (forwarded even when relay intensity is `Off`). Under `Light` (battery saver), forwards critical, ACKs, text, and small emergency media while delaying voice, thumbnails, and bulk chunks (delay, not drop). Under `Normal`/`Heavy`, forwards all traffic.
- **§177 Event Log Durability & Crash Recovery**: updated `siar-dtn-bundle-service::lib.rs` and `siar-dtn-bundle::events.rs` (`resulting_state`, `is_dtn_event_type`). Distinguishes durable events (persisted before ACK; append failure returns `NotDurable` and rolls back in-memory state) from best-effort hop/eviction events. Implements `DtnBundleService::recover_from_log` to reconstruct active bundle states from the durable event log on startup.
- **§178 Wire Fuzz Harness**: new `crates/siar-dtn-bundle/src/fuzz_entry.rs` and `fuzz/fuzz_targets/dtn_wire.rs` — validates that arbitrary input bytes never panic or over-allocate across all DTN wire types (bundles, inventory summaries, ACK summaries, cancels, broadcast scopes, encounter messages), and drives multi-message encounter sessions to verify peers are only ever granted offered bundles.
- **Hakari Workspace Traversal Excludes**: added `hakari/hakari-traversal-excludes.toml` and updated `.config/hakari.toml` to prevent `openmls` crates from breaking trait implementations under Hakari feature unification.
- **Critical Reserve Entitlement Persistence**: updated `siar-resource-limits::restart` and `storage` so durable storage reservations preserve explicit critical reserve entitlement across daemon restart.

**Verification**: 9 new tests in `siar-dtn-bundle` (bringing it to 178 tests: 172 unit + 6 simulation), 4 new tests in `siar-dtn-bundle-service` (10 tests), and 2 new tests in `siar-resource-limits` (438 tests). Zero regressions across all affected and dependent crates.

## Known gaps / open questions

- **Resolved reconciliation**: The former next.md-era `siar-dtn` crate has been retired into `siar-dtn-bundle` (seen-bundle dedup ported) and local quota-bounded storage in `apps/emergency-node` (see [`MIGRATION.md`](../MIGRATION.md)).
- **Encounter protocol transport/daemon wiring** (§27-31, §189 Phase 3) — `encounter.rs` provides the sans-IO protocol state machine and `inventory.rs` provides summary/selection, but daemon transport connection wiring (calling `EncounterSession`) remains open.
- **Storage gate daemon integration** (§55-58, §189 Phase 7): `storage_gate.rs` now wires `StorageQuotas` and `PeerQuotaPolicy` to `siar-resource-limits::StorageReservations`; wiring `DtnStorageGate` into daemon runtime/service storage handlers remains open.
- **No routing integration for gateway/route selection** (§189 Phase 5) — `routing_bridge` bridges policy *into* a bundle at construction; nothing calls `siar-routing-policy` for an actual route plan.
- **No file/blob chunk carriage beyond the type-level reference** (§40-45, §189 Phase 6).
- Transport/daemon wiring of the encounter session, storage_gate, and power_gate (nothing calls them yet), routing integration, running the dtn_wire fuzz target (needs nightly), and the rest of the §183+ phases/DoD.

## Note

Updated 2026-09-28 (round 4), transcribing §54-61. Fraction is an approximation (`~65/192`), not a full section-by-section audit — unlike spec 04, this crate hasn't yet had a dedicated tracker-building pass.
