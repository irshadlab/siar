//! Wire form of the per-device delivery breakdown (see `siar_ui_state::MessageInfoState`).

use serde::{Deserialize, Serialize};
use siar_domain::{DeliveryState, DeviceId};
use siar_ui_state::DeviceDeliveryView;

/// At most this many open infos are synced (the window shows one; the cap bounds a misbehaving
/// client).
pub const MAX_OPEN_INFOS: usize = 4;
/// A contact has few devices; anything beyond this is cut rather than bloating a frame.
pub const MAX_DEVICES: usize = 16;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceDeliveryDto {
    pub device: Option<DeviceId>,
    pub state: DeliveryState,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageInfoDto {
    pub devices: Vec<DeviceDeliveryDto>,
}

impl MessageInfoDto {
    #[must_use]
    pub fn from_views(views: &[DeviceDeliveryView]) -> Self {
        Self {
            devices: views
                .iter()
                .take(MAX_DEVICES)
                .map(|v| DeviceDeliveryDto {
                    device: v.device,
                    state: v.state,
                })
                .collect(),
        }
    }

    #[must_use]
    pub fn to_views(&self) -> Vec<DeviceDeliveryView> {
        self.devices
            .iter()
            .take(MAX_DEVICES)
            .map(|d| DeviceDeliveryView {
                device: d.device,
                state: d.state,
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_round_trips_through_the_wire_encoding_and_is_bounded() {
        let views: Vec<_> = (0..40)
            .map(|i| DeviceDeliveryView {
                device: (i > 0).then(DeviceId::new),
                state: if i % 2 == 0 {
                    DeliveryState::Delivered
                } else {
                    DeliveryState::Sent
                },
            })
            .collect();
        let dto = MessageInfoDto::from_views(&views);
        assert_eq!(dto.devices.len(), MAX_DEVICES);
        let bytes = postcard::to_allocvec(&dto).unwrap();
        let back: MessageInfoDto = postcard::from_bytes(&bytes).unwrap();
        assert_eq!(back.to_views(), views[..MAX_DEVICES]);
        assert_eq!(
            back.to_views()[0].device,
            None,
            "the first device stays the first"
        );
    }
}
