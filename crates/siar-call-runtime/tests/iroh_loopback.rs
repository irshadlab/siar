//! A real call across real QUIC connections: two iroh endpoints on loopback, the call stack on
//! top (signed directory, authenticated endpoints, handshake, sealed media as datagrams), real
//! Opus and AV1. Nothing is simulated except that both ends are on one machine.

mod common;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::*;
use iroh::{EndpointAddr, EndpointId, SecretKey, TransportAddr};
use siar_call_core::*;
use siar_call_io::{endpoint_record, iroh_sink, CallLink, EndpointDirectory, IrohCallLink};
use siar_call_protocol::CallKind;
use siar_domain::DeviceId;
use siar_transport::{BlobStore, SiarEndpoint};
use tokio::sync::mpsc;

#[derive(Default)]
struct NoBlobs;
impl BlobStore for NoBlobs {
    fn get(&self, _: &[u8; 32]) -> Option<Vec<u8>> {
        None
    }
}

/// Authentication from the *real* signed directory; dialling addresses from the test (loopback
/// sockets, so nothing touches discovery or relays).
struct Endpoints {
    dir: Arc<siar_call_adapters::CallDirectory>,
    addrs: Mutex<HashMap<DeviceId, EndpointAddr>>,
}

impl EndpointDirectory for Endpoints {
    fn device_of(&self, ep: EndpointId) -> Option<DeviceId> {
        EndpointDirectory::device_of(&*self.dir, ep)
    }
    fn addr_of(&self, d: DeviceId) -> Option<EndpointAddr> {
        self.addrs.lock().unwrap().get(&d).cloned()
    }
}

