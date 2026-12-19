//! Thread-bound hardware sessions behind `Send` codec traits.
//!
//! Why a bridge: the session objects hardware APIs hand out are often not `Send` (VA-API's
//! `Display` is `Rc`-based) or must stay on the thread that created them (a COM apartment for
//! Media Foundation; a VideoToolbox session's callbacks). `siar-media-core`'s traits are `Send`
//! because the call pipelines run on blocking worker threads of a multi-threaded runtime.
//!
//! The bridge builds the session **on its own thread** from a `Send` factory, forwards each call
//! over a channel, and is robust to the three ways drivers misbehave:
//!
//! * **stall** — a call exceeds the watchdog timeout: the bridge is poisoned and every later
//!   call fails fast, so the caller can switch codec instead of freezing a call. The stuck thread
//!   is detached (joining it would hang us too).
//! * **panic** — caught on the worker, reported as an error, bridge poisoned.
//! * **death** — worker gone: same.
//!
//! Frames are cloned into the job (one memcpy per frame) because `encode` borrows its input but
//! the worker outlives the borrow.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::mpsc::{sync_channel, RecvTimeoutError, SyncSender};
use std::thread::JoinHandle;
use std::time::Duration;

use siar_media_core::{
    DecodeError, DecodedVideoFrame, EncodeError, EncodedVideoFrame, RawVideoFrame, VideoCodec,
    VideoDecoder, VideoEncoder,
};

/// Hardware encode session. Deliberately **not** `Send`: it only ever lives on its worker thread.
pub trait EncodeSession {
    fn encode(&mut self, frame: &RawVideoFrame) -> Result<EncodedVideoFrame, EncodeError>;

    /// The next `encode` must produce a keyframe (called on the worker thread, right before it).
    fn request_keyframe(&mut self) {}
}

/// Hardware decode session (same threading rules as [`EncodeSession`]).
pub trait DecodeSession {
    fn decode(&mut self, frame: &EncodedVideoFrame) -> Result<DecodedVideoFrame, DecodeError>;
}

trait BridgeError: Send + 'static {
    fn backend(msg: String) -> Self;
}
impl BridgeError for EncodeError {
    fn backend(msg: String) -> Self {
        EncodeError::Backend(msg)
    }
}
impl BridgeError for DecodeError {
    fn backend(msg: String) -> Self {
        DecodeError::Backend(msg)
    }
}

type Job<I, O, E> = (I, SyncSender<Result<O, E>>);

struct Bridge<I: Send + 'static, O: Send + 'static, E: BridgeError> {
    tx: Option<SyncSender<Job<I, O, E>>>,
    handle: Option<JoinHandle<()>>,
    timeout: Duration,
    poisoned: bool,
    name: String,
}

impl<I: Send + 'static, O: Send + 'static, E: BridgeError> Bridge<I, O, E> {
    fn spawn<S, F>(
        name: &str,
        startup_timeout: Duration,
        call_timeout: Duration,
        factory: F,
        mut run: impl FnMut(&mut S, I) -> Result<O, E> + Send + 'static,
    ) -> Result<Self, E>
    where
        F: FnOnce() -> Result<S, E> + Send + 'static,
    {
        let (tx, rx) = sync_channel::<Job<I, O, E>>(1);
        let (ready_tx, ready_rx) = sync_channel::<Result<(), E>>(1);
        let thread_name = format!("siar-hw-{name}");
        let handle = std::thread::Builder::new()
            .name(thread_name.clone())
            .spawn(move || {
                // `S` may be !Send: it is created, used and dropped on this thread only.
                let mut session = match catch_unwind(AssertUnwindSafe(factory)) {
                    Ok(Ok(s)) => {
                        let _ = ready_tx.send(Ok(()));
                        s
                    }
                    Ok(Err(e)) => {
                        let _ = ready_tx.send(Err(e));
                        return;
                    }
                    Err(_) => {
                        let _ = ready_tx.send(Err(E::backend("session factory panicked".into())));
                        return;
                    }
                };
                while let Ok((input, reply)) = rx.recv() {
                    match catch_unwind(AssertUnwindSafe(|| run(&mut session, input))) {
                        Ok(result) => {
                            let _ = reply.send(result);
                        }
                        Err(_) => {
                            let _ = reply.send(Err(E::backend("hardware codec panicked".into())));
                            break;
                        }
                    }
                }
            })
            .map_err(|e| E::backend(format!("cannot spawn {thread_name}: {e}")))?;

        match ready_rx.recv_timeout(startup_timeout) {
            Ok(Ok(())) => Ok(Self {
                tx: Some(tx),
                handle: Some(handle),
                timeout: call_timeout,
                poisoned: false,
                name: name.to_owned(),
            }),
            Ok(Err(e)) => {
                let _ = handle.join();
                Err(e)
            }
            Err(RecvTimeoutError::Timeout) => {
                // driver hung while opening the device: detach, report
                Err(E::backend(format!("{name}: opening the hardware codec timed out")))
            }
            Err(RecvTimeoutError::Disconnected) => {
                let _ = handle.join();
                Err(E::backend(format!("{name}: hardware codec thread died while starting")))
            }
        }
    }

