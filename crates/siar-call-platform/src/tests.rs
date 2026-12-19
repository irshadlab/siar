use super::*;
use siar_call_core::{CallEndReason, MissedCallEvent};
use siar_call_protocol::Timestamp;

fn os(n: u8) -> OsCallId {
    OsCallId([n; 16])
}

fn incoming(call: CallId, silent: bool) -> UiEvent {
    UiEvent::Incoming { call, from: AccountId::new(), kind: CallKind::Video, silent, waiting: false }
}

fn fresh() -> OsCallId {
    OsCallId([0xEE; 16])
}

#[test]
fn a_push_is_reported_to_the_os_in_the_same_step_before_anything_is_known() {
    let mut b = Bridge::new();
    b.on_os(0, OsEvent::PushReceived { os: os(1), token: 7 });
    assert_eq!(b.take_os(), vec![OsCommand::ReportIncoming { os: os(1), silent_placeholder: false, kind: None }], "reported immediately: iOS kills the app otherwise");
    assert!(b.take_calls().is_empty(), "nothing has been asked of the call layer yet");
    assert_eq!(b.os_calls(), 1);
}

#[test]
fn a_retried_push_is_reported_to_the_os_but_never_rings_a_second_time() {
    let mut b = Bridge::new();
    b.on_os(0, OsEvent::PushReceived { os: os(1), token: 7 });
    assert_eq!(b.take_os().len(), 1);
    // retry while the first is still ringing: iOS still needs a report; the user must not see two
    b.on_os(5, OsEvent::PushReceived { os: os(2), token: 7 });
    assert_eq!(b.take_os(), vec![OsCommand::ReportIncoming { os: os(2), silent_placeholder: false, kind: None }, OsCommand::ReportEnded(os(2), OsEndReason::Unanswered)]);
    assert_eq!(b.os_calls(), 1, "only the original is a live call");
    // the user dismisses the original; a late retry must not bring it back
    b.on_os(10, OsEvent::UserEnded(os(1)));
    b.on_os(20, OsEvent::PushReceived { os: os(3), token: 7 });
    assert!(b.take_os().contains(&OsCommand::ReportEnded(os(3), OsEndReason::Unanswered)));
    assert_eq!(b.os_calls(), 0);
    // after the memory expires the same token is a new call
    b.poll(20 + TOKEN_MEMORY_MS + 1);
    b.on_os(20 + TOKEN_MEMORY_MS + 2, OsEvent::PushReceived { os: os(4), token: 7 });
    assert_eq!(b.take_os(), vec![OsCommand::ReportIncoming { os: os(4), silent_placeholder: false, kind: None }]);
    assert_eq!(b.os_calls(), 1);
}

#[test]
fn the_real_offer_binds_to_the_placeholder_and_never_reports_a_second_call() {
    let mut b = Bridge::new();
    b.on_os(0, OsEvent::PushReceived { os: os(1), token: 1 });
    b.take_os();
    let call = CallId::random();
    b.on_call(100, &incoming(call, false), fresh);
    let out = b.take_os();
    assert!(matches!(&out[..], [OsCommand::UpdateIncoming { os: o, kind: CallKind::Video, .. }] if *o == os(1)), "{out:?}");
    assert_eq!(b.os_calls(), 1);
}

#[test]
fn a_placeholder_whose_offer_never_arrives_is_ended_not_left_dangling() {
    let mut b = Bridge::new();
    b.on_os(1_000, OsEvent::PushReceived { os: os(1), token: 1 });
    b.take_os();
    b.poll(1_000 + PLACEHOLDER_TIMEOUT_MS - 1);
    assert!(b.take_os().is_empty());
    b.poll(1_000 + PLACEHOLDER_TIMEOUT_MS);
    assert_eq!(b.take_os(), vec![OsCommand::ReportEnded(os(1), OsEndReason::Unanswered)]);
    assert_eq!(b.os_calls(), 0);
    b.poll(10_000_000);
    assert!(b.take_os().is_empty(), "ended once, not repeatedly");
}

#[test]
fn answering_on_the_lock_screen_before_the_offer_arrives_is_applied_when_it_does() {
    let mut b = Bridge::new();
    b.on_os(0, OsEvent::PushReceived { os: os(1), token: 1 });
    b.on_os(50, OsEvent::UserAnswered(os(1)));
    assert!(b.take_calls().is_empty(), "no call to accept yet");
    let call = CallId::random();
    b.on_call(200, &incoming(call, false), fresh);
    assert_eq!(b.take_calls(), vec![CallAction::Command(call, CallCommand::Accept)]);
    // answering again is harmless
    b.on_os(300, OsEvent::UserAnswered(os(1)));
    assert!(b.take_calls().is_empty(), "never accepted twice");
}

