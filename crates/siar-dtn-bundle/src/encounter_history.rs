//! §34 Encounter History, §35 Privacy of Encounter History, §82 Contact
//! Duration Prediction.
//!
//! Encounter logs reveal movement patterns, so this is built to forget:
//!
//! * **local** — no `Serialize`/`Deserialize`, no iterator over peers, and a
//!   `Debug` that prints counts only, so it cannot be exported or logged by
//!   accident; keyed by the opaque [`RouteToken`], never by a device id;
//! * **bounded** — at most `max_peers` records, the least recently seen
//!   evicted first, and a fixed number of recent durations per peer;
//! * **coarse** — `last_seen` is rounded down to a time bucket (so it cannot
//!   place a peer to the minute) and durations to a few seconds;
//! * **retention-limited** — [`EncounterHistory::prune`] drops what is older
//!   than the retention window.
//!
//! The §82 prediction is the "do not overcomplicate v1" version: with enough
//! recent samples, the 25th-percentile contact duration — deliberately
//! pessimistic, so the scheduler (§81) leans toward small critical objects
//! rather than starting something a short contact cannot finish.

use std::collections::HashMap;
use std::fmt;
use std::time::Duration;

use crate::scheduler::{BandwidthClass, EncounterCapacity};
use crate::types::RouteToken;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HistoryLimits {
    pub max_peers: usize,
    pub retention_millis: u64,
    /// `last_seen` is rounded down to a multiple of this.
    pub time_bucket_millis: u64,
    /// Durations are rounded down to a multiple of this many seconds.
    pub duration_step_secs: u64,
    pub recent_durations: usize,
    /// Fewer samples than this and no prediction is made (no guessing).
    pub min_samples_to_predict: usize,
}

impl Default for HistoryLimits {
    /// This crate's own conservative choices; the spec states the properties
    /// (bounded, coarse, retention-limited), not the numbers.
    fn default() -> Self {
        Self {
            max_peers: 256,
            retention_millis: 7 * 24 * 60 * 60 * 1000,
            time_bucket_millis: 15 * 60 * 1000,
            duration_step_secs: 5,
            recent_durations: 8,
            min_samples_to_predict: 3,
        }
    }
}

#[derive(Clone)]
struct Record {
    last_seen_bucket_millis: u64,
    frequency: u32,
    successful_forwards: u32,
    gateway_seen: bool,
    /// Most recent last, at most `recent_durations`, already quantized.
    durations_secs: Vec<u64>,
}

pub struct EncounterHistory {
    limits: HistoryLimits,
    peers: HashMap<RouteToken, Record>,
}

/// Counts only — never a token, never a time.
impl fmt::Debug for EncounterHistory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EncounterHistory")
            .field("peers", &self.peers.len())
            .finish_non_exhaustive()
    }
}

impl EncounterHistory {
    pub fn new(limits: HistoryLimits) -> Self {
        Self {
            limits,
            peers: HashMap::new(),
        }
    }

    pub fn len(&self) -> usize {
        self.peers.len()
    }

    pub fn is_empty(&self) -> bool {
        self.peers.is_empty()
    }

    /// Records a finished (or just started) encounter. `contact` is how long the
    /// peer stayed in reach, if known.
    pub fn record_encounter(
        &mut self,
        peer: &RouteToken,
        now_millis: u64,
        contact: Option<Duration>,
        is_gateway: bool,
    ) {
        let bucket = self.bucket(now_millis);
        let step = self.limits.duration_step_secs.max(1);
        let keep = self.limits.recent_durations.max(1);
        if !self.peers.contains_key(peer) && self.peers.len() >= self.limits.max_peers.max(1) {
            self.evict_least_recently_seen();
        }
        let r = self.peers.entry(peer.clone()).or_insert(Record {
            last_seen_bucket_millis: bucket,
            frequency: 0,
            successful_forwards: 0,
            gateway_seen: false,
            durations_secs: Vec::new(),
        });
        r.last_seen_bucket_millis = r.last_seen_bucket_millis.max(bucket);
        r.frequency = r.frequency.saturating_add(1);
        r.gateway_seen |= is_gateway;
        if let Some(d) = contact {
            r.durations_secs.push(d.as_secs() / step * step);
            if r.durations_secs.len() > keep {
                r.durations_secs.remove(0);
            }
        }
    }

    /// A bundle handed to this peer was acknowledged onward.
    pub fn record_successful_forward(&mut self, peer: &RouteToken) {
        if let Some(r) = self.peers.get_mut(peer) {
            r.successful_forwards = r.successful_forwards.saturating_add(1);
        }
    }

