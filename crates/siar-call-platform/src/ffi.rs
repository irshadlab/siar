//! C ABI of the platform bridge, for the native shells (Swift on iOS, Kotlin through JNI on
//! Android). The shells do nothing but forward OS callbacks into [`siar_bridge_on_event`] and
//! drain [`siar_bridge_next_command`] to run what the bridge decided; every rule lives in
//! [`Bridge`], where it is tested.
//!
//! Stability: structs are `repr(C)`, plain integers and byte arrays only, no pointers inside, so a
//! shell can fill them from any language. Tag, kind, reason and route codes are fixed numbers
//! (see `include/siar_call_bridge.h`); never renumber. A panic can never cross the boundary.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::Mutex;

use siar_call_core::AudioRoute;
use siar_call_protocol::CallKind;
use siar_domain::AccountId;

use crate::{Bridge, OsCallId, OsCommand, OsEndReason, OsEvent};

/// Opaque handle. The Rust side of the app keeps using `inner` directly (`on_call`, `take_calls`)
/// while the shell holds the same object through the pointer.
pub struct SiarBridge {
    pub inner: Mutex<Bridge>,
}

impl SiarBridge {
    pub fn new() -> Self {
        Self { inner: Mutex::new(Bridge::new()) }
    }
}

impl Default for SiarBridge {
    fn default() -> Self {
        Self::new()
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct SiarOsEvent {
    pub tag: u32,
    pub os: [u8; 16],
    pub account: [u8; 16],
    pub token: u64,
    pub kind: u8,
    pub route: u8,
    /// held / muted / granted, depending on `tag`.
    pub flag: u8,
    pub microphone: u8,
    pub camera: u8,
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct SiarOsCommand {
    pub tag: u32,
    pub os: [u8; 16],
    pub account: [u8; 16],
    pub kind: u8,
    pub reason: u8,
    pub flag: u8,
    pub microphone: u8,
    pub camera: u8,
}

pub const EV_PUSH: u32 = 1;
pub const EV_USER_ANSWERED: u32 = 2;
pub const EV_USER_ENDED: u32 = 3;
pub const EV_SET_HELD: u32 = 4;
pub const EV_SET_MUTED: u32 = 5;
pub const EV_AUDIO_SESSION: u32 = 6;
pub const EV_ROUTE_CHANGED: u32 = 7;
pub const EV_PERMISSION_RESULT: u32 = 8;
pub const EV_START_CALL: u32 = 9;
pub const EV_PROVIDER_RESET: u32 = 10;

pub const CMD_REPORT_INCOMING: u32 = 1;
pub const CMD_UPDATE_INCOMING: u32 = 2;
pub const CMD_REPORT_OUTGOING_STARTED: u32 = 3;
pub const CMD_REPORT_CONNECTED: u32 = 4;
pub const CMD_REPORT_ENDED: u32 = 5;
pub const CMD_REPORT_HELD: u32 = 6;
pub const CMD_REPORT_MUTED: u32 = 7;
pub const CMD_REQUEST_PERMISSIONS: u32 = 8;
pub const CMD_POST_MISSED_CALL: u32 = 9;

/// `kind` value meaning "not known yet" in a command.
pub const KIND_NONE: u8 = 255;

fn kind_from(k: u8) -> Option<CallKind> {
    Some(match k {
        0 => CallKind::Audio,
        1 => CallKind::Video,
        2 => CallKind::ScreenShare,
        _ => return None,
    })
}

fn kind_code(k: CallKind) -> u8 {
    match k {
        CallKind::Audio => 0,
        CallKind::Video => 1,
        CallKind::ScreenShare => 2,
        CallKind::GroupAudio => 3,
        CallKind::GroupVideo => 4,
    }
}

fn route_from(r: u8) -> Option<AudioRoute> {
    Some(match r {
        0 => AudioRoute::Earpiece,
        1 => AudioRoute::Speaker,
        2 => AudioRoute::Bluetooth,
        3 => AudioRoute::Wired,
        _ => return None,
    })
}

fn reason_code(r: OsEndReason) -> u8 {
    match r {
        OsEndReason::Failed => 0,
        OsEndReason::RemoteEnded => 1,
        OsEndReason::Unanswered => 2,
        OsEndReason::AnsweredElsewhere => 3,
        OsEndReason::DeclinedElsewhere => 4,
    }
}

fn account_from(b: [u8; 16]) -> AccountId {
    AccountId::from_uuid(uuid::Uuid::from_bytes(b))
}

fn decode(e: &SiarOsEvent) -> Option<OsEvent> {
    let os = OsCallId(e.os);
    Some(match e.tag {
        EV_PUSH => OsEvent::PushReceived { os, token: e.token },
        EV_USER_ANSWERED => OsEvent::UserAnswered(os),
        EV_USER_ENDED => OsEvent::UserEnded(os),
        EV_SET_HELD => OsEvent::SetHeld(os, e.flag != 0),
        EV_SET_MUTED => OsEvent::SetMuted(os, e.flag != 0),
        EV_AUDIO_SESSION => OsEvent::AudioSession(e.flag != 0),
        EV_ROUTE_CHANGED => OsEvent::RouteChanged(route_from(e.route)?),
        EV_PERMISSION_RESULT => OsEvent::PermissionResult { microphone: e.microphone != 0, camera: e.camera != 0 },
        EV_START_CALL => OsEvent::StartCallRequested { os, peer: account_from(e.account), kind: kind_from(e.kind)? },
        EV_PROVIDER_RESET => OsEvent::ProviderReset,
        _ => return None,
    })
}

fn encode(c: OsCommand) -> SiarOsCommand {
    let mut o = SiarOsCommand { kind: KIND_NONE, ..Default::default() };
    match c {
        OsCommand::ReportIncoming { os, silent_placeholder, kind } => {
            o.tag = CMD_REPORT_INCOMING;
            o.os = os.0;
            o.flag = u8::from(silent_placeholder);
            o.kind = kind.map_or(KIND_NONE, kind_code);
        }
        OsCommand::UpdateIncoming { os, kind, from } => {
            o.tag = CMD_UPDATE_INCOMING;
            o.os = os.0;
            o.kind = kind_code(kind);
            o.account = *from.as_uuid().as_bytes();
        }
        OsCommand::ReportOutgoingStarted(os) => (o.tag, o.os) = (CMD_REPORT_OUTGOING_STARTED, os.0),
        OsCommand::ReportConnected(os) => (o.tag, o.os) = (CMD_REPORT_CONNECTED, os.0),
        OsCommand::ReportEnded(os, r) => (o.tag, o.os, o.reason) = (CMD_REPORT_ENDED, os.0, reason_code(r)),
        OsCommand::ReportHeld(os, on) => (o.tag, o.os, o.flag) = (CMD_REPORT_HELD, os.0, u8::from(on)),
        OsCommand::ReportMuted(os, on) => (o.tag, o.os, o.flag) = (CMD_REPORT_MUTED, os.0, u8::from(on)),
        OsCommand::RequestPermissions { microphone, camera } => {
            (o.tag, o.microphone, o.camera) = (CMD_REQUEST_PERMISSIONS, u8::from(microphone), u8::from(camera));
        }
        OsCommand::PostMissedCall(who) => (o.tag, o.account) = (CMD_POST_MISSED_CALL, *who.as_uuid().as_bytes()),
    }
    o
}

/// Returns an owned handle; release with [`siar_bridge_free`]. Never null.
#[unsafe(no_mangle)]
pub extern "C" fn siar_bridge_new() -> *mut SiarBridge {
    Box::into_raw(Box::new(SiarBridge::new()))
}

/// # Safety
/// `b` must be null or a pointer from [`siar_bridge_new`] not yet freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn siar_bridge_free(b: *mut SiarBridge) {
    if !b.is_null() {
        drop(unsafe { Box::from_raw(b) });
    }
}

/// Feed one OS event. Returns 0 on success, -1 for a null argument, -2 for an unknown or
/// malformed event (nothing is applied), -3 if the bridge panicked.
///
/// # Safety
/// `b` and `ev` must be null or valid for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn siar_bridge_on_event(b: *mut SiarBridge, now_ms: u64, ev: *const SiarOsEvent) -> i32 {
    let (Some(b), Some(ev)) = (unsafe { b.as_ref() }, unsafe { ev.as_ref() }) else { return -1 };
    let Some(event) = decode(ev) else { return -2 };
    catch_unwind(AssertUnwindSafe(|| {
        b.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner).on_os(now_ms, event);
        0
    }))
    .unwrap_or(-3)
}

