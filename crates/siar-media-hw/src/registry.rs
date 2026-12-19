//! Backend registry: which hardware (and software) codecs this machine *really* has.
//!
//! A backend crate reports what it believes it can do ([`CodecBackend::probe`]). That is not
//! enough to advertise in call signalling: a driver can list H.264 encode and then fail on the
//! first frame. So the registry
//!
//! 1. orders candidates hardware-first, then software, then registration order;
//! 2. **quarantines** a `(backend, codec, role)` the moment creation fails or a call reports a
//!    failure, so negotiation stops offering it and the next candidate is tried;
//! 3. offers [`BackendRegistry::self_test`]: a real encode → decode round trip per advertised
//!    codec at startup, quarantining whatever does not survive.
//!
//! [`BackendRegistry::capabilities`] is what feeds `siar_media_core::negotiate_call`.

use std::collections::HashSet;
use std::sync::{Arc, Mutex, PoisonError};

use siar_media_core::{
    CodecImplementation, DecodeError, EncodeError, RawVideoFrame, Resolution, VideoCapabilities,
    VideoCodec, VideoCodecCapability, VideoDecoder, VideoEncoder,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Role {
    Encode,
    Decode,
}

/// What a call wants from an encoder. Backends receive it already clamped to what they
/// advertised.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EncoderRequest {
    pub codec: VideoCodec,
    pub resolution: Resolution,
    pub fps: u16,
    pub bitrate_bps: u32,
    /// Frames between forced keyframes (0 = only on request / loss recovery).
    pub keyframe_interval_frames: u32,
}

impl EncoderRequest {
    /// Fits the request inside `cap`, or says why it cannot be done. Resolution is never
    /// silently downscaled (the caller owns the resolution ladder); fps and bitrate are clamped.
    pub fn fit(&self, cap: &VideoCodecCapability) -> Result<Self, String> {
        if self.resolution.width == 0 || self.resolution.height == 0 {
            return Err("resolution is zero".into());
        }
        if self.resolution.width > cap.max_resolution.width
            || self.resolution.height > cap.max_resolution.height
        {
            return Err(format!(
                "{}x{} exceeds the {}x{} this encoder supports",
                self.resolution.width, self.resolution.height, cap.max_resolution.width, cap.max_resolution.height
            ));
        }
        Ok(Self {
            fps: self.fps.clamp(cap.frame_rate_range.min_fps.max(1), cap.frame_rate_range.max_fps.min(cap.max_fps)),
            bitrate_bps: cap.bitrate_range.clamp(self.bitrate_bps),
            ..*self
        })
    }
}

pub trait CodecBackend: Send + Sync {
    /// Stable identifier used for quarantine and logs (`"vaapi"`, `"videotoolbox"`, ...).
    fn id(&self) -> &'static str;
    /// What this backend believes it can do on this machine. Called once at registration.
    /// Must not open a long-lived device handle and must return an empty list (not an error)
    /// when the hardware or driver is absent.
    fn probe(&self) -> Vec<VideoCodecCapability>;
    fn create_encoder(&self, request: &EncoderRequest) -> Result<Box<dyn VideoEncoder>, EncodeError>;
    fn create_decoder(&self, codec: VideoCodec) -> Result<Box<dyn VideoDecoder>, DecodeError>;
}

struct Entry {
    backend: Arc<dyn CodecBackend>,
    caps: Vec<VideoCodecCapability>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelfTestReport {
    pub backend: &'static str,
    pub codec: VideoCodec,
    pub role: Role,
    pub outcome: Result<(), String>,
}

#[derive(Default)]
pub struct BackendRegistry {
    entries: Vec<Entry>,
    quarantine: Mutex<HashSet<(&'static str, VideoCodec, Role)>>,
}

impl BackendRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&mut self, backend: Arc<dyn CodecBackend>) {
        let caps = backend.probe();
        tracing::info!(backend = backend.id(), codecs = caps.len(), "codec backend registered");
        self.entries.push(Entry { backend, caps });
    }

    fn is_quarantined(&self, id: &'static str, codec: VideoCodec, role: Role) -> bool {
        self.quarantine.lock().unwrap_or_else(PoisonError::into_inner).contains(&(id, codec, role))
    }

