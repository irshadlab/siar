#![forbid(unsafe_code)]

//! `04-offline-event-log-architecture.md` §36's own named gap, closed:
//! `siar_dtn_bundle::events::DtnEvent` (§36's catalog, 9 events,
//! `EventTypeId` 300-308) and `siar_dtn_bundle::state::BundleState`
//! (§18's state machine) have both existed since they were first
//! built — that module's own top doc comment says outright "construct
//! only, never append," and `ROADMAP.md`'s own §36/§95 rows confirm
//! nothing in this workspace ever did either. This crate is that
//! caller — same shape `siar-file-transfer-service` already is for
//! §34: DECIDE (`BundleState::transition`) then, only on success,
//! RECORD (`DtnEvent` → `append_with_retry`).
//!
//! ## Two transitions this service deliberately records nothing for
//!
//! `BundleEvent::BecomeEligible` and `BundleEvent::Reject` both
//! succeed as real `BundleState` transitions but map to no
//! `DtnEvent` — not an oversight, but following `siar_dtn_bundle::
//! events`'s own doc comment exactly:
//!
//! - `Eligible` is "scheduling-internal" — §2 "Do Not Event-Source
//!   Everything" applied to a scheduler's own moment-to-moment
//!   decision, not a durable lifecycle fact.
//! - `Rejected` happens before a bundle is ever durably `Stored`, so
//!   there is "no meaningful 'this bundle existed and then was
//!   rejected' history to record distinct from simply never having
//!   created one" — that module's own words. Concretely: this means a
//!   real caller should only call [`DtnBundleService::create_bundle`]
//!   for bundles that already passed whatever validation would
//!   otherwise reject them; this service has no "create, then maybe
//!   reject" flow, matching that the events module itself says this
//!   is "a decision that caller makes, not this module."
//!
//! Both are still real, checked transitions in [`DtnBundleService::
//! apply`] — `BundleState::transition` still validates and rejects an
//! illegal move for either event exactly like any other; they simply
//! produce `Ok` with nothing recorded, rather than an error.
//!
//! ## Durability and recovery (§177)
//!
//! Every transition is DECIDE, then RECORD, and what a failed RECORD means
//! depends on the event's durability class:
//!
//! - **Durable events** (created, stored, destination reached, acknowledged,
//!   completed, expired, cancelled): if the event log does not accept the
//!   append, the call returns [`DtnBundleError::NotDurable`] and the in-memory
//!   state is rolled back to what it was. A caller must never acknowledge a
//!   bundle to a relay on the strength of a transition that did not reach the
//!   log; the retry is clean.
//! - **Best-effort events** (a hop, an eviction): a failed append is logged
//!   and forgiven. DTN is already lossy by design, and a lost hop record
//!   causes at most a redundant re-forward.
//!
//! The `states` map is still process memory, but it is no longer lost on a
//! crash: [`DtnBundleService::recover_from_log`] rebuilds it at start-up by
//! folding the DTN events in log order (foreign events skipped by type,
//! undecodable DTN ones counted in the [`RecoveryReport`], never fatal; bundles
//! already known are left alone, so it is idempotent). A bundle that was
//! `Eligible` before the crash recovers as `Stored`, because eligibility writes
//! no event; the scheduler re-derives it.
//!
//! ## What this closes, and what it doesn't
//!
//! Closes §36/§95's "no real caller" gap for DTN bundles with a real, tested
//! decide→record path, and §177's persist-before-ACK and restart guarantees.
//! Nothing in this workspace's `apps/*`, or in `siar-dtn-bundle`/`siar-dtn`
//! themselves, calls [`DtnBundleService`] yet, so no caller exists that could
//! be affected by `NotDurable`; the first real one (the transport glue) must
//! treat it as "not stored, do not ACK". §37 (Emergency) has the identical gap
//! under a fifth domain, still open after this.

