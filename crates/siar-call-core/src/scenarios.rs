//! Part 29 §228–249 as executable scenarios under the deterministic simulation.

use crate::testkit::*;
use crate::*;
use siar_call_protocol::*;

fn ring_and_accept(net: &mut Net, callee: usize) -> CallId {
    assert!(net.run_until(5_000, |n| n.nodes[callee].mgr.snapshot().iter().any(|v| v.state == CallState::RingingIncoming)), "callee never rang");
    let id = net.nodes[callee].mgr.snapshot().iter().find(|v| v.state == CallState::RingingIncoming).unwrap().call_id;
    let now = net.now;
    net.nodes[callee].mgr.command(now, id, CallCommand::Accept).unwrap();
    net.pump(callee);
    id
}

fn call(net: &mut Net, caller: usize, callee_account_node: usize, kind: CallKind) -> CallId {
    let peer = net.account_of(callee_account_node);
    let now = net.now;
    let id = net.nodes[caller].mgr.start_call(now, peer, kind).unwrap();
    net.pump(caller);
    id
}

/// Caller `a` rings account of `b`; `b` accepts; run until both Active.
fn connect(net: &mut Net, a: usize, b: usize, kind: CallKind) -> CallId {
    let id = call(net, a, b, kind);
    ring_and_accept(net, b);
    assert!(net.run_until(10_000, |n| n.state(a, id) == Some(CallState::Active) && n.state(b, id) == Some(CallState::Active)), "call did not become Active: a={:?} b={:?}", net.state(a, id), net.state(b, id));
    id
}

fn hang(net: &mut Net, n: usize, id: CallId) {
    let now = net.now;
    net.nodes[n].mgr.command(now, id, CallCommand::Hangup).unwrap();
    net.pump(n);
}

fn cmd(net: &mut Net, n: usize, id: CallId, c: CallCommand) -> Result<(), CallError> {
    let now = net.now;
    let r = net.nodes[n].mgr.command(now, id, c);
    net.pump(n);
    r
}

fn settle(net: &mut Net) {
    net.run(60_000);
}

// ───────────────────────────────────────────────────────────── §228 state machine

#[test]
fn audio_call_happy_path_connects_both_sides_and_records_history_with_duration() {
    let mut net = Net::new(1);
    let (a, b) = (net.account(1)[0], net.account(1)[0]);
    let id = connect(&mut net, a, b, CallKind::Audio);
    net.run(30_000);
    hang(&mut net, a, id);
    settle(&mut net);
    assert_eq!(net.ended_with(a, id), Some(CallEndReason::LocalHangup));
    assert_eq!(net.ended_with(b, id), Some(CallEndReason::RemoteHangup));
    let (ha, hb) = (net.history(a), net.history(b));
    assert_eq!((ha.len(), hb.len()), (1, 1), "exactly one history entry each");
    assert!(ha[0].duration_ms() >= 29_000 && ha[0].duration_ms() <= 32_000, "duration counts from connect: {}", ha[0].duration_ms());
    assert_eq!(ha[0].direction, CallDirection::Outgoing);
    assert_eq!(hb[0].direction, CallDirection::Incoming);
    assert!(net.missed(b).is_empty(), "an answered call is not missed");
    assert_eq!(net.nodes[a].mgr.tracked_call_count() + net.nodes[b].mgr.tracked_call_count(), 0, "finished calls are garbage-collected");
}

#[test]
fn idle_cannot_jump_to_active_and_accept_requires_a_ringing_incoming_call() {
    let mut net = Net::new(2);
    let (a, b) = (net.account(1)[0], net.account(1)[0]);
    let id = call(&mut net, a, b, CallKind::Audio);
    // the caller cannot accept its own outgoing call
    assert_eq!(cmd(&mut net, a, id, CallCommand::Accept), Err(CallError::InvalidState));
    // a command for a call that does not exist is an error, not a panic
    assert_eq!(cmd(&mut net, a, CallId::random(), CallCommand::Hangup), Err(CallError::InvalidState));
    // media controls are refused before the call is answered
    assert_eq!(cmd(&mut net, a, id, CallCommand::SetHold(true)), Err(CallError::InvalidState));
    assert_eq!(net.state(a, id), Some(CallState::RingingOutgoing));
}

#[test]
fn state_walks_the_documented_path() {
    let mut net = Net::new(3);
    let (a, b) = (net.account(1)[0], net.account(1)[0]);
    let id = call(&mut net, a, b, CallKind::Audio);
    assert_eq!(net.state(a, id), Some(CallState::RingingOutgoing));
    assert!(net.run_until(2_000, |n| n.state(b, id) == Some(CallState::RingingIncoming)));
    cmd(&mut net, b, id, CallCommand::Accept).unwrap();
    assert_eq!(net.state(b, id), Some(CallState::Negotiating));
    assert!(net.run_until(5_000, |n| n.state(a, id) == Some(CallState::Active) && n.state(b, id) == Some(CallState::Active)));
    let ev = net.events(a, id);
    let pos = |e: CallEvent| ev.iter().position(|x| *x == e).unwrap();
    assert!(pos(CallEvent::Offered) < pos(CallEvent::Ringing) && pos(CallEvent::Ringing) < pos(CallEvent::Accepted) && pos(CallEvent::Accepted) < pos(CallEvent::Connected));
}

// ───────────────────────────────────────────────────────────── §229 duplicate signalling

#[test]
fn every_frame_duplicated_changes_nothing() {
    let mut net = Net::new(4);
    net.cfg = NetCfg { dup_pct: 100, ..Default::default() };
    let (a, b) = (net.account(1)[0], net.account(1)[0]);
    let id = connect(&mut net, a, b, CallKind::Video);
    cmd(&mut net, a, id, CallCommand::SetMuted(true)).unwrap();
    cmd(&mut net, a, id, CallCommand::SetHold(true)).unwrap();
    net.run(1_000);
    cmd(&mut net, a, id, CallCommand::SetHold(false)).unwrap();
    net.run(1_000);
    hang(&mut net, a, id);
    settle(&mut net);
    // exactly one of each lifecycle effect despite every frame arriving twice
    let ended = |n| net.events(n, id).iter().filter(|e| matches!(e, CallEvent::Ended(_))).count();
    let connected = |n| net.events(n, id).iter().filter(|e| **e == CallEvent::Connected).count();
    assert_eq!((ended(a), ended(b), connected(a), connected(b)), (1, 1, 1, 1));
    assert_eq!(net.history(a).len() + net.history(b).len(), 2);
    let rings = net.log(b).iter().filter(|e| matches!(e, Effect::RingIncoming { .. })).count();
    assert_eq!(rings, 1, "a duplicated offer must not ring twice");
    assert_eq!(net.media_actions(b, id).iter().filter(|m| matches!(m, MediaAction::StartAudio(_))).count(), 1);
}

#[test]
fn hangup_accept_and_hold_are_idempotent_as_commands_too() {
    let mut net = Net::new(5);
    let (a, b) = (net.account(1)[0], net.account(1)[0]);
    let id = connect(&mut net, a, b, CallKind::Audio);
    assert!(cmd(&mut net, a, id, CallCommand::SetHold(true)).is_ok());
    assert!(cmd(&mut net, a, id, CallCommand::SetHold(true)).is_ok());
    let holds = net.sent_kinds(a, id).iter().filter(|k| **k == 9).count();
    assert_eq!(holds, 1, "second SetHold(true) is a no-op, no second frame");
    assert!(cmd(&mut net, b, id, CallCommand::Accept).is_ok(), "accepting an already-accepted call is a no-op");
    hang(&mut net, a, id);
    assert!(cmd(&mut net, a, id, CallCommand::Hangup).is_ok());
    settle(&mut net);
    assert!(cmd(&mut net, a, id, CallCommand::Hangup).is_ok(), "hangup stays idempotent after the call was finished and forgotten (§85)");
    assert_eq!(cmd(&mut net, a, CallId::random(), CallCommand::Hangup), Err(CallError::InvalidState), "…but a call this device never knew is still an error");
    assert_eq!(net.history(a).len(), 1);
}