    /// Drops every record last seen longer ago than the retention window.
    pub fn prune(&mut self, now_millis: u64) {
        let keep_after = now_millis.saturating_sub(self.limits.retention_millis);
        self.peers
            .retain(|_, r| r.last_seen_bucket_millis >= keep_after);
    }

    /// "Forget everything" (e.g. a privacy reset).
    pub fn clear(&mut self) {
        self.peers.clear();
    }

    pub fn frequency(&self, peer: &RouteToken) -> u32 {
        self.peers.get(peer).map_or(0, |r| r.frequency)
    }

    pub fn successful_forwards(&self, peer: &RouteToken) -> u32 {
        self.peers.get(peer).map_or(0, |r| r.successful_forwards)
    }

    pub fn gateway_seen(&self, peer: &RouteToken) -> bool {
        self.peers.get(peer).is_some_and(|r| r.gateway_seen)
    }

    pub fn last_seen_bucket_millis(&self, peer: &RouteToken) -> Option<u64> {
        self.peers.get(peer).map(|r| r.last_seen_bucket_millis)
    }

    /// §82: a pessimistic estimate of how long this peer will stay, or `None`
    /// when there is not enough recent history to say. `ceiling` is the
    /// transport's own typical bound (a BLE contact is brief by nature): the
    /// estimate never exceeds it.
    pub fn predict_contact_duration(
        &self,
        peer: &RouteToken,
        ceiling: Option<Duration>,
    ) -> Option<Duration> {
        let r = self.peers.get(peer)?;
        if r.durations_secs.len() < self.limits.min_samples_to_predict.max(1) {
            return None;
        }
        let mut d = r.durations_secs.clone();
        d.sort_unstable();
        // Nearest-rank 25th percentile.
        let idx = (d.len() - 1) / 4;
        let est = Duration::from_secs(d[idx]);
        Some(ceiling.map_or(est, |c| est.min(c)))
    }

    /// §80 with §82 filled in: what the scheduler plans an encounter with this peer around.
    pub fn capacity_for(
        &self,
        peer: &RouteToken,
        bandwidth_class: BandwidthClass,
        max_bytes: u64,
        transport_ceiling: Option<Duration>,
    ) -> EncounterCapacity {
        EncounterCapacity {
            max_bytes,
            estimated_duration: self.predict_contact_duration(peer, transport_ceiling),
            bandwidth_class,
        }
    }

    fn bucket(&self, now_millis: u64) -> u64 {
        let b = self.limits.time_bucket_millis.max(1);
        now_millis / b * b
    }

