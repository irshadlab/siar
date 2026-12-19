//! Product knobs. The protocol hardcodes none of these (§24): every value is policy.

use crate::admission::RequestPolicy;
use crate::negotiate::NegotiationPolicy;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BusyPolicy {
    /// Default (§22): a second call is answered Busy.
    SingleActive,
    /// Ring a waiting call; the user chooses reject / hold-and-answer / end-and-answer (§23).
    AllowCallWaiting,
}

#[derive(Debug, Clone)]
pub struct CallPolicy {
    pub ring_timeout_ms: u64,
    pub offer_ttl_ms: u64,
    /// Accepted → media actually flowing (§167): beyond this, media failure.
    pub connect_timeout_ms: u64,
    pub retransmit_ms: [u64; 5],
    pub heartbeat_ms: u64,
    pub liveness_timeout_ms: u64,
    /// Clamped to 5–15 s (§61).
    pub reconnect_grace_ms: u64,
    pub rekey_interval_ms: u64,
    /// If the app never confirms teardown, finish anyway after this long.
    pub teardown_timeout_ms: u64,
    /// How long an ended call keeps retransmitting its final message.
    pub linger_ms: u64,
    pub clock_skew_ms: u64,
    pub busy: BusyPolicy,
    pub request: RequestPolicy,
    /// Glare: fold the losing call into the winner instead of leaving two (§156).
    pub merge_glare: bool,
    pub max_calls: usize,
    pub negotiation: NegotiationPolicy,
    /// Request a keyframe on resume only if video was paused at least this long (§69).
    pub keyframe_resume_after_ms: u64,
}

impl Default for CallPolicy {
    fn default() -> Self {
        Self {
            ring_timeout_ms: 45_000,
            offer_ttl_ms: 60_000,
            connect_timeout_ms: 20_000,
            retransmit_ms: [500, 1_000, 2_000, 4_000, 8_000],
            heartbeat_ms: 5_000,
            liveness_timeout_ms: 15_000,
            reconnect_grace_ms: 12_000,
            rekey_interval_ms: 600_000,
            teardown_timeout_ms: 5_000,
            linger_ms: 20_000,
            clock_skew_ms: 120_000,
            busy: BusyPolicy::SingleActive,
            request: RequestPolicy::RingAnyone,
            merge_glare: true,
            max_calls: 4,
            negotiation: NegotiationPolicy::default(),
            keyframe_resume_after_ms: 2_000,
        }
    }
}

impl CallPolicy {
    pub fn grace_ms(&self) -> u64 {
        self.reconnect_grace_ms.clamp(5_000, 15_000)
    }
}
