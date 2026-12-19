//! `call/1`: the wire protocol of realtime calls (Part 29 §82–88, §12–38).
//!
//! Pure data: no state machine, no clocks, no I/O. Everything here is parsed from **untrusted
//! peers** (an unknown caller can send us an offer before we have agreed to anything), so:
//!
//! * every collection and string has a bound, enforced by [`CallFrame::decode`] *and* by
//!   `validate()` on the semantic types;
//! * frames are an envelope (`kind`, `required`, opaque payload) rather than one serde enum, so
//!   a peer speaking a newer minor version can add messages: an unknown *optional* kind is
//!   ignored, an unknown *required* kind yields a typed error (§84);
//! * identity on the wire is `CallId` (stable across reconnects), never a transport connection
//!   id (§4); a reconnect keeps the `CallId` and gets a new [`CallSessionId`] (§6);
//! * what a peer's *hardware* can do is deliberately absent (§34): only codecs travel.
//!
//! Authentication of `from` is the signalling channel's job (Part 28); the state machine
//! compares it with the authenticated peer and drops mismatches (§211).

mod body;
mod caps;
mod frame;
mod ids;

pub use body::*;
pub use caps::*;
pub use frame::*;
pub use ids::*;

pub const PROTOCOL_VERSION: u8 = 1;
/// Protocol name for the transport's ALPN / stream-type negotiation.
pub const PROTOCOL_NAME: &str = "call/1";
/// A frame is one datagram-sized control message; offers with full capability lists fit easily.
pub const MAX_FRAME_BYTES: usize = 8 * 1024;