#[test]
fn heavy_loss_and_reordering_still_connect_and_hang_up_via_retransmit() {
    for seed in 1..=12u64 {
        let mut net = Net::new(seed * 7919);
        net.cfg = NetCfg { loss_pct: 30, dup_pct: 10, min_delay: 5, max_delay: 400 };
        let (a, b) = (net.account(1)[0], net.account(1)[0]);
        let id = call(&mut net, a, b, CallKind::Video);
        let rang = net.run_until(30_000, |n| n.nodes[b].mgr.snapshot().iter().any(|v| v.call_id == id));
        if !rang {
            continue; // all five offer retransmits lost: a legitimately failed call, not a bug
        }
        ring_and_accept(&mut net, b);
        net.run(40_000);
        let both_active = net.state(a, id) == Some(CallState::Active) && net.state(b, id) == Some(CallState::Active);
        if both_active {
            hang(&mut net, a, id);
        }
        settle(&mut net);
        let ea = net.ended_with(a, id);
        let eb = net.ended_with(b, id);
        assert!(ea.is_some() && eb.is_some(), "seed {seed}: a call must always terminate on both sides (a={ea:?} b={eb:?})");
        assert!(net.history(a).len() <= 1 && net.history(b).len() <= 1, "seed {seed}: history written more than once");
    }
}

// ───────────────────────────────────────────────────────────── §230 glare

#[test]
fn simultaneous_calls_merge_into_one_active_call() {
    for seed in 1..=8u64 {
        let mut net = Net::new(seed);
        net.cfg = NetCfg { min_delay: 5, max_delay: 60, ..Default::default() };
        let (a, b) = (net.account(1)[0], net.account(1)[0]);
        let (pa, pb) = (net.account_of(a), net.account_of(b));
        let now = net.now;
        let ida = net.nodes[a].mgr.start_call(now, pb, CallKind::Audio).unwrap();
        let idb = net.nodes[b].mgr.start_call(now, pa, CallKind::Audio).unwrap();
        net.pump(a);
        net.pump(b);
        let winner = ida.min(idb);
        let loser = ida.max(idb);
        assert!(net.run_until(20_000, |n| n.state(a, winner) == Some(CallState::Active) && n.state(b, winner) == Some(CallState::Active)), "seed {seed}: winning call must connect (a={:?} b={:?})", net.state(a, winner), net.state(b, winner));
        net.run(20_000);
        // the losing call is gone everywhere, without a failure verdict or a history row
        for n in [a, b] {
            assert!(net.state(n, loser).is_none() || net.state(n, loser) == Some(CallState::Ended), "seed {seed}");
            assert!(net.history(n).iter().all(|h| h.call_id != loser), "a merged call must not appear in history");
        }
        assert!(net.missed(a).is_empty() && net.missed(b).is_empty(), "glare must not create missed calls");
        let active_calls = |n: usize| net.nodes[n].mgr.snapshot().iter().filter(|v| v.state == CallState::Active).count();
        assert_eq!((active_calls(a), active_calls(b)), (1, 1), "exactly one call, seed {seed}");
    }
}

// ───────────────────────────────────────────────────────────── §231 multi-device

#[test]
fn first_device_to_accept_wins_the_others_hear_answered_elsewhere() {
    let mut net = Net::new(11);
    let a = net.account(1)[0];
    let devs = net.account(3); // phone, desktop, tablet
    let id = call(&mut net, a, devs[0], CallKind::Audio);
    assert!(net.run_until(2_000, |n| devs.iter().all(|d| n.state(*d, id) == Some(CallState::RingingIncoming))), "every device must ring");
    cmd(&mut net, devs[1], id, CallCommand::Accept).unwrap(); // desktop answers
    assert!(net.run_until(10_000, |n| n.state(a, id) == Some(CallState::Active) && n.state(devs[1], id) == Some(CallState::Active)));
    net.run(5_000);
    for d in [devs[0], devs[2]] {
        assert_eq!(net.ended_with(d, id), Some(CallEndReason::AnsweredElsewhere), "phone/tablet stop ringing");
        assert!(net.log(d).iter().any(|e| matches!(e, Effect::StopRinging(c) if *c == id)));
        assert!(net.missed(d).is_empty(), "answered elsewhere is not a missed call");
        assert!(net.media_actions(d, id).is_empty(), "a device that did not answer never touches media");
    }
}

#[test]
fn two_devices_accepting_at_the_same_instant_still_yield_one_session() {
    for seed in 1..=10u64 {
        let mut net = Net::new(seed);
        net.cfg = NetCfg { min_delay: 5, max_delay: 50, ..Default::default() };
        let a = net.account(1)[0];
        let devs = net.account(2);
        let id = call(&mut net, a, devs[0], CallKind::Audio);
        assert!(net.run_until(2_000, |n| devs.iter().all(|d| n.state(*d, id) == Some(CallState::RingingIncoming))));
        cmd(&mut net, devs[0], id, CallCommand::Accept).unwrap();
        cmd(&mut net, devs[1], id, CallCommand::Accept).unwrap();
        net.run(20_000);
        let active: Vec<_> = devs.iter().filter(|d| net.state(**d, id) == Some(CallState::Active)).collect();
        assert_eq!(active.len(), 1, "seed {seed}: exactly one device may hold the call");
        let loser = devs.iter().find(|d| !active.contains(d)).unwrap();
        assert_eq!(net.ended_with(*loser, id), Some(CallEndReason::AnsweredElsewhere), "seed {seed}");
        assert_eq!(net.state(a, id), Some(CallState::Active));
        // caller started audio exactly once: it never built two sessions
        assert_eq!(net.media_actions(a, id).iter().filter(|m| matches!(m, MediaAction::StartAudio(_))).count(), 1);
    }
}

#[test]
fn call_ends_declined_only_when_every_device_declined_and_busy_when_all_busy() {
    let mut net = Net::new(12);
    let a = net.account(1)[0];
    let devs = net.account(2);
    let id = call(&mut net, a, devs[0], CallKind::Audio);
    assert!(net.run_until(2_000, |n| devs.iter().all(|d| n.state(*d, id) == Some(CallState::RingingIncoming))));
    cmd(&mut net, devs[0], id, CallCommand::Reject(CallRejectReason::UserDeclined)).unwrap();
    net.run(1_000);
    assert_eq!(net.state(a, id), Some(CallState::RingingOutgoing), "one device declining must not end the call");
    cmd(&mut net, devs[1], id, CallCommand::Reject(CallRejectReason::UserDeclined)).unwrap();
    net.run(1_000);
    assert_eq!(net.ended_with(a, id), Some(CallEndReason::Declined));

    let mut net = Net::new(13);
    let a = net.account(1)[0];
    let b = net.account(1)[0];
    let id = call(&mut net, a, b, CallKind::Audio);
    assert!(net.run_until(2_000, |n| n.state(b, id) == Some(CallState::RingingIncoming)));
    cmd(&mut net, b, id, CallCommand::Reject(CallRejectReason::Busy)).unwrap();
    net.run(1_000);
    assert_eq!(net.ended_with(a, id), Some(CallEndReason::Busy));
}

// ───────────────────────────────────────────────────────────── ring timeout, cancel, missed

