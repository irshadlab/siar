//! §178 Fuzzing: bundle header, inventory summary, ack summary, cancel,
//! broadcast descriptor, and the encounter protocol messages.
//!
//! [`fuzz_entry`] is the one function both the cargo-fuzz target
//! (`fuzz/fuzz_targets/dtn_wire.rs`) and the in-tree test call. Arbitrary bytes
//! may only ever produce `Err`/`None` or a value that survives a round trip;
//! never a panic, and (because every decoder bounds what it reads) never an
//! allocation beyond the documented limits.
//!
//! The strongest part is the session driver: bytes are read as a *stream* of
//! encounter messages fed to a session that is already in the exchange phase
//! with a known set of offered bundles, and the harness checks the property
//! that matters for privacy — a peer is only ever granted what we offered.

use std::collections::HashSet;

use siar_capability::descriptor::{
    CapabilityDescriptor, CapabilityParameters as P, CapabilityRequirement as R,
};
use siar_capability::dtn_extension as dtn;
use siar_capability::id::{CapabilityId, CapabilityNamespace as N};
use siar_capability::registry::CapabilityRegistry;
use siar_capability::set::CapabilitySet;
use siar_capability::version::CapabilityVersion;

use crate::ack::AckSummary;
use crate::bundle::DtnBundle;
use crate::cancel::BundleCancel;
use crate::encounter::{
    EncounterMessage, EncounterPolicy, EncounterSession, Event, PeerAuth, PROTOCOL_VERSION,
};
use crate::inventory::InventorySummary;
use crate::types::{BroadcastScope, BundleId};
use crate::validation::{validate_bundle, BundleValidationLimits};

fn d(code: u32, p: P) -> CapabilityDescriptor {
    CapabilityDescriptor::new(
        CapabilityId::new(N::Dtn, code),
        CapabilityVersion::new(1, 0),
        R::Optional,
        p,
    )
}

fn caps() -> Vec<CapabilityDescriptor> {
    vec![
        d(dtn::DIRECT_ONLY, P::None),
        d(dtn::MAX_BUNDLE_SIZE, P::U32(1 << 20)),
    ]
}

/// A session already in the exchange phase, having offered `offered`.
fn primed(auth: PeerAuth, offered: &[BundleId]) -> EncounterSession {
    let mut s = EncounterSession::new(
        CapabilitySet::from_descriptors(caps()).expect("static capability list"),
        CapabilityRegistry::new(),
        auth,
        EncounterPolicy {
            allow_opaque_to_unknown: true,
        },
    );
    s.on_remote(EncounterMessage::Hello {
        version: PROTOCOL_VERSION,
    })
    .expect("hello");
    s.on_remote(EncounterMessage::Capabilities {
        descriptors: caps(),
    })
    .expect("capabilities");
    s.on_remote(EncounterMessage::Inventory(InventorySummary::RecentIds(
        vec![],
    )))
    .expect("inventory");
    s.offer(offered.to_vec()).expect("offer");
    s
}

/// Decodes `T`, and if that works checks it survives a re-encode.
fn roundtrips<T>(data: &[u8]) -> Option<T>
where
    T: serde::Serialize + serde::de::DeserializeOwned + PartialEq + std::fmt::Debug,
{
    let v: T = postcard::from_bytes(data).ok()?;
    let again = postcard::to_allocvec(&v).expect("a decoded value re-encodes");
    let back: T = postcard::from_bytes(&again).expect("and decodes again");
    assert_eq!(back, v, "decode(encode(x)) == x");
    Some(v)
}

