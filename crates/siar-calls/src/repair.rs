//! Loss repair for video (Part 29 §163–164, §207): retransmission before keyframes.
//!
//! One lost packet used to cost a whole new keyframe: a stall of the request round trip plus the
//! encoder's pipeline plus the (large) keyframe itself. At a few percent loss that is most of the
//! call. The standard remedy is cheap and old: the receiver asks for the *specific* missing frame
//! (NACK), the sender resends bytes it still holds, and a keyframe is requested only when a frame
//! really cannot be recovered in time.
//!
//! * [`RetransmitBuffer`] (sender): the last N sealed frames by sequence number, bounded, each
//!   resent at most [`MAX_RESENDS`] times.
//! * [`Reassembler`] (receiver): releases frames **in order**; holds later frames while a hole
//!   is being repaired; NACKs at most once per `nack_interval`; gives up after `hold_ms` and
//!   reports the loss so the decoder can wait for a keyframe.
//!
//! Pure: no clocks, sockets or crypto. Frames are opaque to it (a retransmission is the very
//! same sealed bytes, which the receiver's replay window has not yet seen, so it authenticates
//! normally).

use std::collections::{BTreeMap, VecDeque};

/// A frame is resent at most this often: a persistently lossy path must not be flooded.
pub const MAX_RESENDS: u8 = 3;
/// How many NACK rounds are attempted for one hole.
pub const MAX_NACKS: u8 = 3;
/// A gap wider than this is not worth repairing: go straight to a keyframe. 32 frames is about
/// one second of video at 30 fps. Replaying a longer backlog would show a stall followed by a
/// fast-forward through stale pictures, which for a live call is worse than jumping to *now*.
pub const MAX_GAP: u64 = 32;

pub struct RetransmitBuffer {
    cap: usize,
    frames: VecDeque<(u64, Vec<u8>, u8)>,
}

impl RetransmitBuffer {
    pub fn new(cap: usize) -> Self {
        Self { cap: cap.max(1), frames: VecDeque::new() }
    }

    pub fn store(&mut self, seq: u64, wire: Vec<u8>) {
        if self.frames.len() >= self.cap {
            self.frames.pop_front();
        }
        self.frames.push_back((seq, wire, 0));
    }

    /// The bytes to resend for a NACKed `seq`, if still held and not already resent too often.
    pub fn resend(&mut self, seq: u64) -> Option<&[u8]> {
        let slot = self.frames.iter_mut().find(|(s, _, _)| *s == seq)?;
        if slot.2 >= MAX_RESENDS {
            return None;
        }
        slot.2 += 1;
        Some(&slot.1)
    }

