//! §178: DTN wire types (bundle header, inventory/ack summaries, cancel,
//! broadcast descriptor, encounter messages). Arbitrary bytes must only yield
//! `Err` or a value that round-trips, and a peer must never be granted a
//! bundle that was not offered.
#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    siar_dtn_bundle::fuzz_entry::fuzz_entry(data);
});
