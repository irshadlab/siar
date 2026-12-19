//! Realtime call control (Part 29).
//!
//! A deterministic, I/O-free controller: it consumes frames, commands, media/transport/security
//! events and the clock, and produces [`Effect`]s. It never opens a socket, camera or microphone,
//! so every rule in the spec's Definition of Done (§272) is tested here under a simulated network
//! with a virtual clock, not hoped for on a device.

mod call;
mod call_rx;
mod manager;
pub mod admission;
pub mod negotiate;
pub mod policy;
pub mod security;
pub mod seq;
#[cfg(any(test, feature = "testkit"))]
pub mod testkit;
#[cfg(test)]
mod scenarios;
mod types;

pub use manager::{CallManager, DeviceDirectory, ManagerStats};
pub use admission::{PeerClass, RequestPolicy};
pub use policy::{BusyPolicy, CallPolicy};
pub use security::{CallSecurity, SecurityFailure};
pub use types::*;
