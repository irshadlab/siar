//! One call that builds the codec registry for this OS.
//!
//! Applications depend on this crate only; they never name a platform backend. Software AV1
//! (`siar-media-av1`) is registered by the application next to it, because it is not an OS API.
//! Backends run in registration order within the same implementation class, and the registry
//! always tries hardware first.

use std::sync::Arc;

use siar_media_hw::BackendRegistry;

/// Registry with this platform's hardware backend registered. Probing happens inside
/// `register`; call `BackendRegistry::self_test()` once at startup (off the UI thread) and
/// advertise `capabilities()` only afterwards.
pub fn platform_registry() -> BackendRegistry {
    #[allow(unused_mut)]
    let mut registry = BackendRegistry::new();
    #[cfg(target_os = "linux")]
    registry.register(Arc::new(siar_media_vaapi::VaapiBackend::new()));
    #[cfg(target_os = "macos")]
    registry.register(Arc::new(siar_media_videotoolbox::VideoToolboxBackend::new()));
    #[cfg(windows)]
    registry.register(Arc::new(siar_media_mediafoundation::MediaFoundationBackend::new()));
    #[allow(unused_imports)]
    use Arc as _;
    registry
}

#[cfg(test)]
mod tests {
    #[test]
    fn builds_and_advertises_only_what_works() {
        let r = super::platform_registry();
        // No implemented sessions yet: negotiation must fall back to software AV1.
        assert!(r.self_test().is_empty());
        assert!(r.capabilities().codecs.is_empty());
    }
}
