//! The call coordinator (Part 29): everything between "the controller decided" and "bytes
//! left / a picture appeared".
//!
//! **Sans-I/O.** It owns no socket, camera, microphone or thread. Inputs are method calls
//! (a signalling datagram arrived, a media packet arrived, the user pressed hang up, time passed);
//! outputs are queues the application drains ([`Output`]). A desktop app, a test and a
//! deterministic simulation drive it identically, which is how it is verified.
//!
//! What it adds to `siar-call-core` (which only *decides*):
//! * **Key lifecycle** (`siar-call-security`): derive on accept, rebind on reconnect, ratchet on
//!   rekey with the previous epoch retired after a short overlap, wipe on revocation and at the
//!   end of the call; media is never sealed or opened with anything else.
//! * **Media egress**: sealing + the priority scheduler (`siar-calls::scheduler`), so voice
//!   leaves immediately and picture absorbs congestion.
//! * **Revalidation** after a reconnect against the device directory (Part 28).
//! * **Persistence**: encrypted history, missed calls and the crash journal, with retry when
//!   storage fails, and journal reconciliation at startup.
//! * **Teardown sequencing**: the controller's ordered steps go to the application; the call
//!   is only finalised when the application confirms resources are released.

mod coordinator;
pub mod video;

pub use coordinator::{Coordinator, CoordinatorConfig, MediaIn, Output, Sealed, SendError, UiEvent};
