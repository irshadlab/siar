//! # siar-ui-sync
//!
//! Lets a window mirror a core that lives in another process, **without**
//! serializing UI structs and without a second source of truth.
//!
//! * [`wire`] — explicit, versioned section types carrying *domain* data.
//! * [`engine`] — daemon side: capture → hash → delta, chunked and bounded.
//! * [`apply`] — window side: replay sections into the window's `Slices`,
//!   leaving selection/composer/filter/banner alone; gap detection.
//! * [`commands`] — the validated wire form of the commands the window sends.

pub mod apply;
pub mod auto_restart;
pub mod backup;
pub mod calls;
pub mod client;
pub mod commands;
pub mod engine;
pub mod groups;
pub mod link;
pub mod message_info;
pub mod profile;
pub mod restart;
pub mod search;
pub mod security;
pub mod server;
pub mod voice;
pub mod wire;

#[cfg(test)]
mod tests;

pub use apply::{apply_delta, apply_snapshot, ApplyError, ClientCursor, Verdict};
pub use auto_restart::{auto_restart_once, AutoRestart};
pub use backup::{create_backup, restore_backup};
pub use client::run_remote;
pub use commands::{WireCommand, WireCommandError};
pub use engine::{capture, SyncServer};
pub use restart::{restart_daemon, RestartError};
pub use server::UiSyncService;
pub use wire::{Section, SectionKey, SectionUpdate, SyncFrame, SYNC_TOPIC};
