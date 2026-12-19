//! A real video call, end to end, headless: signed handshake → AV1 encode → authenticated
//! frames → lossy link → decode, with the call controller driving camera, hold, reconnect and
//! keyframe recovery. Nothing here is mocked except the clock and the network.

use std::collections::HashMap;

use siar_call_core::*;
use siar_calls::repair::{Delivery, Reassembler, RetransmitBuffer};
use siar_call_protocol::*;
use siar_media_av1::{Av1EncoderSettings, Av1SoftwareDecoder, Av1SoftwareEncoder};
use siar_media_core::capability::Resolution;
use siar_media_core::{EncodedVideoFrame, RawVideoFrame, VideoCodec, VideoDecoder, VideoEncoder};

use crate::tests_e2e::{peer2, start, two, World};
use crate::{CallKeys, KeyError};

const W: u32 = 64;
const H: u32 = 64;
const TICK_MS: u64 = 33; // 30 fps

fn src_frame(n: u64) -> RawVideoFrame {
    let (y, u, v) = RawVideoFrame::expected_plane_sizes(Resolution::new(W, H));
    RawVideoFrame {
        resolution: Resolution::new(W, H),
        y_plane: (0..y).map(|i| ((((i % W as usize) as u64) * 3 + n * 5 + (i / W as usize) as u64) % 200) as u8 + 20).collect(),
        u_plane: vec![128; u],
        v_plane: vec![128; v],
        timestamp_micros: n * 33_333,
    }
}

fn mae(a: &[u8], b: &[u8]) -> f64 {
    a.iter().zip(b).map(|(x, y)| (f64::from(*x) - f64::from(*y)).abs()).sum::<f64>() / a.len() as f64
}

struct Side {
    enc: Av1SoftwareEncoder,
    dec: Av1SoftwareDecoder,
    video_on: bool,
    need_key: bool,
    last_seq: Option<u64>,
    srcs: HashMap<u64, Vec<u8>>,
    next_n: u64,
    sent: u64,
    keyframes_sent: Vec<u64>,
    /// (virtual ms shown, frame number, MAE vs the source frame)
    shown: Vec<(u64, u64, f64)>,
    skipped_waiting: u64,
    key_requests: Vec<u64>,
    rtx: RetransmitBuffer,
    reasm: Reassembler<(u32, Vec<u8>)>,
    nacks_sent: u64,
    losses_reported: u64,
}

impl Side {
    fn new(max_key: u64) -> Self {
        Self {
            enc: Av1SoftwareEncoder::new(Av1EncoderSettings { width: W, height: H, speed: 10, target_bitrate_bps: 300_000, max_key_frame_interval: max_key }).unwrap(),
            dec: Av1SoftwareDecoder::new().unwrap(),
            video_on: false, need_key: true, last_seq: None, srcs: HashMap::new(),
            next_n: 0, sent: 0, keyframes_sent: Vec::new(), shown: Vec::new(), skipped_waiting: 0, key_requests: Vec::new(),
            rtx: RetransmitBuffer::new(256), reasm: Reassembler::new(120, 450), nacks_sent: 0, losses_reported: 0,
        }
    }
}

struct Link {
    q: Vec<(u64, usize, Vec<u8>)>,
    loss_pct: u64,
    delay_ms: u64,
    blocked: bool,
    rng: u64,
}

impl Link {
    fn send(&mut self, now: u64, to: usize, bytes: Vec<u8>) {
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 7;
        self.rng ^= self.rng << 17;
        if self.blocked || self.rng % 100 < self.loss_pct {
            return;
        }
        self.q.push((now + self.delay_ms, to, bytes));
    }
}

struct Call {
    w: World,
    a: usize,
    b: usize,
    id: CallId,
    sides: [Side; 2], // [a, b]
    link: Link,
    cursor: [usize; 2],
    keyframe_requests_enabled: bool,
    nack_enabled: bool,
}

impl Call {
    fn connect(seed: u64, loss_pct: u64, max_key: u64, keyreq: bool) -> Self {
        Self::connect_with(seed, loss_pct, max_key, keyreq, true)
    }

