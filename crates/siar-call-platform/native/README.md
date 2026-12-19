# Native shells for the platform bridge

**Status: written, never compiled, never run.** They were produced on a Linux machine with no Xcode
and no Android SDK, so expect to fix API details when you first build them. What *is* tested is
everything underneath: the bridge's rules (`../src/tests.rs`, including a randomized consistency
test) and the C ABI they call (`../src/ffi.rs`, including pinned struct sizes).

* `ios/CallProvider.swift`: CallKit + PushKit. Link the staticlib, include `../include/siar_call_bridge.h`.
* `android/SiarConnectionService.kt` + `jni_bridge.rs`: self-managed Telecom connections; load the cdylib.

The shells contain **no call logic**. They forward an OS callback as an event and execute the
commands that come back. If you find yourself adding a rule to a shell, add it to the bridge instead
and test it there.

Still needed on each platform, none of it written: VoIP push registration and token upload, the
camera capture source, microphone/camera permission prompts, the foreground-service notification,
and the audio-session category setup (`AVAudioSession` / `AudioManager` mode).
