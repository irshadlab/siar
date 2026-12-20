//! Everything except the V4L2 ioctl layer, tested without a camera.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use jpeg_encoder::{ColorType, Encoder, SamplingFactor};
use siar_media_camera::convert::to_i420;
use siar_media_camera::error::CameraError;
use siar_media_camera::pace::FramePacer;
use siar_media_camera::scale::Scaler;
use siar_media_camera::{choose_mode, Camera, FrameSource, Mode, PixelFormat, Pipeline, Request, SourceLayout};

fn mode(format: PixelFormat, width: u32, height: u32, max_fps: u32) -> Mode {
    Mode { format, width, height, max_fps }
}
const REQ: Request = Request { width: 640, height: 360, fps: 30 };

// ---- mode negotiation ---------------------------------------------------------------------

#[test]
fn exact_size_wins_and_prefers_the_cheapest_format() {
    let modes = [
        mode(PixelFormat::Mjpeg, 640, 360, 30),
        mode(PixelFormat::Yuyv, 640, 360, 30),
        mode(PixelFormat::Mjpeg, 1280, 720, 30),
    ];
    assert_eq!(choose_mode(&modes, &REQ), Some(modes[1]));
}

#[test]
fn a_slow_uncompressed_mode_loses_to_mjpeg_that_reaches_the_frame_rate() {
    // Typical USB 2 webcam: YUYV 720p tops out at 10 fps, MJPEG does 30.
    let modes = [mode(PixelFormat::Yuyv, 1280, 720, 10), mode(PixelFormat::Mjpeg, 1280, 720, 30)];
    assert_eq!(choose_mode(&modes, &REQ), Some(modes[1]));
}

#[test]
fn same_aspect_beats_a_closer_area_that_would_need_cropping() {
    let modes = [mode(PixelFormat::Mjpeg, 640, 480, 30), mode(PixelFormat::Mjpeg, 1280, 720, 30)];
    assert_eq!(choose_mode(&modes, &REQ), Some(modes[1]));
}

#[test]
fn never_upscales_when_a_large_enough_mode_exists() {
    let modes = [mode(PixelFormat::Mjpeg, 320, 240, 30), mode(PixelFormat::Mjpeg, 1920, 1080, 30)];
    assert_eq!(choose_mode(&modes, &REQ), Some(modes[1]));
}

#[test]
fn falls_back_to_the_fastest_when_none_reach_the_rate() {
    let modes = [mode(PixelFormat::Yuyv, 640, 360, 5), mode(PixelFormat::Mjpeg, 640, 360, 15)];
    assert_eq!(choose_mode(&modes, &REQ), Some(modes[1]));
    assert_eq!(choose_mode(&[], &REQ), None);
}

// ---- pacing -------------------------------------------------------------------------------

#[test]
fn pacer_halves_30_to_15_and_keeps_30_lossless_despite_jitter() {
    let t0 = Instant::now();
    let at = |ms: u64| t0 + Duration::from_millis(ms);
    let mut half = FramePacer::new(15);
    let kept: Vec<bool> = (0..6).map(|i| half.should_emit(at(i * 33))).collect();
    assert_eq!(kept, [true, false, true, false, true, false]);

    let mut full = FramePacer::new(30);
    // +-3 ms of jitter around 33 ms must not drop frames.
    let kept = [0u64, 31, 67, 99, 134].map(|ms| full.should_emit(at(ms)));
    assert_eq!(kept, [true; 5]);
}

// ---- conversion ---------------------------------------------------------------------------

#[test]
fn yuyv_becomes_i420_with_row_pair_chroma_averaging() {
    // 4x2: row0 U=100/V=200, row1 U=110/V=220; luma ramps.
    let row = |y: [u8; 4], u: u8, v: u8| [y[0], u, y[1], v, y[2], u, y[3], v];
    let mut data = Vec::new();
    data.extend(row([1, 2, 3, 4], 100, 200));
    data.extend(row([5, 6, 7, 8], 110, 220));
    let img = to_i420(PixelFormat::Yuyv, &data, 4, 2, 8).unwrap();
    assert_eq!(img.y, [1, 2, 3, 4, 5, 6, 7, 8]);
    assert_eq!(img.u, [105, 105]);
    assert_eq!(img.v, [210, 210]);
}

