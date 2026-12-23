//! The whole call stack, both ends, under a deterministic simulation (Part 29 §272).

mod common;

use common::*;
use siar_call_coordinator::{MediaIn, UiEvent};
use siar_call_core::*;
use siar_call_protocol::*;
use siar_calls::scheduler::{Class, SchedulerConfig};
use siar_media_av1::{Av1EncoderSettings, Av1SoftwareDecoder, Av1SoftwareEncoder};

fn fake() -> CodecFactory {
    Box::new(|| (Box::new(FakeEnc::new(300, 6_000, 1_200)), Box::new(FakeDec::default())))
}

/// ~720 kbps of video at 30 fps: more than the 450 kbps the scheduler is allowed to use.
fn fake_heavy() -> CodecFactory {
    Box::new(|| (Box::new(FakeEnc::new(300, 9_000, 3_000)), Box::new(FakeDec::default())))
}

fn av1() -> CodecFactory {
    Box::new(|| {
        (
            Box::new(Av1SoftwareEncoder::new(Av1EncoderSettings { width: 16, height: 16, speed: 10, target_bitrate_bps: 200_000, max_key_frame_interval: 600 }).unwrap()),
            Box::new(Av1SoftwareDecoder::new().unwrap()),
        )
    })
}

fn sim(seed: u64, uplink: Option<u64>, f: fn() -> CodecFactory) -> Sim {
    Sim::new(seed, SchedulerConfig { rate_bps: 100_000_000, burst_bytes: 1 << 20, ..Default::default() }, uplink, f)
}

#[test]
fn a_real_video_call_runs_end_to_end_persists_history_and_wipes_its_keys() {
    let mut s = sim(1, None, av1);
    let (a, b) = (0, 1);
    let id = s.connect(a, b, CallKind::Video);
    s.run(3_000);
    for n in [a, b] {
        let p = &s.nodes[n].planes[&id];
        assert!(p.stats.decoded >= 50, "node {n}: decoded {} frames in 3 s of real AV1", p.stats.decoded);
        assert_eq!(p.stats.decode_errors, 0, "node {n}");
        assert!(s.nodes[n].coord.has_keys(id));
    }
    assert!(s.nodes[b].audio_latency_ms.len() > 100, "audio flowed too");
    // the crash journal tracks the live call, encrypted
    assert_eq!(s.nodes[a].store().journal().unwrap().len(), 1);

    s.cmd(a, id, CallCommand::Hangup).unwrap();
    s.run(5_000);
    assert_eq!(s.ended(a, id), Some(CallEndReason::LocalHangup));
    assert_eq!(s.ended(b, id), Some(CallEndReason::RemoteHangup));
    for n in [a, b] {
        let (h, bad) = s.nodes[n].store().history().unwrap();
        assert_eq!((h.len(), bad), (1, 0), "node {n}: exactly one history entry");
        assert!(h[0].duration_ms() >= 2_500, "duration {}", h[0].duration_ms());
        assert!(s.nodes[n].store().journal().unwrap().is_empty(), "node {n}: journal cleared once history is safe");
        assert!(!s.nodes[n].coord.has_keys(id), "node {n}: keys wiped at the end of the call");
    }
}

fn run_congested(scheduler_rate_bps: u64) -> (Sim, u64) {
    let sched = SchedulerConfig { rate_bps: scheduler_rate_bps, burst_bytes: 3_000, ..Default::default() };
    let mut s = Sim::new(5, sched, Some(500_000), fake_heavy);
    s.prop_ms = 20;
    let id = s.connect(0, 1, CallKind::Video);
    let dev_b = s.device(1);
    for _ in 0..80 {
        // 10 s: a background transfer of ~500 kbps on the same uplink on top of the call
        let now = s.now;
        let _ = s.nodes[0].coord.enqueue_background(now, dev_b, &vec![0u8; 6_250]);
        s.run(100);
    }
    assert_eq!(s.state(0, id), Some(CallState::Active));
    let sent_at_end = s.nodes[0].audio_sent;
    s.run(400); // let what is in flight land
    (s, sent_at_end)
}

#[test]
fn voice_stays_clear_on_a_congested_uplink_and_the_picture_absorbs_it() {
    let (mut prioritised, sent) = run_congested(450_000); // scheduler paced just under the 500 kbps link
    let (naive, _) = run_congested(1_000_000_000); // no pacing: everything straight into the link FIFO

    let got = prioritised.nodes[1].audio_latency_ms.len() as u64;
    let (p99, naive_p99) = (prioritised.audio_p99(1), naive.audio_p99(1));
    assert!(got >= sent, "voice lost under congestion: {got} arrived of {sent} sent before the cut-off");
    assert!(p99 <= 120, "audio p99 latency {p99} ms with priority");
    assert!(naive_p99 >= 500, "baseline sanity: without priority bufferbloat wrecks voice (p99 {naive_p99} ms)");
    assert!(naive_p99 > 5 * p99, "priority is what protects voice: {p99} ms vs {naive_p99} ms");

    let st = &prioritised.nodes[0].planes.values().next().unwrap().stats;
    assert!(st.skipped_congestion > 0, "the encoder shed frames instead of queueing them");
    let rx = &prioritised.nodes[1].planes.values().next().unwrap().stats;
    assert!(rx.decoded > 40, "…but video still flowed ({} frames decoded)", rx.decoded);
    assert_eq!(prioritised.nodes[0].coord.scheduler().stats.dropped_stale[Class::Audio as usize], 0, "never a stale or dropped voice packet");
    let stats = prioritised.nodes[0].coord.scheduler().stats.clone();
    let video_bytes = stats.sent_bytes[Class::VideoKey as usize] + stats.sent_bytes[Class::VideoDelta as usize];
    assert!(stats.sent_bytes[Class::Bulk as usize] < video_bytes / 4, "the background transfer is starved first ({} B vs {} B of video)", stats.sent_bytes[Class::Bulk as usize], video_bytes);
    assert_eq!(stats.dropped_stale[Class::Bulk as usize], 0, "…but never dropped: it waits");
}

