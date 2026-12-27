# UI/UX Part 07 — Calls & Realtime Media UX Architecture

Source spec: `sys-arch/ui-ux-07-calls-realtime-media-architecture.md` — 235 numbered sections (verified via `grep -c '^# [0-9]*\.'`).

## Implementation status

**⚪ UI unbuilt (Slint tab is a stub); OS call-UI bridge state machine implemented in `siar-call-platform` (20 tests, C ABI).**
Native mobile shells (`native/ios/CallProvider.swift`, `native/android/SiarConnectionService.kt`) are written but not yet compiled or run.

## Implementing crate(s)

- `siar-call-platform` (`src/lib.rs`, `src/ffi.rs`, `src/tests.rs`) — pure OS call-UI bridge state machine and C ABI (immediate push reporting, lock-screen answer before offer, no echo of OS-initiated actions, retried-push fix for declined calls).
- See [29-realtime-calls-media-session-protocol-architecture.md](29-realtime-calls-media-session-protocol-architecture.md) and [PART29_STATUS.md](file:///home/irshad/Projects/siar/crates/siar-call-core/PART29_STATUS.md) for the underlying call protocol and runtime.