    fn call(&mut self, input: I) -> Result<O, E> {
        if self.poisoned {
            return Err(E::backend(format!("{}: disabled after an earlier failure", self.name)));
        }
        let Some(tx) = self.tx.as_ref() else {
            return Err(E::backend(format!("{}: not running", self.name)));
        };
        let (reply_tx, reply_rx) = sync_channel(1);
        if tx.send((input, reply_tx)).is_err() {
            self.poisoned = true;
            return Err(E::backend(format!("{}: hardware codec thread is gone", self.name)));
        }
        match reply_rx.recv_timeout(self.timeout) {
            Ok(result) => {
                if result.is_err() && !self.thread_alive() {
                    self.poisoned = true;
                }
                result
            }
            Err(RecvTimeoutError::Timeout) => {
                self.poison_and_detach();
                tracing::warn!(codec = %self.name, "hardware codec stalled past the watchdog; disabling it");
                Err(E::backend(format!("{}: hardware codec stalled", self.name)))
            }
            Err(RecvTimeoutError::Disconnected) => {
                self.poisoned = true;
                Err(E::backend(format!("{}: hardware codec died mid-call", self.name)))
            }
        }
    }

    fn thread_alive(&self) -> bool {
        self.handle.as_ref().is_some_and(|h| !h.is_finished())
    }

    fn poison_and_detach(&mut self) {
        self.poisoned = true;
        self.tx = None;
        self.handle = None; // dropping a JoinHandle detaches the thread
    }
}

impl<I: Send + 'static, O: Send + 'static, E: BridgeError> Drop for Bridge<I, O, E> {
    fn drop(&mut self) {
        self.tx = None; // ends the worker loop, which then drops the session on its own thread
        if let Some(h) = self.handle.take() {
            if !self.poisoned {
                let _ = h.join();
            }
        }
    }
}

/// `Send` video encoder backed by a thread-bound hardware session.
pub struct ThreadedEncoder {
    codec: VideoCodec,
    bridge: Bridge<(RawVideoFrame, bool), EncodedVideoFrame, EncodeError>,
    keyframe_requested: bool,
}

impl ThreadedEncoder {
    /// `factory` runs on the new thread and may build a `!Send` session.
    pub fn spawn<S, F>(
        codec: VideoCodec,
        name: &str,
        startup_timeout: Duration,
        call_timeout: Duration,
        factory: F,
    ) -> Result<Self, EncodeError>
    where
        S: EncodeSession + 'static,
        F: FnOnce() -> Result<S, EncodeError> + Send + 'static,
    {
        let bridge = Bridge::spawn(name, startup_timeout, call_timeout, factory, |s: &mut S, (f, key): (RawVideoFrame, bool)| {
            if key {
                s.request_keyframe();
            }
            s.encode(&f)
        })?;
        Ok(Self { codec, bridge, keyframe_requested: false })
    }
}

impl VideoEncoder for ThreadedEncoder {
    fn codec(&self) -> VideoCodec {
        self.codec
    }
    fn encode(&mut self, frame: &RawVideoFrame) -> Result<EncodedVideoFrame, EncodeError> {
        if !frame.is_well_formed() {
            return Err(EncodeError::MalformedFrame);
        }
        // The request rides along with the *next* frame so it is applied on the worker thread,
        // in order, with no extra round trip.
        let key = std::mem::take(&mut self.keyframe_requested);
        self.bridge.call((frame.clone(), key))
    }

    fn request_keyframe(&mut self) {
        self.keyframe_requested = true;
    }
}

