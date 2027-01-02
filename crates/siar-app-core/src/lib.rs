//! # siar-app-core
//!
//! The application core, extracted from `apps/desktop` so it no longer drags
//! a GUI toolkit along. It takes an `Arc<StateHub>` (from `siar-ui-model`)
//! and a command channel; *who* drives those — a Slint window, a daemon, an
//! end-to-end test — is the host's business.

mod attach;
pub mod bootstrap;
pub mod contact_devices;
pub mod copy_tracking;
pub mod core;
pub mod delegation_chain;
mod group_devices;
mod history;
mod host;
mod link_flow;
pub mod linking;
pub use link_flow::{LinkOfferView, PendingLinkView};
mod peers;
pub use peers::conversation_for;
mod audit;
mod emergency;
pub mod group_history;
mod group_unread;
pub mod power_gate;
mod read_marks;
mod search;
mod security_log;
mod verification;

#[cfg(test)]
mod e2e_test;

#[cfg(feature = "calls")]
pub mod calls;
#[cfg(feature = "calls")]
pub mod voice;
