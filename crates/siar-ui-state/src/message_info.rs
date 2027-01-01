//! "Message info": where one sent message stands on each of the contact's devices.
//!
//! On demand, not per message: the window asks for one message, the daemon fills this in and keeps
//! it current while it is open, and drops it when the window closes it. `by_message` is synced
//! from the daemon; `open` is the window's own choice of which message to show and is never
//! overwritten by a sync frame.

use std::collections::HashMap;

use siar_domain::{DeliveryState, DeviceId, MessageId};

/// One device's view of a message. `device: None` is the contact's first device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeviceDeliveryView {
    pub device: Option<DeviceId>,
    pub state: DeliveryState,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MessageInfoState {
    open: Option<MessageId>,
    by_message: HashMap<MessageId, Vec<DeviceDeliveryView>>,
}

impl MessageInfoState {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The message the window is showing, if any.
    #[must_use]
    pub fn opened(&self) -> Option<MessageId> {
        self.open
    }

    pub fn open(&mut self, message: MessageId) {
        self.open = Some(message);
    }

    /// Close the panel and forget what was loaded for it.
    pub fn close(&mut self) {
        if let Some(m) = self.open.take() {
            self.by_message.remove(&m);
        }
    }

    pub fn set(&mut self, message: MessageId, devices: Vec<DeviceDeliveryView>) {
        self.by_message.insert(message, devices);
    }

    pub fn forget(&mut self, message: MessageId) {
        self.by_message.remove(&message);
    }

    /// Drop everything the daemon sent (a full sync frame), keeping the window's own selection.
    pub fn clear_synced(&mut self) {
        self.by_message.clear();
    }

    #[must_use]
    pub fn get(&self, message: MessageId) -> Option<&[DeviceDeliveryView]> {
        self.by_message.get(&message).map(Vec::as_slice)
    }

    pub fn iter(&self) -> impl Iterator<Item = (MessageId, &[DeviceDeliveryView])> {
        self.by_message.iter().map(|(m, d)| (*m, d.as_slice()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view(state: DeliveryState) -> DeviceDeliveryView {
        DeviceDeliveryView {
            device: None,
            state,
        }
    }

    #[test]
    fn closing_forgets_what_was_loaded_and_a_sync_reset_keeps_the_selection() {
        let (a, b) = (MessageId::new(), MessageId::new());
        let mut s = MessageInfoState::new();
        s.open(a);
        s.set(a, vec![view(DeliveryState::Sent)]);
        s.set(b, vec![view(DeliveryState::Read)]);
        s.clear_synced();
        assert_eq!(s.opened(), Some(a), "a reconnect must not close the panel");
        assert!(s.get(a).is_none() && s.get(b).is_none());
        s.set(a, vec![view(DeliveryState::Delivered)]);
        s.close();
        assert_eq!((s.opened(), s.get(a)), (None, None));
    }
}