/// `Send` video decoder backed by a thread-bound hardware session.
pub struct ThreadedDecoder {
    codec: VideoCodec,
    bridge: Bridge<EncodedVideoFrame, DecodedVideoFrame, DecodeError>,
}

impl ThreadedDecoder {
    pub fn spawn<S, F>(
        codec: VideoCodec,
        name: &str,
        startup_timeout: Duration,
        call_timeout: Duration,
        factory: F,
    ) -> Result<Self, DecodeError>
    where
        S: DecodeSession + 'static,
        F: FnOnce() -> Result<S, DecodeError> + Send + 'static,
    {
        let bridge = Bridge::spawn(name, startup_timeout, call_timeout, factory, |s: &mut S, f| {
            s.decode(&f)
        })?;
        Ok(Self { codec, bridge })
    }
}

impl VideoDecoder for ThreadedDecoder {
    fn codec(&self) -> VideoCodec {
        self.codec
    }
    fn decode(&mut self, frame: &EncodedVideoFrame) -> Result<DecodedVideoFrame, DecodeError> {
        self.bridge.call(frame.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use siar_media_core::Resolution;
    use std::rc::Rc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    const T: Duration = Duration::from_secs(5);

    fn frame(w: u32, h: u32) -> RawVideoFrame {
        let (y, u, v) = RawVideoFrame::expected_plane_sizes(Resolution::new(w, h));
        RawVideoFrame {
            resolution: Resolution::new(w, h),
            y_plane: vec![128; y],
            u_plane: vec![128; u],
            v_plane: vec![128; v],
            timestamp_micros: 7,
        }
    }

    /// A session that is deliberately `!Send` (holds an `Rc`), as VA-API's display is.
    struct RcSession {
        _not_send: Rc<()>,
        calls: u32,
        dropped_on: Arc<std::sync::Mutex<Option<String>>>,
    }
    impl EncodeSession for RcSession {
        fn encode(&mut self, f: &RawVideoFrame) -> Result<EncodedVideoFrame, EncodeError> {
            self.calls += 1;
            Ok(EncodedVideoFrame {
                codec: VideoCodec::H264,
                data: vec![self.calls as u8],
                is_keyframe: self.calls == 1,
                timestamp_micros: f.timestamp_micros,
            })
        }
    }
    impl Drop for RcSession {
        fn drop(&mut self) {
            *self.dropped_on.lock().unwrap() = std::thread::current().name().map(str::to_owned);
        }
    }

    #[test]
    fn a_not_send_session_works_through_a_send_encoder_and_is_dropped_on_its_own_thread() {
        let dropped_on = Arc::new(std::sync::Mutex::new(None));
        let d2 = Arc::clone(&dropped_on);
        let mut enc = ThreadedEncoder::spawn(VideoCodec::H264, "test", T, T, move || {
            Ok(RcSession { _not_send: Rc::new(()), calls: 0, dropped_on: d2 })
        })
        .unwrap();
        fn assert_send<X: Send>(_: &X) {}
        assert_send(&enc);
        let a = enc.encode(&frame(64, 64)).unwrap();
        let b = enc.encode(&frame(64, 64)).unwrap();
        assert!(a.is_keyframe && !b.is_keyframe);
        assert_eq!((a.data, b.data, a.timestamp_micros), (vec![1], vec![2], 7));
        drop(enc);
        assert_eq!(dropped_on.lock().unwrap().as_deref(), Some("siar-hw-test"));
    }

    struct KeySession(bool);
    impl EncodeSession for KeySession {
        fn request_keyframe(&mut self) {
            self.0 = true;
        }
        fn encode(&mut self, f: &RawVideoFrame) -> Result<EncodedVideoFrame, EncodeError> {
            let key = std::mem::take(&mut self.0);
            Ok(EncodedVideoFrame { codec: VideoCodec::H264, data: vec![1], is_keyframe: key, timestamp_micros: f.timestamp_micros })
        }
    }

    #[test]
    fn a_keyframe_request_reaches_the_hardware_session_before_the_next_encode() {
        let mut enc = ThreadedEncoder::spawn(VideoCodec::H264, "k", T, T, || Ok(KeySession(false))).unwrap();
        assert!(!enc.encode(&frame(64, 64)).unwrap().is_keyframe);
        enc.request_keyframe();
        assert!(enc.encode(&frame(64, 64)).unwrap().is_keyframe, "applied to the very next frame");
        assert!(!enc.encode(&frame(64, 64)).unwrap().is_keyframe, "and only that one");
    }

    #[test]
    fn a_malformed_frame_is_refused_before_reaching_the_driver() {
        let mut enc = ThreadedEncoder::spawn(VideoCodec::H264, "t", T, T, || {
            Ok(RcSession { _not_send: Rc::new(()), calls: 0, dropped_on: Default::default() })
        })
        .unwrap();
        let mut f = frame(64, 64);
        f.u_plane.pop();
        assert_eq!(enc.encode(&f), Err(EncodeError::MalformedFrame));
    }

    #[test]
    fn factory_errors_and_panics_surface_synchronously() {
        let err = ThreadedEncoder::spawn::<RcSession, _>(VideoCodec::H264, "t", T, T, || {
            Err(EncodeError::Unsupported("no device".into()))
        })
        .err()
        .unwrap();
        assert_eq!(err, EncodeError::Unsupported("no device".into()));
        let err = ThreadedEncoder::spawn::<RcSession, _>(VideoCodec::H264, "t", T, T, || {
            panic!("driver exploded")
        })
        .err()
        .unwrap();
        assert!(matches!(err, EncodeError::Backend(m) if m.contains("panicked")));
    }

    struct Slow(Arc<AtomicBool>);
    impl EncodeSession for Slow {
        fn encode(&mut self, f: &RawVideoFrame) -> Result<EncodedVideoFrame, EncodeError> {
            if self.0.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(600));
            }
            Ok(EncodedVideoFrame { codec: VideoCodec::H264, data: vec![1], is_keyframe: true, timestamp_micros: f.timestamp_micros })
        }
    }

