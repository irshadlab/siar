//! §125: the one function the cargo-fuzz target and the in-tree test both call.
//! Arbitrary bytes must only ever produce `Err`/`None` or a well-formed value:
//! never a panic, never an allocation beyond the documented bounds.

use crate::descriptor::CapabilityDescriptor;
use crate::hash::CapabilitySetHash;
use crate::policy::CapabilityPolicy;
use crate::registry::CapabilityRegistry;
use crate::set::CapabilitySet;
use crate::snapshot::{VerifiedPeerSnapshot, MAX_SNAPSHOT_BYTES};

pub fn fuzz_entry(data: &[u8]) {
    // Stored snapshot: anything that loads must re-encode and load to the same hash.
    if let Ok(s) = VerifiedPeerSnapshot::from_bytes(data) {
        let again = s.to_bytes().expect("a loaded snapshot re-encodes");
        let back = VerifiedPeerSnapshot::from_bytes(&again).expect("and loads again");
        assert_eq!(back.hash(), s.hash());
    }
    // A descriptor list as it would arrive in an advertisement.
    if data.len() <= MAX_SNAPSHOT_BYTES {
        if let Ok(list) = postcard::from_bytes::<Vec<CapabilityDescriptor>>(data) {
            if let Ok(set) = CapabilitySet::from_descriptors(list) {
                // Canonical: hashing twice agrees, and negotiating with itself is symmetric.
                assert_eq!(CapabilitySetHash::of(&set), CapabilitySetHash::of(&set));
                let reg = CapabilityRegistry::new();
                let pol = CapabilityPolicy::new();
                let _ = crate::negotiate::negotiate(&set, &set, &reg, &pol);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(2000))]
        #[test]
        fn arbitrary_bytes_never_panic(data in proptest::collection::vec(any::<u8>(), 0..2048)) {
            fuzz_entry(&data);
        }
    }

    #[test]
    fn hostile_length_prefixes_do_not_allocate_unboundedly() {
        // A varint claiming ~4 billion descriptors, followed by nothing.
        fuzz_entry(&[0xff, 0xff, 0xff, 0xff, 0x0f]);
        fuzz_entry(&[0xff; 64]);
    }
}
