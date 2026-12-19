//! Media fragmentation: sealed frames are split into datagram-sized pieces before scheduling.
//!
//! Why this layer exists: (1) datagram transports carry ~1200 bytes, a keyframe is tens of kB;
//! (2) the egress scheduler can only interleave voice *between* packets, so a keyframe released
//! as one 9 kB packet holds the uplink for ~140 ms at 500 kbps and every voice packet behind it
//! waits. Fragments of ≤ MTU bound that to one fragment's serialization time (~20 ms).
//!
//! Header (8 bytes): `frame_id u32 BE | index u16 BE | count u16 BE`. A frame is lost if any
//! fragment is lost and not repaired; incomplete frames are discarded after a timeout and the
//! frame-level repair above (NACK / keyframe) takes over. Everything is bounded: a peer sending
//! fragments of frames that never complete cannot grow memory.

use std::collections::BTreeMap;

pub const HEADER_LEN: usize = 8;
pub const DEFAULT_MTU: usize = 1_200;
/// Upper bound on fragments per frame: 64 x ~1.2 kB = ~77 kB, well above any real call frame.
pub const MAX_FRAGMENTS: usize = 64;

/// Splits `wire` into datagrams of at most `mtu` bytes (including the header).
/// Returns `None` if the frame would need more than [`MAX_FRAGMENTS`] pieces.
pub fn fragment(frame_id: u32, wire: &[u8], mtu: usize) -> Option<Vec<Vec<u8>>> {
    let payload = mtu.checked_sub(HEADER_LEN).filter(|p| *p > 0)?;
    let count = wire.len().div_ceil(payload).max(1);
    if count > MAX_FRAGMENTS {
        return None;
    }
    Some(
        (0..count)
            .map(|i| {
                let chunk = &wire[(i * payload).min(wire.len())..((i + 1) * payload).min(wire.len())];
                let mut d = Vec::with_capacity(HEADER_LEN + chunk.len());
                d.extend_from_slice(&frame_id.to_be_bytes());
                d.extend_from_slice(&(i as u16).to_be_bytes());
                d.extend_from_slice(&(count as u16).to_be_bytes());
                d.extend_from_slice(chunk);
                d
            })
            .collect(),
    )
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct DefragStats {
    pub completed: u64,
    pub timed_out: u64,
    pub malformed: u64,
    pub duplicates: u64,
    pub evicted: u64,
}

struct Slot {
    count: usize,
    parts: Vec<Option<Vec<u8>>>,
    have: usize,
    bytes: usize,
    first_ms: u64,
}

pub struct Defragmenter {
    slots: BTreeMap<u32, Slot>,
    timeout_ms: u64,
    max_frames: usize,
    max_bytes: usize,
    held_bytes: usize,
    pub stats: DefragStats,
}

impl Defragmenter {
    pub fn new(timeout_ms: u64) -> Self {
        Self { slots: BTreeMap::new(), timeout_ms, max_frames: 64, max_bytes: 1 << 20, held_bytes: 0, stats: DefragStats::default() }
    }

    pub fn pending(&self) -> usize {
        self.slots.len()
    }

    /// Feed one datagram. Returns the whole frame when its last fragment arrives.
    pub fn push(&mut self, datagram: &[u8], now_ms: u64) -> Option<Vec<u8>> {
        if datagram.len() < HEADER_LEN {
            self.stats.malformed += 1;
            return None;
        }
        let id = u32::from_be_bytes(datagram[0..4].try_into().expect("4 bytes"));
        let idx = usize::from(u16::from_be_bytes([datagram[4], datagram[5]]));
        let count = usize::from(u16::from_be_bytes([datagram[6], datagram[7]]));
        if count == 0 || count > MAX_FRAGMENTS || idx >= count {
            self.stats.malformed += 1;
            return None;
        }
        let payload = &datagram[HEADER_LEN..];
        if count == 1 {
            self.stats.completed += 1;
            return Some(payload.to_vec()); // the common case (voice): no state at all
        }
        if let Some(s) = self.slots.get(&id) {
            if s.count != count {
                self.stats.malformed += 1; // same frame id, different shape: refuse, do not guess
                return None;
            }
        } else {
            self.make_room(now_ms);
            self.slots.insert(id, Slot { count, parts: vec![None; count], have: 0, bytes: 0, first_ms: now_ms });
        }
        let slot = self.slots.get_mut(&id).expect("just ensured");
        if slot.parts[idx].is_some() {
            self.stats.duplicates += 1;
            return None;
        }
        if self.held_bytes + payload.len() > self.max_bytes {
            self.stats.evicted += 1;
            return None;
        }
        slot.bytes += payload.len();
        self.held_bytes += payload.len();
        slot.parts[idx] = Some(payload.to_vec());
        slot.have += 1;
        if slot.have < slot.count {
            return None;
        }
        let slot = self.slots.remove(&id).expect("present");
        self.held_bytes -= slot.bytes;
        self.stats.completed += 1;
        Some(slot.parts.into_iter().flatten().flatten().collect())
    }

    fn make_room(&mut self, _now: u64) {
        while self.slots.len() >= self.max_frames {
            if let Some((&oldest, _)) = self.slots.iter().next() {
                if let Some(s) = self.slots.remove(&oldest) {
                    self.held_bytes -= s.bytes;
                    self.stats.evicted += 1;
                }
            }
        }
    }

    /// Discard frames that never completed.
    pub fn poll(&mut self, now_ms: u64) {
        let timeout = self.timeout_ms;
        let mut freed = 0;
        let mut dropped = 0;
        self.slots.retain(|_, s| {
            let keep = now_ms.saturating_sub(s.first_ms) < timeout;
            if !keep {
                freed += s.bytes;
                dropped += 1;
            }
            keep
        });
        self.held_bytes -= freed;
        self.stats.timed_out += dropped;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn data(n: usize) -> Vec<u8> {
        (0..n).map(|i| (i * 31 % 251) as u8).collect()
    }

    #[test]
    fn every_frame_size_roundtrips_and_no_datagram_exceeds_the_mtu() {
        for n in [0usize, 1, 100, 1_191, 1_192, 1_193, 2_384, 9_000, 50_000, 60_000] {
            let wire = data(n);
            let frags = fragment(7, &wire, DEFAULT_MTU).unwrap_or_else(|| panic!("{n} bytes must fit"));
            assert!(frags.iter().all(|f| f.len() <= DEFAULT_MTU), "size {n}");
            let mut d = Defragmenter::new(1_000);
            let mut out = None;
            for f in &frags {
                out = d.push(f, 0).or(out);
            }
            assert_eq!(out.as_deref(), Some(&wire[..]), "size {n}");
            assert_eq!(d.pending(), 0);
        }
    }

    #[test]
    fn single_fragment_frames_keep_no_state_and_reordering_and_duplicates_are_fine() {
        let mut d = Defragmenter::new(1_000);
        assert!(d.push(&fragment(1, b"voice", DEFAULT_MTU).unwrap()[0], 0).is_some());
        assert_eq!(d.pending(), 0);
        let wire = data(5_000);
        let mut frags = fragment(2, &wire, DEFAULT_MTU).unwrap();
        frags.reverse(); // arrive backwards
        let dup = frags[1].clone();
        let mut out = None;
        for (i, f) in frags.iter().enumerate() {
            if i == 2 {
                assert!(d.push(&dup, 0).is_none());
            }
            out = d.push(f, 0).or(out);
        }
        assert_eq!(out.unwrap(), wire);
        assert!(d.stats.duplicates >= 1);
    }

    #[test]
    fn a_frame_missing_a_fragment_is_dropped_after_the_timeout_and_frees_its_memory() {
        let mut d = Defragmenter::new(500);
        let frags = fragment(3, &data(6_000), DEFAULT_MTU).unwrap();
        for f in frags.iter().skip(1) {
            assert!(d.push(f, 0).is_none());
        }
        assert_eq!(d.pending(), 1);
        d.poll(499);
        assert_eq!(d.pending(), 1);
        d.poll(500);
        assert_eq!(d.pending(), 0);
        assert_eq!(d.stats.timed_out, 1);
        // the late fragment then starts a fresh (never-completing) slot, bounded like any other
        assert!(d.push(&frags[0], 600).is_none());
    }

    #[test]
    fn hostile_input_is_refused_and_memory_is_bounded() {
        let mut d = Defragmenter::new(1_000);
        assert!(d.push(&[1, 2, 3], 0).is_none()); // shorter than the header
        let bad_count = [0, 0, 0, 1, 0, 0, 0, 0];
        let bad_idx = [0, 0, 0, 1, 0, 5, 0, 3];
        let huge = [0, 0, 0, 1, 0, 0, 0xFF, 0xFF];
        for b in [&bad_count[..], &bad_idx[..], &huge[..]] {
            assert!(d.push(b, 0).is_none());
        }
        assert_eq!(d.stats.malformed, 4);
        // same frame id announcing two different shapes
        let mut a = fragment(9, &data(3_000), DEFAULT_MTU).unwrap();
        let mut b = fragment(9, &data(9_000), DEFAULT_MTU).unwrap();
        assert!(d.push(&a.remove(0), 0).is_none());
        assert!(d.push(&b.remove(1), 0).is_none());
        assert_eq!(d.stats.malformed, 5, "conflicting counts for one frame id");
        // a flood of never-completing frames cannot grow state without bound
        let mut flood = Defragmenter::new(10_000);
        for id in 0..10_000u32 {
            flood.push(&fragment(id, &data(2_400), DEFAULT_MTU).unwrap()[0], u64::from(id));
        }
        assert!(flood.pending() <= 64, "pending {}", flood.pending());
        // and a frame too big to fragment is refused up front
        assert!(fragment(1, &data(100_000), DEFAULT_MTU).is_none());
        assert!(fragment(1, &data(10), 8).is_none(), "an MTU with no room for payload");
    }

    #[test]
    fn random_datagrams_never_panic() {
        let mut x = 0x1234_5678_9ABC_DEF1u64;
        let mut d = Defragmenter::new(100);
        for t in 0..5_000u64 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            let len = (x % 40) as usize;
            let b: Vec<u8> = (0..len).map(|i| (x >> (i % 7 * 8)) as u8).collect();
            let _ = d.push(&b, t);
            if t % 50 == 0 {
                d.poll(t);
            }
        }
    }
}