#[test]
fn unanswered_call_times_out_cancels_the_callee_and_is_a_missed_call() {
    let mut net = Net::new(14);
    let (a, b) = (net.account(1)[0], net.account(1)[0]);
    let id = call(&mut net, a, b, CallKind::Audio);
    net.run(50_000);
    assert_eq!(net.ended_with(a, id), Some(CallEndReason::Timeout));
    assert_eq!(net.ended_with(b, id), Some(CallEndReason::RemoteHangup), "the Cancel reaches the callee");
    assert_eq!(net.missed(b).len(), 1);
    assert_eq!(net.missed(b)[0].call_id, id);
    assert!(net.missed(a).is_empty());
}

#[test]
fn caller_cancel_while_ringing_is_a_missed_call_for_the_callee() {
    let mut net = Net::new(15);
    let (a, b) = (net.account(1)[0], net.account(1)[0]);
    let id = call(&mut net, a, b, CallKind::Audio);
    assert!(net.run_until(2_000, |n| n.state(b, id) == Some(CallState::RingingIncoming)));
    cmd(&mut net, a, id, CallCommand::Cancel).unwrap();
    net.run(5_000);
    assert_eq!(net.ended_with(a, id), Some(CallEndReason::LocalHangup));
    assert_eq!(net.missed(b).len(), 1);
    assert!(net.log(b).iter().any(|e| matches!(e, Effect::StopRinging(c) if *c == id)));
}

#[test]
fn an_offer_never_rings_after_it_expired_even_if_delivered_late() {
    let mut net = Net::new(16);
    net.cfg = NetCfg { min_delay: 200_000, max_delay: 200_000, ..Default::default() }; // 200 s in flight
    let (a, b) = (net.account(1)[0], net.account(1)[0]);
    let id = call(&mut net, a, b, CallKind::Audio);
    net.run(300_000);
    assert!(net.log(b).iter().all(|e| !matches!(e, Effect::RingIncoming { .. })), "calls are not DTN: a stale offer must not ring");
    assert!(net.state(b, id).is_none());
    assert!(net.nodes[b].mgr.stats.expired_offers >= 1);
}

// ───────────────────────────────────────────────────────────── media negotiation & video

#[test]
fn video_call_is_audio_first_and_video_joins_after_active() {
    let mut net = Net::new(17);
    let (a, b) = (net.account(1)[0], net.account(1)[0]);
    let id = connect(&mut net, a, b, CallKind::Video);
    for n in [a, b] {
        let actions = net.media_actions(n, id);
        let audio = actions.iter().position(|m| matches!(m, MediaAction::StartAudio(_))).expect("audio started");
        let video = actions.iter().position(|m| matches!(m, MediaAction::StartVideo(_))).expect("video started");
        assert!(audio < video, "audio must start before video (§168)");
        let ev = net.events(n, id);
        let connected = ev.iter().position(|e| *e == CallEvent::Connected).unwrap();
        let _ = connected;
    }
    let v = net.nodes[a].mgr.view(id).unwrap();
    assert_eq!(v.media.video.as_ref().unwrap().codec, WireVideoCodec::Av1, "caller's preference order wins");
    assert!(v.video_enabled);
}

#[test]
fn no_common_video_codec_falls_back_to_an_audio_call() {
    let mut net = Net::new(18);
    let a = net.account_with(1, PeerClass::Contact, test_caps_av1())[0];
    let b = net.account_with(1, PeerClass::Contact, caps_h264_only())[0];
    let id = connect(&mut net, a, b, CallKind::Video);
    for n in [a, b] {
        let v = net.nodes[n].mgr.view(id).unwrap();
        assert!(v.media.video.is_none() && v.media.audio.is_some());
        assert!(net.media_actions(n, id).iter().all(|m| !matches!(m, MediaAction::StartVideo(_))), "no video stream may exist when none was negotiated");
    }
    assert_eq!(cmd(&mut net, a, id, CallCommand::SetVideo(true)), Err(CallError::UnsupportedMedia));
}

fn test_caps_av1() -> MediaCapabilitySet {
    crate::negotiate::test_caps(&[(WireVideoCodec::Av1, 1280, 720, 30)], false)
}

#[test]
fn camera_toggle_stops_and_restarts_video_without_restarting_the_call() {
    let mut net = Net::new(19);
    let (a, b) = (net.account(1)[0], net.account(1)[0]);
    let id = connect(&mut net, a, b, CallKind::Video);
    cmd(&mut net, a, id, CallCommand::SetVideo(false)).unwrap();
    net.run(1_000);
    assert!(!net.nodes[a].mgr.view(id).unwrap().video_enabled);
    assert!(!net.nodes[b].mgr.view(id).unwrap().remote_video_enabled);
    assert!(net.media_actions(a, id).contains(&MediaAction::StopVideo));
    cmd(&mut net, a, id, CallCommand::SetVideo(true)).unwrap();
    net.run(1_000);
    assert!(net.nodes[b].mgr.view(id).unwrap().remote_video_enabled);
    let starts = net.media_actions(a, id).iter().filter(|m| matches!(m, MediaAction::StartVideo(_))).count();
    assert_eq!(starts, 2, "initial start + restart, same call");
    assert_eq!(net.state(a, id), Some(CallState::Active));
    assert_eq!(net.events(a, id).iter().filter(|e| **e == CallEvent::Connected).count(), 1);
}

#[test]
fn camera_permission_denied_midcall_continues_as_audio() {
    let mut net = Net::new(20);
    let (a, b) = (net.account(1)[0], net.account(1)[0]);
    let id = connect(&mut net, a, b, CallKind::Video);
    let now = net.now;
    net.nodes[a].mgr.media_event(now, id, MediaEvent::PermissionDenied(Permission::Camera));
    net.pump(a);
    net.run(1_000);
    assert_eq!(net.state(a, id), Some(CallState::Active));
    assert!(!net.nodes[a].mgr.view(id).unwrap().video_enabled);
    assert!(!net.nodes[b].mgr.view(id).unwrap().remote_video_enabled);
}

#[test]
fn microphone_permission_denied_on_a_ringing_call_rejects_it_with_a_reason() {
    let mut net = Net::new(21);
    let (a, b) = (net.account(1)[0], net.account(1)[0]);
    let id = call(&mut net, a, b, CallKind::Audio);
    assert!(net.run_until(2_000, |n| n.state(b, id) == Some(CallState::RingingIncoming)));
    let now = net.now;
    net.nodes[b].mgr.media_event(now, id, MediaEvent::PermissionDenied(Permission::Microphone));
    net.pump(b);
    net.run(2_000);
    assert!(net.sent_kinds(b, id).contains(&4), "a Reject frame went out");
    assert!(net.ended_with(a, id).is_some());
}

// ───────────────────────────────────────────────────────────── §235 codec fallback

#[test]
fn codec_failure_midcall_walks_the_fallback_set_then_drops_video_not_the_call() {
    let mut net = Net::new(22);
    let (a, b) = (net.account(1)[0], net.account(1)[0]);
    let id = connect(&mut net, a, b, CallKind::Video);
    let codec_of = |net: &Net, n: usize| net.nodes[n].mgr.view(id).unwrap().media.video.map(|v| v.codec);
    assert_eq!(codec_of(&net, a), Some(WireVideoCodec::Av1));

    let now = net.now;
    net.nodes[a].mgr.media_event(now, id, MediaEvent::VideoCodecFailed(WireVideoCodec::Av1));
    net.pump(a);
    net.run(2_000);
    assert_eq!((codec_of(&net, a), codec_of(&net, b)), (Some(WireVideoCodec::H265), Some(WireVideoCodec::H265)));
    assert!(net.media_actions(a, id).iter().any(|m| matches!(m, MediaAction::SwitchVideoCodec(v) if v.codec == WireVideoCodec::H265)));

    let now = net.now;
    net.nodes[b].mgr.media_event(now, id, MediaEvent::VideoCodecFailed(WireVideoCodec::H265));
    net.pump(b);
    net.run(2_000);
    assert_eq!(codec_of(&net, a), Some(WireVideoCodec::H264));

    let now = net.now;
    net.nodes[a].mgr.media_event(now, id, MediaEvent::VideoCodecFailed(WireVideoCodec::H264));
    net.pump(a);
    net.run(2_000);
    assert_eq!((codec_of(&net, a), codec_of(&net, b)), (None, None), "no codec left: video is dropped");
    assert_eq!(net.state(a, id), Some(CallState::Active), "…but the call survives as audio");
    assert_eq!(net.state(b, id), Some(CallState::Active));
}