#[test]
fn a_silent_request_that_a_push_forced_us_to_show_is_ended_quietly_and_never_rings() {
    let mut b = Bridge::new();
    b.on_os(0, OsEvent::PushReceived { os: os(1), token: 1 });
    b.take_os();
    b.on_call(10, &incoming(CallId::random(), true), fresh);
    assert_eq!(b.take_os(), vec![OsCommand::ReportEnded(os(1), OsEndReason::Unanswered)]);
    assert!(b.take_calls().is_empty());
    // with no push (app in the foreground) a silent request never involves the OS at all
    b.on_call(20, &incoming(CallId::random(), true), fresh);
    assert!(b.take_os().is_empty());
    assert_eq!(b.os_calls(), 0);
}

#[test]
fn a_foreground_offer_with_no_push_is_reported_to_the_os_once() {
    let mut b = Bridge::new();
    let call = CallId::random();
    b.on_call(0, &incoming(call, false), fresh);
    let out = b.take_os();
    assert!(matches!(out[0], OsCommand::ReportIncoming { os: o, kind: Some(CallKind::Video), .. } if o == fresh()));
    b.on_call(1, &incoming(call, false), fresh); // duplicate notification
    assert!(b.take_os().is_empty());
}

#[test]
fn ending_from_the_os_rejects_while_ringing_hangs_up_when_active_and_is_never_echoed_back() {
    let mut b = Bridge::new();
    let ringing = CallId::random();
    b.on_call(0, &incoming(ringing, false), fresh);
    b.take_os();
    b.on_os(1, OsEvent::UserEnded(fresh()));
    assert!(matches!(&b.take_calls()[..], [CallAction::Command(c, CallCommand::Reject(_))] if *c == ringing));
    b.on_call(2, &UiEvent::Call(ringing, CallEvent::Ended(CallEndReason::Declined)), fresh);
    assert!(b.take_os().is_empty(), "the OS caused this end: do not report it back");

    let active = CallId::random();
    b.on_call(3, &incoming(active, false), fresh);
    b.take_os();
    b.on_call(4, &UiEvent::Call(active, CallEvent::Connected), fresh);
    assert_eq!(b.take_os(), vec![OsCommand::ReportConnected(fresh())]);
    b.on_os(5, OsEvent::UserEnded(fresh()));
    assert_eq!(b.take_calls(), vec![CallAction::Command(active, CallCommand::Hangup)]);
    b.on_call(6, &UiEvent::Call(active, CallEvent::Ended(CallEndReason::LocalHangup)), fresh);
    assert!(b.take_os().is_empty());
    assert_eq!(b.os_calls(), 0);
}

#[test]
fn a_call_that_ends_for_other_reasons_is_reported_to_the_os_with_the_matching_reason() {
    for (reason, want) in [
        (CallEndReason::RemoteHangup, OsEndReason::RemoteEnded),
        (CallEndReason::Timeout, OsEndReason::Unanswered),
        (CallEndReason::AnsweredElsewhere, OsEndReason::AnsweredElsewhere),
        (CallEndReason::Declined, OsEndReason::DeclinedElsewhere),
        (CallEndReason::NetworkLost, OsEndReason::Failed),
        (CallEndReason::SecurityError, OsEndReason::Failed),
        (CallEndReason::MediaFailure, OsEndReason::Failed),
        (CallEndReason::Abnormal, OsEndReason::Failed),
    ] {
        let mut b = Bridge::new();
        let call = CallId::random();
        b.on_call(0, &incoming(call, false), fresh);
        b.take_os();
        b.on_call(1, &UiEvent::Call(call, CallEvent::Ended(reason)), fresh);
        assert_eq!(b.take_os(), vec![OsCommand::ReportEnded(fresh(), want)], "{reason:?}");
        assert_eq!(b.os_calls(), 0);
    }
}

#[test]
fn hold_from_the_os_is_not_echoed_but_hold_from_the_peer_is_reported() {
    let mut b = Bridge::new();
    let call = CallId::random();
    b.on_call(0, &incoming(call, false), fresh);
    b.take_os();
    b.on_os(1, OsEvent::SetHeld(fresh(), true));
    assert_eq!(b.take_calls(), vec![CallAction::Command(call, CallCommand::SetHold(true))]);
    b.on_call(2, &UiEvent::Call(call, CallEvent::Held), fresh);
    assert!(b.take_os().is_empty(), "no echo of a hold the OS asked for");
    // the peer resumes → the OS UI must reflect it
    b.on_call(3, &UiEvent::Call(call, CallEvent::Resumed), fresh);
    assert_eq!(b.take_os(), vec![OsCommand::ReportHeld(fresh(), false)]);
}

