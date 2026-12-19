//! `call/1` over iroh (Part 29): signalling and media for realtime calls.
//!
//! * **Signalling** rides reliable unidirectional streams, one per frame, so a slow or lost
//!   message never blocks the next and QUIC retransmits for us. Every frame is length-limited
//!   *before* a buffer is reserved (`read_to_end(limit)`).
//! * **Media** rides QUIC datagrams: unreliable and unordered by design. Retransmission and
//!   reordering of video are the call layer's job (`siar-calls::repair`), where *what is worth
//!   resending* is known; the transport must not hide loss from it.
//! * Authentication of the peer is QUIC/TLS: `from` is the connection's verified endpoint id.
//!   Mapping an endpoint id to a *device* is the caller's job (the signed device directory lists
//!   each device's transport endpoints); this layer never guesses.
//!
//! Sinks are synchronous and must not block: a slow consumer drops datagrams (acceptable for
//! media) instead of building a queue inside the transport.

use std::sync::Arc;

use iroh::{
    endpoint::Connection,
    protocol::{AcceptError, ProtocolHandler},
    EndpointId,
};

/// Same name as `siar_call_protocol::PROTOCOL_NAME` (this crate sits below it).
pub const CALLS_ALPN: &[u8] = b"call/1";
/// Same as `siar_call_protocol::MAX_FRAME_BYTES`.
pub const CALL_SIGNAL_MAX: usize = 8 * 1024;

pub trait CallsSink: Send + Sync + 'static {
    fn on_signal(&self, from: EndpointId, frame: Vec<u8>);
    fn on_media(&self, from: EndpointId, datagram: Vec<u8>);
    /// The connection ended (closed, reset or timed out): the call layer decides what that means.
    fn on_connection_lost(&self, from: EndpointId);
}

#[derive(Clone)]
pub struct CallsProtocolHandler {
    sink: Arc<dyn CallsSink>,
}

impl std::fmt::Debug for CallsProtocolHandler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CallsProtocolHandler").finish_non_exhaustive()
    }
}

impl CallsProtocolHandler {
    pub fn new(sink: Arc<dyn CallsSink>) -> Self {
        Self { sink }
    }
}

/// Runs the receive loops of one connection until it ends. Used for accepted connections and for
/// connections we dialled.
pub(crate) async fn serve_call_connection(connection: Connection, sink: Arc<dyn CallsSink>) {
    let from = connection.remote_id();
    let streams = {
        let (connection, sink) = (connection.clone(), Arc::clone(&sink));
        tokio::spawn(async move {
            while let Ok(mut recv) = connection.accept_uni().await {
                let sink = Arc::clone(&sink);
                tokio::spawn(async move {
                    match recv.read_to_end(CALL_SIGNAL_MAX).await {
                        Ok(frame) => sink.on_signal(from, frame),
                        Err(e) => tracing::debug!(%from, error = %e, "call signalling stream dropped (over the limit or reset)"),
                    }
                });
            }
        })
    };
    while let Ok(datagram) = connection.read_datagram().await {
        sink.on_media(from, datagram.to_vec());
    }
    streams.abort();
    sink.on_connection_lost(from);
}

impl ProtocolHandler for CallsProtocolHandler {
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        serve_call_connection(connection, Arc::clone(&self.sink)).await;
        Ok(())
    }
}
