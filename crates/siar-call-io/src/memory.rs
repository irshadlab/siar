//! In-process link for deterministic tests: same trait, no sockets.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use siar_domain::DeviceId;
use tokio::sync::mpsc;

use crate::{CallLink, LinkError, LinkEvent};

#[derive(Default)]
pub struct Switch {
    inboxes: Mutex<HashMap<DeviceId, mpsc::Sender<LinkEvent>>>,
    /// While set, nothing is delivered (a network outage).
    pub down: AtomicBool,
    pub media_sent: AtomicU64,
    pub media_dropped: AtomicU64,
    /// Drop every Nth media datagram (0 = none).
    pub drop_every: AtomicU64,
}

pub struct MemoryLink {
    me: DeviceId,
    sw: Arc<Switch>,
    mtu: usize,
}

impl Switch {
    /// Tell both ends the connection between them ended (what a reset or idle timeout does).
    pub fn drop_connection(&self, a: DeviceId, b: DeviceId) {
        let inboxes = self.inboxes.lock().unwrap();
        if let Some(t) = inboxes.get(&a) {
            let _ = t.try_send(LinkEvent::Lost(b));
        }
        if let Some(t) = inboxes.get(&b) {
            let _ = t.try_send(LinkEvent::Lost(a));
        }
    }

    pub fn join(self: &Arc<Self>, device: DeviceId, mtu: usize) -> (MemoryLink, mpsc::Receiver<LinkEvent>) {
        let (tx, rx) = mpsc::channel(4096);
        self.inboxes.lock().unwrap().insert(device, tx);
        (MemoryLink { me: device, sw: self.clone(), mtu }, rx)
    }
}

#[async_trait]
impl CallLink for MemoryLink {
    async fn send_signal(&self, to: DeviceId, bytes: Vec<u8>) -> Result<(), LinkError> {
        if self.sw.down.load(Ordering::SeqCst) {
            return Err(LinkError::Send("network down".into()));
        }
        let tx = self.sw.inboxes.lock().unwrap().get(&to).cloned().ok_or(LinkError::UnknownDevice)?;
        tx.try_send(LinkEvent::Signal { from: self.me, bytes }).map_err(|e| LinkError::Send(e.to_string()))
    }

    async fn send_media(&self, to: DeviceId, datagram: Vec<u8>) -> Result<(), LinkError> {
        let n = self.sw.media_sent.fetch_add(1, Ordering::SeqCst) + 1;
        let every = self.sw.drop_every.load(Ordering::SeqCst);
        if self.sw.down.load(Ordering::SeqCst) || (every > 0 && n.is_multiple_of(every)) {
            self.sw.media_dropped.fetch_add(1, Ordering::SeqCst);
            return Ok(()); // datagrams vanish silently, like the real thing
        }
        let tx = self.sw.inboxes.lock().unwrap().get(&to).cloned().ok_or(LinkError::UnknownDevice)?;
        let _ = tx.try_send(LinkEvent::Media { from: self.me, datagram });
        Ok(())
    }

    async fn max_datagram(&self, to: DeviceId) -> Option<usize> {
        (!self.sw.down.load(Ordering::SeqCst) && self.sw.inboxes.lock().unwrap().contains_key(&to)).then_some(self.mtu)
    }
}
