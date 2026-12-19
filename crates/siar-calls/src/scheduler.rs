//! Egress scheduler for call media (Part 29 §13th DoD bullet: audio outranks video and bulk).
//!
//! Voice must not wait behind a video keyframe or a file transfer, and a congested uplink must
//! cost *picture*, never *speech*. Pure (virtual time, no sockets): the coordinator feeds it
//! sealed frames and a measured rate; it says what to put on the wire now.
//!
//! * **Strict priority**: Control > Audio > Retransmit > VideoKey > VideoDelta > Bulk.
//! * **Pacing**: a token bucket sized to the estimated rate. Control and Audio *bypass* it (they
//!   are always sent immediately) but still **pay into it**, going into debt, so video and bulk
//!   yield exactly as much capacity as voice used. Everything else waits for tokens.
//! * **Staleness**: an old video frame is worse than none; each class has a maximum queue age and
//!   expired items are dropped at dequeue. Bulk is never dropped, only back-pressured.
//! * **Backlog signal**: [`MediaScheduler::video_backlog_ms`] lets the encoder skip frames and
//!   lower its bitrate *before* a queue forms, which is cheaper than dropping encoded frames.
//! * Bounded memory: every queue has a byte cap.

use std::collections::VecDeque;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Class {
    Control,
    Audio,
    /// A resend of something the peer asked for: late is useless, but cheap and valuable.
    Retransmit,
    VideoKey,
    VideoDelta,
    Bulk,
}

const CLASSES: [Class; 6] = [Class::Control, Class::Audio, Class::Retransmit, Class::VideoKey, Class::VideoDelta, Class::Bulk];

fn idx(c: Class) -> usize {
    c as usize
}

#[derive(Debug, Clone)]
pub struct SchedulerConfig {
    /// Estimated usable uplink, bits per second.
    pub rate_bps: u64,
    /// Bucket depth in bytes (how large a burst may leave at once).
    pub burst_bytes: u64,
    /// Maximum time an item may wait before it is dropped, per class (ms). `None` = never.
    pub max_age_ms: [Option<u64>; 6],
    /// Maximum queued bytes per class.
    pub max_bytes: [usize; 6],
}