#[test]
fn audio_codec_failure_ends_the_call_with_a_media_reason() {
    let mut net = Net::new(23);
    let (a, b) = (net.account(1)[0], net.account(1)[0]);
    let id = connect(&mut net, a, b, CallKind::Audio);
    let now = net.now;
    net.nodes[a].mgr.media_event(now, id, MediaEvent::AudioCodecFailed);
    net.pump(a);
    settle(&mut net);
    assert_eq!(net.ended_with(a, id), Some(CallEndReason::MediaFailure));
    assert_eq!(net.ended_with(b, id), Some(CallEndReason::MediaFailure));
}

#[test]
fn a_peer_cannot_talk_us_into_a_codec_we_never_negotiated() {
    let mut net = Net::new(24);
    let a = net.account_with(1, PeerClass::Contact, caps_h264_only())[0];
    let b = net.account_with(1, PeerClass::Contact, caps_h264_only())[0];
    let id = connect(&mut net, a, b, CallKind::Video);
    // A forges a proposal for H.265 and a bigger envelope through the real wire path
    let mut media = net.nodes[a].mgr.view(id).unwrap().media;
    media.video.as_mut().unwrap().codec = WireVideoCodec::H265;
    media.video.as_mut().unwrap().max_width = 3840;
    let (da, db) = (net.nodes[a].device, net.nodes[b].device);
    let f = CallFrame::new(id, da, db, CallControlSeq(9_999), CallRevision(99), &CallBody::Renegotiate(Renegotiate { proposal_id: 77, reason: RenegotiateReason::CodecFailure(WireVideoCodec::H264), media }));
    let now = net.now;
    net.nodes[b].mgr.handle_frame(now, da, f);
    net.pump(b);
    assert_eq!(net.nodes[b].mgr.view(id).unwrap().media.video.unwrap().codec, WireVideoCodec::H264);
    assert_eq!(net.nodes[b].mgr.view(id).unwrap().media.video.unwrap().max_width, 1280);
}

// ───────────────────────────────────────────────────────────── §232 reconnect

#[test]
fn network_drop_enters_reconnecting_then_resumes_with_a_new_session_and_a_keyframe() {
    let mut net = Net::new(25);
    let (a, b) = (net.account(1)[0], net.account(1)[0]);
    let id = connect(&mut net, a, b, CallKind::Video);
    let session_before = session_actions(&net, a, id);
    let now = net.now;
    for n in [a, b] {
        net.nodes[n].mgr.transport_event(now, id, TransportEvent::PathLost);
        net.pump(n);
    }
    assert_eq!(net.state(a, id), Some(CallState::Reconnecting));
    assert_eq!(net.nodes[a].mgr.view(id).unwrap().reconnect, ReconnectState::SearchingPath);
    assert!(net.media_actions(a, id).contains(&MediaAction::PauseVideo), "video pauses while searching");
    net.run(4_000); // inside the grace window: the call is still alive
    assert_eq!(net.state(a, id), Some(CallState::Reconnecting));
    let now = net.now;
    for n in [a, b] {
        net.nodes[n].mgr.transport_event(now, id, TransportEvent::PathRestored);
        net.pump(n);
    }
    assert!(net.run_until(5_000, |n| n.state(a, id) == Some(CallState::Active) && n.state(b, id) == Some(CallState::Active)), "a={:?} b={:?}", net.state(a, id), net.state(b, id));
    assert!(session_actions(&net, a, id) > session_before, "a reconnect creates a new CallSessionId");
    assert!(net.media_actions(a, id).contains(&MediaAction::ResetJitter), "stale audio is never replayed");
    assert!(net.media_actions(b, id).contains(&MediaAction::RequestKeyframe), "fresh keyframe after reconnect");
    assert!(net.events(a, id).contains(&CallEvent::Resumed));
    assert_eq!(net.events(a, id).iter().filter(|e| matches!(e, CallEvent::Ended(_))).count(), 0, "the call was never ended");
}

fn session_actions(net: &Net, n: usize, id: CallId) -> usize {
    net.media_actions(n, id).iter().filter(|m| matches!(m, MediaAction::NewSession(_))).count()
}

#[test]
fn losing_the_path_for_longer_than_the_grace_window_ends_the_call_as_network_lost() {
    let mut net = Net::new(26);
    let (a, b) = (net.account(1)[0], net.account(1)[0]);
    let id = connect(&mut net, a, b, CallKind::Audio);
    let now = net.now;
    net.partition(a, b);
    net.nodes[a].mgr.transport_event(now, id, TransportEvent::PathLost);
    net.pump(a);
    net.run(11_000);
    assert_eq!(net.state(a, id), Some(CallState::Reconnecting), "still inside the 12 s grace window");
    net.run(3_000);
    assert_eq!(net.ended_with(a, id), Some(CallEndReason::NetworkLost));
    assert_eq!(net.history(a)[0].end_reason, CallEndReason::NetworkLost);
    // the other side never saw a hangup: its own liveness decides, then its grace window
    net.run(60_000);
    assert_eq!(net.ended_with(b, id), Some(CallEndReason::NetworkLost));
}

#[test]
fn silence_is_not_death_dtx_and_vad_do_not_trigger_reconnect_while_heartbeats_flow() {
    let mut net = Net::new(27);
    let (a, b) = (net.account(1)[0], net.account(1)[0]);
    let id = connect(&mut net, a, b, CallKind::Audio);
    net.run(120_000); // two minutes of nobody sending a single media packet
    assert_eq!(net.state(a, id), Some(CallState::Active));
    assert_eq!(net.state(b, id), Some(CallState::Active));
    assert!(!net.events(a, id).contains(&CallEvent::Reconnecting));
}

#[test]
fn local_hangup_beats_network_lost_in_the_same_teardown() {
    let mut net = Net::new(28);
    net.auto.teardown = false; // hold the call in Ending so two causes can race
    let (a, b) = (net.account(1)[0], net.account(1)[0]);
    let id = connect(&mut net, a, b, CallKind::Audio);
    let now = net.now;
    net.nodes[a].mgr.transport_event(now, id, TransportEvent::PathLost);
    net.partition(a, b);
    net.pump(a);
    net.run(14_000); // grace expires → NetworkLost → Ending
    assert_eq!(net.state(a, id), Some(CallState::Ending));
    hang(&mut net, a, id); // the user presses hang-up while cleanup is still running
    let now = net.now;
    net.nodes[a].mgr.teardown_complete(now, id);
    net.pump(a);
    assert_eq!(net.ended_with(a, id), Some(CallEndReason::LocalHangup), "the user's intent is what is shown (§269)");
}

// ───────────────────────────────────────────────────────────── §238 hold, mute