    fn connect_with(seed: u64, loss_pct: u64, max_key: u64, keyreq: bool, nack: bool) -> Self {
        let (mut w, a, b) = two();
        let id = start(&mut w, a, b, CallKind::Video);
        let cursor = [w.net.nodes[a].log.len(), w.net.nodes[b].log.len()];
        let mut c = Self {
            w, a, b, id,
            sides: [Side::new(max_key), Side::new(max_key)],
            link: Link { q: Vec::new(), loss_pct, delay_ms: 40, blocked: false, rng: seed | 1 },
            cursor: [0, 0],
            keyframe_requests_enabled: keyreq,
            nack_enabled: nack,
        };
        // the call is Active: replay the effects so far to learn that video started
        c.cursor = [0, 0];
        let _ = cursor;
        c.scan_effects();
        c
    }

    fn idx(&self, side: usize) -> usize {
        if side == 0 { self.a } else { self.b }
    }

    fn scan_effects(&mut self) {
        for s in 0..2 {
            let n = self.idx(s);
            let new: Vec<Effect> = self.w.net.nodes[n].log[self.cursor[s]..].iter().map(|(_, e)| e.clone()).collect();
            self.cursor[s] = self.w.net.nodes[n].log.len();
            let now = self.w.net.now;
            for e in new {
                let Effect::Media(c, act) = e else { continue };
                if c != self.id {
                    continue;
                }
                let side = &mut self.sides[s];
                match act {
                    MediaAction::StartVideo(_) | MediaAction::ResumeVideo => {
                        side.video_on = true;
                        side.enc.request_keyframe(); // a (re)started encoder begins with a keyframe
                    }
                    MediaAction::StopVideo | MediaAction::PauseVideo | MediaAction::HoldMedia => side.video_on = false,
                    MediaAction::ResumeMedia => {
                        side.video_on = self.w.net.nodes[n].mgr.view(self.id).is_some_and(|v| v.video_enabled);
                        side.enc.request_keyframe();
                    }
                    MediaAction::ResetJitter | MediaAction::NewSession(_) => {
                        side.last_seq = None;
                        side.need_key = true; // new session: sequence space and decoder state restart
                        side.reasm.reset();
                        side.rtx = RetransmitBuffer::new(256);
                    }
                    MediaAction::RequestKeyframe => {
                        side.key_requests.push(now);
                        if self.keyframe_requests_enabled {
                            // a sealed Control-stream message to the peer's media layer
                            if let Some(k) = self.w.keys[n].get_mut(&self.id) {
                                if let Ok(w) = k.seal(StreamKind::Control, 0, b"K") {
                                    let to = if s == 0 { 1 } else { 0 };
                                    self.link.send(now, to, w);
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    fn deliver(&mut self) {
        let now = self.w.net.now;
        let mut due: Vec<(u64, usize, Vec<u8>)> = Vec::new();
        self.link.q.retain(|item| {
            if item.0 <= now {
                due.push(item.clone());
                false
            } else {
                true
            }
        });
        due.sort_by_key(|d| d.0);
        for (_, to, wire) in due {
            let node = self.idx(to);
            let opened = match self.w.keys[node].get_mut(&self.id).map(|k| k.open(&wire)) {
                Some(Ok(o)) => o,
                _ => continue, // wrong session, forged or replayed: dropped, never decoded
            };
            match opened.stream {
                StreamKind::Control => {
                    if opened.plaintext == b"K" {
                        self.sides[to].enc.request_keyframe(); // peer asked: our encoder obeys
                    } else if opened.plaintext.first() == Some(&b'N') {
                        // NACK: resend the very same sealed bytes for each requested sequence number
                        for chunk in opened.plaintext[1..].chunks_exact(8) {
                            let seq = u64::from_le_bytes(chunk.try_into().unwrap());
                            if let Some(w) = self.sides[to].rtx.resend(seq) {
                                let w = w.to_vec();
                                self.link.send(now, 1 - to, w);
                            }
                        }
                    }
                }
                StreamKind::Video => {
                    let deliveries = if self.nack_enabled {
                        self.sides[to].reasm.push(opened.seq, (opened.timestamp, opened.plaintext), now)
                    } else {
                        // no repair: strictly newer frames only, a hole means a lost reference
                        let side = &mut self.sides[to];
                        let mut v = Vec::new();
                        match side.last_seq {
                            Some(l) if opened.seq <= l => {}
                            Some(l) => {
                                if opened.seq != l + 1 {
                                    v.push(Delivery::Lost { from: l + 1, to: opened.seq - 1 });
                                }
                                side.last_seq = Some(opened.seq);
                                v.push(Delivery::Frame(opened.seq, (opened.timestamp, opened.plaintext)));
                            }
                            None => {
                                side.last_seq = Some(opened.seq);
                                v.push(Delivery::Frame(opened.seq, (opened.timestamp, opened.plaintext)));
                            }
                        }
                        v
                    };
                    self.consume(to, deliveries);
                }
                _ => {}
            }
        }
    }

    /// What the video receiver does with in-order frames and loss reports.
    fn consume(&mut self, to: usize, deliveries: Vec<Delivery<(u32, Vec<u8>)>>) {
        let now = self.w.net.now;
        let node = self.idx(to);
        for d in deliveries {
            match d {
                Delivery::Lost { .. } => {
                    self.sides[to].need_key = true; // the reference chain is broken
                    self.sides[to].losses_reported += 1;
                    self.w.net.nodes[node].mgr.media_event(now, self.id, MediaEvent::DecoderNeedsKeyframe);
                    self.w.net.pump(node);
                    self.scan_effects();
                }
                Delivery::Frame(_, (ts, plain)) => {
                    let side = &mut self.sides[to];
                    let is_key = plain[0] == 1;
                    if is_key {
                        side.need_key = false;
                    }
                    if side.need_key {
                        side.skipped_waiting += 1;
                        continue; // never feed an inter frame to a decoder that missed its reference
                    }
                    let enc = EncodedVideoFrame { codec: VideoCodec::Av1, data: plain[1..].to_vec(), is_keyframe: is_key, timestamp_micros: u64::from(ts) * 33_333 };
                    if let Ok(d) = side.dec.decode(&enc) {
                        let n = u64::from(ts);
                        let peer = 1 - to;
                        if let Some(src) = self.sides[peer].srcs.get(&n) {
                            let err = mae(&d.frame.y_plane, src);
                            self.sides[to].shown.push((now, n, err));
                        }
                    }
                }
            }
        }
    }

    fn tick(&mut self) {
        let p = peer2(self.a, self.b);
        self.w.run(TICK_MS, &p);
        self.scan_effects();
        let now = self.w.net.now;
        for s in 0..2 {
            let node = self.idx(s);
            let active = self.w.net.state(node, self.id) == Some(CallState::Active);
            if !(active && self.sides[s].video_on) {
                continue;
            }
            let n = self.sides[s].next_n;
            self.sides[s].next_n += 1;
            let frame = src_frame(n);
            self.sides[s].srcs.insert(n, frame.y_plane.clone());
            let out = self.sides[s].enc.encode(&frame).unwrap();
            if out.data.is_empty() {
                continue; // encoder pipeline still filling
            }
            let src_n = out.timestamp_micros / 33_333; // which input this packet encodes
            let mut payload = Vec::with_capacity(out.data.len() + 1);
            payload.push(u8::from(out.is_keyframe));
            payload.extend_from_slice(&out.data);
            if out.is_keyframe {
                self.sides[s].keyframes_sent.push(src_n);
            }
            self.sides[s].sent += 1;
            let k = self.w.keys[node].get_mut(&self.id).unwrap();
            let wire = k.seal(StreamKind::Video, src_n as u32, &payload).unwrap();
            let seq = u64::from_be_bytes(wire[10..18].try_into().unwrap());
            self.sides[s].rtx.store(seq, wire.clone());
            let to = 1 - s;
            self.link.send(now, to, wire);
        }
        self.deliver();
        if self.nack_enabled {
            for s in 0..2 {
                let (poll, out) = self.sides[s].reasm.poll(now);
                self.consume(s, out);
                if !poll.nack.is_empty() {
                    let node = self.idx(s);
                    let mut msg = vec![b'N'];
                    for q in poll.nack.iter().take(16) {
                        msg.extend_from_slice(&q.to_le_bytes());
                    }
                    self.sides[s].nacks_sent += poll.nack.len() as u64;
                    if let Some(k) = self.w.keys[node].get_mut(&self.id) {
                        if let Ok(w) = k.seal(StreamKind::Control, 0, &msg) {
                            self.link.send(now, 1 - s, w);
                        }
                    }
                }
            }
        }
    }

    fn run_ms(&mut self, ms: u64) {
        let ticks = ms / TICK_MS;
        for _ in 0..ticks {
            self.tick();
        }
    }

    /// Longest gap between two consecutive shown frames, after `after_ms` of the run.
    fn max_freeze(&self, side: usize, after_ms: u64) -> u64 {
        let shown: Vec<u64> = self.sides[side].shown.iter().map(|s| s.0).filter(|t| *t >= after_ms).collect();
        shown.windows(2).map(|w| w[1] - w[0]).max().unwrap_or(0)
    }
}

fn mean_mae(shown: &[(u64, u64, f64)]) -> f64 {
    shown.iter().map(|s| s.2).sum::<f64>() / shown.len().max(1) as f64
}

#[test]
fn lossless_video_call_decodes_the_right_picture_at_full_frame_rate_with_no_recovery_traffic() {
    let mut c = Call::connect(1, 0, 60, true);
    let t0 = c.w.net.now;
    c.run_ms(4_000);
    for s in 0..2 {
        let shown = &c.sides[s].shown;
        assert!(shown.len() >= 100, "side {s}: only {} frames shown in 4 s at 30 fps", shown.len());
        assert!(mean_mae(shown) < 12.0, "side {s}: picture does not match the source (mean abs error {:.1})", mean_mae(shown));
        assert!(shown.iter().all(|f| f.2 < 40.0), "side {s}: a corrupted frame was displayed");
        assert!(shown[0].0 - t0 < 700, "side {s}: first picture took {} ms", shown[0].0 - t0);
        assert!(c.sides[s].key_requests.is_empty(), "side {s}: a clean link must not trigger keyframe requests");
        assert!(c.max_freeze(s, t0 + 500) <= 100, "side {s}: freeze of {} ms on a clean link", c.max_freeze(s, t0 + 500));
    }
}

#[test]
fn ten_percent_packet_loss_is_repaired_by_retransmission_with_no_keyframes_and_no_garbage() {
    let mut c = Call::connect(7, 10, 300, true); // scheduled keyframes only every 10 s
    let t0 = c.w.net.now;
    c.run_ms(12_000);
    for s in 0..2 {
        let st = &c.sides[s];
        let sent = c.sides[1 - s].sent;
        assert!(st.shown.iter().all(|f| f.2 < 40.0), "side {s}: a corrupted frame was displayed (max error {:.1})", st.shown.iter().map(|f| f.2).fold(0.0, f64::max));
        assert!(st.shown.len() as u64 * 100 >= sent * 90, "side {s}: {} of {sent} frames shown: retransmission should recover nearly all", st.shown.len());
        assert!(st.nacks_sent > 0, "side {s}: loss must have produced NACKs");
        assert!(st.key_requests.len() <= 3, "side {s}: {} keyframe requests: repair should make them rare", st.key_requests.len());
        let freeze = c.max_freeze(s, t0 + 1_000);
        assert!(freeze <= 800, "side {s}: worst freeze {freeze} ms");
    }
}

#[test]
fn retransmission_beats_keyframe_only_recovery_several_times_over() {
    // identical link and seed; the only difference is whether lost frames can be re-requested
    let (mut with, mut without) = (Call::connect_with(11, 10, 300, true, true), Call::connect_with(11, 10, 300, true, false));
    let (t_with, t_without) = (with.w.net.now, without.w.net.now);
    with.run_ms(10_000);
    without.run_ms(10_000);
    let (shown_with, shown_without) = (with.sides[1].shown.len(), without.sides[1].shown.len());
    assert!(shown_with >= shown_without * 3, "frames shown with repair {shown_with} vs keyframe-only {shown_without}");
    let (f_with, f_without) = (with.max_freeze(1, t_with + 1_000), without.max_freeze(1, t_without + 1_000));
    assert!(f_with * 2 <= f_without, "worst freeze with repair {f_with} ms vs keyframe-only {f_without} ms");
    assert!(without.sides[1].key_requests.len() > with.sides[1].key_requests.len(), "keyframe-only recovery leans on keyframe requests");
}

#[test]
fn a_burst_outage_that_retransmission_cannot_fix_falls_back_to_a_keyframe_and_recovers_cleanly() {
    let mut c = Call::connect(13, 0, 600, true);
    c.run_ms(2_000);
    let shown_before = c.sides[1].shown.len();
    // 1.2 s with every packet lost: too long for NACKs (hold time 450 ms), the frames are gone
    c.link.blocked = true;
    c.run_ms(1_200);
    c.link.blocked = false;
    let resumed_at = c.w.net.now;
    c.run_ms(3_000);
    let st = &c.sides[1];
    assert!(st.losses_reported >= 1, "the unrecoverable hole must be reported, not silently skipped");
    assert!(!st.key_requests.is_empty(), "…and must escalate to a keyframe request");
    let after: Vec<_> = st.shown.iter().filter(|f| f.0 >= resumed_at).collect();
    assert!(after.len() >= 30, "video recovered: {} frames after the burst", after.len());
    assert!(after.iter().all(|f| f.2 < 40.0), "and every picture after recovery is correct");
    assert!(after[0].0 - resumed_at < 1_500, "first good picture {} ms after the link came back", after[0].0 - resumed_at);
    assert!(c.sides[1].shown.len() > shown_before);
}

#[test]
fn camera_off_stops_video_and_turning_it_on_starts_with_a_keyframe() {
    let mut c = Call::connect(3, 0, 600, true);
    c.run_ms(1_000);
    let sent_before = c.sides[0].sent;
    let (a, id) = (c.a, c.id);
    let now = c.w.net.now;
    c.w.net.nodes[a].mgr.command(now, id, CallCommand::SetVideo(false)).unwrap();
    c.w.net.pump(a);
    c.run_ms(1_500);
    let frozen_at = c.sides[0].sent;
    c.run_ms(1_000);
    assert_eq!(c.sides[0].sent, frozen_at, "no video frames while the camera is off");
    assert!(frozen_at >= sent_before);
    let keys_before = c.sides[0].keyframes_sent.len();
    let now = c.w.net.now;
    c.w.net.nodes[a].mgr.command(now, id, CallCommand::SetVideo(true)).unwrap();
    c.w.net.pump(a);
    c.run_ms(1_500);
    assert!(c.sides[0].sent > frozen_at, "video resumed");
    assert!(c.sides[0].keyframes_sent.len() > keys_before, "the restarted camera begins with a keyframe");
    let after: Vec<_> = c.sides[1].shown.iter().filter(|f| f.1 >= frozen_at).collect();
    assert!(!after.is_empty() && after.iter().all(|f| f.2 < 40.0), "the peer shows a correct picture again");
}

#[test]
fn hold_stops_video_and_resume_restarts_it_with_a_fresh_keyframe() {
    let mut c = Call::connect(4, 0, 600, true);
    c.run_ms(1_000);
    let (a, id) = (c.a, c.id);
    let now = c.w.net.now;
    c.w.net.nodes[a].mgr.command(now, id, CallCommand::SetHold(true)).unwrap();
    c.w.net.pump(a);
    c.run_ms(300);
    let sent_at_hold = c.sides[0].sent;
    c.run_ms(3_000);
    assert_eq!(c.sides[0].sent, sent_at_hold, "a held call sends no video");
    assert_eq!(c.w.net.state(a, id), Some(CallState::Held));
    let keys = c.sides[0].keyframes_sent.len();
    let now = c.w.net.now;
    c.w.net.nodes[a].mgr.command(now, id, CallCommand::SetHold(false)).unwrap();
    c.w.net.pump(a);
    c.run_ms(2_000);
    assert!(c.sides[0].sent > sent_at_hold);
    assert!(c.sides[0].keyframes_sent.len() > keys, "resuming from hold starts with a keyframe");
    assert!(c.sides[1].shown.iter().filter(|f| f.1 > 60).all(|f| f.2 < 40.0));
}

#[test]
fn a_network_outage_and_reconnect_resumes_video_on_new_keys_with_a_fresh_keyframe() {
    let mut c = Call::connect(5, 0, 600, true);
    c.run_ms(2_000);
    let shown_before = c.sides[1].shown.len();
    let session_before = c.w.keys[c.b][&c.id].session();
    let (a, b, id) = (c.a, c.b, c.id);

    // outage: the media link dies and both controllers lose their path
    c.link.blocked = true;
    c.w.net.partition(a, b);
    let now = c.w.net.now;
    for n in [a, b] {
        c.w.net.nodes[n].mgr.transport_event(now, id, TransportEvent::PathLost);
        c.w.net.pump(n);
    }
    c.run_ms(3_000);
    assert_eq!(c.w.net.state(a, id), Some(CallState::Reconnecting));
    let during = c.sides[1].shown.len();
    assert!(during <= shown_before + 5, "nothing new can arrive during the outage");

    // path restored
    c.link.blocked = false;
    c.w.net.heal(a, b);
    let now = c.w.net.now;
    for n in [a, b] {
        c.w.net.nodes[n].mgr.transport_event(now, id, TransportEvent::PathRestored);
        c.w.net.pump(n);
    }
    let restored_at = c.w.net.now;
    c.run_ms(4_000);
    assert_eq!(c.w.net.state(a, id), Some(CallState::Active));
    assert_ne!(c.w.keys[c.b][&c.id].session(), session_before, "new media session after reconnect");
    let after: Vec<_> = c.sides[1].shown.iter().filter(|f| f.0 >= restored_at).collect();
    assert!(after.len() >= 40, "video resumed: {} frames after the outage", after.len());
    assert!(after.iter().all(|f| f.2 < 40.0), "and the first picture after reconnect is correct, not a smear");
    assert!(after[0].0 - restored_at < 1_500, "first frame {} ms after restore", after[0].0 - restored_at);
}

#[test]
fn media_from_before_a_reconnect_cannot_be_replayed_into_the_new_session() {
    let mut c = Call::connect(6, 0, 600, true);
    c.run_ms(500);
    // capture a genuine sealed frame, then reconnect, then replay it
    let (a, b, id) = (c.a, c.b, c.id);
    let old = c.w.keys[a].get_mut(&id).unwrap().seal(StreamKind::Video, 1, b"\x01old-session-video").unwrap();
    let now = c.w.net.now;
    for n in [a, b] {
        c.w.net.nodes[n].mgr.transport_event(now, id, TransportEvent::PathLost);
        c.w.net.pump(n);
    }
    c.run_ms(500);
    let now = c.w.net.now;
    for n in [a, b] {
        c.w.net.nodes[n].mgr.transport_event(now, id, TransportEvent::PathRestored);
        c.w.net.pump(n);
    }
    c.run_ms(3_000);
    assert_eq!(c.w.net.state(a, id), Some(CallState::Active));
    let r: Result<_, KeyError> = c.w.keys[b].get_mut(&id).unwrap().open(&old);
    assert!(r.is_err(), "a captured frame from the previous session must not open in the new one");
}

#[allow(dead_code)]
fn _types(_: &CallKeys) {}