#[test]
fn nv12_is_deinterleaved_and_stride_padding_is_dropped() {
    // 4x2 luma with stride 6 (2 bytes padding per row); one chroma row of 2 UV pairs.
    let mut data = vec![];
    data.extend([1, 2, 3, 4, 0xEE, 0xEE]);
    data.extend([5, 6, 7, 8, 0xEE, 0xEE]);
    data.extend([10, 20, 11, 21, 0xEE, 0xEE]);
    let img = to_i420(PixelFormat::Nv12, &data, 4, 2, 6).unwrap();
    assert_eq!(img.y, [1, 2, 3, 4, 5, 6, 7, 8]);
    assert_eq!(img.u, [10, 11]);
    assert_eq!(img.v, [20, 21]);
}

#[test]
fn i420_with_stride_padding_is_repacked() {
    // 4x2, stride 6 -> chroma stride 3, chroma 2x1.
    let mut data = vec![];
    data.extend([1, 2, 3, 4, 9, 9]);
    data.extend([5, 6, 7, 8, 9, 9]);
    data.extend([30, 31, 9]);
    data.extend([40, 41, 9]);
    let img = to_i420(PixelFormat::I420, &data, 4, 2, 6).unwrap();
    assert_eq!((img.y.len(), img.u, img.v), (8, vec![30, 31], vec![40, 41]));
}

#[test]
fn short_or_malformed_buffers_are_errors_not_panics() {
    assert!(matches!(to_i420(PixelFormat::Yuyv, &[0; 10], 4, 2, 8), Err(CameraError::BadFrame(_))));
    assert!(matches!(to_i420(PixelFormat::Nv12, &[0; 10], 4, 2, 4), Err(CameraError::BadFrame(_))));
    assert!(matches!(to_i420(PixelFormat::I420, &[], 4, 2, 4), Err(CameraError::BadFrame(_))));
    assert!(matches!(to_i420(PixelFormat::Mjpeg, b"not a jpeg", 0, 0, 0), Err(CameraError::BadFrame(_))));
    assert!(matches!(to_i420(PixelFormat::Yuyv, &[0; 64], 5, 2, 10), Err(CameraError::BadFrame(_))));
}

fn jpeg(w: u16, h: u16, rgb: [u8; 3], sampling: SamplingFactor) -> Vec<u8> {
    let pixels: Vec<u8> = (0..w as usize * h as usize).flat_map(|_| rgb).collect();
    let mut out = Vec::new();
    let mut enc = Encoder::new(&mut out, 95);
    enc.set_sampling_factor(sampling);
    enc.encode(&pixels, w, h, ColorType::Rgb).unwrap();
    out
}

fn close(plane: &[u8], want: u8, tol: u8) -> bool {
    plane.iter().all(|&p| p.abs_diff(want) <= tol)
}

#[test]
fn mjpeg_decodes_to_the_right_colour_whatever_the_chroma_subsampling() {
    // Pure red in BT.601 full range: Y ~ 76, U ~ 85, V ~ 255.
    for sampling in [SamplingFactor::R_4_2_0, SamplingFactor::R_4_2_2, SamplingFactor::R_4_4_4] {
        let data = jpeg(64, 48, [255, 0, 0], sampling);
        let img = to_i420(PixelFormat::Mjpeg, &data, 0, 0, 0).unwrap();
        assert_eq!((img.width, img.height), (64, 48), "{sampling:?}");
        assert_eq!((img.u.len(), img.v.len()), (32 * 24, 32 * 24), "{sampling:?}");
        assert!(close(&img.y, 76, 4), "{sampling:?} y={:?}", &img.y[..4]);
        assert!(close(&img.u, 85, 4), "{sampling:?} u={:?}", &img.u[..4]);
        assert!(close(&img.v, 255, 4), "{sampling:?} v={:?}", &img.v[..4]);
    }
}

// ---- scaling ------------------------------------------------------------------------------

fn flat(w: u32, h: u32, y: u8, u: u8, v: u8) -> siar_media_camera::convert::I420Image {
    let (cw, ch) = siar_media_camera::convert::I420Image::chroma_dims(w, h);
    siar_media_camera::convert::I420Image {
        width: w,
        height: h,
        y: vec![y; (w * h) as usize],
        u: vec![u; cw * ch],
        v: vec![v; cw * ch],
    }
}