#[test]
fn the_keys_ratchet_every_ten_minutes_for_over_half_an_hour_without_losing_a_frame() {
    let mut s = sim(7, None, fake);
    let id = s.connect(0, 1, CallKind::Audio);
    for _ in 0..31 {
        s.run(60_000);
        assert_eq!(s.state(0, id), Some(CallState::Active), "call dropped at t+{}", s.now);
    }
    let (ea, eb) = (s.nodes[0].coord.key_epoch(id).unwrap(), s.nodes[1].coord.key_epoch(id).unwrap());
    assert!(ea >= 4, "epoch {ea}: three rekeys on top of the initial epoch");
    assert_eq!(ea, eb, "both sides converged");
    for (n, node) in s.nodes.iter().take(2).enumerate() {
        assert_eq!(node.coord.stats.media_rejected, 0, "node {n}: no frame failed to open across rekeys");
    }
    let sent = s.nodes[0].audio_sent;
    let got = s.nodes[1].audio_latency_ms.len() as u64;
    assert!(got * 1000 >= sent * 998, "audio {got}/{sent} delivered across 31 minutes");
}

#[test]
fn a_device_revoked_mid_call_loses_its_keys_and_the_call_ends_with_a_security_reason() {
    let mut s = sim(9, None, fake);
    let id = s.connect(0, 1, CallKind::Video);
    s.run(1_000);
    let (b_dev, b_id) = (s.device(1), &s.nodes[1].id);
    // Bob's account owner revokes his device: a new signed directory generation
    s.dir.accept_directory(b_id.directory(2, siar_identity_multidevice::DeviceStatus::Revoked), &b_id.root.root_public_key()).unwrap();
    let now = s.now;
    s.nodes[0].coord.device_revoked(now, b_dev);
    s.drain(0);
    s.run(5_000);
    assert_eq!(s.ended(0, id), Some(CallEndReason::SecurityError));
    assert!(!s.nodes[0].coord.has_keys(id), "keys wiped immediately");
    assert_eq!(s.ended(1, id), Some(CallEndReason::SecurityError), "the revoked side is told why");
    // anything the revoked device still sends is dropped without being opened
    let before = s.nodes[0].coord.stats.media_from_unknown_peer + s.nodes[0].coord.stats.media_rejected;
    let now = s.now;
    s.nodes[0].coord.on_media_packet(now, b_dev, &[1u8; 64]);
    assert!(s.nodes[0].coord.stats.media_from_unknown_peer + s.nodes[0].coord.stats.media_rejected > before);
}

#[test]
fn a_crash_mid_call_is_recorded_as_abnormal_on_restart_and_nothing_is_resurrected() {
    let mut s = sim(11, None, fake);
    let id = s.connect(0, 1, CallKind::Audio);
    s.run(2_000);
    assert_eq!(s.nodes[0].store().journal().unwrap().len(), 1);
    s.restart(0); // process killed: no hangup, no history written
    let now = s.now;
    assert_eq!(s.nodes[0].coord.recover(now), 1);
    let (h, _) = s.nodes[0].store().history().unwrap();
    assert_eq!(h.len(), 1);
    assert_eq!((h[0].call_id, h[0].end_reason), (id, CallEndReason::Abnormal));
    assert!(s.nodes[0].store().journal().unwrap().is_empty(), "journal reconciled");
    assert!(s.nodes[0].coord.snapshot().is_empty(), "the call is not resurrected");
    assert!(!s.nodes[0].coord.has_keys(id));
    // the peer notices on its own: no heartbeats arrive, then its grace window runs out
    assert!(s.run_until(90_000, |s| s.ended(1, id).is_some()), "peer never ended the orphaned call");
    assert_eq!(s.ended(1, id), Some(CallEndReason::NetworkLost));
}