    /// Stop offering and using `(backend, codec, role)` for the rest of this process.
    pub fn report_failure(&self, backend: &'static str, codec: VideoCodec, role: Role) {
        tracing::warn!(backend, %codec, ?role, "codec path quarantined");
        self.quarantine.lock().unwrap_or_else(PoisonError::into_inner).insert((backend, codec, role));
    }

    /// Capabilities to advertise in signalling: quarantined paths removed, entries with neither
    /// encode nor decode left dropped.
    pub fn capabilities(&self) -> VideoCapabilities {
        let mut out = Vec::new();
        for e in &self.entries {
            for cap in &e.caps {
                let mut c = cap.clone();
                c.can_encode &= !self.is_quarantined(e.backend.id(), c.codec, Role::Encode);
                c.can_decode &= !self.is_quarantined(e.backend.id(), c.codec, Role::Decode);
                if c.can_encode || c.can_decode {
                    out.push(c);
                }
            }
        }
        VideoCapabilities::new(out)
    }

    /// Entry indices that can do `role` for `codec`, hardware before software, otherwise in
    /// registration order.
    fn candidates(&self, codec: VideoCodec, role: Role) -> Vec<(usize, &VideoCodecCapability)> {
        let mut v: Vec<_> = self
            .entries
            .iter()
            .enumerate()
            .flat_map(|(i, e)| e.caps.iter().map(move |c| (i, c)))
            .filter(|(i, c)| {
                c.codec == codec
                    && match role {
                        Role::Encode => c.can_encode,
                        Role::Decode => c.can_decode,
                    }
                    && !self.is_quarantined(self.entries[*i].backend.id(), codec, role)
            })
            .collect();
        v.sort_by_key(|(_, c)| c.implementation != CodecImplementation::Hardware); // stable
        v
    }

    /// Creates the best available encoder; a backend that fails to create one is quarantined and
    /// the next candidate is tried. Returns the encoder and the backend that produced it (so a
    /// later mid-call failure can be reported against the right path).
    pub fn create_encoder(
        &self,
        request: &EncoderRequest,
    ) -> Result<(Box<dyn VideoEncoder>, &'static str), EncodeError> {
        let mut last = EncodeError::Unsupported(format!("no encoder for {}", request.codec));
        for (i, cap) in self.candidates(request.codec, Role::Encode) {
            let backend = &self.entries[i].backend;
            let fitted = match request.fit(cap) {
                Ok(f) => f,
                Err(why) => {
                    last = EncodeError::Unsupported(why);
                    continue; // a request this backend can't take is not a backend failure
                }
            };
            match backend.create_encoder(&fitted) {
                Ok(enc) => return Ok((enc, backend.id())),
                Err(e) => {
                    self.report_failure(backend.id(), request.codec, Role::Encode);
                    last = e;
                }
            }
        }
        Err(last)
    }

    pub fn create_decoder(
        &self,
        codec: VideoCodec,
    ) -> Result<(Box<dyn VideoDecoder>, &'static str), DecodeError> {
        let mut last = DecodeError::Unsupported(format!("no decoder for {codec}"));
        for (i, _) in self.candidates(codec, Role::Decode) {
            let backend = &self.entries[i].backend;
            match backend.create_decoder(codec) {
                Ok(dec) => return Ok((dec, backend.id())),
                Err(e) => {
                    self.report_failure(backend.id(), codec, Role::Decode);
                    last = e;
                }
            }
        }
        Err(last)
    }