#[test]
fn scaler_hits_the_exact_size_for_every_aspect_and_preserves_flat_colour() {
    let mut s = Scaler::default();
    for (sw, sh) in [(1280, 720), (640, 480), (1920, 1080), (320, 240), (641, 481)] {
        let out = s.fit(flat(sw, sh, 120, 90, 200), 640, 360).unwrap();
        assert_eq!((out.width, out.height), (640, 360), "{sw}x{sh}");
        assert_eq!((out.y.len(), out.u.len(), out.v.len()), (640 * 360, 320 * 180, 320 * 180));
        assert!(close(&out.y, 120, 1) && close(&out.u, 90, 1) && close(&out.v, 200, 1), "{sw}x{sh}");
    }
}

#[test]
fn scaler_crops_instead_of_stretching() {
    // 640x360 (16:9) -> 320x240 (4:3). The centred 4:3 crop is x in [80, 560), so a bright stripe
    // in the leftmost 80 px must vanish; a stretch (the bug this guards) would keep it.
    let (sw, sh) = (640usize, 360usize);
    let mut img = flat(sw as u32, sh as u32, 16, 128, 128);
    for row in 0..sh {
        for x in 0..80 {
            img.y[row * sw + x] = 235;
        }
    }
    let out = Scaler::default().fit(img, 320, 240).unwrap();
    let left_edge: Vec<u8> = (0..240).flat_map(|r| out.y[r * 320..r * 320 + 6].to_vec()).collect();
    assert!(left_edge.iter().all(|&p| p < 40), "stripe outside the crop leaked in: stretched?");
}

#[test]
fn scaler_crop_is_centred_not_top_left() {
    // Bright stripe at x in [80, 160) is the first thing inside the crop: it must land at the
    // output's left edge (80 source px * 320/480 ~ 53 output px wide).
    let (sw, sh) = (640usize, 360usize);
    let mut img = flat(sw as u32, sh as u32, 16, 128, 128);
    for row in 0..sh {
        for x in 80..160 {
            img.y[row * sw + x] = 235;
        }
    }
    let out = Scaler::default().fit(img, 320, 240).unwrap();
    let row = &out.y[120 * 320..121 * 320];
    assert!(row[4..48].iter().all(|&p| p > 200), "{:?}", &row[..60]);
    assert!(row[64..120].iter().all(|&p| p < 40), "{:?}", &row[60..130]);
}

// ---- pipeline -----------------------------------------------------------------------------

#[test]
fn pipeline_drops_to_rate_and_emits_well_formed_exact_size_frames() {
    let layout = SourceLayout { format: PixelFormat::Yuyv, width: 1280, height: 720, stride: 1280 * 2 };
    let t0 = Instant::now();
    let mut p = Pipeline::new(layout, 640, 360, 15, t0);
    let data: Vec<u8> = (0..1280 * 720 * 2).map(|i| if i % 2 == 0 { 100 } else { 128 }).collect();
    let mut emitted = Vec::new();
    for i in 0..6u64 {
        if let Some(f) = p.process(&data, t0 + Duration::from_millis(i * 33)).unwrap() {
            assert!(f.is_well_formed());
            assert_eq!((f.resolution.width, f.resolution.height), (640, 360));
            emitted.push(f.timestamp_micros);
        }
    }
    assert_eq!(emitted, [0, 66_000, 132_000]);
}

// ---- camera thread (fake device) ----------------------------------------------------------

struct Fake {
    layout: SourceLayout,
    next: u8,
    limit: usize,
    fail: bool,
    stalls: usize,
    alive: Arc<AtomicUsize>,
    produced: Arc<AtomicUsize>,
}
impl Drop for Fake {
    fn drop(&mut self) {
        self.alive.fetch_sub(1, Ordering::SeqCst); // "device released"
    }
}
impl FrameSource for Fake {
    fn layout(&self) -> SourceLayout {
        self.layout
    }
    fn read(&mut self, sink: &mut dyn FnMut(&[u8])) -> Result<bool, CameraError> {
        if self.fail {
            return Err(CameraError::Io(std::io::Error::other("unplugged")));
        }
        if self.stalls > 0 {
            self.stalls -= 1;
            std::thread::sleep(Duration::from_millis(5));
            return Ok(false); // a read timeout: not an error
        }
        if self.produced.load(Ordering::SeqCst) >= self.limit {
            std::thread::sleep(Duration::from_millis(5));
            return Ok(false);
        }
        // Each frame is a flat luma level equal to its sequence number.
        let (w, h) = (16usize, 16usize);
        let mut buf = vec![self.next; w * h];
        buf.extend(vec![128; w * h / 2]);
        self.next += 1;
        self.produced.fetch_add(1, Ordering::SeqCst);
        sink(&buf);
        std::thread::sleep(Duration::from_millis(40));
        Ok(true)
    }
}