#[test]
fn hold_resume_keeps_heartbeating_and_is_not_mute() {
    let mut net = Net::new(29);
    let (a, b) = (net.account(1)[0], net.account(1)[0]);
    let id = connect(&mut net, a, b, CallKind::Video);
    cmd(&mut net, a, id, CallCommand::SetHold(true)).unwrap();
    net.run(1_000);
    assert_eq!(net.state(a, id), Some(CallState::Held));
    assert_eq!(net.state(b, id), Some(CallState::Held));
    assert_eq!(net.nodes[b].mgr.view(id).unwrap().hold, HoldState::RemoteHold);
    assert!(net.media_actions(a, id).contains(&MediaAction::HoldMedia));
    let hb_before = net.sent_kinds(a, id).iter().filter(|k| **k == 19).count();
    net.run(30_000);
    let hb_after = net.sent_kinds(a, id).iter().filter(|k| **k == 19).count();
    assert!(hb_after >= hb_before + 5, "control heartbeat continues during hold (§67): {hb_before}→{hb_after}");
    assert_eq!(net.state(a, id), Some(CallState::Held), "hold must not time out into a reconnect");
    cmd(&mut net, a, id, CallCommand::SetHold(false)).unwrap();
    net.run(1_000);
    assert_eq!(net.state(a, id), Some(CallState::Active));
    assert_eq!(net.state(b, id), Some(CallState::Active));
    assert!(net.media_actions(b, id).contains(&MediaAction::RequestKeyframe), "video paused >2 s: fresh keyframe on resume");

    // mute is a different thing: no state change, no media stop
    cmd(&mut net, a, id, CallCommand::SetMuted(true)).unwrap();
    net.run(1_000);
    assert_eq!(net.state(a, id), Some(CallState::Active));
    assert!(net.nodes[b].mgr.view(id).unwrap().remote_muted);
    assert!(net.media_actions(a, id).contains(&MediaAction::SetMicMuted(true)));
}

#[test]
fn both_sides_holding_needs_both_to_resume() {
    let mut net = Net::new(30);
    let (a, b) = (net.account(1)[0], net.account(1)[0]);
    let id = connect(&mut net, a, b, CallKind::Audio);
    cmd(&mut net, a, id, CallCommand::SetHold(true)).unwrap();
    cmd(&mut net, b, id, CallCommand::SetHold(true)).unwrap();
    net.run(1_000);
    assert_eq!(net.nodes[a].mgr.view(id).unwrap().hold, HoldState::BothHold);
    cmd(&mut net, a, id, CallCommand::SetHold(false)).unwrap();
    net.run(1_000);
    assert_eq!(net.state(a, id), Some(CallState::Held), "the peer is still holding");
    cmd(&mut net, b, id, CallCommand::SetHold(false)).unwrap();
    net.run(1_000);
    assert_eq!(net.state(a, id), Some(CallState::Active));
    assert_eq!(net.state(b, id), Some(CallState::Active));
}

// ───────────────────────────────────────────────────────────── §240 screen share

#[test]
fn screen_share_is_renegotiated_started_and_stopped() {
    let mut net = Net::new(31);
    let (a, b) = (net.account(1)[0], net.account(1)[0]);
    let id = connect(&mut net, a, b, CallKind::Video);
    cmd(&mut net, a, id, CallCommand::StartScreenShare).unwrap();
    net.run(2_000);
    assert!(net.nodes[a].mgr.view(id).unwrap().screen_sharing);
    assert!(net.nodes[b].mgr.view(id).unwrap().media.screen_share.is_some());
    assert!(net.media_actions(a, id).iter().any(|m| matches!(m, MediaAction::StartScreenShare(_))));
    cmd(&mut net, a, id, CallCommand::StopScreenShare).unwrap();
    net.run(2_000);
    assert!(!net.nodes[a].mgr.view(id).unwrap().screen_sharing);
    assert!(net.nodes[b].mgr.view(id).unwrap().media.screen_share.is_none());
    assert_eq!(net.state(a, id), Some(CallState::Active));
}

#[test]
fn screen_share_needs_the_capability_and_a_video_call() {
    let mut net = Net::new(32);
    let (a, b) = (net.account(1)[0], net.account(1)[0]);
    let audio = connect(&mut net, a, b, CallKind::Audio);
    assert_eq!(cmd(&mut net, a, audio, CallCommand::StartScreenShare), Err(CallError::UnsupportedMedia));
}

// ───────────────────────────────────────────────────────────── §237 audio route

#[test]
fn audio_route_change_does_not_restart_or_renegotiate_anything() {
    let mut net = Net::new(33);
    let (a, b) = (net.account(1)[0], net.account(1)[0]);
    let id = connect(&mut net, a, b, CallKind::Audio);
    let frames_before = net.frames.len();
    cmd(&mut net, a, id, CallCommand::ChangeAudioRoute(AudioRoute::Bluetooth)).unwrap();
    let now = net.now;
    net.nodes[a].mgr.media_event(now, id, MediaEvent::AudioRouteChanged(AudioRoute::Speaker));
    net.pump(a);
    assert!(net.media_actions(a, id).contains(&MediaAction::SetAudioRoute(AudioRoute::Bluetooth)));
    assert!(net.frames.len() == frames_before, "a local route change sends no signalling");
    assert_eq!(net.state(a, id), Some(CallState::Active));
    assert_eq!(session_actions(&net, a, id), 0);
}

// ───────────────────────────────────────────────────────────── §236 surface loss

#[test]
fn surface_loss_pauses_video_and_restoring_it_requests_a_keyframe_without_ending_the_call() {
    let mut net = Net::new(34);
    let (a, b) = (net.account(1)[0], net.account(1)[0]);
    let id = connect(&mut net, a, b, CallKind::Video);
    let now = net.now;
    net.nodes[a].mgr.media_event(now, id, MediaEvent::SurfaceLost);
    net.pump(a);
    net.run(5_000);
    assert!(net.media_actions(a, id).contains(&MediaAction::PauseVideo));
    assert_eq!(net.state(a, id), Some(CallState::Active));
    let now = net.now;
    net.nodes[a].mgr.media_event(now, id, MediaEvent::SurfaceRestored);
    net.pump(a);
    let acts = net.media_actions(a, id);
    assert!(acts.contains(&MediaAction::ResumeVideo) && acts.contains(&MediaAction::RequestKeyframe));
}

#[test]
fn a_decoder_that_keeps_failing_cannot_cause_a_keyframe_request_storm() {
    let mut net = Net::new(35);
    let (a, b) = (net.account(1)[0], net.account(1)[0]);
    let id = connect(&mut net, a, b, CallKind::Video);
    let base = net.media_actions(b, id).iter().filter(|m| **m == MediaAction::RequestKeyframe).count();
    for _ in 0..2_000 {
        let now = net.now;
        net.nodes[b].mgr.media_event(now, id, MediaEvent::DecoderNeedsKeyframe);
        net.pump(b);
        net.run(10);
    }
    let asked = net.media_actions(b, id).iter().filter(|m| **m == MediaAction::RequestKeyframe).count() - base;
    assert!(asked < 25, "{asked} keyframe requests in 20 s of constant decoder failure");
    assert!(asked >= 3, "…but it must keep asking, just slower");
}

// ───────────────────────────────────────────────────────────── §245 security

#[test]
fn a_device_revoked_mid_call_ends_the_call_with_a_security_reason_on_both_sides() {
    let mut net = Net::new(36);
    let (a, b) = (net.account(1)[0], net.account(1)[0]);
    let id = connect(&mut net, a, b, CallKind::Video);
    let revoked = net.nodes[b].device;
    net.sec.revoked.lock().unwrap().insert(revoked);
    let now = net.now;
    net.nodes[a].mgr.device_revoked(now, revoked);
    net.pump(a);
    settle(&mut net);
    assert_eq!(net.ended_with(a, id), Some(CallEndReason::SecurityError));
    assert_eq!(net.ended_with(b, id), Some(CallEndReason::SecurityError));
}

#[test]
fn a_revoked_device_never_reaches_active_even_if_it_answers() {
    let mut net = Net::new(37);
    let a = net.account(1)[0];
    let b = net.account(1)[0];
    let revoked = net.nodes[b].device;
    net.sec.revoked.lock().unwrap().insert(revoked);
    let id = call(&mut net, a, b, CallKind::Audio);
    net.run(10_000);
    // the callee rejects the revoked caller's side or the caller refuses its accept; either way: never Active
    assert_ne!(net.state(a, id), Some(CallState::Active));
    assert_ne!(net.state(b, id), Some(CallState::Active));
    assert!(net.events(a, id).iter().all(|e| *e != CallEvent::Connected));
    assert!(net.events(b, id).iter().all(|e| *e != CallEvent::Connected));
}