    /// Real round trip per advertised codec. For every backend that claims to encode a codec:
    /// encode a few synthetic frames (the first must be a keyframe, all non-empty). For every
    /// backend that claims to decode it: feed it that keyframe and require a frame of the right
    /// size. Failures are quarantined, so call [`Self::capabilities`] *after* this.
    pub fn self_test(&self) -> Vec<SelfTestReport> {
        const RES: Resolution = Resolution { width: 640, height: 360 };
        let mut reports = Vec::new();
        let mut keyframes: Vec<(VideoCodec, siar_media_core::EncodedVideoFrame)> = Vec::new();

        for e in &self.entries {
            let id = e.backend.id();
            for cap in e.caps.iter().filter(|c| c.can_encode) {
                if self.is_quarantined(id, cap.codec, Role::Encode) {
                    continue;
                }
                let req = EncoderRequest {
                    codec: cap.codec,
                    resolution: RES,
                    fps: 30,
                    bitrate_bps: 1_000_000,
                    keyframe_interval_frames: 0,
                };
                let outcome = req
                    .fit(cap)
                    .map_err(|e| format!("request rejected: {e}"))
                    .and_then(|r| e.backend.create_encoder(&r).map_err(|e| e.to_string()))
                    .and_then(|mut enc| {
                        let mut first = None;
                        for n in 0..3u64 {
                            let out = enc.encode(&test_frame(RES, n)).map_err(|e| e.to_string())?;
                            if out.data.is_empty() {
                                return Err("encoder produced an empty frame".into());
                            }
                            if n == 0 {
                                if !out.is_keyframe {
                                    return Err("first frame was not a keyframe".into());
                                }
                                first = Some(out);
                            }
                        }
                        Ok(first.expect("n == 0 ran"))
                    });
                match outcome {
                    Ok(k) => {
                        keyframes.push((cap.codec, k));
                        reports.push(SelfTestReport { backend: id, codec: cap.codec, role: Role::Encode, outcome: Ok(()) });
                    }
                    Err(why) => {
                        self.report_failure(id, cap.codec, Role::Encode);
                        reports.push(SelfTestReport { backend: id, codec: cap.codec, role: Role::Encode, outcome: Err(why) });
                    }
                }
            }
        }

        for e in &self.entries {
            let id = e.backend.id();
            for cap in e.caps.iter().filter(|c| c.can_decode) {
                if self.is_quarantined(id, cap.codec, Role::Decode) {
                    continue;
                }
                let Some((_, key)) = keyframes.iter().find(|(c, _)| *c == cap.codec) else {
                    // no verified encoder produced a stream to decode: say so rather than pass
                    reports.push(SelfTestReport {
                        backend: id,
                        codec: cap.codec,
                        role: Role::Decode,
                        outcome: Err("no verified encoder to produce a test stream".into()),
                    });
                    continue;
                };
                let outcome = e
                    .backend
                    .create_decoder(cap.codec)
                    .map_err(|e| e.to_string())
                    .and_then(|mut dec| dec.decode(key).map_err(|e| e.to_string()))
                    .and_then(|out| {
                        if out.frame.resolution == RES && out.frame.is_well_formed() {
                            Ok(())
                        } else {
                            Err(format!("decoded {}x{}, expected 640x360", out.frame.resolution.width, out.frame.resolution.height))
                        }
                    });
                if outcome.is_err() {
                    self.report_failure(id, cap.codec, Role::Decode);
                }
                reports.push(SelfTestReport { backend: id, codec: cap.codec, role: Role::Decode, outcome });
            }
        }
        reports
    }
}