/// Time passes (placeholder timeouts). Call about once a second while the app is alive.
///
/// # Safety
/// `b` must be null or valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn siar_bridge_poll(b: *mut SiarBridge, now_ms: u64) -> i32 {
    let Some(b) = (unsafe { b.as_ref() }) else { return -1 };
    catch_unwind(AssertUnwindSafe(|| {
        b.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner).poll(now_ms);
        0
    }))
    .unwrap_or(-3)
}

/// Pop the next command for the OS. Returns 1 and fills `out`, 0 if there is none, negative on error.
///
/// # Safety
/// `b` and `out` must be null or valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn siar_bridge_next_command(b: *mut SiarBridge, out: *mut SiarOsCommand) -> i32 {
    let (Some(b), false) = (unsafe { b.as_ref() }, out.is_null()) else { return -1 };
    catch_unwind(AssertUnwindSafe(|| {
        let mut g = b.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        match g.next_os() {
            Some(c) => {
                unsafe { *out = encode(c) };
                1
            }
            None => 0,
        }
    }))
    .unwrap_or(-3)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(tag: u32) -> SiarOsEvent {
        SiarOsEvent { tag, ..Default::default() }
    }

    unsafe fn drain(b: *mut SiarBridge) -> Vec<SiarOsCommand> {
        let mut v = Vec::new();
        let mut c = SiarOsCommand::default();
        while unsafe { siar_bridge_next_command(b, &mut c) } == 1 {
            v.push(c);
        }
        v
    }

    #[test]
    fn a_push_through_the_c_abi_produces_an_immediate_report_command() {
        unsafe {
            let b = siar_bridge_new();
            let e = SiarOsEvent { tag: EV_PUSH, os: [7; 16], token: 42, ..ev(EV_PUSH) };
            assert_eq!(siar_bridge_on_event(b, 1_000, &e), 0);
            let cmds = drain(b);
            assert_eq!(cmds.len(), 1);
            assert_eq!((cmds[0].tag, cmds[0].os, cmds[0].kind), (CMD_REPORT_INCOMING, [7; 16], KIND_NONE));
            // nothing left, and the placeholder times out through the same ABI
            assert!(drain(b).is_empty());
            assert_eq!(siar_bridge_poll(b, 1_000 + crate::PLACEHOLDER_TIMEOUT_MS), 0);
            let ended = drain(b);
            assert_eq!((ended[0].tag, ended[0].reason), (CMD_REPORT_ENDED, 2), "Unanswered");
            siar_bridge_free(b);
        }
    }

    #[test]
    fn commands_come_out_one_at_a_time_in_order_without_loss() {
        unsafe {
            let b = siar_bridge_new();
            for n in 0..5u8 {
                let e = SiarOsEvent { tag: EV_PUSH, os: [n + 1; 16], token: u64::from(n), ..ev(EV_PUSH) };
                siar_bridge_on_event(b, 0, &e);
            }
            let cmds = drain(b);
            assert_eq!(cmds.iter().map(|c| c.os[0]).collect::<Vec<_>>(), vec![1, 2, 3, 4, 5]);
            siar_bridge_free(b);
        }
    }

    #[test]
    fn bad_input_is_refused_not_applied_and_null_is_harmless() {
        unsafe {
            let b = siar_bridge_new();
            assert_eq!(siar_bridge_on_event(b, 0, &ev(9_999)), -2, "unknown tag");
            let bad_route = SiarOsEvent { route: 77, ..ev(EV_ROUTE_CHANGED) };
            assert_eq!(siar_bridge_on_event(b, 0, &bad_route), -2);
            let bad_kind = SiarOsEvent { kind: 9, ..ev(EV_START_CALL) };
            assert_eq!(siar_bridge_on_event(b, 0, &bad_kind), -2);
            assert!(drain(b).is_empty() && (*b).inner.lock().unwrap().os_calls() == 0);
            assert_eq!(siar_bridge_on_event(std::ptr::null_mut(), 0, &ev(EV_PROVIDER_RESET)), -1);
            assert_eq!(siar_bridge_on_event(b, 0, std::ptr::null()), -1);
            assert_eq!(siar_bridge_poll(std::ptr::null_mut(), 0), -1);
            assert_eq!(siar_bridge_next_command(b, std::ptr::null_mut()), -1);
            siar_bridge_free(std::ptr::null_mut());
            siar_bridge_free(b);
        }
    }

    #[test]
    fn the_abi_layout_is_pinned() {
        // a shell compiled against the header must keep working: changing these is an ABI break
        assert_eq!(std::mem::size_of::<SiarOsEvent>(), 56);
        assert_eq!(std::mem::size_of::<SiarOsCommand>(), 44);
        assert_eq!(std::mem::align_of::<SiarOsCommand>(), 4);
        assert_eq!(std::mem::align_of::<SiarOsEvent>(), 8);
    }
}