fn direct(full: EndpointAddr) -> EndpointAddr {
    EndpointAddr::from_parts(full.id, full.addrs.into_iter().filter(|a| matches!(a, TransportAddr::Ip(_))))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_real_video_call_crosses_real_quic_connections_with_authenticated_endpoints() {
    let (ia, ib) = (Identity::new(), Identity::new());
    let (ka, kb) = (SecretKey::generate(), SecretKey::generate());
    // the signed directory is the only thing that says which endpoint belongs to which device
    let dir = directory_for(&[&ia, &ib], &[endpoint_record(ka.public()), endpoint_record(kb.public())]);
    let endpoints = Arc::new(Endpoints { dir: dir.clone(), addrs: Mutex::new(HashMap::new()) });

    let (sink_a, rx_a, stats_a) = iroh_sink(endpoints.clone(), 4096);
    let (sink_b, rx_b, _) = iroh_sink(endpoints.clone(), 4096);
    let blobs: Arc<dyn BlobStore> = Arc::new(NoBlobs);
    let (tx1, _r1) = mpsc::channel(4);
    let (tx2, _r2) = mpsc::channel(4);
    let ep_a = Arc::new(SiarEndpoint::bind_with_calls(ka, tx1, blobs.clone(), None, Some(sink_a)).await.expect("A binds"));
    let ep_b = Arc::new(SiarEndpoint::bind_with_calls(kb, tx2, blobs, None, Some(sink_b)).await.expect("B binds"));
    endpoints.addrs.lock().unwrap().insert(ia.device, direct(ep_a.addr()));
    endpoints.addrs.lock().unwrap().insert(ib.device, direct(ep_b.addr()));

    let link_a: Arc<dyn CallLink> = Arc::new(IrohCallLink::new(ep_a.clone(), endpoints.clone()));
    let link_b: Arc<dyn CallLink> = Arc::new(IrohCallLink::new(ep_b.clone(), endpoints.clone()));
    let dev_b = ib.device;
    let a = make_peer(&dir, ia, link_a.clone(), rx_a, 440.0, None);
    let b = make_peer(&dir, ib, link_b, rx_b, 1_000.0, None);

    let call = tokio::time::timeout(Duration::from_secs(20), a.handle.start_call(b.id.account, CallKind::Video)).await.unwrap().unwrap();
    let answered = tokio::time::timeout(Duration::from_secs(20), ring_and_accept(&b.handle)).await.expect("B was never rung over real QUIC");
    assert_eq!(answered, call);
    assert!(wait_state(&a.handle, call, CallState::Active, 20_000).await, "A never became Active");
    assert!(wait_state(&b.handle, call, CallState::Active, 20_000).await, "B never became Active");

    tokio::time::sleep(Duration::from_secs(4)).await;
    let mtu = link_a.max_datagram(dev_b).await.expect("datagrams are supported on the live path");
    assert!(mtu >= 1_000, "path datagram size {mtu}");

    let heard_by_b = b.dev.lock().unwrap().played.clone();
    let heard_by_a = a.dev.lock().unwrap().played.clone();
    assert!(heard_by_b.len() > 48_000 && heard_by_a.len() > 48_000, "audio flowed both ways ({} / {} samples)", heard_by_a.len(), heard_by_b.len());
    assert!(tone_strength(&heard_by_b, 440.0) > 0.5, "B hears A's tone through QUIC datagrams");
    assert!(tone_strength(&heard_by_a, 1_000.0) > 0.5, "A hears B's tone");
    for peer in [&a, &b] {
        let rendered = peer.dev.lock().unwrap().rendered;
        assert!(rendered >= 40, "only {rendered} video frames rendered across real QUIC in 4 s");
    }
    assert_eq!(stats_a.unattributed.load(std::sync::atomic::Ordering::Relaxed), 0, "every packet came from a directory-listed endpoint");

    a.handle.command(call, CallCommand::Hangup).await.unwrap();
    tokio::time::sleep(Duration::from_secs(3)).await;
    for peer in [&a, &b] {
        assert!(peer.handle.snapshot().await.is_empty(), "call ended on both sides");
        assert_eq!(peer.store().history().unwrap().0.len(), 1);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn traffic_from_an_endpoint_the_directory_does_not_list_is_dropped_not_attributed() {
    let (ia, ib) = (Identity::new(), Identity::new());
    let (ka, kb) = (SecretKey::generate(), SecretKey::generate());
    // B's directory entry carries a *different* endpoint id than the key B actually uses
    let other = SecretKey::generate().public();
    let dir = directory_for(&[&ia, &ib], &[endpoint_record(ka.public()), endpoint_record(other)]);
    let endpoints = Arc::new(Endpoints { dir: dir.clone(), addrs: Mutex::new(HashMap::new()) });
    let (sink_a, mut rx_a, stats_a) = iroh_sink(endpoints.clone(), 64);
    let (sink_b, _rx_b, _) = iroh_sink(endpoints.clone(), 64);
    let blobs: Arc<dyn BlobStore> = Arc::new(NoBlobs);
    let (t1, _r1) = mpsc::channel(4);
    let (t2, _r2) = mpsc::channel(4);
    let ep_a = Arc::new(SiarEndpoint::bind_with_calls(ka, t1, blobs.clone(), None, Some(sink_a)).await.unwrap());
    let ep_b = Arc::new(SiarEndpoint::bind_with_calls(kb, t2, blobs, None, Some(sink_b)).await.unwrap());
    endpoints.addrs.lock().unwrap().insert(ia.device, direct(ep_a.addr()));
    endpoints.addrs.lock().unwrap().insert(ib.device, direct(ep_b.addr()));
    // B dials A with a perfectly valid QUIC connection... from an endpoint no device owns
    let to_a = direct(ep_a.addr());
    ep_b.send_call_signal(to_a.clone(), b"hello from an unlisted endpoint").await.unwrap();
    ep_b.send_call_datagram(to_a, vec![1, 2, 3]).await.unwrap();
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(rx_a.try_recv().is_err(), "nothing from an unattributable endpoint reaches the call layer");
    assert!(stats_a.unattributed.load(std::sync::atomic::Ordering::Relaxed) >= 1);
}