#[test]
fn the_runtime_may_open_audio_devices_only_while_the_os_has_granted_the_session() {
    let mut b = Bridge::new();
    b.on_os(0, OsEvent::AudioSession(true));
    b.on_os(1, OsEvent::AudioSession(false));
    assert_eq!(b.take_calls(), vec![CallAction::AudioAllowed(true), CallAction::AudioAllowed(false)]);
}

#[test]
fn a_denied_microphone_permission_reaches_every_call_as_a_media_event() {
    let mut b = Bridge::new();
    let call = CallId::random();
    b.on_call(0, &incoming(call, false), fresh);
    b.take_os();
    b.on_os(1, OsEvent::PermissionResult { microphone: false, camera: true });
    assert_eq!(b.take_calls(), vec![CallAction::MediaEvent(call, MediaEvent::PermissionDenied(Permission::Microphone))]);
    // answering when the microphone is known to be denied asks for it again
    b.on_os(2, OsEvent::UserAnswered(fresh()));
    assert!(b.take_os().contains(&OsCommand::RequestPermissions { microphone: true, camera: false }));
}

#[test]
fn a_call_started_from_the_system_ui_flows_through_and_failure_cleans_up() {
    let mut b = Bridge::new();
    let peer = AccountId::new();
    b.on_os(0, OsEvent::StartCallRequested { os: os(9), peer, kind: CallKind::Audio });
    assert_eq!(b.take_calls(), vec![CallAction::StartCall { peer, kind: CallKind::Audio, os: os(9) }]);
    let call = CallId::random();
    b.outgoing_started(os(9), call);
    assert_eq!(b.take_os(), vec![OsCommand::ReportOutgoingStarted(os(9))]);
    b.on_call(1, &UiEvent::Call(call, CallEvent::Connected), fresh);
    assert_eq!(b.take_os(), vec![OsCommand::ReportConnected(os(9))]);

    let mut b = Bridge::new();
    b.on_os(0, OsEvent::StartCallRequested { os: os(3), peer, kind: CallKind::Video });
    b.take_calls();
    b.outgoing_failed(os(3)); // peer offline / busy
    assert_eq!(b.take_os(), vec![OsCommand::ReportEnded(os(3), OsEndReason::Failed)]);
    assert_eq!(b.os_calls(), 0);
    b.outgoing_failed(os(3));
    assert!(b.take_os().is_empty(), "idempotent");
}

#[test]
fn a_provider_reset_hangs_up_every_call() {
    let mut b = Bridge::new();
    let (c1, c2) = (CallId::random(), CallId::random());
    b.on_call(0, &incoming(c1, false), || os(1));
    b.on_call(0, &incoming(c2, false), || os(2));
    b.take_os();
    b.on_os(1, OsEvent::ProviderReset);
    let acts = b.take_calls();
    assert!(acts.contains(&CallAction::Command(c1, CallCommand::Hangup)) && acts.contains(&CallAction::Command(c2, CallCommand::Hangup)));
    assert_eq!(b.os_calls(), 0);
}

#[test]
fn unknown_ids_and_duplicate_events_are_harmless_and_missed_calls_are_posted() {
    let mut b = Bridge::new();
    b.on_os(0, OsEvent::UserAnswered(os(42)));
    b.on_os(0, OsEvent::UserEnded(os(42)));
    b.on_os(0, OsEvent::SetHeld(os(42), true));
    b.on_os(0, OsEvent::SetMuted(os(42), true));
    b.on_call(0, &UiEvent::Call(CallId::random(), CallEvent::Ended(CallEndReason::RemoteHangup)), fresh);
    b.on_call(0, &UiEvent::StopRinging(CallId::random()), fresh);
    assert!(b.take_os().is_empty() && b.take_calls().is_empty());
    let who = AccountId::new();
    b.on_call(0, &UiEvent::Missed(MissedCallEvent { call_id: CallId::random(), caller: who, kind: CallKind::Audio, timestamp: Timestamp(1) }), fresh);
    assert_eq!(b.take_os(), vec![OsCommand::PostMissedCall(who)]);
}

mod properties {
    use super::*;
    use proptest::prelude::*;
    use std::collections::HashSet;