use siar_dtn_bundle::events::{decode_dtn_event, DtnEvent};
use siar_dtn_bundle::state::{BundleEvent, BundleState, InvalidBundleTransition};
use siar_dtn_bundle::types::{BundleId, DtnDestination, DtnPriority, PayloadTypeId};
use siar_event_log::{append_with_retry, EventId, EventOrigin, EventStore};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use thiserror::Error;

/// Same bound every sibling real caller in this workspace already
/// uses — matched, not re-derived.
const EVENT_LOG_APPEND_MAX_ATTEMPTS: u32 = 5;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum DtnBundleError {
    #[error("bundle {0} already exists")]
    DuplicateBundle(BundleId),
    #[error("bundle {0} is not known to this service")]
    UnknownBundle(BundleId),
    #[error(transparent)]
    InvalidTransition(#[from] InvalidBundleTransition),
    /// §177: a durable lifecycle fact could not be written to the event log. The
    /// in-memory state was rolled back, so the caller must not acknowledge the
    /// bundle to a relay (it is not safely stored) and may retry.
    #[error("bundle {0}: the event log did not accept a durable event")]
    NotDurable(BundleId),
    #[error("could not read the event log to recover: {0}")]
    Recovery(String),
}

/// What [`DtnBundleService::recover_from_log`] found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RecoveryReport {
    /// Bundles whose state was rebuilt.
    pub recovered: usize,
    /// DTN events that could not be decoded (unknown schema, corrupt payload) and were skipped.
    pub skipped_malformed: usize,
    /// Bundles already live in memory, left untouched.
    pub already_known: usize,
}

/// The real caller — see this module's own doc comment.
///
/// `event_log` optional, `states` process-memory-only: same shape and
/// same reasoning as `siar-file-transfer-service::FileTransferService`
/// — see that crate's own doc comment for the full argument, not
/// re-derived here.
pub struct DtnBundleService {
    event_log: Option<Arc<dyn EventStore + Send + Sync>>,
    states: Mutex<HashMap<BundleId, BundleState>>,
}

impl Default for DtnBundleService {
    fn default() -> Self {
        Self {
            event_log: None,
            states: Mutex::new(HashMap::new()),
        }
    }
}

impl DtnBundleService {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_event_log(mut self, event_log: Arc<dyn EventStore + Send + Sync>) -> Self {
        self.event_log = Some(event_log);
        self
    }

    pub fn current_state(&self, bundle_id: BundleId) -> Option<BundleState> {
        self.states
            .lock()
            .expect("state lock")
            .get(&bundle_id)
            .copied()
    }

    /// §18's initial state (`BundleState::Created`) plus §36's
    /// `DtnEvent::BundleCreated` — the one transition this service
    /// doesn't get from `BundleState::transition` itself. See this
    /// module's own doc comment: only call this for a bundle that has
    /// already passed whatever validation would otherwise reject it —
    /// this service has no separate "undo" for a bundle recorded here
    /// and rejected a moment later.
    pub async fn create_bundle(
        &self,
        bundle_id: BundleId,
        destination: DtnDestination,
        priority: DtnPriority,
        payload_type: PayloadTypeId,
        origin: EventOrigin,
    ) -> Result<BundleState, DtnBundleError> {
        {
            let mut states = self.states.lock().expect("state lock");
            if states.contains_key(&bundle_id) {
                return Err(DtnBundleError::DuplicateBundle(bundle_id));
            }
            states.insert(bundle_id, BundleState::Created);
        }
        if self
            .record(
                DtnEvent::BundleCreated {
                    bundle_id,
                    destination,
                    priority,
                    payload_type,
                },
                origin,
            )
            .await
            .is_err()
        {
            // Not persisted, so it does not exist: a retry is a clean create.
            self.states.lock().expect("state lock").remove(&bundle_id);
            return Err(DtnBundleError::NotDurable(bundle_id));
        }
        Ok(BundleState::Created)
    }

