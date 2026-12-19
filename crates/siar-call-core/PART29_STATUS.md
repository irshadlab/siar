# Part 29 (Realtime Calls): status against the spec's Definition of Done (§272)

Verified = covered by an automated test in this tree (run under a deterministic simulation: virtual
clock, seeded loss/reorder/duplication, real signed handshakes, real AV1). **"Verified in
simulation" is not "shipped": nothing here has run on a phone or over the real network.**

| §272 requirement | Status | Evidence |
|---|---|---|
| stable logical `CallId` | Verified | `siar-call-protocol` ids; reconnect keeps the id (`network_drop_enters_reconnecting_then_resumes…`) |
| call state independent of any transport connection | Verified | reconnect/resume scenarios; `ResumeSession` re-binds, never re-creates |
| offer/ring/accept/reject/cancel/hangup idempotent and versioned | Verified | `every_frame_duplicated_changes_nothing`, `hangup_…_idempotent…`, `heavy_loss_and_reordering…`; sequence window + revision; version byte; published vectors |
| multi-device first-answer-wins | Verified | `first_device_to_accept_wins…`, `two_devices_accepting_at_the_same_instant…` |
| simultaneous-call glare resolves deterministically | Verified | `simultaneous_calls_merge_into_one_active_call` (8 seeds) |
| Opus and H.264/H.265/AV1 negotiation | Verified (negotiation) | `negotiate.rs` tests. **Only software AV1 has a working codec in-tree**; H.264/H.265 hardware backends are inert shells (see `siar-media-hw`) |
| audio can connect before video | Verified | `video_call_is_audio_first…` |
| HW/SW codec choice stays local policy | Verified | wire types carry codecs only; `siar-media-hw` registry |
| call security bound to Part 28 device identity | Verified | `DeviceCallSecurity` signs/verifies with `DeviceIdentity`; `siar-call-adapters::CallDirectory` feeds it from the root-signed device directory (`TrustedAccountStore`: forged, rolled-back and forked directories refused; revocation, expiry and the `REALTIME_MEDIA` capability enforced at every lookup) |
| separate audio/video/control security contexts | Verified | distinct keys per stream *and* direction; frame AAD binds stream, sender, epoch, session |
| path changes do not create a new call | Verified (control plane) | `PathChanged` is a no-op; no multipath scheduler exists |
| reconnect: bounded grace + fresh media recovery | Verified | grace 12 s (clamped 5–15 s), new session id + rekeyed media + `ResetJitter` + keyframe; real-AV1 outage test |
| audio higher priority than video/bulk | Verified (scheduler + simulation) | `siar-calls::scheduler`: strict priority, voice bypasses pacing but pays into it, stale video dropped, bulk back-pressured; whole-stack test on a congested uplink: **zero voice loss, p99 ≤ 120 ms vs > 500 ms without it**. The real network scheduler (QUIC stream priorities) must honour the same classes |
| mute, camera, hold/resume, route, screen-share explicit | Verified (signalling + effects) | scenarios for each; screen *capture* itself is not implemented |
| Android Surface loss does not end the call | Verified (controller) | `surface_loss_pauses_video…`; Android glue not written |
| Bluetooth/route change does not restart the call | Verified (controller) | `audio_route_change_does_not_restart…` |
| hardware codec failure → fallback/renegotiation | Verified | `codec_failure_midcall_walks_the_fallback_set…` |
| call history is private durable metadata | Verified | `CallStore` over `siar-storage`'s new `call_records` table: every record sealed (peer, times and duration never visible to the database), per-call and clear-all deletion, corrupt rows skipped and counted, survives restart, writes queued and retried through a storage outage |
| live media not persisted by default | Verified by construction | no persistence API for media; the crash journal holds intent only |
| incoming abuse cannot activate camera/mic before acceptance | Verified | property test invariant + flood test: no `Media`/`Security` effect before `Accepted` |
| unknown-call floods rate-limited | Verified | 600 forged offers → ≤10 rings, bounded state |
| crash / reconnect / handoff / codec fallback / route change / long-call soak tests | Verified | journal reconciliation; 3 h control soak (≈18 rekeys); 1 h of media with ≈184 000 frames across 6 rekeys, none dropped |
| `call/1` ready for Part 23 vectors | Verified | `siar-call-protocol/vectors/call1.txt` (29 vectors incl. negatives), golden-file test |

## Built in the second round
* `siar-call-coordinator`: sans-I/O glue (key lifecycle, scheduled+fragmented sealed media,
  revalidation, persisted history/journal with retry, crash reconciliation, ordered teardown) and
  the production `VideoPlane` (encode → seal → NACK repair → decode → keyframe recovery → frame
  skipping under congestion). Nine whole-stack tests incl. real AV1 and a 31-minute rekey run.
* `siar-calls::{scheduler, fragment}`; `siar-call-adapters`; `siar-storage::call_records`.

