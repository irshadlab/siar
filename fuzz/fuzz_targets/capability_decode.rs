//! §125: capability snapshots and advertisement descriptor lists. Arbitrary
//! bytes must only ever yield `Err` or a value that re-encodes and loads again;
//! never a panic or an unbounded allocation.
#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    siar_capability::fuzz_entry::fuzz_entry(data);
});
