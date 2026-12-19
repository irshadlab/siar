use serde::{Deserialize, Serialize};
use std::fmt;

macro_rules! id16 {
    ($name:ident) => {
        #[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        pub struct $name(pub [u8; 16]);

        impl $name {
            /// Random id from a v4 UUID (the same generator every other id in the workspace uses).
            pub fn random() -> Self {
                Self(*siar_domain::DeviceId::new().as_uuid().as_bytes())
            }
            pub const fn from_bytes(b: [u8; 16]) -> Self {
                Self(b)
            }
            pub const fn as_bytes(&self) -> &[u8; 16] {
                &self.0
            }
        }
        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{}({:02x}{:02x}{:02x}{:02x}..)", stringify!($name), self.0[0], self.0[1], self.0[2], self.0[3])
            }
        }
    };
}

// Total order on `CallId` is what glare resolution compares: lower wins (§155).
id16!(CallId);
id16!(CallSessionId);

/// Per-sender control sequence number (ordering, duplicate detection, §86).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default)]
pub struct CallControlSeq(pub u64);

/// Sender's call-state revision; every material state update increases it (§87).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default)]
pub struct CallRevision(pub u64);

/// Unix milliseconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Timestamp(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CallKind {
    Audio,
    Video,
    ScreenShare,
    GroupAudio,
    GroupVideo,
}

impl CallKind {
    /// v1 ships 1:1 calls (§271); group kinds parse but are refused with `Unsupported`.
    pub fn is_one_to_one(self) -> bool {
        matches!(self, CallKind::Audio | CallKind::Video | CallKind::ScreenShare)
    }
    pub fn wants_video(self) -> bool {
        matches!(self, CallKind::Video | CallKind::GroupVideo)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CallDirection {
    Incoming,
    Outgoing,
}

/// Logical stream identity inside a call (§79–80). The security layer binds it into every frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum StreamKind {
    Audio,
    Video,
    ScreenShare,
    Control,
}
