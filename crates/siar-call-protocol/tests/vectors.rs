//! Interoperability vectors for `call/1` (Part 29 §272, Part 23).
//!
//! `vectors/call1.txt` is the contract an independent implementation is checked against: for each
//! message, the exact bytes of the frame, plus negative vectors with the exact outcome a receiver
//! must produce. This test regenerates them from the types and fails if the wire format ever
//! changes silently. Intentional change: bump the protocol version, then regenerate with
//! `UPDATE_VECTORS=1 cargo test -p siar-call-protocol --test vectors`.

use siar_call_protocol::*;
use siar_domain::DeviceId;
use uuid::Uuid;

const FILE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/vectors/call1.txt");

fn dev(b: u8) -> DeviceId {
    DeviceId::from_uuid(Uuid::from_bytes([b; 16]))
}

fn caps() -> MediaCapabilitySet {
    MediaCapabilitySet {
        audio: AudioCaps::opus(),
        video: vec![
            VideoCodecCaps { codec: WireVideoCodec::Av1, profiles: vec!["main".into()], max_width: 1280, max_height: 720, max_fps: 30 },
            VideoCodecCaps { codec: WireVideoCodec::H264, profiles: vec!["high".into()], max_width: 1920, max_height: 1080, max_fps: 60 },
        ],
        screen_share: true,
    }
}

fn media() -> NegotiatedMedia {
    NegotiatedMedia {
        audio: Some(NegotiatedAudio { codec: AudioCodec::Opus, sample_rate: 48_000, channels: 1, packet_ms: 20, fec: true, dtx: true }),
        video: Some(NegotiatedVideo { codec: WireVideoCodec::Av1, profile: "main".into(), max_width: 1280, max_height: 720, max_fps: 30 }),
        screen_share: None,
        fallback_video: vec![WireVideoCodec::H264],
    }
}

fn security() -> CallSecurityOffer {
    CallSecurityOffer { version: 1, security_epoch: 3, ephemeral: [0x77; 32], auth: vec![0x55; 64] }
}

fn call() -> CallId {
    CallId::from_bytes([0x11; 16])
}