fn fake_stalling(stalls: usize) -> (Box<Fake>, Arc<AtomicUsize>, Arc<AtomicUsize>) {
    let (mut f, a, p) = fake(1, false);
    f.stalls = stalls;
    (f, a, p)
}

fn fake(limit: usize, fail: bool) -> (Box<Fake>, Arc<AtomicUsize>, Arc<AtomicUsize>) {
    let alive = Arc::new(AtomicUsize::new(1));
    let produced = Arc::new(AtomicUsize::new(0));
    let f = Fake {
        layout: SourceLayout { format: PixelFormat::I420, width: 16, height: 16, stride: 16 },
        next: 1,
        limit,
        fail,
        stalls: 0,
        alive: alive.clone(),
        produced: produced.clone(),
    };
    (Box::new(f), alive, produced)
}

fn wait_for(mut cond: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + Duration::from_secs(5);
    while Instant::now() < end {
        if cond() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    false
}

#[test]
fn camera_hands_out_only_the_newest_frame_once_and_never_blocks() {
    let (src, _alive, produced) = fake(3, false);
    let cam = Camera::start(src, Request { width: 16, height: 16, fps: 60 });
    assert!(wait_for(|| produced.load(Ordering::SeqCst) == 3));
    std::thread::sleep(Duration::from_millis(60)); // let the last frame land
    let f = cam.take_frame().expect("a frame is waiting");
    assert_eq!(f.y_plane[0], 3, "stale frames must be overwritten by the newest");
    assert!(cam.take_frame().is_none(), "a frame is returned once");
}

#[test]
fn dropping_the_camera_stops_the_thread_and_releases_the_device() {
    let (src, alive, _) = fake(usize::MAX, false);
    let cam = Camera::start(src, Request { width: 16, height: 16, fps: 60 });
    assert_eq!(alive.load(Ordering::SeqCst), 1);
    drop(cam);
    assert_eq!(alive.load(Ordering::SeqCst), 0, "device must be closed by the time drop returns");
}

#[test]
fn read_timeouts_during_warm_up_never_end_capture() {
    // Regression for the hardware bug: a camera that is silent for many reads (warm-up) must keep
    // being polled and then deliver, not be treated as failed.
    let (src, _alive, _p) = fake_stalling(40);
    let cam = Camera::start(src, Request { width: 16, height: 16, fps: 60 });
    assert!(wait_for(|| cam.take_frame().is_some()), "no frame after the stalls");
    assert!(!cam.has_failed());
}

#[test]
fn a_device_error_is_reported_and_stops_capture() {
    let (src, alive, _) = fake(0, true);
    let cam = Camera::start(src, Request { width: 16, height: 16, fps: 30 });
    assert!(wait_for(|| cam.has_failed()));
    assert!(cam.take_frame().is_none());
    assert!(wait_for(|| alive.load(Ordering::SeqCst) == 0), "failed device is released");
}

// ---- real hardware (run manually) ---------------------------------------------------------

/// `cargo test -p siar-media-camera -- --ignored --nocapture` on a machine with a camera.
#[test]
#[ignore = "needs a real V4L2 camera"]
#[cfg(target_os = "linux")]
fn real_camera_delivers_frames_at_the_requested_size() {
    for d in siar_media_camera::v4l2::list_devices() {
        println!("camera: {} ({})", d.name, d.path.display());
    }
    let cam = Camera::open(None, Request { width: 640, height: 360, fps: 30 }).expect("open camera");
    let mut got = 0;
    let end = Instant::now() + Duration::from_secs(5);
    while got < 30 && Instant::now() < end {
        if let Some(f) = cam.take_frame() {
            assert!(f.is_well_formed());
            assert_eq!((f.resolution.width, f.resolution.height), (640, 360));
            let mean = f.y_plane.iter().map(|&p| u64::from(p)).sum::<u64>() / f.y_plane.len() as u64;
            assert!(mean > 0 || got > 0, "first frame is entirely black");
            got += 1;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(got >= 15, "only {got} frames in 5 s");
}