    /// §18's own transition table, decided first — recorded (§36) only
    /// for the seven `BundleEvent` variants that have a corresponding
    /// `DtnEvent`. As of §29 "Pure Decision Functions," the decide
    /// step is [`siar_dtn_bundle::decide`], not duplicated here — see
    /// that function's own doc comment. `BecomeEligible`/`Reject`
    /// still transition and still return `Ok`, just record nothing
    /// (an empty `Vec` from `decide`, not a special case this method
    /// has to know about anymore) — see this module's own doc comment
    /// for why that's deliberate rather than a silent bug.
    pub async fn apply(
        &self,
        bundle_id: BundleId,
        event: BundleEvent,
        origin: EventOrigin,
    ) -> Result<BundleState, DtnBundleError> {
        let current = {
            let states = self.states.lock().expect("state lock");
            let Some(&current) = states.get(&bundle_id) else {
                return Err(DtnBundleError::UnknownBundle(bundle_id));
            };
            current
        };
        let (next, events) = siar_dtn_bundle::decide(current, event, bundle_id)?;
        self.states
            .lock()
            .expect("state lock")
            .insert(bundle_id, next);
        for dtn_event in events {
            if self.record(dtn_event, origin).await.is_err() {
                // The transition did not reach the log: put the old state back
                // rather than report progress that a restart would not see.
                self.states
                    .lock()
                    .expect("state lock")
                    .insert(bundle_id, current);
                return Err(DtnBundleError::NotDurable(bundle_id));
            }
        }
        Ok(next)
    }

    /// Same no-op-without-a-log, log-not-propagate-on-failure pattern
    /// every sibling real caller in this workspace already uses — see
    /// `siar-file-transfer-service`'s own `record` for the full
    /// reasoning.
    /// Appends `event`. A failure matters only for events that must survive a
    /// restart: `BestEffort` ones (a hop, an eviction) are redundant bookkeeping
    /// in a lossy domain and are logged and forgiven; anything stricter is an
    /// error the caller must see (§177 "persisted before the relay ACK").
    async fn record(&self, event: DtnEvent, origin: EventOrigin) -> Result<(), ()> {
        let Some(store) = self.event_log.as_deref() else {
            return Ok(());
        };
        let must_persist = event.durability_class() != siar_event_log::DurabilityClass::BestEffort;
        let stream_id = event.stream_id();
        let new_event = event.into_new_event(EventId::new(), origin, None, None);
        match append_with_retry(store, stream_id, new_event, EVENT_LOG_APPEND_MAX_ATTEMPTS).await {
            Ok(_) => Ok(()),
            Err(e) if must_persist => {
                tracing::warn!(error = %e, "failed to record a durable DTN bundle event");
                Err(())
            }
            Err(e) => {
                tracing::warn!(error = %e, "failed to record a best-effort DTN bundle event");
                Ok(())
            }
        }
    }