fn frame(seq: u64, rev: u64, body: &CallBody) -> CallFrame {
    CallFrame::new(call(), dev(0xAA), dev(0xBB), CallControlSeq(seq), CallRevision(rev), body)
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn bodies() -> Vec<(&'static str, CallBody)> {
    let offer = CallOffer {
        call_id: call(), caller: dev(0xAA), callee: dev(0xBB), kind: CallKind::Video, media_caps: caps(),
        security: security(), created_at: Timestamp(1_700_000_000_000), expires_at: Timestamp(1_700_000_060_000),
    };
    vec![
        ("offer_video", CallBody::Offer(offer)),
        ("ringing", CallBody::Ringing),
        ("accept", CallBody::Accept(CallAccept { call_id: call(), accepter_device: dev(0xBB), session_id: CallSessionId::from_bytes([0x22; 16]), selected_media: media(), security: security() })),
        ("reject_busy", CallBody::Reject(CallRejectReason::Busy)),
        ("cancel", CallBody::Cancel),
        ("media_ready", CallBody::MediaReady),
        ("mute_on", CallBody::MuteChanged(true)),
        ("video_off", CallBody::VideoChanged(false)),
        ("hold", CallBody::Hold),
        ("resume", CallBody::Resume),
        ("screen_share_start", CallBody::ScreenShareStart),
        ("screen_share_stop", CallBody::ScreenShareStop),
        ("path_changed", CallBody::PathChanged),
        ("renegotiate_codec_failure", CallBody::Renegotiate(Renegotiate { proposal_id: 9, reason: RenegotiateReason::CodecFailure(WireVideoCodec::Av1), media: media() })),
        ("renegotiate_reply_ok", CallBody::RenegotiateReply { proposal_id: 9, accepted: true }),
        ("hangup_normal", CallBody::Hangup(HangupReason::Normal)),
        ("ack", CallBody::Ack(CallControlSeq(5))),
        ("answered_elsewhere", CallBody::AnsweredElsewhere),
        ("heartbeat", CallBody::Heartbeat),
        ("rekey", CallBody::Rekey { epoch: 4 }),
        ("error_malformed", CallBody::Error(ProtocolError::Malformed)),
        ("resume_session", CallBody::ResumeSession { session: CallSessionId::from_bytes([0x33; 16]) }),
    ]
}

/// What a conforming receiver must conclude about these bytes.
fn outcome(bytes: &[u8]) -> String {
    match CallFrame::decode(bytes) {
        Err(e) => format!("decode-error:{e:?}"),
        Ok(f) => match f.open() {
            Ok(Opened::Known(b)) => format!("ok:kind={}", b.kind()),
            Ok(Opened::IgnoredOptional { kind }) => format!("ignored-optional:{kind}"),
            Err(e) => format!("open-error:{e:?}"),
        },
    }
}

fn render() -> String {
    let mut out = String::from("# call/1 interoperability vectors, protocol version 1\n# fixed ids: call=11*16 caller=AA*16 callee=BB*16 session=22*16\n# format: name | frame hex | expected receiver outcome\n");
    for (i, (name, body)) in bodies().into_iter().enumerate() {
        let bytes = frame(i as u64 + 1, 1, &body).encode().unwrap();
        out.push_str(&format!("{name} | {} | {}\n", hex(&bytes), outcome(&bytes)));
    }
    // negative vectors
    let good = frame(1, 1, &CallBody::Hold).encode().unwrap();
    let mut unknown_optional = frame(2, 1, &CallBody::Heartbeat);
    unknown_optional.kind = 500;
    unknown_optional.required = false;
    let mut unknown_required = frame(3, 1, &CallBody::Heartbeat);
    unknown_required.kind = 501;
    unknown_required.required = true;
    let mut future_version = good.clone();
    future_version[0] = 2;
    let mut trailing = good.clone();
    trailing.push(0);
    let mut kind_mismatch = frame(4, 1, &CallBody::Hold);
    kind_mismatch.kind = CallBody::Resume.kind();
    let neg: Vec<(&str, Vec<u8>)> = vec![
        ("neg_unknown_optional_kind", unknown_optional.encode().unwrap()),
        ("neg_unknown_required_kind", unknown_required.encode().unwrap()),
        ("neg_future_version", future_version),
        ("neg_trailing_bytes", trailing),
        ("neg_kind_body_mismatch", kind_mismatch.encode().unwrap()),
        ("neg_truncated", good[..good.len() - 1].to_vec()),
        ("neg_empty", Vec::new()),
    ];
    for (name, bytes) in neg {
        out.push_str(&format!("{name} | {} | {}\n", hex(&bytes), outcome(&bytes)));
    }
    out
}

#[test]
fn the_wire_format_matches_the_published_vectors() {
    let fresh = render();
    if std::env::var("UPDATE_VECTORS").is_ok() {
        std::fs::write(FILE, &fresh).unwrap();
        return;
    }
    let on_disk = std::fs::read_to_string(FILE).expect("vectors/call1.txt missing: run with UPDATE_VECTORS=1");
    assert_eq!(fresh, on_disk, "the call/1 wire format changed. If intentional, bump the protocol version and regenerate the vectors");
}

#[test]
fn every_published_vector_yields_exactly_the_stated_outcome_from_its_bytes_alone() {
    // what an independent implementation does: read the file, never touch our types to build bytes
    let text = std::fs::read_to_string(FILE).expect("vectors file");
    let mut n = 0;
    for line in text.lines().filter(|l| !l.starts_with('#') && !l.is_empty()) {
        let parts: Vec<&str> = line.split(" | ").collect();
        assert_eq!(parts.len(), 3, "malformed vector line: {line}");
        let bytes: Vec<u8> = (0..parts[1].len()).step_by(2).map(|i| u8::from_str_radix(&parts[1][i..i + 2], 16).unwrap()).collect();
        assert_eq!(outcome(&bytes), parts[2], "vector {}", parts[0]);
        n += 1;
    }
    assert!(n >= 29, "expected every message kind plus the negative cases, found {n}");
}