    #[derive(Debug, Clone)]
    enum Op {
        Push(u8),
        Answer(u8),
        UserEnd(u8),
        Offer { silent: bool },
        RemoteEnd(u8),
        Poll(u16),
    }

    fn arb() -> impl Strategy<Value = Op> {
        prop_oneof![
            (0u8..4).prop_map(Op::Push),
            (0u8..4).prop_map(Op::Answer),
            (0u8..4).prop_map(Op::UserEnd),
            any::<bool>().prop_map(|silent| Op::Offer { silent }),
            (0u8..4).prop_map(Op::RemoteEnd),
            (1u16..20_000).prop_map(Op::Poll),
        ]
    }

    proptest! {
        #![proptest_config(ProptestConfig { cases: 400, ..ProptestConfig::default() })]

        /// In any order of pushes, answers, ends, offers and timeouts: every push is reported
        /// to the OS immediately; no OS call is reported twice; none is left dangling.
        #[test]
        fn the_os_and_the_call_layer_never_disagree(ops in proptest::collection::vec(arb(), 1..60)) {
            let mut b = Bridge::new();
            let (mut reported, mut ended, mut user_ended): (HashSet<OsCallId>, HashSet<OsCallId>, HashSet<OsCallId>) = Default::default();
            let mut calls: Vec<CallId> = Vec::new();
            let mut now = 0u64;
            let mut next_fresh = 100u8;
            let mut seen_tokens = HashSet::new();
            let mut push_serial = 0u8;

            let absorb = |b: &mut Bridge, reported: &mut HashSet<OsCallId>, ended: &mut HashSet<OsCallId>| -> Result<(), TestCaseError> {
                for c in b.take_os() {
                    match c {
                        OsCommand::ReportIncoming { os, .. } => prop_assert!(reported.insert(os), "{os:?} reported incoming twice"),
                        OsCommand::ReportEnded(os, _) => prop_assert!(ended.insert(os), "{os:?} ended twice"),
                        _ => {}
                    }
                }
                b.take_calls();
                Ok(())
            };

            for op in ops {
                now += 1;
                match op {
                    Op::Push(n) => {
                        // a real shell gives every push its own OS id; the token identifies the call
                        push_serial = push_serial.wrapping_add(1);
                        let id = OsCallId([200, push_serial, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
                        let _ = seen_tokens.insert(u64::from(n));
                        b.on_os(now, OsEvent::PushReceived { os: id, token: u64::from(n) });
                        let out = b.take_os();
                        prop_assert!(out.iter().any(|c| matches!(c, OsCommand::ReportIncoming { os: o, .. } if *o == id)), "every push must be reported to the OS in the same step");
                        for c in out {
                            match c {
                                OsCommand::ReportIncoming { os, .. } => { prop_assert!(reported.insert(os), "{os:?} reported incoming twice"); }
                                OsCommand::ReportEnded(os, _) => { prop_assert!(ended.insert(os), "{os:?} ended twice"); }
                                _ => {}
                            }
                        }
                    }
                    Op::Answer(n) => b.on_os(now, OsEvent::UserAnswered(os(n))),
                    Op::UserEnd(n) => { user_ended.insert(os(n)); b.on_os(now, OsEvent::UserEnded(os(n))); }
                    Op::Offer { silent } => {
                        let call = CallId::random();
                        calls.push(call);
                        next_fresh = next_fresh.wrapping_add(1);
                        let id = os(next_fresh);
                        b.on_call(now, &incoming(call, silent), || id);
                    }
                    Op::RemoteEnd(i) => {
                        if let Some(c) = calls.get(usize::from(i) % calls.len().max(1)).copied() {
                            b.on_call(now, &UiEvent::Call(c, CallEvent::Ended(CallEndReason::RemoteHangup)), fresh);
                        }
                    }
                    Op::Poll(dt) => { now += u64::from(dt); b.poll(now); }
                }
                absorb(&mut b, &mut reported, &mut ended)?;
            }
            // settle: everything still alive ends, placeholders time out
            for c in calls { b.on_call(now, &UiEvent::Call(c, CallEvent::Ended(CallEndReason::RemoteHangup)), fresh); }
            b.poll(now + 10 * PLACEHOLDER_TIMEOUT_MS);
            absorb(&mut b, &mut reported, &mut ended)?;
            prop_assert_eq!(b.os_calls(), 0, "calls left behind after everything ended");
            for os in &reported {
                prop_assert!(ended.contains(os) || user_ended.contains(os), "{os:?} was shown to the user and never ended");
            }
        }
    }
}