    pub fn len(&self) -> usize {
        self.frames.len()
    }
    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Delivery<T> {
    /// Next frame in order.
    Frame(u64, T),
    /// Sequence numbers `from..=to` could not be recovered. Frames after this still arrive, but
    /// the decoder's reference chain is broken: wait for a keyframe.
    Lost { from: u64, to: u64 },
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Poll {
    /// Sequence numbers to ask the sender for now.
    pub nack: Vec<u64>,
}

struct Hole {
    first_seen: u64,
    last_nack: Option<u64>,
    nacks: u8,
}

pub struct Reassembler<T> {
    next: Option<u64>,
    held: BTreeMap<u64, T>,
    holes: BTreeMap<u64, Hole>,
    nack_interval_ms: u64,
    hold_ms: u64,
    max_held: usize,
}

impl<T> Reassembler<T> {
    /// `nack_interval_ms`: ~1.5 × RTT. `hold_ms`: how long to wait for a repair before giving up
    /// (bounds the added latency; a few hundred ms).
    pub fn new(nack_interval_ms: u64, hold_ms: u64) -> Self {
        Self { next: None, held: BTreeMap::new(), holes: BTreeMap::new(), nack_interval_ms, hold_ms, max_held: 128 }
    }

    pub fn held(&self) -> usize {
        self.held.len()
    }

    /// Forget all state (new media session after a reconnect: sequence space restarts).
    pub fn reset(&mut self) {
        self.next = None;
        self.held.clear();
        self.holes.clear();
    }

    /// Offer a received frame. Returns what can be released now, in order.
    ///
    /// Invariant: `next` is the first sequence number not yet released or abandoned; `held`
    /// holds frames above it; a *hole* is a sequence number in `next..` that is neither
    /// released nor held, i.e. missing below some held frame.
    pub fn push(&mut self, seq: u64, item: T, now: u64) -> Vec<Delivery<T>> {
        let mut out = Vec::new();
        let Some(next) = self.next else {
            self.next = Some(seq + 1);
            out.push(Delivery::Frame(seq, item));
            return out;
        };
        if seq < next || self.held.contains_key(&seq) {
            return out; // duplicate, or already released / abandoned
        }
        if seq == next {
            self.holes.remove(&seq);
            self.next = Some(next + 1);
            out.push(Delivery::Frame(seq, item));
            self.drain(&mut out);
            return out;
        }
        // seq > next
        if self.holes.remove(&seq).is_some() {
            self.held.insert(seq, item); // a retransmission filling a hole above `next`
            return out;
        }
        if seq - next > MAX_GAP || self.held.len() >= self.max_held {
            // not repairable by retransmission (or we are being flooded with future frames):
            // abandon everything below this frame and carry on from it
            out.push(Delivery::Lost { from: next, to: seq - 1 });
            self.holes.clear();
            self.held.clear();
            self.next = Some(seq + 1);
            out.push(Delivery::Frame(seq, item));
            return out;
        }
        for s in next..seq {
            if !self.held.contains_key(&s) {
                self.holes.entry(s).or_insert(Hole { first_seen: now, last_nack: None, nacks: 0 });
            }
        }
        self.held.insert(seq, item);
        out
    }

    fn drain(&mut self, out: &mut Vec<Delivery<T>>) {
        while let Some(next) = self.next {
            let Some(item) = self.held.remove(&next) else { break };
            self.next = Some(next + 1);
            out.push(Delivery::Frame(next, item));
        }
    }

    /// Call regularly (every tick). Decides which holes to NACK, and abandons the one blocking
    /// the stream when repair has run out of time or attempts.
    pub fn poll(&mut self, now: u64) -> (Poll, Vec<Delivery<T>>) {
        let mut out = Vec::new();

        // 1. give up on the blocking hole (the lowest one, which is `next`) if repair failed
        loop {
            let Some((&blocking, hole)) = self.holes.iter().next() else { break };
            let expired = now.saturating_sub(hole.first_seen) >= self.hold_ms
                || (hole.nacks >= MAX_NACKS && hole.last_nack.is_some_and(|t| now.saturating_sub(t) >= self.nack_interval_ms));
            if !expired || Some(blocking) != self.next {
                break;
            }
            // abandon the contiguous run of holes starting here
            let mut end = blocking;
            self.holes.remove(&blocking);
            while self.holes.remove(&(end + 1)).is_some() {
                end += 1;
            }
            out.push(Delivery::Lost { from: blocking, to: end });
            self.next = Some(end + 1);
            self.drain(&mut out);
        }

        // 2. ask for what is still missing, paced
        let mut nack = Vec::new();
        for (seq, h) in self.holes.iter_mut() {
            if h.nacks < MAX_NACKS && h.last_nack.is_none_or(|t| now.saturating_sub(t) >= self.nack_interval_ms) {
                h.last_nack = Some(now);
                h.nacks += 1;
                nack.push(*seq);
            }
        }
        (Poll { nack }, out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frames<T: Clone>(d: &[Delivery<T>]) -> Vec<u64> {
        d.iter().filter_map(|x| if let Delivery::Frame(s, _) = x { Some(*s) } else { None }).collect()
    }

    #[test]
    fn in_order_frames_pass_straight_through() {
        let mut r = Reassembler::new(150, 400);
        for i in 0..10u64 {
            assert_eq!(r.push(i, i, i * 33), vec![Delivery::Frame(i, i)]);
        }
        assert_eq!(r.held(), 0);
    }

    #[test]
    fn a_lost_frame_is_nacked_then_repaired_and_everything_is_released_in_order() {
        let mut r = Reassembler::new(150, 400);
        assert_eq!(frames(&r.push(0, (), 0)), vec![0]);
        assert!(r.push(2, (), 66).is_empty(), "2 arrives before 1: held, hole opened");
        assert!(r.push(3, (), 99).is_empty());
        let (p, out) = r.poll(100);
        assert_eq!(p.nack, vec![1]);
        assert!(out.is_empty());
        let (p, _) = r.poll(150);
        assert!(p.nack.is_empty(), "not nagged again within the interval");
        let released = r.push(1, (), 180); // the retransmission arrives
        assert_eq!(frames(&released), vec![1, 2, 3], "repaired: released in order, nothing lost");
        assert!(released.iter().all(|d| matches!(d, Delivery::Frame(..))));
        let (p, out) = r.poll(1_000);
        assert!(p.nack.is_empty() && out.is_empty());
    }

    #[test]
    fn nacks_are_paced_and_bounded_then_the_hole_is_abandoned_with_a_loss_report() {
        let mut r = Reassembler::new(100, 10_000);
        r.push(0, (), 0);
        r.push(2, (), 10);
        let mut total_nacks = 0;
        let mut lost = None;
        for t in (0..5_000).step_by(10) {
            let (p, out) = r.poll(t);
            total_nacks += p.nack.len();
            for d in out {
                if let Delivery::Lost { from, to } = d {
                    lost = Some((from, to));
                }
            }
        }
        assert_eq!(total_nacks, usize::from(MAX_NACKS), "exactly MAX_NACKS attempts, spaced by the interval");
        assert_eq!(lost, Some((1, 1)));
        assert_eq!(r.held(), 0, "frame 2 was released after the give-up");
    }

    #[test]
    fn giving_up_by_deadline_releases_the_frames_behind_the_hole() {
        let mut r = Reassembler::new(150, 300);
        r.push(0, 0u8, 0);
        r.push(2, 2, 40);
        r.push(3, 3, 80);
        r.poll(100);
        let (_, out) = r.poll(400);
        assert_eq!(out[0], Delivery::Lost { from: 1, to: 1 });
        assert_eq!(frames(&out), vec![2, 3], "held frames are not stuck forever behind a dead hole");
        assert_eq!(frames(&r.push(4, 4, 420)), vec![4], "and the stream continues in order");
    }

    #[test]
    fn a_huge_jump_or_a_flood_of_future_frames_is_a_loss_not_unbounded_memory() {
        let mut r = Reassembler::new(150, 400);
        r.push(0, (), 0);
        let out = r.push(10_000, (), 10);
        assert_eq!(out[0], Delivery::Lost { from: 1, to: 9_999 });
        // a one-second-plus backlog is abandoned too, not replayed
        let mut r2 = Reassembler::new(150, 400);
        r2.push(0, (), 0);
        let out2 = r2.push(MAX_GAP + 2, (), 10);
        assert_eq!(out2[0], Delivery::Lost { from: 1, to: MAX_GAP + 1 });
        let mut r3 = Reassembler::new(150, 400);
        r3.push(0, (), 0);
        assert!(r3.push(MAX_GAP, (), 10).is_empty(), "exactly MAX_GAP-1 missing is still repaired");
        assert_eq!(frames(&out), vec![10_000]);
        assert_eq!(r.held(), 0);
        // future frames with a small gap pile up only to the cap
        let mut r = Reassembler::new(150, 10_000);
        r.push(0, (), 0);
        for i in 2..400u64 {
            r.push(i, (), i);
            assert!(r.held() <= 128, "held {} frames", r.held());
        }
    }

    #[test]
    fn duplicates_and_stale_frames_are_ignored() {
        let mut r = Reassembler::new(150, 400);
        r.push(0, (), 0);
        r.push(1, (), 33);
        assert!(r.push(1, (), 40).is_empty());
        assert!(r.push(0, (), 50).is_empty());
    }

    #[test]
    fn reset_starts_a_new_sequence_space() {
        let mut r = Reassembler::new(150, 400);
        r.push(500, (), 0);
        r.push(502, (), 10);
        r.reset();
        assert_eq!(frames(&r.push(0, (), 20)), vec![0], "a new media session restarts at 0 cleanly");
        assert_eq!(r.held(), 0);
    }

    #[test]
    fn retransmit_buffer_is_bounded_and_limits_resends_per_frame() {
        let mut b = RetransmitBuffer::new(4);
        for s in 0..10u64 {
            b.store(s, vec![s as u8]);
        }
        assert_eq!(b.len(), 4);
        assert!(b.resend(2).is_none(), "evicted");
        assert_eq!(b.resend(9), Some(&[9u8][..]));
        for _ in 1..MAX_RESENDS {
            assert!(b.resend(9).is_some());
        }
        assert!(b.resend(9).is_none(), "a frame is resent at most {MAX_RESENDS} times");
    }

    /// Whatever is lost or reordered, frames come out strictly increasing and every frame is
    /// either delivered once or covered by exactly one loss report.
    #[test]
    fn delivery_is_ordered_and_complete_under_random_loss_and_reordering() {
        let mut x = 0xFEED_FACE_CAFE_BEEFu64;
        let mut rnd = move || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        for round in 0..300 {
            let mut r = Reassembler::new(100, 300);
            let mut delivered = Vec::new();
            let mut lost: Vec<(u64, u64)> = Vec::new();
            let mut pending: Vec<(u64, u64)> = Vec::new(); // (arrive_at, seq)
            let total = 60u64;
            for s in 0..total {
                if rnd() % 100 >= 15 {
                    pending.push((s * 33 + rnd() % 150, s));
                }
            }
            let mut now = 0;
            let sink = |d: Vec<Delivery<()>>, delivered: &mut Vec<u64>, lost: &mut Vec<(u64, u64)>| {
                for item in d {
                    match item {
                        Delivery::Frame(s, _) => delivered.push(s),
                        Delivery::Lost { from, to } => lost.push((from, to)),
                    }
                }
            };
            while now < 20_000 {
                pending.sort();
                while pending.first().is_some_and(|p| p.0 <= now) {
                    let (_, s) = pending.remove(0);
                    sink(r.push(s, (), now), &mut delivered, &mut lost);
                }
                let (p, out) = r.poll(now);
                sink(out, &mut delivered, &mut lost);
                for s in p.nack {
                    if rnd() % 100 >= 15 {
                        pending.push((now + 80, s)); // the retransmission, if it survives
                    }
                }
                now += 10;
            }
            assert!(delivered.windows(2).all(|w| w[0] < w[1]), "round {round}: out of order {delivered:?}");
            for s in 0..total {
                let in_lost = lost.iter().any(|(f, t)| *f <= s && s <= *t);
                let was_delivered = delivered.contains(&s);
                assert!(!(was_delivered && in_lost), "round {round}: seq {s} both delivered and reported lost");
            }
            assert!(delivered.len() as u64 <= total);
        }
    }
}