#[test]
fn history_is_not_lost_when_storage_fails_during_the_call_and_recovers_in_order() {
    let mut s = sim(13, None, fake);
    s.nodes[0].repo.fail.store(true, std::sync::atomic::Ordering::SeqCst);
    let id = s.connect(0, 1, CallKind::Audio);
    s.run(2_000);
    s.cmd(0, id, CallCommand::Hangup).unwrap();
    s.run(3_000);
    assert!(s.nodes[0].coord.pending_store_len() > 0, "writes are queued, not dropped");
    assert!(s.nodes[0].store().history().unwrap().0.is_empty());
    s.nodes[0].repo.fail.store(false, std::sync::atomic::Ordering::SeqCst);
    s.run(1_000);
    assert_eq!(s.nodes[0].coord.pending_store_len(), 0);
    assert_eq!(s.nodes[0].store().history().unwrap().0.len(), 1, "the entry arrived once storage came back");
    assert!(s.nodes[0].store().journal().unwrap().is_empty(), "and the journal entry was removed after it, in order");
}

#[test]
fn media_from_strangers_garbage_and_replays_is_dropped_and_never_reaches_the_decoder() {
    let mut s = sim(15, None, fake);
    let id = s.connect(0, 1, CallKind::Audio);
    let (a_dev, b_dev) = (s.device(0), s.device(1));
    let now = s.now;
    // a stranger, and garbage from the real peer
    s.nodes[0].coord.on_media_packet(now, siar_domain::DeviceId::new(), &[7u8; 80]);
    assert_eq!(s.nodes[0].coord.stats.media_from_unknown_peer, 1);
    s.nodes[0].coord.on_media_packet(now, b_dev, &[7u8; 80]);
    assert_eq!(s.nodes[0].coord.stats.media_rejected, 1);
    // a genuine frame opens once; replaying the same datagrams is rejected
    let _ = s.nodes[1].coord.take_output();
    s.nodes[1].coord.send_media(now, id, StreamKind::Control, Class::Control, 0, b"genuine").unwrap();
    let datagrams: Vec<Vec<u8>> = s.nodes[1].coord.take_output().media.into_iter().map(|(_, d)| d).collect();
    assert!(!datagrams.is_empty());
    for d in &datagrams {
        s.nodes[0].coord.on_media_packet(now, b_dev, d);
    }
    let first = s.nodes[0].coord.take_output().media_in;
    assert!(first.iter().any(|(_, m): &(CallId, MediaIn)| m.payload == b"genuine"));
    for d in &datagrams {
        s.nodes[0].coord.on_media_packet(now, b_dev, d);
    }
    assert!(s.nodes[0].coord.take_output().media_in.is_empty(), "a replayed frame is not delivered twice");
    assert_eq!(s.nodes[0].coord.stats.media_rejected, 2);
    let _ = a_dev;
}

#[test]
fn ring_stop_and_missed_call_reach_the_ui_and_the_missed_call_is_persisted() {
    let mut s = sim(17, None, fake);
    let id = s.call(0, 1, CallKind::Video);
    assert!(s.run_until(3_000, |s| s.nodes[1].ui.iter().any(|e| matches!(e, UiEvent::Incoming { .. }))));
    assert!(matches!(s.nodes[1].ui.iter().find(|e| matches!(e, UiEvent::Incoming { .. })), Some(UiEvent::Incoming { call, silent: false, waiting: false, kind: CallKind::Video, .. }) if *call == id));
    s.cmd(0, id, CallCommand::Cancel).unwrap();
    s.run(3_000);
    assert!(s.nodes[1].ui.iter().any(|e| matches!(e, UiEvent::StopRinging(c) if *c == id)));
    assert!(s.nodes[1].ui.iter().any(|e| matches!(e, UiEvent::Missed(m) if m.call_id == id)));
    let missed = s.nodes[1].store().missed().unwrap();
    assert_eq!(missed.len(), 1);
    assert_eq!(missed[0].caller, s.nodes[0].id.account);
    assert!(s.nodes[1].coord.snapshot().is_empty());
}

#[test]
fn an_outage_and_reconnect_resumes_audio_and_video_on_rebound_keys() {
    let mut s = sim(19, None, fake);
    let id = s.connect(0, 1, CallKind::Video);
    s.run(2_000);
    let decoded_before = s.nodes[1].planes[&id].stats.decoded;
    s.blocked = true;
    let now = s.now;
    for n in 0..2 {
        s.nodes[n].coord.on_transport_event(now, id, TransportEvent::PathLost);
        s.drain(n);
    }
    s.run(3_000);
    assert_eq!(s.state(0, id), Some(CallState::Reconnecting));
    s.blocked = false;
    let now = s.now;
    for n in 0..2 {
        s.nodes[n].coord.on_transport_event(now, id, TransportEvent::PathRestored);
        s.drain(n);
    }
    s.run(5_000);
    assert_eq!(s.state(0, id), Some(CallState::Active));
    assert_eq!(s.state(1, id), Some(CallState::Active));
    let after = s.nodes[1].planes[&id].stats.decoded;
    assert!(after > decoded_before + 40, "video resumed after the outage: {decoded_before} → {after}");
    assert_eq!(s.nodes[1].planes[&id].stats.decode_errors, 0, "and resumed from a clean keyframe, not by decoding garbage");
    let lat_after = s.nodes[1].audio_latency_ms.iter().rev().take(50).copied().max().unwrap_or(0);
    assert!(lat_after <= 100, "audio is back and prompt: {lat_after} ms");
}
