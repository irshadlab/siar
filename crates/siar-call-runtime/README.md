# siar-call-runtime

The async driver that turns the verified call core into a working desktop call. Tests:
* `tests/runtime_calls.rs`: in-memory link, virtual time, real Opus + AV1 + signed handshake.
* `tests/iroh_loopback.rs`: two real iroh endpoints on loopback (needs loopback networking).

Wire a call: bind `SiarEndpoint::bind_with_calls` with the sink from `siar_call_io::iroh_sink`,
build a `Coordinator` (set `auto_teardown: false`), pick `MediaDevices` (`DesktopDevices` or your
own) and a `CodecProvider` (`DefaultCodecs`), then `spawn(...)` and drive it through `CallHandle`.
