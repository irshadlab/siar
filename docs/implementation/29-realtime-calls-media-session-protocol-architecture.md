# Part 29 — Realtime Calls & Media Session Protocol Architecture

Source spec: `sys-arch/29-realtime-calls-media-session-protocol-architecture.md` — 275 numbered sections (verified via `grep -c '^# [0-9]*\.'`).

## Implementation status

**🟡 Substantially implemented through I/O edge and platform bridge (Linux headless verified; native mobile/audio shells uncompiled).**
Primary §272 Definition-of-Done tracker lives in [PART29_STATUS.md](file:///home/irshad/Projects/siar/crates/siar-call-core/PART29_STATUS.md).

## Implementing crate(s)

- `siar-call-protocol` — `call/1` wire format (29 golden interoperability vectors incl. negatives).
- `siar-call-core` — call lifecycle state machine, glare/first-answer-wins, negotiation, reconnect grace.
- `siar-call-security` / `siar-call-adapters` — Part 28 device-identity signing and root-signed `CallDirectory` checks.
- `siar-calls` — priority scheduler and datagram fragmentation.
- `siar-call-coordinator` — sans-I/O glue, key lifecycle, `VideoPlane` (encode → seal → NACK repair → decode → keyframe recovery).
- `siar-transport` (`calls_handler.rs`) — `call/1` ALPN on the existing iroh endpoint (signalling on reliable unidirectional streams, media as QUIC datagrams).
- `siar-call-io` — `CallLink` (iroh + in-memory) and endpoint authentication against the signed device directory.
- `siar-call-runtime` — async driver between coordinator, link, devices, and real Opus/AV1 codecs (7 async tests + loopback video call test; `DesktopDevices` cpal backend compile-checked only).
- `siar-call-platform` — pure OS call-UI bridge state machine with C ABI (20 tests: 16 in `tests.rs` + 4 in `ffi.rs`).

---

## Second Round — Audio Priority, Adapters & Sans-I/O Coordinator

- **Audio priority (`siar-calls::{scheduler, fragment}`)**: strict priority order (control → voice → retransmits → keyframes → delta frames → bulk) with token-bucket pacing that voice bypasses while still paying into. On a congested uplink, zero voice packets were lost and p99 latency was under 120 ms (vs. >500 ms without priority); video sheds frames and bulk traffic is starved without being dropped. Media is fragmented into ≤1,200 B datagrams so large keyframes cannot stall voice.
- **Adapters (`siar-call-adapters`, `siar-storage::call_records`)**:
  - `CallDirectory` sits on the existing signed device directory and `TrustedAccountStore`. Forged, rolled-back, and forked directories are refused; revoked devices lose trust immediately; devices without the `REALTIME_MEDIA` capability are never offered calls.
  - Call history, missed calls, and the crash journal are sealed/encrypted in a new `call_records` table in `siar-storage` (peer, times, and duration are never visible to the database). Records survive restart, and writes retry through storage outages.
- **Coordinator (`siar-call-coordinator`)**: sans-I/O glue owning the key lifecycle, fragmented/sealed/prioritised media, post-reconnect directory rechecks, history writes, crash-journal recovery, and ordered teardown. Driven identically in simulation and in the app runtime. Nine whole-stack tests cover real AV1, congestion, 31 minutes of rekeys, revocation, crash recovery, a storage outage, replay/garbage rejection, a missed call, and an outage with reconnect.

## Third Round — Real Network Call, Runtime & Platform Bridge

- **Real network video call (`call/1`, `siar-transport`, `siar-call-io`, `iroh_loopback.rs`)**: video call across two real iroh QUIC connections on loopback. Both sides heard the other's tone through Opus, 40+ video frames rendered on each end, call history was persisted (sealed in `call_records`), and traffic from an endpoint not listed in the signed device directory was refused and counted. `call/1` sits on the existing endpoint with signalling on reliable streams and media as datagrams.
- **Runtime (`siar-call-runtime`)**: async driver bridging the call core, network link, devices, and real Opus + AV1 codecs. Its 7 tests cover mute/hold/route, 10% media loss, network outage with recovery, and audio fallback when no video codec can be built. Holds back the microphone until the OS grants the audio session. Desktop audio devices (`cpal`) are compile-checked only.
- **Platform bridge (`siar-call-platform`)**: OS call-UI rules as a pure state machine with a C ABI and 20 tests. Every push is reported to the OS immediately (avoiding iOS kills), a lock-screen answer before the offer arrives is queued and applied later, and OS-initiated actions are not echoed back. Randomized testing caught a bug where a retried push would re-ring a call the user had just declined; fixed by reporting the retry and ending it immediately.

## Not Done / Open Items

- **H.264 / H.265 codecs**: hardware backends (VA-API, VideoToolbox, Media Foundation) remain inert shells; software H.264 (`openh264`) omitted by default due to patent licensing.
- **Camera & screen capture backends**: V4L2 / AVFoundation / Media Foundation capture and screen capture not built.
- **Native shells**: `native/ios/CallProvider.swift`, `native/android/SiarConnectionService.kt`, and `native/android/jni_bridge.rs` are written but not yet compiled or run (no Xcode / Android SDK / audio hardware in sandbox).
- **Audio → video upgrade**, group calls, call links, recording (deferred by §271), and the **Slint call UI**.
- **QUIC datagram wire priority**: scheduler orders local sends, but QUIC datagrams carry no wire priority.
