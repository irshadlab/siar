//! The desktop runtime end to end: real Opus, real AV1, real signed handshake and sealed media,
//! driven through the async runner over an in-memory link, in virtual time.

mod common;

use std::sync::atomic::Ordering;
use std::sync::Arc;

use common::*;
use siar_call_core::*;
use siar_call_io::memory::Switch;
use siar_call_protocol::CallKind;
use tokio::time::{sleep, Duration};

struct Pair {
    a: Peer,
    b: Peer,
    sw: Arc<Switch>,
}

fn pair(codecs_a: Option<Box<dyn siar_call_runtime::CodecProvider>>, codecs_b: Option<Box<dyn siar_call_runtime::CodecProvider>>) -> Pair {
    let (ia, ib) = (Identity::new(), Identity::new());
    let dir = directory_for(&[&ia, &ib], &[]);
    let sw = Arc::new(Switch::default());
    let (la, ra) = sw.join(ia.device, 1_100);
    let (lb, rb) = sw.join(ib.device, 1_100);
    let a = make_peer(&dir, ia, Arc::new(la), ra, 440.0, codecs_a);
    let b = make_peer(&dir, ib, Arc::new(lb), rb, 1_000.0, codecs_b);
    Pair { a, b, sw }
}

async fn connect(p: &Pair, kind: CallKind) -> siar_call_protocol::CallId {
    let call = p.a.handle.start_call(p.b.id.account, kind).await.unwrap();
    ring_and_accept(&p.b.handle).await;
    assert!(wait_state(&p.a.handle, call, CallState::Active, 10_000).await, "caller never became Active");
    assert!(wait_state(&p.b.handle, call, CallState::Active, 10_000).await, "callee never became Active");
    call
}

fn played(p: &Peer) -> Vec<i16> {
    p.dev.lock().unwrap().played.clone()
}

#[tokio::test(start_paused = true)]
async fn a_video_call_runs_end_to_end_through_the_runtime_with_real_codecs() {
    let p = pair(None, None);
    let call = connect(&p, CallKind::Video).await;
    sleep(Duration::from_secs(4)).await;

    // each side hears the *other* side's tone, through Opus, sealing, fragmentation and back
    let (heard_by_b, heard_by_a) = (played(&p.b), played(&p.a));
    assert!(heard_by_b.len() > 48_000, "B heard {} samples in 4 s", heard_by_b.len());
    assert!(tone_strength(&heard_by_b, 440.0) > 0.5, "B should hear A's 440 Hz tone");
    assert!(tone_strength(&heard_by_b, 1_000.0) < 0.1);
    assert!(tone_strength(&heard_by_a, 1_000.0) > 0.5, "A should hear B's 1 kHz tone");
    for peer in [&p.a, &p.b] {
        let d = peer.dev.lock().unwrap();
        assert_eq!(d.camera, Some((64, 64)));
        assert!(d.rendered >= 40, "only {} video frames rendered in 4 s", d.rendered);
    }

    p.a.handle.command(call, CallCommand::Hangup).await.unwrap();
    sleep(Duration::from_secs(3)).await;
    for peer in [&p.a, &p.b] {
        assert!(peer.dev.lock().unwrap().closed >= 1, "devices were released at the end of the call");
        assert!(peer.handle.snapshot().await.is_empty());
        let (h, bad) = peer.store().history().unwrap();
        assert_eq!((h.len(), bad), (1, 0));
        assert!(h[0].duration_ms() >= 3_500);
        assert!(peer.store().journal().unwrap().is_empty());
    }
}

#[tokio::test(start_paused = true)]
async fn mute_hold_and_route_reach_the_devices_and_stop_the_right_media() {
    let p = pair(None, None);
    let call = connect(&p, CallKind::Audio).await;
    sleep(Duration::from_secs(1)).await;

    p.a.handle.command(call, CallCommand::SetMuted(true)).await.unwrap();
    sleep(Duration::from_millis(500)).await;
    let before = played(&p.b).len();
    sleep(Duration::from_secs(1)).await;
    let grew = played(&p.b).len() - before.min(played(&p.b).len());
    assert!(grew < 2_000, "a muted caller sends no audio ({grew} samples arrived)");
    assert!(p.a.dev.lock().unwrap().muted);
    p.a.handle.command(call, CallCommand::SetMuted(false)).await.unwrap();
    sleep(Duration::from_secs(1)).await;
    assert!(tone_strength(&played(&p.b)[played(&p.b).len() - 24_000..], 440.0) > 0.5, "audio is back after unmute");

    p.a.handle.command(call, CallCommand::ChangeAudioRoute(AudioRoute::Speaker)).await.unwrap();
    sleep(Duration::from_millis(200)).await;
    assert_eq!(p.a.dev.lock().unwrap().route, Some(AudioRoute::Speaker));

    p.a.handle.command(call, CallCommand::SetHold(true)).await.unwrap();
    sleep(Duration::from_secs(2)).await;
    assert!(is_state(&p.b.handle, call, CallState::Held).await, "the peer sees the hold");
    p.a.handle.command(call, CallCommand::SetHold(false)).await.unwrap();
    assert!(wait_state(&p.a.handle, call, CallState::Active, 5_000).await);
}