    fn evict_least_recently_seen(&mut self) {
        // Ties broken by lower frequency: a one-off contact goes before a regular.
        if let Some(victim) = self
            .peers
            .iter()
            .min_by_key(|(_, r)| (r.last_seen_bucket_millis, r.frequency))
            .map(|(k, _)| k.clone())
        {
            self.peers.remove(&victim);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tok(n: u8) -> RouteToken {
        RouteToken(vec![n])
    }

    fn secs(n: u64) -> Option<Duration> {
        Some(Duration::from_secs(n))
    }

    #[test]
    fn last_seen_is_coarse_two_encounters_in_one_bucket_are_indistinguishable() {
        let mut h = EncounterHistory::new(HistoryLimits::default());
        let bucket = HistoryLimits::default().time_bucket_millis;
        h.record_encounter(&tok(1), 10 * bucket + 7, None, false);
        let a = h.last_seen_bucket_millis(&tok(1)).unwrap();
        h.record_encounter(&tok(1), 10 * bucket + bucket - 1, None, false);
        assert_eq!(h.last_seen_bucket_millis(&tok(1)), Some(a));
        assert_eq!(a, 10 * bucket, "rounded down, never to the minute");
        assert_eq!(h.frequency(&tok(1)), 2);
    }

    #[test]
    fn the_history_is_bounded_and_evicts_the_least_recently_seen_first() {
        let limits = HistoryLimits {
            max_peers: 3,
            ..HistoryLimits::default()
        };
        let bucket = limits.time_bucket_millis;
        let mut h = EncounterHistory::new(limits);
        for (i, n) in [1u8, 2, 3].into_iter().enumerate() {
            h.record_encounter(&tok(n), (i as u64 + 1) * bucket, None, false);
        }
        h.record_encounter(&tok(4), 10 * bucket, None, false);
        assert_eq!(h.len(), 3);
        assert_eq!(h.frequency(&tok(1)), 0, "the oldest went");
        assert_eq!(h.frequency(&tok(4)), 1);
        // Seeing an existing peer again never evicts anyone.
        h.record_encounter(&tok(4), 11 * bucket, None, false);
        assert_eq!(h.len(), 3);
    }

    #[test]
    fn retention_drops_old_records_and_clear_forgets_everything() {
        let limits = HistoryLimits::default();
        let mut h = EncounterHistory::new(limits);
        h.record_encounter(&tok(1), 0, None, false);
        h.record_encounter(&tok(2), limits.retention_millis, None, false);
        h.prune(limits.retention_millis + limits.time_bucket_millis);
        assert_eq!(h.frequency(&tok(1)), 0);
        assert_eq!(h.frequency(&tok(2)), 1);
        h.clear();
        assert!(h.is_empty());
    }

    #[test]
    fn it_remembers_gateways_and_successful_forwards_but_only_for_known_peers() {
        let mut h = EncounterHistory::new(HistoryLimits::default());
        h.record_encounter(&tok(1), 0, None, true);
        h.record_encounter(&tok(1), 0, None, false);
        assert!(
            h.gateway_seen(&tok(1)),
            "once seen as a gateway, remembered as one"
        );
        h.record_successful_forward(&tok(1));
        h.record_successful_forward(&tok(9)); // never met: nothing is created
        assert_eq!((h.successful_forwards(&tok(1)), h.len()), (1, 1));
    }

    #[test]
    fn no_prediction_without_enough_history() {
        let mut h = EncounterHistory::new(HistoryLimits::default());
        assert_eq!(
            h.predict_contact_duration(&tok(1), None),
            None,
            "unknown peer"
        );
        h.record_encounter(&tok(1), 0, secs(60), false);
        h.record_encounter(&tok(1), 0, secs(60), false);
        assert_eq!(
            h.predict_contact_duration(&tok(1), None),
            None,
            "two samples are not enough"
        );
        h.record_encounter(&tok(1), 0, None, false); // an encounter without a duration adds no sample
        assert_eq!(h.predict_contact_duration(&tok(1), None), None);
    }

    #[test]
    fn the_estimate_is_pessimistic_quantized_and_capped_by_the_transport() {
        let mut h = EncounterHistory::new(HistoryLimits::default());
        for s in [118, 12, 61, 300, 27, 44, 9, 83] {
            h.record_encounter(&tok(1), 0, secs(s), false);
        }
        // Quantized to 5 s: 115 10 60 300 25 40 5 80 → sorted 5 10 25 40 60 80 115 300; 25th pct = 10.
        assert_eq!(h.predict_contact_duration(&tok(1), None), secs(10));
        // A transport bound lower than the history wins.
        h.record_encounter(&tok(2), 0, secs(120), false);
        h.record_encounter(&tok(2), 0, secs(120), false);
        h.record_encounter(&tok(2), 0, secs(120), false);
        assert_eq!(h.predict_contact_duration(&tok(2), secs(30)), secs(30));
        assert_eq!(h.predict_contact_duration(&tok(2), None), secs(120));
    }

    #[test]
    fn only_the_most_recent_durations_count() {
        let limits = HistoryLimits {
            recent_durations: 3,
            ..HistoryLimits::default()
        };
        let mut h = EncounterHistory::new(limits);
        for s in [5, 5, 5, 200, 200, 200] {
            h.record_encounter(&tok(1), 0, secs(s), false);
        }
        assert_eq!(
            h.predict_contact_duration(&tok(1), None),
            secs(200),
            "old short contacts aged out"
        );
    }

    #[test]
    fn the_scheduler_gets_a_capacity_with_the_prediction_filled_in() {
        let mut h = EncounterHistory::new(HistoryLimits::default());
        for _ in 0..3 {
            h.record_encounter(&tok(1), 0, secs(20), false);
        }
        let c = h.capacity_for(&tok(1), BandwidthClass::Medium, 10 << 20, None);
        assert_eq!(c.estimated_duration, secs(20));
        assert_eq!(
            c.byte_budget(),
            BandwidthClass::Medium.nominal_bytes_per_sec() * 20
        );
        let stranger = h.capacity_for(&tok(9), BandwidthClass::Medium, 10 << 20, None);
        assert_eq!(stranger.estimated_duration, None);
        assert_eq!(stranger.byte_budget(), 10 << 20);
    }

    #[test]
    fn debug_output_leaks_neither_tokens_nor_times() {
        let mut h = EncounterHistory::new(HistoryLimits::default());
        h.record_encounter(&RouteToken(vec![0xAB, 0xCD]), 123_456_789, secs(33), true);
        let shown = format!("{h:?}");
        assert!(shown.contains("peers: 1"));
        assert!(
            !shown.contains("171") && !shown.contains("205") && !shown.contains("123456789"),
            "{shown}"
        );
    }
}