pub fn fuzz_entry(data: &[u8]) {
    // 1. Each wire type on its own.
    if let Some(b) = roundtrips::<DtnBundle>(data) {
        let _ = validate_bundle(
            &b,
            None,
            0,
            &BundleValidationLimits {
                max_wire_size_bytes: 1 << 20,
            },
        );
        let _ = b.is_expired(u64::MAX);
        let _ = b.clone().forwarded();
    }
    if let Some(s) = roundtrips::<InventorySummary>(data) {
        let _ = s.validate();
    }
    if let Some(a) = roundtrips::<AckSummary>(data) {
        let _ = a.clone().validated();
        let _ = a.len();
    }
    let _ = roundtrips::<BundleCancel>(data);
    let _ = roundtrips::<BroadcastScope>(data);
    let _ = roundtrips::<EncounterMessage>(data);

    // 2. A stream of encounter messages against a primed session.
    let offered: Vec<BundleId> = (0..4).map(|_| BundleId::new()).collect();
    let offered_set: HashSet<_> = offered.iter().copied().collect();
    for auth in [PeerAuth::Authenticated, PeerAuth::Unknown] {
        let mut session = primed(auth, &offered);
        let mut rest = data;
        for _ in 0..64 {
            let Ok((msg, tail)) = postcard::take_from_bytes::<EncounterMessage>(rest) else {
                break;
            };
            rest = tail;
            match session.on_remote(msg) {
                Ok(Event::Requested(ids)) => {
                    assert!(
                        ids.iter().all(|i| offered_set.contains(i)),
                        "a peer is only ever granted what was offered"
                    );
                }
                Ok(_) => {}
                Err(_) => {
                    assert_eq!(
                        session.phase(),
                        crate::encounter::Phase::Closed,
                        "a protocol error closes the session"
                    );
                    break;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bloom::BundleBloom;
    use crate::types::DtnPriority;

    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
        }
    }

    fn valid_corpus() -> Vec<Vec<u8>> {
        let ids: Vec<_> = (0..5).map(|_| BundleId::new()).collect();
        let mut bloom = BundleBloom::with_capacity(64, 0.01, 7);
        for i in &ids {
            bloom.insert(i);
        }
        [
            EncounterMessage::Hello { version: 1 },
            EncounterMessage::Capabilities {
                descriptors: caps(),
            },
            EncounterMessage::Inventory(InventorySummary::RecentIds(ids.clone())),
            EncounterMessage::Inventory(InventorySummary::Bloom(bloom)),
            EncounterMessage::Offer { ids: ids.clone() },
            EncounterMessage::Request { ids: ids.clone() },
            EncounterMessage::Stored { ids },
            EncounterMessage::Bye,
        ]
        .iter()
        .map(|m| postcard::to_allocvec(m).expect("encode"))
        .collect()
    }

    #[test]
    fn random_bytes_never_panic() {
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
        for _ in 0..30_000 {
            let len = (rng.next() % 400) as usize;
            let buf: Vec<u8> = (0..len).map(|_| rng.next() as u8).collect();
            fuzz_entry(&buf);
        }
    }

    #[test]
    fn mutated_valid_messages_never_panic_and_never_grant_more_than_was_offered() {
        let mut rng = Rng(42);
        for seed_msg in valid_corpus() {
            fuzz_entry(&seed_msg); // the unmodified message is handled too
            for _ in 0..4_000 {
                let mut b = seed_msg.clone();
                for _ in 0..=(rng.next() % 3) {
                    let i = (rng.next() as usize) % b.len();
                    match rng.next() % 3 {
                        0 => b[i] ^= 1 << (rng.next() % 8),
                        1 => b[i] = rng.next() as u8,
                        _ => {
                            b.truncate(i.max(1));
                        }
                    }
                }
                fuzz_entry(&b);
            }
        }
    }

    #[test]
    fn concatenated_message_streams_never_panic() {
        // A believable attack: a valid prelude followed by valid-looking requests.
        let corpus = valid_corpus();
        let mut rng = Rng(7);
        for _ in 0..5_000 {
            let mut stream = Vec::new();
            for _ in 0..(1 + rng.next() % 8) {
                stream.extend_from_slice(&corpus[(rng.next() as usize) % corpus.len()]);
            }
            fuzz_entry(&stream);
        }
    }

    #[test]
    fn hostile_length_prefixes_do_not_allocate_or_panic() {
        // A varint claiming ~4 billion ids, then nothing; and the same inside each message shape.
        for prefix in [&[0xffu8, 0xff, 0xff, 0xff, 0x0f][..], &[0xff; 24][..]] {
            fuzz_entry(prefix);
            for tag in 0u8..12 {
                let mut b = vec![tag];
                b.extend_from_slice(prefix);
                fuzz_entry(&b);
            }
        }
        let _ = DtnPriority::Normal; // keep the import honest across feature changes
    }
}