    /// §177 crash recovery: rebuild bundle states from the event log. Call once
    /// at start-up, before serving. Events are folded in log order, so the last
    /// durable fact about a bundle wins; foreign events are skipped by type and
    /// undecodable DTN ones are counted, not fatal. Bundles already known in
    /// memory are left alone. A recovered bundle is never `Eligible` (that
    /// state writes no event): the caller re-derives eligibility.
    pub async fn recover_from_log(&self) -> Result<RecoveryReport, DtnBundleError> {
        const PAGE: usize = 1024;
        let Some(store) = self.event_log.as_deref() else {
            return Ok(RecoveryReport::default());
        };
        let mut rebuilt: HashMap<BundleId, BundleState> = HashMap::new();
        let mut report = RecoveryReport::default();
        let mut after = siar_event_log::ids::LocalLogOffset(0);
        loop {
            let page = store
                .read_log(after, PAGE)
                .await
                .map_err(|e| DtnBundleError::Recovery(e.to_string()))?;
            let Some(last) = page.last() else { break };
            after = last.local_offset;
            for ev in &page {
                let env = &ev.envelope;
                if !siar_dtn_bundle::events::is_dtn_event_type(env.event_type) {
                    continue;
                }
                match decode_dtn_event(env.schema_version, &env.payload) {
                    Ok(e) => {
                        rebuilt.insert(e.bundle_id(), e.resulting_state());
                    }
                    Err(_) => report.skipped_malformed += 1,
                }
            }
        }
        let mut states = self.states.lock().expect("state lock");
        for (id, state) in rebuilt {
            match states.entry(id) {
                std::collections::hash_map::Entry::Occupied(_) => report.already_known += 1,
                std::collections::hash_map::Entry::Vacant(v) => {
                    v.insert(state);
                    report.recovered += 1;
                }
            }
        }
        Ok(report)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use siar_dtn_bundle::events::bundle_stream_id;
    use siar_dtn_bundle::types::{BroadcastScope, RouteToken};
    use siar_event_log::InMemoryEventStore;

    fn sample_destination() -> DtnDestination {
        DtnDestination::LocalBroadcast(BroadcastScope { radius_hops: 3 })
    }

    #[tokio::test]
    async fn a_normal_bundle_walks_creation_to_completion_and_records_every_step() {
        let store: Arc<dyn EventStore + Send + Sync> = Arc::new(InMemoryEventStore::new());
        let service = DtnBundleService::new().with_event_log(store.clone());
        let bundle_id = BundleId::new();

        let state = service
            .create_bundle(
                bundle_id,
                sample_destination(),
                DtnPriority::Normal,
                PayloadTypeId(7),
                EventOrigin::System,
            )
            .await
            .unwrap();
        assert_eq!(state, BundleState::Created);

        let state = service
            .apply(bundle_id, BundleEvent::PersistDurably, EventOrigin::System)
            .await
            .unwrap();
        assert_eq!(state, BundleState::Stored);

        // Scheduling-internal — no event, per this crate's own doc
        // comment, but still a real, tracked state change.
        let state = service
            .apply(bundle_id, BundleEvent::BecomeEligible, EventOrigin::System)
            .await
            .unwrap();
        assert_eq!(state, BundleState::Eligible);

        let state = service
            .apply(bundle_id, BundleEvent::Forward, EventOrigin::System)
            .await
            .unwrap();
        assert_eq!(state, BundleState::Forwarded);
        // A second hop stays in Forwarded — no distinct state, per
        // `BundleState`'s own doc comment — and records a SECOND
        // `BundleForwarded`, not a no-op.
        service
            .apply(bundle_id, BundleEvent::Forward, EventOrigin::System)
            .await
            .unwrap();

        let state = service
            .apply(
                bundle_id,
                BundleEvent::ReachDestination,
                EventOrigin::System,
            )
            .await
            .unwrap();
        assert!(state.is_delivered());

        service
            .apply(bundle_id, BundleEvent::Acknowledge, EventOrigin::System)
            .await
            .unwrap();
        let state = service
            .apply(bundle_id, BundleEvent::Complete, EventOrigin::System)
            .await
            .unwrap();
        assert!(state.is_terminal());

        // BundleCreated, BundleStored, (nothing for BecomeEligible),
        // BundleForwarded x2, BundleDestinationReached,
        // BundleAcknowledged, BundleCompleted = 7 recorded events.
        let stream = store
            .read_stream(bundle_stream_id(bundle_id), 0, 100)
            .await
            .unwrap();
        assert_eq!(stream.len(), 7);
        let decoded: Vec<_> = stream
            .iter()
            .map(|e| decode_dtn_event(e.envelope.schema_version, &e.envelope.payload).unwrap())
            .collect();
        assert!(matches!(decoded[0], DtnEvent::BundleCreated { .. }));
        assert!(matches!(decoded[1], DtnEvent::BundleStored { .. }));
        assert!(matches!(decoded[2], DtnEvent::BundleForwarded { .. }));
        assert!(matches!(decoded[3], DtnEvent::BundleForwarded { .. }));
        assert!(matches!(
            decoded[4],
            DtnEvent::BundleDestinationReached { .. }
        ));
        assert!(matches!(decoded[5], DtnEvent::BundleAcknowledged { .. }));
        assert!(matches!(decoded[6], DtnEvent::BundleCompleted { .. }));
    }

    #[tokio::test]
    async fn reject_transitions_cleanly_but_records_nothing() {
        let store: Arc<dyn EventStore + Send + Sync> = Arc::new(InMemoryEventStore::new());
        let service = DtnBundleService::new().with_event_log(store.clone());
        let bundle_id = BundleId::new();
        service
            .create_bundle(
                bundle_id,
                sample_destination(),
                DtnPriority::Low,
                PayloadTypeId(1),
                EventOrigin::System,
            )
            .await
            .unwrap();

        let state = service
            .apply(bundle_id, BundleEvent::Reject, EventOrigin::System)
            .await
            .unwrap();
        assert_eq!(state, BundleState::Rejected);

        // Only the earlier BundleCreated is in the log — Reject itself
        // recorded nothing, per this crate's own doc comment.
        let stream = store
            .read_stream(bundle_stream_id(bundle_id), 0, 100)
            .await
            .unwrap();
        assert_eq!(stream.len(), 1);
        assert!(matches!(
            decode_dtn_event(
                stream[0].envelope.schema_version,
                &stream[0].envelope.payload
            )
            .unwrap(),
            DtnEvent::BundleCreated { .. }
        ));
    }

    #[tokio::test]
    async fn an_invalid_transition_is_rejected_and_records_nothing() {
        let store: Arc<dyn EventStore + Send + Sync> = Arc::new(InMemoryEventStore::new());
        let service = DtnBundleService::new().with_event_log(store.clone());
        let bundle_id = BundleId::new();
        service
            .create_bundle(
                bundle_id,
                sample_destination(),
                DtnPriority::Normal,
                PayloadTypeId(1),
                EventOrigin::System,
            )
            .await
            .unwrap();

        // Created can't Forward without going through Stored/Eligible
        // first (see `BundleState`'s own transition table).
        let result = service
            .apply(bundle_id, BundleEvent::Forward, EventOrigin::System)
            .await;
        assert!(matches!(result, Err(DtnBundleError::InvalidTransition(_))));
        assert_eq!(service.current_state(bundle_id), Some(BundleState::Created));
        let stream = store
            .read_stream(bundle_stream_id(bundle_id), 0, 100)
            .await
            .unwrap();
        assert_eq!(stream.len(), 1);
    }

    #[tokio::test]
    async fn an_unknown_bundle_is_rejected() {
        let service = DtnBundleService::new();
        let result = service
            .apply(BundleId::new(), BundleEvent::Forward, EventOrigin::System)
            .await;
        assert!(matches!(result, Err(DtnBundleError::UnknownBundle(_))));
    }

    #[tokio::test]
    async fn creating_the_same_bundle_twice_is_rejected() {
        let service = DtnBundleService::new();
        let bundle_id = BundleId::new();
        service
            .create_bundle(
                bundle_id,
                sample_destination(),
                DtnPriority::Normal,
                PayloadTypeId(1),
                EventOrigin::System,
            )
            .await
            .unwrap();
        let result = service
            .create_bundle(
                bundle_id,
                sample_destination(),
                DtnPriority::Normal,
                PayloadTypeId(1),
                EventOrigin::System,
            )
            .await;
        assert_eq!(result, Err(DtnBundleError::DuplicateBundle(bundle_id)));
    }

    /// Confirms the sidestep this crate's own `Cargo.toml` comment
    /// promises actually holds — a device-scoped origin still works
    /// fine here via `RouteToken`, with no `siar_domain` dependency.
    #[tokio::test]
    async fn works_with_an_opaque_route_token_destination() {
        let service = DtnBundleService::new();
        let bundle_id = BundleId::new();
        let destination = DtnDestination::DeviceOpaque(RouteToken(vec![1, 2, 3, 4]));
        let state = service
            .create_bundle(
                bundle_id,
                destination,
                DtnPriority::Important,
                PayloadTypeId(42),
                EventOrigin::Imported,
            )
            .await
            .unwrap();
        assert_eq!(state, BundleState::Created);
    }

    // ---------------------------------------------------------------- §177

    use siar_event_log::{FaultInjectingEventStore, FaultMode};

    fn faulty() -> Arc<FaultInjectingEventStore<InMemoryEventStore>> {
        Arc::new(FaultInjectingEventStore::new(InMemoryEventStore::new()))
    }

    async fn new_bundle(svc: &DtnBundleService) -> BundleId {
        let id = BundleId::new();
        svc.create_bundle(
            id,
            sample_destination(),
            DtnPriority::Normal,
            PayloadTypeId(1),
            EventOrigin::System,
        )
        .await
        .unwrap();
        id
    }

    async fn step(svc: &DtnBundleService, id: BundleId, e: BundleEvent) -> BundleState {
        svc.apply(id, e, EventOrigin::System).await.unwrap()
    }

    #[tokio::test]
    async fn a_durable_event_that_cannot_be_logged_is_an_error_and_rolls_the_state_back() {
        let log = faulty();
        let svc = DtnBundleService::new().with_event_log(log.clone());
        let id = new_bundle(&svc).await;

        log.arm(FaultMode::FailBeforeAppend);
        let err = svc
            .apply(id, BundleEvent::PersistDurably, EventOrigin::System)
            .await;
        assert_eq!(
            err,
            Err(DtnBundleError::NotDurable(id)),
            "the relay must not be told it is stored"
        );
        assert_eq!(
            svc.current_state(id),
            Some(BundleState::Created),
            "state rolled back"
        );
        // The retry is clean.
        assert_eq!(
            step(&svc, id, BundleEvent::PersistDurably).await,
            BundleState::Stored
        );

        // A creation that cannot be logged does not exist at all.
        log.arm(FaultMode::FailBeforeAppend);
        let other = BundleId::new();
        let r = svc
            .create_bundle(
                other,
                sample_destination(),
                DtnPriority::Normal,
                PayloadTypeId(1),
                EventOrigin::System,
            )
            .await;
        assert_eq!(r, Err(DtnBundleError::NotDurable(other)));
        assert_eq!(svc.current_state(other), None);
        assert!(svc
            .create_bundle(
                other,
                sample_destination(),
                DtnPriority::Normal,
                PayloadTypeId(1),
                EventOrigin::System
            )
            .await
            .is_ok());
    }

    #[tokio::test]
    async fn a_lost_best_effort_event_is_forgiven() {
        let log = faulty();
        let svc = DtnBundleService::new().with_event_log(log.clone());
        let id = new_bundle(&svc).await;
        step(&svc, id, BundleEvent::PersistDurably).await;
        step(&svc, id, BundleEvent::BecomeEligible).await;
        log.arm(FaultMode::FailBeforeAppend);
        // A hop record is redundant bookkeeping in a lossy domain: forwarding proceeds.
        assert_eq!(
            step(&svc, id, BundleEvent::Forward).await,
            BundleState::Forwarded
        );
    }

    #[tokio::test]
    async fn after_a_crash_the_states_are_rebuilt_from_the_log_and_duplicates_stay_refused() {
        let log = Arc::new(InMemoryEventStore::new());
        let (done, waiting, cancelled);
        {
            let svc = DtnBundleService::new().with_event_log(log.clone());
            done = new_bundle(&svc).await;
            for e in [
                BundleEvent::PersistDurably,
                BundleEvent::BecomeEligible,
                BundleEvent::Forward,
                BundleEvent::ReachDestination,
                BundleEvent::Acknowledge,
            ] {
                step(&svc, done, e).await;
            }
            waiting = new_bundle(&svc).await;
            step(&svc, waiting, BundleEvent::PersistDurably).await;
            step(&svc, waiting, BundleEvent::BecomeEligible).await;
            cancelled = new_bundle(&svc).await;
            step(&svc, cancelled, BundleEvent::PersistDurably).await;
            step(&svc, cancelled, BundleEvent::Cancel).await;
        } // the process dies here: only the log survives

        let svc = DtnBundleService::new().with_event_log(log.clone());
        assert_eq!(
            svc.current_state(done),
            None,
            "a fresh process knows nothing yet"
        );
        let report = svc.recover_from_log().await.unwrap();
        assert_eq!(
            report,
            RecoveryReport {
                recovered: 3,
                skipped_malformed: 0,
                already_known: 0
            }
        );
        assert_eq!(svc.current_state(done), Some(BundleState::Acknowledged));
        assert_eq!(svc.current_state(cancelled), Some(BundleState::Cancelled));
        // It was Eligible before the crash; eligibility writes no event, so it is re-derived.
        assert_eq!(svc.current_state(waiting), Some(BundleState::Stored));
        assert_eq!(
            step(&svc, waiting, BundleEvent::BecomeEligible).await,
            BundleState::Eligible
        );

        // A resent copy of a bundle we already hold is refused, not stored twice.
        let dup = svc
            .create_bundle(
                waiting,
                sample_destination(),
                DtnPriority::Normal,
                PayloadTypeId(1),
                EventOrigin::System,
            )
            .await;
        assert_eq!(dup, Err(DtnBundleError::DuplicateBundle(waiting)));

        // Recovery is idempotent and never overwrites live state.
        let again = svc.recover_from_log().await.unwrap();
        assert_eq!(
            again,
            RecoveryReport {
                recovered: 0,
                skipped_malformed: 0,
                already_known: 3
            }
        );
        assert_eq!(svc.current_state(waiting), Some(BundleState::Eligible));
    }

    #[tokio::test]
    async fn recovery_skips_foreign_events_and_counts_undecodable_dtn_ones() {
        use siar_event_log::ids::{EventTypeId, StreamId, Timestamp};
        use siar_event_log::store::{AppendRequest, NewEvent};

        let log = Arc::new(InMemoryEventStore::new());
        let svc = DtnBundleService::new().with_event_log(log.clone());
        let id = new_bundle(&svc).await;
        step(&svc, id, BundleEvent::PersistDurably).await;

        let raw = |ty: u32, payload: Vec<u8>| NewEvent {
            event_id: EventId::new(),
            event_type: EventTypeId(ty),
            schema_version: 1,
            created_at: Timestamp::now(),
            origin: EventOrigin::System,
            correlation_id: None,
            causation_id: None,
            payload,
        };
        // Someone else's event, and a DTN-typed one whose payload is garbage.
        for (stream, ty, payload) in [
            ("foreign/x", 7u32, vec![1, 2, 3]),
            ("bundle/garbled", 301, vec![0xff; 5]),
        ] {
            log.append(AppendRequest {
                stream_id: StreamId::from_name(stream),
                expected_version: 0,
                events: vec![raw(ty, payload)],
            })
            .await
            .unwrap();
        }

        let fresh = DtnBundleService::new().with_event_log(log.clone());
        let r = fresh.recover_from_log().await.unwrap();
        assert_eq!(
            r,
            RecoveryReport {
                recovered: 1,
                skipped_malformed: 1,
                already_known: 0
            }
        );
        assert_eq!(fresh.current_state(id), Some(BundleState::Stored));
        // Without an event log there is nothing to recover from, and that is not an error.
        assert_eq!(
            DtnBundleService::new().recover_from_log().await.unwrap(),
            RecoveryReport::default()
        );
    }
}
