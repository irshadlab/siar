//! The network edge of calls (Part 29): the *only* place that touches sockets.
//!
//! * [`CallLink`]: what the call runtime needs from a network: reliable signalling frames,
//!   unreliable media datagrams, the current datagram size.
//! * [`IrohCallLink`]: that over `siar-transport` (iroh QUIC, ALPN `call/1`).
//! * **Authentication.** QUIC authenticates the peer's *endpoint id*; the signed device
//!   directory says which device owns which endpoint ([`EndpointDirectory`]). Traffic from an
//!   endpoint no active device owns is dropped, never attributed. The call layer then still
//!   verifies the device's signatures inside the handshake: two independent checks.
//! * [`memory`]: an in-process link for deterministic tests of everything above this layer.

pub mod memory;

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use iroh::{EndpointAddr, EndpointId};
use siar_call_adapters::CallDirectory;
use siar_domain::DeviceId;
use siar_transport::{CallsSink, SiarEndpoint};
use tokio::sync::mpsc;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkEvent {
    Signal { from: DeviceId, bytes: Vec<u8> },
    Media { from: DeviceId, datagram: Vec<u8> },
    /// The connection to this device ended: the call layer decides what that means.
    Lost(DeviceId),
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LinkError {
    #[error("no known transport endpoint for that device")]
    UnknownDevice,
    #[error("send failed: {0}")]
    Send(String),
}

#[async_trait]
pub trait CallLink: Send + Sync + 'static {
    async fn send_signal(&self, to: DeviceId, bytes: Vec<u8>) -> Result<(), LinkError>;
    async fn send_media(&self, to: DeviceId, datagram: Vec<u8>) -> Result<(), LinkError>;
    /// Largest media datagram the path carries now. `Some` also means "connected".
    async fn max_datagram(&self, to: DeviceId) -> Option<usize>;
}

/// Endpoint ↔ device mapping, from the signed directory.
pub trait EndpointDirectory: Send + Sync + 'static {
    fn device_of(&self, endpoint: EndpointId) -> Option<DeviceId>;
    fn addr_of(&self, device: DeviceId) -> Option<EndpointAddr>;
}

/// A call endpoint record in `DeviceDirectoryEntry::transport_endpoints` is the 32-byte iroh
/// endpoint id; addresses come from discovery.
pub fn endpoint_record(id: EndpointId) -> Vec<u8> {
    id.as_bytes().to_vec()
}

impl EndpointDirectory for CallDirectory {
    fn device_of(&self, endpoint: EndpointId) -> Option<DeviceId> {
        self.device_by_endpoint(endpoint.as_bytes())
    }
    fn addr_of(&self, device: DeviceId) -> Option<EndpointAddr> {
        let record = self.endpoints_of(device).into_iter().next()?;
        let bytes: [u8; 32] = record.try_into().ok()?;
        Some(EndpointAddr::from(EndpointId::from_bytes(&bytes).ok()?))
    }
}

#[derive(Default)]
pub struct SinkStats {
    pub unattributed: AtomicU64,
    pub dropped_full: AtomicU64,
}

struct IrohSink {
    dir: Arc<dyn EndpointDirectory>,
    tx: mpsc::Sender<LinkEvent>,
    stats: Arc<SinkStats>,
}

impl IrohSink {
    fn forward(&self, from: EndpointId, make: impl FnOnce(DeviceId) -> LinkEvent) {
        let Some(device) = self.dir.device_of(from) else {
            self.stats.unattributed.fetch_add(1, Ordering::Relaxed);
            return;
        };
        if self.tx.try_send(make(device)).is_err() {
            self.stats.dropped_full.fetch_add(1, Ordering::Relaxed); // a slow consumer sheds media, never blocks the transport
        }
    }
}

impl CallsSink for IrohSink {
    fn on_signal(&self, from: EndpointId, frame: Vec<u8>) {
        self.forward(from, |d| LinkEvent::Signal { from: d, bytes: frame });
    }
    fn on_media(&self, from: EndpointId, datagram: Vec<u8>) {
        self.forward(from, |d| LinkEvent::Media { from: d, datagram });
    }
    fn on_connection_lost(&self, from: EndpointId) {
        self.forward(from, LinkEvent::Lost);
    }
}

/// Build the sink to hand to `SiarEndpoint::bind_with_calls`, and the event stream for the runtime.
pub fn iroh_sink(dir: Arc<dyn EndpointDirectory>, capacity: usize) -> (Arc<dyn CallsSink>, mpsc::Receiver<LinkEvent>, Arc<SinkStats>) {
    let (tx, rx) = mpsc::channel(capacity);
    let stats = Arc::new(SinkStats::default());
    (Arc::new(IrohSink { dir, tx, stats: stats.clone() }), rx, stats)
}

pub struct IrohCallLink {
    ep: Arc<SiarEndpoint>,
    dir: Arc<dyn EndpointDirectory>,
}

impl IrohCallLink {
    pub fn new(ep: Arc<SiarEndpoint>, dir: Arc<dyn EndpointDirectory>) -> Self {
        Self { ep, dir }
    }
}

#[async_trait]
impl CallLink for IrohCallLink {
    async fn send_signal(&self, to: DeviceId, bytes: Vec<u8>) -> Result<(), LinkError> {
        let addr = self.dir.addr_of(to).ok_or(LinkError::UnknownDevice)?;
        self.ep.send_call_signal(addr, &bytes).await.map_err(|e| LinkError::Send(e.to_string()))
    }
    async fn send_media(&self, to: DeviceId, datagram: Vec<u8>) -> Result<(), LinkError> {
        let addr = self.dir.addr_of(to).ok_or(LinkError::UnknownDevice)?;
        self.ep.send_call_datagram(addr, datagram).await.map_err(|e| LinkError::Send(e.to_string()))
    }
    async fn max_datagram(&self, to: DeviceId) -> Option<usize> {
        self.ep.call_max_datagram(self.dir.addr_of(to)?).await
    }
}