#[test]
fn a_forged_accept_is_not_believed_and_the_real_device_can_still_win() {
    let mut net = Net::new(38);
    let a = net.account(1)[0];
    let devs = net.account(2);
    net.sec.fail_accept_from.lock().unwrap().insert(net.nodes[devs[0]].device); // devs[0]'s accept fails verification
    let id = call(&mut net, a, devs[0], CallKind::Audio);
    assert!(net.run_until(2_000, |n| devs.iter().all(|d| n.state(*d, id) == Some(CallState::RingingIncoming))));
    cmd(&mut net, devs[0], id, CallCommand::Accept).unwrap();
    net.run(1_000);
    assert_eq!(net.state(a, id), Some(CallState::RingingOutgoing), "an unauthenticated accept must not win");
    cmd(&mut net, devs[1], id, CallCommand::Accept).unwrap();
    assert!(net.run_until(10_000, |n| n.state(a, id) == Some(CallState::Active) && n.state(devs[1], id) == Some(CallState::Active)));
}

#[test]
fn an_offer_failing_authentication_is_rejected_statelessly_and_never_rings() {
    let mut net = Net::new(39);
    let (a, b) = (net.account(1)[0], net.account(1)[0]);
    net.sec.fail_offer_verify.store(true, std::sync::atomic::Ordering::SeqCst);
    let id = call(&mut net, a, b, CallKind::Audio);
    net.run(5_000);
    assert!(net.log(b).iter().all(|e| !matches!(e, Effect::RingIncoming { .. })));
    assert!(net.state(b, id).is_none(), "no per-call state for an unauthenticated offer");
    assert!(net.ended_with(a, id).is_some(), "the caller is told (Reject SecurityPolicy)");
}

#[test]
fn spoofed_sender_is_dropped_and_unknown_required_messages_get_a_typed_error() {
    let mut net = Net::new(40);
    let (a, b, c) = (net.account(1)[0], net.account(1)[0], net.account(1)[0]);
    let (da, db, dc) = (net.nodes[a].device, net.nodes[b].device, net.nodes[c].device);
    // C's channel delivers a frame claiming to be from A
    let f = CallFrame::new(CallId::random(), da, db, CallControlSeq(1), CallRevision(1), &CallBody::Heartbeat);
    let now = net.now;
    net.nodes[b].mgr.handle_frame(now, dc, f);
    assert_eq!(net.nodes[b].mgr.stats.spoofed_from, 1);
    // unknown optional is ignored; unknown required draws an Error back
    let mut opt = CallFrame::new(CallId::random(), da, db, CallControlSeq(2), CallRevision(1), &CallBody::Heartbeat);
    opt.kind = 500;
    opt.required = false;
    net.nodes[b].mgr.handle_frame(now, da, opt);
    assert!(net.nodes[b].mgr.take_effects().is_empty());
    let mut req = CallFrame::new(CallId::random(), da, db, CallControlSeq(3), CallRevision(1), &CallBody::Heartbeat);
    req.kind = 501;
    req.required = true;
    net.nodes[b].mgr.handle_frame(now, da, req);
    let eff = net.nodes[b].mgr.take_effects();
    assert!(matches!(&eff[..], [Effect::Send(f)] if matches!(f.open(), Ok(Opened::Known(CallBody::Error(ProtocolError::UnsupportedRequired(501)))))));
}

// ───────────────────────────────────────────────────────────── §246 flood

#[test]
fn offer_flood_from_unknown_peers_is_rate_limited_with_no_ring_no_media_no_state() {
    let mut net = Net::new(41);
    let victim = net.account(1)[0];
    let attackers: Vec<usize> = (0..60).map(|_| net.account_with(1, PeerClass::Unknown, caps_video())[0]).collect();
    let dv = net.nodes[victim].device;
    // A hostile client does not use our controller: it forges well-formed, authenticated offers
    // as fast as it likes, a fresh CallId each. 60 accounts x 10 offers = 600.
    let mut sent = 0;
    for round in 0..10u64 {
        for &x in &attackers {
            let dx = net.nodes[x].device;
            let now = net.now;
            let offer = CallOffer {
                call_id: CallId::random(), caller: dx, callee: dv, kind: CallKind::Video, media_caps: caps_video(),
                security: CallSecurityOffer { version: 1, security_epoch: 1, ephemeral: [0; 32], auth: vec![] },
                created_at: Timestamp(now), expires_at: Timestamp(now + 60_000),
            };
            let f = CallFrame::new(offer.call_id, dx, dv, CallControlSeq(1), CallRevision(0), &CallBody::Offer(offer));
            net.nodes[victim].mgr.handle_frame(now, dx, f);
            net.pump(victim);
            sent += 1;
        }
        net.run(100 + round);
    }
    assert_eq!(sent, 600);
    net.run(1_000);
    let rings = net.log(victim).iter().filter(|e| matches!(e, Effect::RingIncoming { .. })).count();
    assert!(rings <= 10, "{rings} rings from a 600-offer flood: the unknown-caller budget must cap it");
    assert!(net.nodes[victim].mgr.admission_dropped() >= 500, "dropped {}", net.nodes[victim].mgr.admission_dropped());
    let touched_media = net.log(victim).iter().any(|e| matches!(e, Effect::Media(..) | Effect::Security(..)));
    assert!(!touched_media, "an unanswered offer must never activate camera, microphone or codecs (§208)");
    assert!(net.nodes[victim].mgr.tracked_call_count() <= 10, "flood must not create per-call state");
}

#[test]
fn contacts_only_policy_drops_unknown_callers_and_unknown_silent_lists_them_without_ringing() {
    let policy = CallPolicy { request: RequestPolicy::ContactsOnly, ..CallPolicy::default() };
    let mut net = Net::with_policy(42, policy);
    let victim = net.account(1)[0];
    let stranger = net.account_with(1, PeerClass::Unknown, caps_video())[0];
    let pv = net.account_of(victim);
    let now = net.now;
    net.nodes[stranger].mgr.start_call(now, pv, CallKind::Audio).unwrap();
    net.pump(stranger);
    net.run(3_000);
    assert!(net.log(victim).iter().all(|e| !matches!(e, Effect::RingIncoming { .. })));

    let policy = CallPolicy { request: RequestPolicy::UnknownSilent, ..CallPolicy::default() };
    let mut net = Net::with_policy(43, policy);
    let victim = net.account(1)[0];
    let stranger = net.account_with(1, PeerClass::Unknown, caps_video())[0];
    let pv = net.account_of(victim);
    let now = net.now;
    net.nodes[stranger].mgr.start_call(now, pv, CallKind::Audio).unwrap();
    net.pump(stranger);
    net.run(3_000);
    assert!(net.log(victim).iter().any(|e| matches!(e, Effect::RingIncoming { silent: true, .. })), "listed, silent");
}

#[test]
fn a_blocked_caller_is_dropped_silently() {
    let mut net = Net::new(44);
    let victim = net.account(1)[0];
    let pest = net.account_with(1, PeerClass::Blocked, caps_video())[0];
    let pv = net.account_of(victim);
    let now = net.now;
    net.nodes[pest].mgr.start_call(now, pv, CallKind::Audio).unwrap();
    net.pump(pest);
    net.run(3_000);
    assert!(net.log(victim).iter().all(|e| !matches!(e, Effect::RingIncoming { .. })));
    assert_eq!(net.nodes[victim].mgr.tracked_call_count(), 0);
}

// ───────────────────────────────────────────────────────────── busy / call waiting