#[tokio::test(start_paused = true)]
async fn ten_percent_media_loss_does_not_break_the_call_and_video_is_repaired() {
    let p = pair(None, None);
    let call = connect(&p, CallKind::Video).await;
    p.sw.drop_every.store(10, Ordering::SeqCst);
    let before = p.b.dev.lock().unwrap().rendered;
    sleep(Duration::from_secs(6)).await;
    assert!(is_state(&p.a.handle, call, CallState::Active).await && is_state(&p.b.handle, call, CallState::Active).await);
    let after = p.b.dev.lock().unwrap().rendered;
    assert!(after - before >= 90, "video kept flowing under loss ({} frames in 6 s)", after - before);
    let tail = played(&p.b);
    assert!(tone_strength(&tail[tail.len() - 24_000..], 440.0) > 0.4, "voice is still intelligible under loss");
}

#[tokio::test(start_paused = true)]
async fn a_connection_loss_then_recovery_resumes_the_call_without_a_new_one() {
    let p = pair(None, None);
    let call = connect(&p, CallKind::Video).await;
    sleep(Duration::from_secs(2)).await;
    p.sw.down.store(true, Ordering::SeqCst);
    p.sw.drop_connection(p.a.id.device, p.b.id.device);
    sleep(Duration::from_secs(3)).await;
    assert!(is_state(&p.a.handle, call, CallState::Reconnecting).await, "the outage is a reconnect, not a hangup");
    p.sw.down.store(false, Ordering::SeqCst); // the path comes back; the runtime's probe finds it
    assert!(wait_state(&p.a.handle, call, CallState::Active, 10_000).await);
    assert!(wait_state(&p.b.handle, call, CallState::Active, 10_000).await);
    let before = p.b.dev.lock().unwrap().rendered;
    sleep(Duration::from_secs(3)).await;
    assert!(p.b.dev.lock().unwrap().rendered - before >= 40, "video resumed after the outage");
    let tail = played(&p.b);
    assert!(tone_strength(&tail[tail.len() - 24_000..], 440.0) > 0.5, "and so did audio");
    assert_eq!(p.a.handle.snapshot().await.len(), 1, "still one call");
}

#[tokio::test(start_paused = true)]
async fn when_no_video_codec_can_be_built_the_controller_falls_back_to_an_audio_call() {
    let p = pair(Some(Box::new(NoVideoCodecs)), Some(Box::new(NoVideoCodecs)));
    let call = connect(&p, CallKind::Video).await;
    sleep(Duration::from_secs(6)).await;
    for h in [&p.a.handle, &p.b.handle] {
        let v = h.snapshot().await.into_iter().find(|v| v.call_id == call).unwrap();
        assert_eq!(v.state, CallState::Active, "the call survives");
        assert!(v.media.video.is_none(), "video was dropped after every codec failed");
    }
    let tail = played(&p.b);
    assert!(tone_strength(&tail[tail.len() - 24_000..], 440.0) > 0.5, "audio is untouched by the video failure");
    assert_eq!(p.a.dev.lock().unwrap().rendered + p.b.dev.lock().unwrap().rendered, 0);
}

#[tokio::test(start_paused = true)]
async fn shutdown_ends_calls_cleanly_and_the_peer_is_told() {
    let p = pair(None, None);
    let call = connect(&p, CallKind::Audio).await;
    let mut ui = p.b.handle.subscribe();
    p.a.handle.shutdown().await;
    sleep(Duration::from_secs(3)).await;
    let mut ended = None;
    while let Ok(e) = ui.try_recv() {
        if let siar_call_coordinator::UiEvent::Call(c, CallEvent::Ended(r)) = e {
            if c == call {
                ended = Some(r);
            }
        }
    }
    assert_eq!(ended, Some(CallEndReason::RemoteHangup));
    assert!(p.a.dev.lock().unwrap().closed >= 1);
}

#[tokio::test(start_paused = true)]
async fn audio_devices_stay_closed_until_the_os_grants_the_audio_session() {
    // iOS CallKit: the microphone must not be touched before `didActivate`; Android: before audio focus
    let p = pair(None, None);
    p.b.handle.set_audio_allowed(false).await;
    let call = p.a.handle.start_call(p.b.id.account, CallKind::Audio).await.unwrap();
    ring_and_accept(&p.b.handle).await;
    sleep(Duration::from_secs(3)).await;
    assert!(!p.b.dev.lock().unwrap().audio_open, "the microphone must stay closed without the OS audio session");
    assert!(!is_state(&p.b.handle, call, CallState::Active).await, "and the call cannot become active without local audio");
    p.b.handle.set_audio_allowed(true).await; // the OS activated the session
    assert!(wait_state(&p.b.handle, call, CallState::Active, 10_000).await);
    assert!(wait_state(&p.a.handle, call, CallState::Active, 10_000).await);
    assert!(p.b.dev.lock().unwrap().audio_open);
    sleep(Duration::from_secs(2)).await;
    assert!(tone_strength(&played(&p.a), 1_000.0) > 0.5, "audio flows once granted");
}