/// Deterministic moving gradient: not flat (a flat frame can encode to almost nothing).
fn test_frame(res: Resolution, n: u64) -> RawVideoFrame {
    let (yl, ul, vl) = RawVideoFrame::expected_plane_sizes(res);
    let w = res.width as usize;
    RawVideoFrame {
        resolution: res,
        y_plane: (0..yl).map(|i| (((i % w) as u64 * 255 / w as u64 + n * 8) % 256) as u8).collect(),
        u_plane: vec![110; ul],
        v_plane: vec![150; vl],
        timestamp_micros: n * 33_333,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use siar_media_core::{
        BitrateRange, CodecProfile, DecodedVideoFrame, EncodedVideoFrame, FrameRateRange,
    };

    fn cap(codec: VideoCodec, imp: CodecImplementation, enc: bool, dec: bool) -> VideoCodecCapability {
        VideoCodecCapability {
            codec,
            implementation: imp,
            can_encode: enc,
            can_decode: dec,
            max_resolution: Resolution::new(1920, 1080),
            max_fps: 60,
            supported_profiles: vec![CodecProfile::new("High")],
            bitrate_range: BitrateRange { min_bps: 100_000, max_bps: 8_000_000 },
            frame_rate_range: FrameRateRange { min_fps: 10, max_fps: 60 },
        }
    }

    #[derive(Clone, Copy, PartialEq)]
    enum Mode {
        Good,
        CreateFails,
        NoKeyframe,
        WrongSize,
    }

    struct Fake {
        id: &'static str,
        imp: CodecImplementation,
        mode: Mode,
        made: Mutex<Vec<EncoderRequest>>,
    }
    impl Fake {
        fn new(id: &'static str, imp: CodecImplementation, mode: Mode) -> Arc<Self> {
            Arc::new(Self { id, imp, mode, made: Mutex::new(vec![]) })
        }
    }
    struct FakeEnc(VideoCodec, u64, bool);
    impl VideoEncoder for FakeEnc {
        fn codec(&self) -> VideoCodec {
            self.0
        }
        fn encode(&mut self, f: &RawVideoFrame) -> Result<EncodedVideoFrame, EncodeError> {
            self.1 += 1;
            let mut data = f.resolution.width.to_be_bytes().to_vec();
            data.extend(f.resolution.height.to_be_bytes());
            Ok(EncodedVideoFrame { codec: self.0, data, is_keyframe: self.1 == 1 && !self.2, timestamp_micros: f.timestamp_micros })
        }
    }
    struct FakeDec(VideoCodec, bool);
    impl VideoDecoder for FakeDec {
        fn codec(&self) -> VideoCodec {
            self.0
        }
        fn decode(&mut self, f: &EncodedVideoFrame) -> Result<DecodedVideoFrame, DecodeError> {
            let w = u32::from_be_bytes(f.data[0..4].try_into().unwrap());
            let h = u32::from_be_bytes(f.data[4..8].try_into().unwrap());
            let res = if self.1 { Resolution::new(w / 2, h) } else { Resolution::new(w, h) };
            let (y, u, v) = RawVideoFrame::expected_plane_sizes(res);
            Ok(DecodedVideoFrame { frame: RawVideoFrame { resolution: res, y_plane: vec![0; y], u_plane: vec![0; u], v_plane: vec![0; v], timestamp_micros: 0 } })
        }
    }
    impl CodecBackend for Fake {
        fn id(&self) -> &'static str {
            self.id
        }
        fn probe(&self) -> Vec<VideoCodecCapability> {
            vec![cap(VideoCodec::H264, self.imp, true, true)]
        }
        fn create_encoder(&self, r: &EncoderRequest) -> Result<Box<dyn VideoEncoder>, EncodeError> {
            if self.mode == Mode::CreateFails {
                return Err(EncodeError::Backend("device busy".into()));
            }
            self.made.lock().unwrap().push(*r);
            Ok(Box::new(FakeEnc(r.codec, 0, self.mode == Mode::NoKeyframe)))
        }
        fn create_decoder(&self, c: VideoCodec) -> Result<Box<dyn VideoDecoder>, DecodeError> {
            Ok(Box::new(FakeDec(c, self.mode == Mode::WrongSize)))
        }
    }

    fn req() -> EncoderRequest {
        EncoderRequest {
            codec: VideoCodec::H264,
            resolution: Resolution::new(1280, 720),
            fps: 30,
            bitrate_bps: 2_000_000,
            keyframe_interval_frames: 0,
        }
    }

    #[test]
    fn hardware_is_preferred_over_software_regardless_of_registration_order() {
        let mut r = BackendRegistry::new();
        r.register(Fake::new("soft", CodecImplementation::Software, Mode::Good));
        r.register(Fake::new("hard", CodecImplementation::Hardware, Mode::Good));
        assert_eq!(r.create_encoder(&req()).unwrap().1, "hard");
        assert_eq!(r.create_decoder(VideoCodec::H264).unwrap().1, "hard");
    }

    #[test]
    fn a_backend_that_fails_to_create_is_quarantined_and_the_next_one_is_used() {
        let mut r = BackendRegistry::new();
        r.register(Fake::new("hard", CodecImplementation::Hardware, Mode::CreateFails));
        r.register(Fake::new("soft", CodecImplementation::Software, Mode::Good));
        assert_eq!(r.create_encoder(&req()).unwrap().1, "soft");
        let adv = r.capabilities();
        let hw = adv.codecs.iter().find(|c| c.implementation == CodecImplementation::Hardware).unwrap();
        assert!(!hw.can_encode && hw.can_decode, "only the failed role is withdrawn");
    }

    #[test]
    fn requests_are_clamped_and_oversize_is_refused_without_quarantine() {
        let b = Fake::new("hard", CodecImplementation::Hardware, Mode::Good);
        let mut r = BackendRegistry::new();
        r.register(b.clone());
        let mut q = req();
        q.fps = 240;
        q.bitrate_bps = 50_000_000;
        r.create_encoder(&q).unwrap();
        let seen = b.made.lock().unwrap()[0];
        assert_eq!((seen.fps, seen.bitrate_bps), (60, 8_000_000));

        q.resolution = Resolution::new(3840, 2160);
        assert!(matches!(r.create_encoder(&q), Err(EncodeError::Unsupported(_))));
        assert!(r.capabilities().codecs[0].can_encode, "a too-big request is not a backend fault");
    }

    #[test]
    fn self_test_keeps_a_good_path_and_withdraws_broken_ones() {
        let mut r = BackendRegistry::new();
        r.register(Fake::new("good", CodecImplementation::Hardware, Mode::Good));
        r.register(Fake::new("nokey", CodecImplementation::Hardware, Mode::NoKeyframe));
        r.register(Fake::new("wrongsize", CodecImplementation::Software, Mode::WrongSize));
        let reports = r.self_test();
        let get = |b, role| reports.iter().find(|x| x.backend == b && x.role == role).unwrap();
        assert!(get("good", Role::Encode).outcome.is_ok() && get("good", Role::Decode).outcome.is_ok());
        assert!(get("nokey", Role::Encode).outcome.as_ref().unwrap_err().contains("keyframe"));
        assert!(get("wrongsize", Role::Decode).outcome.as_ref().unwrap_err().contains("expected 640x360"));

        let adv = r.capabilities();
        let find = |imp, enc: bool| adv.codecs.iter().any(|c| c.implementation == imp && (if enc { c.can_encode } else { c.can_decode }));
        assert!(find(CodecImplementation::Hardware, true));
        // nokey's encoder and wrongsize's decoder are gone
        let nokey_enc = r.create_encoder(&req()).unwrap().1;
        assert_eq!(nokey_enc, "good");
        assert!(adv.codecs.iter().filter(|c| c.implementation == CodecImplementation::Software).all(|c| !c.can_decode));
    }

    #[test]
    fn a_decoder_with_no_verified_encoder_is_reported_not_silently_passed() {
        struct DecOnly;
        impl CodecBackend for DecOnly {
            fn id(&self) -> &'static str { "deconly" }
            fn probe(&self) -> Vec<VideoCodecCapability> { vec![cap(VideoCodec::H265, CodecImplementation::Hardware, false, true)] }
            fn create_encoder(&self, _: &EncoderRequest) -> Result<Box<dyn VideoEncoder>, EncodeError> { Err(EncodeError::Unsupported("x".into())) }
            fn create_decoder(&self, c: VideoCodec) -> Result<Box<dyn VideoDecoder>, DecodeError> { Ok(Box::new(FakeDec(c, false))) }
        }
        let mut r = BackendRegistry::new();
        r.register(Arc::new(DecOnly));
        let rep = r.self_test();
        assert_eq!(rep.len(), 1);
        assert!(rep[0].outcome.as_ref().unwrap_err().contains("no verified encoder"));
    }

    #[test]
    fn negotiation_sees_only_what_survived() {
        use siar_media_core::negotiate_direction;
        let mut r = BackendRegistry::new();
        r.register(Fake::new("hard", CodecImplementation::Hardware, Mode::Good));
        let local = r.capabilities();
        let remote = VideoCapabilities::new(vec![cap(VideoCodec::H264, CodecImplementation::Hardware, true, true)]);
        assert_eq!(negotiate_direction(&local, &remote).unwrap().codec, VideoCodec::H264);
        r.report_failure("hard", VideoCodec::H264, Role::Encode);
        assert!(negotiate_direction(&r.capabilities(), &remote).is_none());
    }
}