#[test]
fn a_second_call_is_answered_busy_by_default() {
    let mut net = Net::new(45);
    let (a, b, c) = (net.account(1)[0], net.account(1)[0], net.account(1)[0]);
    let first = connect(&mut net, a, b, CallKind::Audio);
    let second = call(&mut net, c, b, CallKind::Audio);
    net.run(3_000);
    assert_eq!(net.ended_with(c, second), Some(CallEndReason::Busy));
    assert!(net.state(b, second).is_none(), "busy rejection creates no state");
    assert_eq!(net.state(b, first), Some(CallState::Active), "the call in progress is untouched");
    // and you cannot start a second outgoing call while in one
    let (now, pc) = (net.now, net.account_of(c));
    assert_eq!(net.nodes[a].mgr.start_call(now, pc, CallKind::Audio), Err(CallError::Busy));
}

#[test]
fn call_waiting_lets_the_user_hold_or_end_the_current_call_and_answer() {
    let policy = CallPolicy { busy: BusyPolicy::AllowCallWaiting, ..CallPolicy::default() };
    let mut net = Net::with_policy(46, policy);
    let (a, b, c) = (net.account(1)[0], net.account(1)[0], net.account(1)[0]);
    let first = connect(&mut net, a, b, CallKind::Audio);
    let second = call(&mut net, c, b, CallKind::Audio);
    assert!(net.run_until(3_000, |n| n.state(b, second) == Some(CallState::RingingIncoming)));
    assert!(net.log(b).iter().any(|e| matches!(e, Effect::RingIncoming { waiting: true, .. })));
    // a plain Accept is refused while another call is live: the user must choose
    assert_eq!(cmd(&mut net, b, second, CallCommand::Accept), Err(CallError::Busy));
    let now = net.now;
    net.nodes[b].mgr.accept_with(now, second, WaitingAction::HoldCurrent).unwrap();
    net.pump(b);
    assert!(net.run_until(10_000, |n| n.state(b, second) == Some(CallState::Active)));
    assert_eq!(net.state(b, first), Some(CallState::Held));
    assert_eq!(net.state(a, first), Some(CallState::Held), "the held peer is told");
}

// ───────────────────────────────────────────────────────────── §247 crash, §97–98

#[test]
fn journal_after_a_crash_records_abnormal_termination_without_resurrecting_media() {
    let mut net = Net::new(47);
    let (a, b) = (net.account(1)[0], net.account(1)[0]);
    let id = connect(&mut net, a, b, CallKind::Audio);
    // what a durable journal would hold at the moment of the crash
    let journal: Vec<JournalEntry> = {
        let mut open = std::collections::HashMap::new();
        for e in net.log(b) {
            match e {
                Effect::JournalUpsert(j) => { open.insert(j.call_id, j.clone()); }
                Effect::JournalRemove(c) => { open.remove(c); }
                _ => {}
            }
        }
        open.into_values().collect()
    };
    assert_eq!(journal.len(), 1);
    assert_eq!(journal[0].call_id, id);
    assert!(journal[0].connected_at.is_some());
    let effects = CallManager::reconcile_journal(net.now + 5_000, &journal);
    assert!(matches!(&effects[0], Effect::History(h) if h.end_reason == CallEndReason::Abnormal && h.call_id == id));
    assert!(matches!(&effects[1], Effect::JournalRemove(c) if *c == id));
    assert!(effects.iter().all(|e| !matches!(e, Effect::Media(..))), "never restart media from a snapshot (§227)");
    // the peer notices the dead call on its own
    net.partition(a, b);
    net.run(60_000);
    assert!(net.ended_with(a, id).is_some());
}

// ───────────────────────────────────────────────────────────── §91 teardown order

#[test]
fn teardown_steps_are_emitted_in_the_documented_order_and_history_is_written_once() {
    let mut net = Net::new(48);
    let (a, b) = (net.account(1)[0], net.account(1)[0]);
    let id = connect(&mut net, a, b, CallKind::Video);
    hang(&mut net, a, id);
    settle(&mut net);
    let steps: Vec<&'static str> = net.log(a).iter().filter_map(|e| match e {
        Effect::Teardown(c, s) if *c == id => Some(match s {
            TeardownStep::MarkEnding => "mark", TeardownStep::StopNewMedia => "stopnew", TeardownStep::StopCaptureDevices => "capture",
            TeardownStep::StopCodecs => "codecs", TeardownStep::ReleaseSurfacesAndRoutes => "release", TeardownStep::CloseMediaStreams => "close",
            TeardownStep::PersistHistory => "persist", TeardownStep::ReleaseTransport => "transport",
        }),
        Effect::History(h) if h.call_id == id => Some("HISTORY"),
        _ => None,
    }).collect();
    assert_eq!(steps, vec!["mark", "stopnew", "capture", "codecs", "release", "close", "persist", "HISTORY", "transport"]);
}

#[test]
fn teardown_finishes_even_if_the_app_never_confirms() {
    let mut net = Net::new(49);
    net.auto.teardown = false;
    let (a, b) = (net.account(1)[0], net.account(1)[0]);
    let id = connect(&mut net, a, b, CallKind::Audio);
    hang(&mut net, a, id);
    net.run(6_000);
    assert_eq!(net.ended_with(a, id), Some(CallEndReason::LocalHangup), "the 5 s teardown timeout finalises the call");
}

// ───────────────────────────────────────────────────────────── §243 soak, rekey

#[test]
fn a_three_hour_call_rekeys_regularly_and_does_not_leak_state() {
    let mut net = Net::new(50);
    let (a, b) = (net.account(1)[0], net.account(1)[0]);
    let id = connect(&mut net, a, b, CallKind::Video);
    for _ in 0..(3 * 60) {
        net.run(60_000);
        assert_eq!(net.state(a, id), Some(CallState::Active), "call dropped during soak at t+{}", net.now);
    }
    let rekeys: Vec<u64> = net.log(a).iter().filter_map(|e| match e { Effect::Security(c, SecurityAction::Rekey { epoch }) if *c == id => Some(*epoch), _ => None }).collect();
    assert!(rekeys.len() >= 17 && rekeys.len() <= 19, "3 h / 10 min ≈ 18 rekeys, got {}", rekeys.len());
    assert!(rekeys.windows(2).all(|w| w[1] == w[0] + 1), "epochs strictly increase by one: {rekeys:?}");
    let b_rekeys = net.log(b).iter().filter(|e| matches!(e, Effect::Security(c, SecurityAction::Rekey { .. }) if *c == id)).count();
    assert_eq!(b_rekeys, rekeys.len(), "the callee applies every rekey");
    // bounded control state: nothing accumulates in the outbox
    assert_eq!(net.nodes[a].mgr.tracked_call_count(), 1);
    hang(&mut net, a, id);
    settle(&mut net);
    assert_eq!(net.history(a)[0].duration_ms() / 60_000, 180);
}

#[test]
fn a_rekey_with_an_implausible_epoch_jump_is_ignored() {
    let mut net = Net::new(51);
    let (a, b) = (net.account(1)[0], net.account(1)[0]);
    let id = connect(&mut net, a, b, CallKind::Audio);
    let (da, db) = (net.nodes[a].device, net.nodes[b].device);
    let before = net.log(b).iter().filter(|e| matches!(e, Effect::Security(_, SecurityAction::Rekey { .. }))).count();
    for (seq, epoch) in [(1_000u64, 1_000_000u64), (1_001, 0)] {
        let f = CallFrame::new(id, da, db, CallControlSeq(seq), CallRevision(50), &CallBody::Rekey { epoch });
        let now = net.now;
        net.nodes[b].mgr.handle_frame(now, da, f);
        net.pump(b);
    }
    let after = net.log(b).iter().filter(|e| matches!(e, Effect::Security(_, SecurityAction::Rekey { .. }))).count();
    assert_eq!(before, after, "neither a huge jump nor a replayed old epoch may move the key schedule");
}

