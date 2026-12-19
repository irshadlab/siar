//! The video media plane for one call: encode → seal → prioritised send, and the receive side
//! with retransmission, in-order reassembly, decode and keyframe recovery.
//!
//! Sans-I/O like the coordinator: the application feeds it captured frames, media instructions
//! (`MediaAction`) and decrypted packets, and it calls back into the [`Coordinator`] to send.
//! Generic over `VideoEncoder`/`VideoDecoder`, so hardware, software AV1 and test codecs are
//! interchangeable.
//!
//! Loss policy, in order of cost: (1) NACK the missing frame and resend the *same sealed bytes*;
//! (2) if it cannot be recovered in time, report the loss and **ask for a keyframe**, rate-limited
//! by the controller (`MediaEvent::DecoderNeedsKeyframe` → `MediaAction::RequestKeyframe`);
//! (3) never feed an inter frame to a decoder that missed its reference.
//! Congestion policy: when the scheduler's video backlog grows, *skip capturing frames*: cheaper
//! than encoding frames that would be dropped stale, and it leaves no hole in the stream.

use siar_call_core::{MediaAction, MediaEvent};
use siar_call_protocol::{CallId, StreamKind};
use siar_calls::repair::{Delivery, Reassembler, RetransmitBuffer};
use siar_calls::scheduler::Class;
use siar_media_core::{DecodedVideoFrame, RawVideoFrame, VideoDecoder, VideoEncoder};

use crate::{Coordinator, MediaIn};

/// Skip capture while the oldest queued video has waited this long.
const BACKLOG_SKIP_MS: u64 = 120;
const NACK_INTERVAL_MS: u64 = 120;
const REPAIR_HOLD_MS: u64 = 450;

#[derive(Debug, Default, Clone, Copy)]
pub struct VideoStats {
    pub captured: u64,
    pub skipped_congestion: u64,
    pub sent: u64,
    pub keyframes_sent: u64,
    pub resent: u64,
    pub refused_backpressure: u64,
    pub received: u64,
    pub decoded: u64,
    pub decode_errors: u64,
    pub skipped_before_keyframe: u64,
    pub nacks_sent: u64,
    pub losses_reported: u64,
    pub keyframe_requests_sent: u64,
}

pub struct VideoPlane {
    call: CallId,
    enc: Box<dyn VideoEncoder>,
    dec: Box<dyn VideoDecoder>,
    rtx: RetransmitBuffer,
    reasm: Reassembler<(u32, Vec<u8>)>,
    /// Sending video right now (negotiated, camera on, not held, not paused).
    sending: bool,
    need_key: bool,
    want_keyframe_sent: bool,
    next_frame: u32,
    decoded: Vec<(u32, DecodedVideoFrame)>,
    pub stats: VideoStats,
}

impl VideoPlane {
    pub fn new(call: CallId, enc: Box<dyn VideoEncoder>, dec: Box<dyn VideoDecoder>) -> Self {
        Self {
            call, enc, dec, rtx: RetransmitBuffer::new(256), reasm: Reassembler::new(NACK_INTERVAL_MS, REPAIR_HOLD_MS),
            sending: false, need_key: true, want_keyframe_sent: false, next_frame: 0, decoded: Vec::new(), stats: VideoStats::default(),
        }
    }

    pub fn is_sending(&self) -> bool {
        self.sending
    }

    pub fn take_decoded(&mut self) -> Vec<(u32, DecodedVideoFrame)> {
        std::mem::take(&mut self.decoded)
    }

    /// Apply a controller instruction. Unrelated actions are ignored.
    pub fn on_action(&mut self, a: &MediaAction) {
        match a {
            MediaAction::StartVideo(_) | MediaAction::ResumeVideo => {
                self.sending = true;
                self.enc.request_keyframe(); // a (re)started encoder begins with a keyframe
            }
            MediaAction::StopVideo | MediaAction::PauseVideo | MediaAction::HoldMedia => self.sending = false,
            MediaAction::ResumeMedia => {
                self.sending = true;
                self.enc.request_keyframe();
            }
            MediaAction::ResetJitter | MediaAction::NewSession(_) => {
                // a new media session restarts the sequence space and invalidates decoder state
                self.reasm.reset();
                self.rtx = RetransmitBuffer::new(256);
                self.need_key = true;
            }
            MediaAction::RequestKeyframe => self.want_keyframe_sent = false,
            _ => {}
        }
    }