impl Default for SchedulerConfig {
    fn default() -> Self {
        Self {
            rate_bps: 1_000_000,
            burst_bytes: 6_000,
            //                 ctl   audio   rtx        key         delta       bulk
            max_age_ms: [Some(500), Some(60), Some(300), Some(400), Some(200), None],
            max_bytes: [16 * 1024, 32 * 1024, 128 * 1024, 512 * 1024, 512 * 1024, 4 * 1024 * 1024],
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Enqueue {
    Queued,
    /// The class queue is full. For `Bulk` that is back-pressure (try later); for media it means
    /// the frame was refused.
    Full,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outgoing {
    pub class: Class,
    pub bytes: Vec<u8>,
    /// How long it waited in the scheduler.
    pub waited_ms: u64,
}

struct Item {
    bytes: Vec<u8>,
    enq_ms: u64,
}

#[derive(Debug, Default, Clone)]
pub struct Stats {
    pub sent: [u64; 6],
    pub sent_bytes: [u64; 6],
    pub dropped_stale: [u64; 6],
    pub refused_full: [u64; 6],
    pub max_wait_ms: [u64; 6],
}

pub struct MediaScheduler {
    cfg: SchedulerConfig,
    queues: [VecDeque<Item>; 6],
    queued_bytes: [usize; 6],
    /// Signed micro-bytes so sub-byte refill is exact (no float, no drift).
    tokens_ub: i64,
    last_ms: u64,
    pub stats: Stats,
}

impl MediaScheduler {
    pub fn new(cfg: SchedulerConfig, now_ms: u64) -> Self {
        let tokens_ub = cfg.burst_bytes as i64 * 1_000_000;
        Self { cfg, queues: Default::default(), queued_bytes: [0; 6], tokens_ub, last_ms: now_ms, stats: Stats::default() }
    }

    /// New rate estimate from congestion control. Takes effect immediately.
    pub fn set_rate(&mut self, bps: u64) {
        self.cfg.rate_bps = bps.max(8_000);
    }

    pub fn rate_bps(&self) -> u64 {
        self.cfg.rate_bps
    }

    pub fn enqueue(&mut self, class: Class, bytes: Vec<u8>, now_ms: u64) -> Enqueue {
        let i = idx(class);
        if self.queued_bytes[i] + bytes.len() > self.cfg.max_bytes[i] {
            self.stats.refused_full[i] += 1;
            return Enqueue::Full;
        }
        self.queued_bytes[i] += bytes.len();
        self.queues[i].push_back(Item { bytes, enq_ms: now_ms });
        Enqueue::Queued
    }

    fn refill(&mut self, now_ms: u64) {
        let dt = now_ms.saturating_sub(self.last_ms);
        self.last_ms = self.last_ms.max(now_ms);
        // bytes/ms = rate_bps / 8000; in micro-bytes: rate_bps * 125
        let add = u128::from(dt).saturating_mul(u128::from(self.cfg.rate_bps)).saturating_mul(125).min(i64::MAX as u128) as i64;
        let cap = self.cfg.burst_bytes as i64 * 1_000_000;
        self.tokens_ub = (self.tokens_ub.saturating_add(add)).min(cap);
    }

    fn pop(&mut self, i: usize) -> Item {
        let it = self.queues[i].pop_front().expect("checked non-empty");
        self.queued_bytes[i] -= it.bytes.len();
        it
    }

    /// What to transmit right now, in order.
    pub fn poll(&mut self, now_ms: u64) -> Vec<Outgoing> {
        self.refill(now_ms);
        let mut out = Vec::new();
        for class in CLASSES {
            let i = idx(class);
            // drop what is too old to be worth sending
            if let Some(max_age) = self.cfg.max_age_ms[i] {
                while self.queues[i].front().is_some_and(|f| now_ms.saturating_sub(f.enq_ms) > max_age) {
                    self.pop(i);
                    self.stats.dropped_stale[i] += 1;
                }
            }
            let bypass = matches!(class, Class::Control | Class::Audio);
            loop {
                let Some(front) = self.queues[i].front() else { break };
                let cost = front.bytes.len() as i64 * 1_000_000;
                // An item bigger than the bucket (a large keyframe, a big chunk) could otherwise
                // never be sent and would block its class forever. It is released when the bucket
                // is *full*, and the shortfall becomes debt: the next sends wait it out, so the
                // average rate is still the configured one.
                let needed = cost.min(self.cfg.burst_bytes as i64 * 1_000_000);
                if !bypass && self.tokens_ub < needed {
                    break; // wait for tokens; lower classes wait behind this one
                }
                let it = self.pop(i);
                // voice and control are never delayed, but they use capacity: go into debt
                self.tokens_ub = self.tokens_ub.saturating_sub(cost);
                let waited = now_ms.saturating_sub(it.enq_ms);
                self.stats.sent[i] += 1;
                self.stats.sent_bytes[i] += it.bytes.len() as u64;
                self.stats.max_wait_ms[i] = self.stats.max_wait_ms[i].max(waited);
                out.push(Outgoing { class, bytes: it.bytes, waited_ms: waited });
            }
            // strict priority: if this class still has queued items it is out of tokens, so
            // nothing below it may jump ahead
            if !bypass && !self.queues[i].is_empty() {
                break;
            }
        }
        out
    }

    /// How long the oldest queued video has been waiting. The encoder should skip frames and
    /// reduce bitrate when this grows, instead of letting a queue build.
    pub fn video_backlog_ms(&self, now_ms: u64) -> u64 {
        [Class::VideoKey, Class::VideoDelta]
            .iter()
            .filter_map(|c| self.queues[idx(*c)].front().map(|f| now_ms.saturating_sub(f.enq_ms)))
            .max()
            .unwrap_or(0)
    }

    /// Bitrate the video encoder may use: what is left after voice and control, with margin.
    pub fn suggested_video_bps(&self, audio_bps: u64) -> u64 {
        (self.cfg.rate_bps.saturating_sub(audio_bps) * 85 / 100).max(30_000)
    }

    /// Bytes still accepted for `class`; lets a caller enqueue all fragments of a frame or none.
    pub fn room(&self, c: Class) -> usize {
        self.cfg.max_bytes[idx(c)].saturating_sub(self.queued_bytes[idx(c)])
    }

    pub fn queued(&self, c: Class) -> usize {
        self.queues[idx(c)].len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sched(rate: u64) -> MediaScheduler {
        MediaScheduler::new(SchedulerConfig { rate_bps: rate, ..Default::default() }, 0)
    }

    #[test]
    fn audio_is_never_delayed_even_when_video_and_bulk_saturate_a_slow_link() {
        let mut s = sched(300_000); // 300 kbps uplink
        let mut audio_sent = 0;
        let mut video_bytes = 0u64;
        for t in (0..10_000u64).step_by(20) {
            // every 20 ms: one audio packet (80 B ≈ 32 kbps), a 1.2 kB video delta every 33 ms
            s.enqueue(Class::Audio, vec![0; 80], t);
            if t % 40 == 0 {
                s.enqueue(Class::VideoDelta, vec![1; 3_000], t); // far more than the link allows
            }
            s.enqueue(Class::Bulk, vec![2; 4_000], t);
            for o in s.poll(t) {
                match o.class {
                    Class::Audio => {
                        assert_eq!(o.waited_ms, 0, "audio waited {} ms", o.waited_ms);
                        audio_sent += 1;
                    }
                    Class::VideoDelta | Class::VideoKey => video_bytes += o.bytes.len() as u64,
                    _ => {}
                }
            }
        }
        assert_eq!(audio_sent, 500, "every audio packet left immediately");
        assert!(video_bytes > 0, "the picture degrades but is not starved to nothing");
        assert_eq!(s.stats.dropped_stale[idx(Class::Audio)], 0);
        assert_eq!(s.stats.max_wait_ms[idx(Class::Audio)], 0);
        assert!(s.stats.dropped_stale[idx(Class::VideoDelta)] > 0, "excess video is dropped when stale, not queued forever");
        // total egress respects the link rate (burst + rate*time + the debt voice ran up)
        let total: u64 = s.stats.sent_bytes.iter().sum();
        let allowed = 6_000 + 300_000 / 8 * 10 + 500 * 80;
        assert!(total <= allowed, "sent {total} B, budget {allowed} B");
    }

    #[test]
    fn strict_priority_order_within_one_poll() {
        let mut s = sched(8_000_000);
        for (c, n) in [(Class::Bulk, 1u8), (Class::VideoDelta, 2), (Class::VideoKey, 3), (Class::Retransmit, 4), (Class::Audio, 5), (Class::Control, 6)] {
            s.enqueue(c, vec![n; 100], 0);
        }
        let order: Vec<Class> = s.poll(0).into_iter().map(|o| o.class).collect();
        assert_eq!(order, vec![Class::Control, Class::Audio, Class::Retransmit, Class::VideoKey, Class::VideoDelta, Class::Bulk]);
    }

    #[test]
    fn a_keyframe_leaves_before_older_delta_frames_and_nothing_jumps_a_starved_class() {
        let mut s = sched(80_000); // 10 kB/s, 6 kB burst
        s.enqueue(Class::VideoDelta, vec![0; 5_000], 0);
        s.enqueue(Class::VideoKey, vec![1; 5_500], 0);
        s.enqueue(Class::Bulk, vec![2; 100], 0);
        let first = s.poll(0);
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].class, Class::VideoKey, "key before delta");
        assert_eq!(s.queued(Class::Bulk), 1, "bulk must not slip past a video frame waiting for tokens");
    }

    #[test]
    fn stale_video_is_dropped_and_stale_audio_never_exists_because_it_is_never_queued() {
        let mut s = sched(8_000); // starved
        s.enqueue(Class::VideoDelta, vec![0; 2_000], 0);
        s.enqueue(Class::VideoDelta, vec![0; 2_000], 0);
        assert!(s.poll(1_000).iter().all(|o| o.class != Class::VideoDelta || o.waited_ms <= 200), "nothing older than the deadline is sent");
        assert!(s.stats.dropped_stale[idx(Class::VideoDelta)] >= 1);
    }

    #[test]
    fn video_backlog_signal_rises_under_congestion_and_the_suggested_bitrate_follows_the_rate() {
        let mut s = sched(200_000); // 25 kB/s, 6 kB bucket
        assert_eq!(s.video_backlog_ms(0), 0);
        s.enqueue(Class::VideoKey, vec![0; 20_000], 0); // leaves at once, running up 14 kB of debt
        s.enqueue(Class::VideoDelta, vec![0; 1_200], 0); // must wait behind that debt
        assert_eq!(s.poll(0).len(), 1);
        s.poll(150);
        assert!(s.video_backlog_ms(150) >= 150, "the queued frame's wait is the congestion signal the encoder reads");
        assert_eq!(s.suggested_video_bps(32_000), (200_000 - 32_000) * 85 / 100);
        s.set_rate(1_000_000);
        assert!(s.suggested_video_bps(32_000) > 800_000);
        s.set_rate(0);
        assert_eq!(s.rate_bps(), 8_000, "a zero estimate must not stall the scheduler or divide by zero");
    }

    #[test]
    fn bulk_is_backpressured_not_dropped_and_memory_is_bounded() {
        let cfg = SchedulerConfig { max_bytes: [1_000; 6], ..Default::default() };
        let mut s = MediaScheduler::new(cfg, 0);
        assert_eq!(s.enqueue(Class::Bulk, vec![0; 800], 0), Enqueue::Queued);
        assert_eq!(s.enqueue(Class::Bulk, vec![0; 800], 0), Enqueue::Full, "caller must wait: nothing was lost");
        s.poll(10_000_000);
        assert_eq!(s.stats.dropped_stale[idx(Class::Bulk)], 0, "bulk is never dropped for age");
        assert_eq!(s.enqueue(Class::Bulk, vec![0; 800], 10_000_000), Enqueue::Queued, "and drains, freeing space");
    }

    #[test]
    fn an_item_larger_than_the_bucket_is_still_sent_paced_by_debt_never_starved() {
        // 450 kbps, 3 kB bucket; a 50 kB keyframe is 16x the bucket
        let mut s = MediaScheduler::new(SchedulerConfig { rate_bps: 450_000, burst_bytes: 3_000, ..Default::default() }, 0);
        s.enqueue(Class::VideoKey, vec![1; 50_000], 0);
        s.enqueue(Class::VideoDelta, vec![2; 1_200], 0);
        let first = s.poll(0);
        assert_eq!(first.len(), 1, "the keyframe leaves as soon as the bucket is full");
        assert_eq!(first[0].class, Class::VideoKey);
        // the debt (47 kB at 56 kB/s) delays what follows by ~0.84 s: pacing is preserved on average
        assert!(s.poll(500).is_empty(), "the next frame is still paying for the keyframe");
        assert!(s.poll(1_000).is_empty(), "the delta frame that waited a full second is stale: dropped, not sent late");
        assert_eq!(s.stats.dropped_stale[idx(Class::VideoDelta)], 1);
        s.enqueue(Class::VideoDelta, vec![3; 1_200], 1_000);
        let later = s.poll(1_000);
        assert_eq!(later.len(), 1, "a fresh frame goes out once the debt is paid");
        assert_eq!(later[0].class, Class::VideoDelta);
        // and nothing stays stuck however large the item is relative to the bucket
        let mut s = MediaScheduler::new(SchedulerConfig { rate_bps: 80_000, burst_bytes: 1_500, ..Default::default() }, 0);
        s.enqueue(Class::Bulk, vec![0; 200_000], 0);
        let mut sent = 0;
        for t in (0..60_000).step_by(100) {
            sent += s.poll(t).len();
        }
        assert_eq!(sent, 1, "a 200 kB chunk on a 10 kB/s link is delivered, not wedged");
    }

    #[test]
    fn arithmetic_is_total_for_extreme_times_and_rates() {
        let mut s = sched(u64::MAX);
        s.enqueue(Class::VideoKey, vec![0; 10], u64::MAX);
        let _ = s.poll(u64::MAX);
        let _ = s.poll(0); // time going backwards
        s.set_rate(1);
        let _ = s.poll(u64::MAX / 2);
    }

    /// Whatever arrives, the bytes leaving never exceed burst + rate × time + voice debt, and
    /// audio never waits.
    #[test]
    fn egress_never_exceeds_the_budget_under_random_load() {
        let mut x = 0x9E37_79B9_7F4A_7C15u64;
        let mut rnd = move || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        for _ in 0..40 {
            let rate = 100_000 + rnd() % 3_000_000;
            let mut s = sched(rate);
            let mut audio_bytes = 0u64;
            let horizon = 5_000u64;
            for t in 0..horizon {
                if t % 20 == 0 {
                    s.enqueue(Class::Audio, vec![0; 60 + (rnd() % 40) as usize], t);
                }
                for _ in 0..(rnd() % 3) {
                    let c = [Class::VideoKey, Class::VideoDelta, Class::Bulk, Class::Retransmit, Class::Control][(rnd() % 5) as usize];
                    s.enqueue(c, vec![0; (rnd() % 4_000) as usize], t);
                }
                for o in s.poll(t) {
                    if o.class == Class::Audio {
                        assert_eq!(o.waited_ms, 0);
                        audio_bytes += o.bytes.len() as u64;
                    }
                }
            }
            let total: u64 = s.stats.sent_bytes.iter().sum();
            let control: u64 = s.stats.sent_bytes[idx(Class::Control)];
            let budget = 6_000 + rate / 8 * horizon / 1_000 + audio_bytes + control + 1;
            assert!(total <= budget, "rate {rate}: sent {total} > budget {budget}");
        }
    }
}
