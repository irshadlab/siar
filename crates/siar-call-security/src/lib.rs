//! Cryptography of realtime calls (Part 29 §13, §27–30, §93, §101–103, §217–218).
//!
//! * [`provider`]: the signed, ephemeral-DH handshake, implementing `siar_call_core::CallSecurity`.
//! * [`keys`]: per-stream, per-direction keys; authenticated media frames; rekey; rebind.
//! * [`history`]: encrypted-at-rest call history.
//!
//! What this does *not* do: carry the frames (the media transport does), decide when to rekey
//! (the call controller does: `SecurityAction::Rekey`), or store keys anywhere durable (call
//! keys live in memory for the life of the call and are wiped on drop).

pub mod history;
pub mod keys;
pub mod provider;
pub mod window;

pub use history::{HistoryVault, VaultError};
pub use keys::{CallKeys, KeyError, OpenedFrame, Role};
pub use provider::{DeviceCallSecurity, DeviceKeyDirectory, HandshakeError};

#[cfg(test)]
mod tests_e2e;
#[cfg(test)]
mod tests_video;