## Third round: the I/O edge and the platform
Built and tested (Linux, headless):
* `siar-transport`: the `call/1` protocol on the existing iroh endpoint (signalling on one-shot
  unidirectional streams, media as QUIC datagrams, receive loops on accepted *and* dialled
  connections).
* `siar-call-io`: `CallLink` (iroh + in-memory), and **authentication of the peer's endpoint through
  the signed device directory**: traffic from an endpoint no active device owns is dropped and counted.
* `siar-call-runtime`: the async runner (coordinator ⇄ link ⇄ devices ⇄ real Opus/AV1), path probing
  and reconnect, teardown confirmation, an OS audio-session gate, and codec failure → the controller's
  own fallback. **A real video call crosses real QUIC connections in a test** (tones heard both ways,
  40+ frames rendered each side, history persisted, an unlisted endpoint refused).
* `siar-call-platform`: the OS-call-UI bridge as a pure state machine (every push reported at once and
  never left dangling, lock-screen answer before the offer, audio only when the OS grants the session,
  no echo of OS-initiated actions, retried pushes), a randomized consistency test, and a tested C ABI.

Written but **never compiled or run** (no Xcode, no Android SDK, no audio hardware here):
* `native/ios/CallProvider.swift`, `native/android/SiarConnectionService.kt`, `native/android/jni_bridge.rs`
* `siar-call-runtime::DesktopDevices` (cpal): compile-checked only.

## Not done (honest list)
* **Hardware and software H.264/H.265 sessions.** VA-API (`cros-codecs`), VideoToolbox and Media
  Foundation stay inert shells: each needs a GPU or an OS this sandbox lacks, and the encoder side
  needs real-device validation that the registry self-test will then enforce. A software H.264
  (`openh264`) would give desktop↔mobile interop sooner, but building it from source makes *you* the
  party responsible for H.264 patent licensing, so it was not added by default.
* **A camera capture backend** (V4L2 / AVFoundation / Media Foundation) and screen capture.
* VoIP push registration/token upload, permission prompts, foreground-service notification,
  audio-session category setup (the platform work the shells list).
* Multipath/relay selection beyond what iroh does; the scheduler orders *our* sends but QUIC
  datagrams carry no priority on the wire.
* Audio→video upgrade of an audio call; group calls, call links, recording (deferred by §271).
* The Slint UI.

## Additions to the spec's vocabulary
`CallEndReason::{Merged, AnsweredElsewhere, Abnormal}`; `ResumeSession` (kind 22); a
`VideoEncoder::request_keyframe()`; a 32-frame repair window.

## Findings from the second round
* The scheduler released an item larger than its token bucket **never**: any keyframe bigger than
  the burst would have been starved forever. Found by a whole-stack test whose "naive baseline"
  showed no congestion because the background transfer had never sent a byte. Oversize items are
  now released when the bucket is full and paid for as debt.
* Voice p99 was 160 ms *with* priority until media was fragmented: a 9 kB keyframe sent as one
  packet holds a 500 kbps link for ~140 ms. Added `fragment` (≤1200 B datagrams, bounded,
  loss-tolerant); the egress queues all fragments of a frame or none.
* `CallView` now exposes the peer device (the coordinator needs it for keys and routing).

## Findings that changed existing code
* `VideoEncoder` had **no keyframe request**, yet §170/§207 depend on one. Added (default no-op),
  implemented for AV1 and forwarded through the hardware worker.
* The AV1 wrapper stamped each packet with the **newest input's** timestamp, ~13 frames (≈430 ms)
  late, and buffered 13 frames before the first packet. Now: correct per-packet timestamps and a
  4-frame floor (rav1e's minimum; measured).
* rav1e is generic, so its hot code compiles in `siar-media-av1`: per-package opt-level overrides
  must name that crate too (10–16× on 1 core; see `encoder.rs` bench docs).
* Software AV1 at 640×360 is ≈100 ms/frame on a weak single core: advertise it conservatively.
* Loss: with no retransmission a 10 % loss link showed 37 frames in 12 s; with NACK repair, all 357,
  no keyframe requests, worst freeze 396 ms.

## Reproduce
```
cargo test -p siar-call-protocol -p siar-call-core -p siar-call-security -p siar-calls \
  --config profile.dev.package.rav1e.opt-level=3 --config profile.dev.package.rav1e.debug-assertions=false \
  --config profile.dev.package.siar-media-av1.opt-level=3 --config profile.dev.package.siar-media-av1.debug-assertions=false
PROPTEST_CASES=4000 cargo test -p siar-call-core --lib lifecycle_invariants
```
Kani (`cargo kani -p siar-call-core -p siar-call-security`) has **not been run** here (its setup
needs `rustup` and static.rust-lang.org, blocked in my sandbox); CI runs it. Finite kernels
(hold algebra, end-reason order) are proven by exhaustive tests that do run.