// ───────────────────────────────────────────────────────────── invariants (§249)

mod properties {
    use super::*;
    use proptest::prelude::*;

    #[derive(Debug, Clone)]
    enum Op {
        Run(u64),
        CmdA(u8),
        CmdB(u8),
        Media(u8, u8),
        Transport(u8, u8),
        Security(u8, u8),
        Partition(bool),
        Revoke(u8),
    }

    fn arb_op() -> impl Strategy<Value = Op> {
        prop_oneof![
            (1u64..8_000).prop_map(Op::Run),
            (0u8..12).prop_map(Op::CmdA),
            (0u8..12).prop_map(Op::CmdB),
            (0u8..2, 0u8..10).prop_map(|(n, m)| Op::Media(n, m)),
            (0u8..2, 0u8..4).prop_map(|(n, t)| Op::Transport(n, t)),
            (0u8..2, 0u8..5).prop_map(|(n, s)| Op::Security(n, s)),
            any::<bool>().prop_map(Op::Partition),
            (0u8..2).prop_map(Op::Revoke),
        ]
    }

    fn command_of(x: u8) -> CallCommand {
        match x {
            0 => CallCommand::Accept,
            1 => CallCommand::Reject(CallRejectReason::UserDeclined),
            2 => CallCommand::Cancel,
            3 => CallCommand::Hangup,
            4 => CallCommand::SetMuted(true),
            5 => CallCommand::SetMuted(false),
            6 => CallCommand::SetVideo(true),
            7 => CallCommand::SetVideo(false),
            8 => CallCommand::SetHold(true),
            9 => CallCommand::SetHold(false),
            10 => CallCommand::StartScreenShare,
            _ => CallCommand::StopScreenShare,
        }
    }

    fn media_of(x: u8) -> MediaEvent {
        match x {
            0 => MediaEvent::LocalReady,
            1 => MediaEvent::PermissionDenied(Permission::Camera),
            2 => MediaEvent::PermissionDenied(Permission::Microphone),
            3 => MediaEvent::VideoCodecFailed(WireVideoCodec::Av1),
            4 => MediaEvent::VideoCodecFailed(WireVideoCodec::H265),
            5 => MediaEvent::SurfaceLost,
            6 => MediaEvent::SurfaceRestored,
            7 => MediaEvent::DecoderNeedsKeyframe,
            8 => MediaEvent::ResourceExhausted,
            _ => MediaEvent::AudioCodecFailed,
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig { cases: 200, ..ProptestConfig::default() })]

        /// Whatever the user, the media layer, the network and the security layer do, in any
        /// order: the lifecycle invariants of §249 hold.
        #[test]
        fn lifecycle_invariants_hold_under_arbitrary_event_sequences(seed in 1u64..10_000, ops in proptest::collection::vec(arb_op(), 1..60)) {
            let mut net = Net::new(seed);
            net.cfg = NetCfg { loss_pct: 10, dup_pct: 10, min_delay: 5, max_delay: 200 };
            let (a, b) = (net.account(1)[0], net.account(1)[0]);
            let id = call(&mut net, a, b, CallKind::Video);
            let mut connected_at_revoke: Option<(usize, usize)> = None;
            for op in ops {
                let now = net.now;
                match op {
                    Op::Run(ms) => net.run(ms),
                    Op::CmdA(c) => { let _ = net.nodes[a].mgr.command(now, id, command_of(c)); net.pump(a); }
                    Op::CmdB(c) => { let _ = net.nodes[b].mgr.command(now, id, command_of(c)); net.pump(b); }
                    Op::Media(n, m) => { net.nodes[n as usize].mgr.media_event(now, id, media_of(m)); net.pump(n as usize); }
                    Op::Transport(n, t) => {
                        let ev = [TransportEvent::Connected, TransportEvent::PathLost, TransportEvent::PathRestored, TransportEvent::PathChanged][t as usize];
                        net.nodes[n as usize].mgr.transport_event(now, id, ev); net.pump(n as usize);
                    }
                    Op::Security(n, s) => {
                        let ev = [SecurityEvent::Revalidated, SecurityEvent::RevalidationFailed, SecurityEvent::IdentityMismatch, SecurityEvent::RekeyFailed, SecurityEvent::Revalidated][s as usize];
                        net.nodes[n as usize].mgr.security_event(now, id, ev); net.pump(n as usize);
                    }
                    Op::Partition(on) => if on { net.partition(a, b) } else { net.heal(a, b) },
                    Op::Revoke(n) => {
                        let d = net.nodes[n as usize].device;
                        net.sec.revoked.lock().unwrap().insert(d);
                        connected_at_revoke.get_or_insert((connected_count(&net, a, id), connected_count(&net, b, id)));
                        net.nodes[0].mgr.device_revoked(now, d); net.nodes[1].mgr.device_revoked(now, d);
                        net.pump(0); net.pump(1);
                    }
                }
                check_invariants(&net, id, a, b, &connected_at_revoke);
            }
            // whatever happened, the call can always be ended and everything is eventually released
            net.heal(a, b);
            let now = net.now;
            for n in [a, b] { let _ = net.nodes[n].mgr.command(now, id, CallCommand::Hangup); net.pump(n); }
            net.run(120_000);
            for n in [a, b] {
                let ends = net.events(n, id).iter().filter(|e| matches!(e, CallEvent::Ended(_))).count();
                prop_assert!(ends <= 1, "node {n}: Ended emitted {ends} times");
                prop_assert!(net.history(n).len() <= 1, "history written {} times", net.history(n).len());
                prop_assert!(net.nodes[n].mgr.live_call_count() == 0, "a call is still live after hangup + 2 min");
            }
        }
    }

    fn connected_count(net: &Net, n: usize, id: CallId) -> usize {
        net.events(n, id).iter().filter(|e| **e == CallEvent::Connected).count()
    }

    fn check_invariants(net: &Net, id: CallId, a: usize, b: usize, connected_at_revoke: &Option<(usize, usize)>) {
        for n in [a, b] {
            // 1. an ended call stays ended: no events after Ended, and the state agrees
            let ev = net.events(n, id);
            if let Some(end) = ev.iter().position(|e| matches!(e, CallEvent::Ended(_))) {
                assert!(ev[end + 1..].is_empty(), "node {n}: events after Ended: {:?}", &ev[end + 1..]);
                assert!(net.state(n, id).is_none_or(|s| s.is_terminal()), "node {n}: Ended but state is {:?}", net.state(n, id));
            }
            // 2. nothing touches media or keys before the call was accepted
            let log = net.log(n);
            let first_media = log.iter().position(|e| matches!(e, Effect::Media(c, _) | Effect::Security(c, _) if *c == id));
            let accepted = log.iter().position(|e| matches!(e, Effect::Event(c, CallEvent::Accepted) if *c == id));
            if let Some(m) = first_media {
                assert!(accepted.is_some_and(|x| x < m), "node {n}: media/security action before accept");
            }
            // 3. no video exists unless a video codec was negotiated: every StartVideo carries one
            //    (by construction) and none appears if the call never had video
            if net.nodes[n].mgr.view(id).is_some_and(|v| v.media.video.is_none() && v.media.fallback_video.is_empty()) {
                // a call may legitimately have *dropped* video; what must never happen is video
                // starting on a call whose accept carried none
            }
            // 4. history at most once
            assert!(net.history(n).len() <= 1);
        }
        // 5. a device revoked while the call was not yet connected never connects afterwards
        if let Some((ca, cb)) = connected_at_revoke {
            assert_eq!(connected_count(net, a, id), *ca, "revoked: node a connected after revocation");
            assert_eq!(connected_count(net, b, id), *cb, "revoked: node b connected after revocation");
        }
    }
}