    /// Encode and send one captured frame (if video is on and the uplink can take it).
    pub fn capture(&mut self, now: u64, frame: &RawVideoFrame, coord: &mut Coordinator) {
        if !self.sending {
            return;
        }
        self.stats.captured += 1;
        if coord.scheduler().video_backlog_ms(now) > BACKLOG_SKIP_MS {
            self.stats.skipped_congestion += 1;
            return;
        }
        let Ok(out) = self.enc.encode(frame) else { return };
        if out.data.is_empty() {
            return; // encoder pipeline still filling
        }
        let ts = self.next_frame;
        self.next_frame = self.next_frame.wrapping_add(1);
        let mut payload = Vec::with_capacity(out.data.len() + 1);
        payload.push(u8::from(out.is_keyframe));
        payload.extend_from_slice(&out.data);
        let class = if out.is_keyframe { Class::VideoKey } else { Class::VideoDelta };
        match coord.send_media(now, self.call, StreamKind::Video, class, ts, &payload) {
            Ok(sealed) => {
                self.rtx.store(sealed.seq, sealed.wire);
                self.stats.sent += 1;
                if out.is_keyframe {
                    self.stats.keyframes_sent += 1;
                }
            }
            Err(_) => {
                // a frame was refused after encoding: the receiver will see a hole it cannot
                // repair, so make the next frame a keyframe and resynchronise at once
                self.stats.refused_backpressure += 1;
                self.enc.request_keyframe();
            }
        }
    }

    /// Feed a decrypted media frame addressed to this call.
    pub fn on_media_in(&mut self, now: u64, m: MediaIn, coord: &mut Coordinator) {
        match m.stream {
            StreamKind::Video => {
                self.stats.received += 1;
                let d = self.reasm.push(m.seq, (m.timestamp, m.payload), now);
                self.consume(now, d, coord);
            }
            StreamKind::Control => self.on_control(now, &m.payload, coord),
            _ => {}
        }
    }

    fn on_control(&mut self, now: u64, p: &[u8], coord: &mut Coordinator) {
        match p.first() {
            Some(b'K') => self.enc.request_keyframe(), // the peer's decoder wants a keyframe
            Some(b'N') => {
                for chunk in p[1..].chunks_exact(8) {
                    let seq = u64::from_le_bytes(chunk.try_into().expect("8 bytes"));
                    if let Some(wire) = self.rtx.resend(seq).map(<[u8]>::to_vec) {
                        if coord.resend_sealed(now, self.call, &wire).is_ok() {
                            self.stats.resent += 1;
                        }
                    }
                }
            }
            _ => {}
        }
    }

    /// Call every tick: asks for missing frames, abandons unrecoverable ones, and sends the
    /// keyframe request the controller approved.
    pub fn tick(&mut self, now: u64, coord: &mut Coordinator) {
        let (poll, deliveries) = self.reasm.poll(now);
        self.consume(now, deliveries, coord);
        if !poll.nack.is_empty() {
            let mut msg = vec![b'N'];
            for q in poll.nack.iter().take(16) {
                msg.extend_from_slice(&q.to_le_bytes());
            }
            self.stats.nacks_sent += poll.nack.len() as u64;
            let _ = coord.send_media(now, self.call, StreamKind::Control, Class::Control, 0, &msg);
        }
    }

    /// The controller approved a keyframe request (`MediaAction::RequestKeyframe`): tell the peer.
    pub fn send_keyframe_request(&mut self, now: u64, coord: &mut Coordinator) {
        if coord.send_media(now, self.call, StreamKind::Control, Class::Control, 0, b"K").is_ok() {
            self.stats.keyframe_requests_sent += 1;
        }
    }

    fn consume(&mut self, now: u64, deliveries: Vec<Delivery<(u32, Vec<u8>)>>, coord: &mut Coordinator) {
        for d in deliveries {
            match d {
                Delivery::Lost { .. } => {
                    self.need_key = true;
                    self.stats.losses_reported += 1;
                    coord.on_media_event(now, self.call, MediaEvent::DecoderNeedsKeyframe);
                }
                Delivery::Frame(_, (ts, plain)) => {
                    let is_key = plain[0] == 1;
                    if is_key {
                        self.need_key = false;
                    }
                    if self.need_key {
                        self.stats.skipped_before_keyframe += 1;
                        continue;
                    }
                    let enc = siar_media_core::EncodedVideoFrame {
                        codec: self.dec.codec(), data: plain[1..].to_vec(), is_keyframe: is_key, timestamp_micros: u64::from(ts),
                    };
                    match self.dec.decode(&enc) {
                        Ok(f) => {
                            self.stats.decoded += 1;
                            self.decoded.push((ts, f));
                        }
                        Err(_) => {
                            self.stats.decode_errors += 1;
                            self.need_key = true;
                            coord.on_media_event(now, self.call, MediaEvent::DecoderNeedsKeyframe);
                        }
                    }
                }
            }
        }
    }
}