    #[test]
    fn a_stalled_driver_poisons_the_encoder_and_later_calls_fail_fast() {
        let stall = Arc::new(AtomicBool::new(false));
        let s2 = Arc::clone(&stall);
        let mut enc = ThreadedEncoder::spawn(VideoCodec::H264, "slow", T, Duration::from_millis(150), move || {
            Ok(Slow(s2))
        })
        .unwrap();
        assert!(enc.encode(&frame(64, 64)).is_ok());
        stall.store(true, Ordering::SeqCst);
        let err = enc.encode(&frame(64, 64)).unwrap_err();
        assert!(matches!(&err, EncodeError::Backend(m) if m.contains("stalled")), "{err:?}");
        let t0 = std::time::Instant::now();
        let again = enc.encode(&frame(64, 64)).unwrap_err();
        assert!(t0.elapsed() < Duration::from_millis(50), "poisoned calls must fail immediately");
        assert!(matches!(again, EncodeError::Backend(m) if m.contains("disabled")));
    }

    struct Panicky;
    impl EncodeSession for Panicky {
        fn encode(&mut self, _: &RawVideoFrame) -> Result<EncodedVideoFrame, EncodeError> {
            panic!("vendor bug")
        }
    }

    #[test]
    fn a_panicking_session_is_contained() {
        let mut enc = ThreadedEncoder::spawn(VideoCodec::H264, "p", T, T, || Ok(Panicky)).unwrap();
        let err = enc.encode(&frame(64, 64)).unwrap_err();
        assert!(matches!(err, EncodeError::Backend(m) if m.contains("panicked")));
        assert!(enc.encode(&frame(64, 64)).is_err(), "and it stays disabled");
    }

    struct Echo;
    impl DecodeSession for Echo {
        fn decode(&mut self, f: &EncodedVideoFrame) -> Result<DecodedVideoFrame, DecodeError> {
            if f.data.is_empty() {
                return Err(DecodeError::MalformedBitstream("empty".into()));
            }
            Ok(DecodedVideoFrame { frame: frame(64, 64) })
        }
    }

    #[test]
    fn decoder_bridge_forwards_ordinary_errors_without_poisoning() {
        let mut dec = ThreadedDecoder::spawn(VideoCodec::H264, "d", T, T, || Ok(Echo)).unwrap();
        let bad = EncodedVideoFrame { codec: VideoCodec::H264, data: vec![], is_keyframe: false, timestamp_micros: 0 };
        assert!(matches!(dec.decode(&bad), Err(DecodeError::MalformedBitstream(m)) if m == "empty"));
        let good = EncodedVideoFrame { data: vec![1], ..bad };
        assert!(dec.decode(&good).is_ok(), "an ordinary bitstream error must not disable the decoder");
    }
}
