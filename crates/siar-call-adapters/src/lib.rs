//! Adapters from the call controller to the workspace's existing identity and storage layers.
//!
//! * [`CallDirectory`]: who may ring, as `siar-call-core::DeviceDirectory`, and whose signatures
//!   to believe, as `siar-call-security::DeviceKeyDirectory`. Built on
//!   `siar-identity-multidevice::TrustedAccountStore`, which already refuses a forged directory,
//!   a rolled-back generation, and two conflicting directories at one generation (§56–57), so
//!   none of that is re-implemented here.
//! * [`CallStore`]: call history, missed calls and the crash journal, encrypted per record
//!   (`HistoryVault`) over `siar-storage`'s opaque `call_records` table.

mod directory;
mod store;

pub use directory::CallDirectory;
pub use store::{CallStore, StoreError};

#[cfg(test)]
mod tests;
