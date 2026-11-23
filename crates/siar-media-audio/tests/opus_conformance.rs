//! Is the pure-Rust `opus-rs` interchangeable with libopus? This is the evidence
//! behind keeping libopus as siar's shipped codec (see `DSP_DECISIONS.md`), kept
//! as a test so the decision can be re-made when `opus-rs` changes: if every check
//! here keeps passing *and* the crate has matured (mobile benchmarks, sanitizer
//! fuzzing, more maintainers), switching becomes a one-line backend change.
//!
//! `opus-rs` is a dev-dependency only; nothing here ships.

use opus::{Application, Channels};

const FS: usize = 48_000;

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
}

/// Harmonic, syllable-modulated surrogate for speech, 48 kHz.
fn speech(n: usize) -> Vec<f32> {
    let (mut ph, mut out) = (0.0f32, vec![0.0f32; n]);
    for (i, o) in out.iter_mut().enumerate() {
        let t = i as f32 / FS as f32;
        let f0 = 130.0 + 30.0 * (t * 1.7).sin();
        ph = (ph + f0 / FS as f32).fract();
        let mut s = 0.0;
        for h in 1..=30 {
            let f = h as f32 * f0;
            let a = (-((f - 700.0) / 500.0).powi(2)).exp()
                + 0.4 * (-((f - 1800.0) / 700.0).powi(2)).exp()
                + 0.02;
            s += a / h as f32 * (2.0 * std::f32::consts::PI * h as f32 * ph).sin();
        }
        *o = 0.3 * s * (2.0 * std::f32::consts::PI * 3.0 * t).sin().abs().powf(0.7);
    }
    out
}

fn agreement_db(a: &[f32], b: &[f32]) -> f64 {
    let (mut e, mut s) = (0.0f64, 0.0f64);
    for (x, y) in a.iter().zip(b) {
        e += f64::from(x - y).powi(2);
        s += f64::from(*x).powi(2);
    }
    10.0 * (s / e.max(1e-30)).log10()
}

#[test]
fn opus_rs_decodes_libopus_packets_to_the_same_samples_in_every_mode_and_frame_size() {
    let pcm = speech(6 * FS);
    for (app, kbps, ms) in [
        (Application::Voip, 24_000, 20usize),
        (Application::Voip, 16_000, 10),
        (Application::Voip, 32_000, 40),
        (Application::Voip, 32_000, 60),
        (Application::Audio, 64_000, 20),
        (Application::LowDelay, 48_000, 10),
    ] {
        let frame = FS * ms / 1000;
        let mut enc = opus::Encoder::new(48_000, Channels::Mono, app).unwrap();
        enc.set_bitrate(opus::Bitrate::Bits(kbps)).unwrap();
        let mut reference = opus::Decoder::new(48_000, Channels::Mono).unwrap();
        let mut pure = opus_rs::OpusDecoder::new(48_000, 1).unwrap();
        let (mut pk, mut a, mut b) = (vec![0u8; 1500], vec![0.0f32; 2880], vec![0.0f32; 2880]);
        for c in 0..pcm.len() / frame {
            let nb = enc
                .encode_float(&pcm[c * frame..(c + 1) * frame], &mut pk)
                .unwrap();
            let ka = reference.decode_float(&pk[..nb], &mut a, false).unwrap();
            let kb = pure
                .decode(&pk[..nb], frame, &mut b)
                .expect("opus-rs must decode a valid packet");
            assert_eq!(ka, kb);
            if c > 5 {
                let ag = agreement_db(&a[..ka], &b[..kb]);
                assert!(
                    ag > 100.0,
                    "{app:?} {kbps} bps {ms} ms frame {c}: only {ag:.1} dB agreement"
                );
            }
        }
    }
}

#[test]
fn packets_written_by_opus_rs_decode_in_libopus() {
    let pcm = speech(4 * FS);
    let frame = 960;
    let mut enc = opus_rs::OpusEncoder::new(48_000, 1, opus_rs::Application::Voip).unwrap();
    enc.bitrate_bps = 24_000;
    let mut dec = opus::Decoder::new(48_000, Channels::Mono).unwrap();
    let (mut pk, mut out) = (vec![0u8; 1500], vec![0.0f32; frame]);
    for c in 0..pcm.len() / frame {
        let nb = enc
            .encode(&pcm[c * frame..(c + 1) * frame], frame, &mut pk)
            .unwrap();
        assert_eq!(dec.decode_float(&pk[..nb], &mut out, false).unwrap(), frame);
    }
}

#[test]
fn in_band_fec_recovers_a_lost_frame_the_same_way_in_both_decoders() {
    let pcm = speech(6 * FS);
    let frame = 960;
    let mut enc = opus::Encoder::new(48_000, Channels::Mono, Application::Voip).unwrap();
    enc.set_bitrate(opus::Bitrate::Bits(24_000)).unwrap();
    enc.set_inband_fec(true).unwrap();
    enc.set_packet_loss_perc(20).unwrap();
    let mut pk = vec![0u8; 1500];
    let packets: Vec<Vec<u8>> = (0..pcm.len() / frame)
        .map(|c| {
            let n = enc
                .encode_float(&pcm[c * frame..(c + 1) * frame], &mut pk)
                .unwrap();
            pk[..n].to_vec()
        })
        .collect();
    let (mut reference, mut pure) = (
        opus::Decoder::new(48_000, Channels::Mono).unwrap(),
        opus_rs::OpusDecoder::new(48_000, 1).unwrap(),
    );
    let (mut a, mut b) = (vec![0.0f32; frame], vec![0.0f32; frame]);
    let mut checked = 0;
    for k in 11..packets.len() - 1 {
        reference
            .decode_float(&packets[k - 1], &mut a, false)
            .unwrap();
        pure.decode(&packets[k - 1], frame, &mut b).unwrap();
        if k % 30 == 0 {
            // packet k is "lost": recover it from the FEC data inside packet k+1
            let ka = reference
                .decode_float(&packets[k + 1], &mut a, true)
                .unwrap();
            let kb = pure.decode_fec(&packets[k + 1], frame, &mut b).unwrap();
            assert_eq!(ka, kb);
            assert!(agreement_db(&a[..ka], &b[..kb]) > 100.0);
            checked += 1;
            reference.decode_float(&packets[k], &mut a, false).unwrap();
            pure.decode(&packets[k], frame, &mut b).unwrap();
        }
    }
    assert!(checked >= 5);
}

#[test]
fn dtx_reduces_silence_to_a_one_byte_packet_and_plc_fills_missing_frames() {
    let frame = 960;
    let pcm = speech(FS);
    let mut enc = opus_rs::OpusEncoder::new(48_000, 1, opus_rs::Application::Voip).unwrap();
    enc.bitrate_bps = 24_000;
    enc.set_dtx(true);
    let mut pk = vec![0u8; 1500];
    let silence = vec![0.0f32; frame];
    let mut last = usize::MAX;
    for c in 0..60 {
        let f = if c < 10 {
            &pcm[c * frame..(c + 1) * frame]
        } else {
            &silence[..]
        };
        last = enc.encode(f, frame, &mut pk).unwrap();
    }
    assert!(
        last <= 2,
        "steady silence still costs {last} bytes per frame"
    );

    let mut dec = opus_rs::OpusDecoder::new(48_000, 1).unwrap();
    let mut out = vec![0.0f32; frame];
    let mut enc = opus_rs::OpusEncoder::new(48_000, 1, opus_rs::Application::Voip).unwrap();
    enc.bitrate_bps = 24_000;
    let n = enc.encode(&pcm[..frame], frame, &mut pk).unwrap();
    dec.decode(&pk[..n], frame, &mut out).unwrap();
    assert_eq!(
        dec.decode(&[], frame, &mut out).unwrap(),
        frame,
        "a lost packet is concealed, not an error"
    );
}

#[test]
fn the_pure_rust_decoder_survives_hostile_packets_without_panicking() {
    let pcm = speech(4 * FS);
    let frame = 960;
    let mut enc = opus::Encoder::new(48_000, Channels::Mono, Application::Voip).unwrap();
    enc.set_bitrate(opus::Bitrate::Bits(24_000)).unwrap();
    let mut pk = vec![0u8; 1500];
    let valid: Vec<Vec<u8>> = (0..150)
        .map(|c| {
            let n = enc
                .encode_float(&pcm[c * frame..(c + 1) * frame], &mut pk)
                .unwrap();
            pk[..n].to_vec()
        })
        .collect();
    let (mut rng, mut out) = (Rng(0xC0FFEE), vec![0.0f32; 5760]);
    let mut dec = opus_rs::OpusDecoder::new(48_000, 1).unwrap();
    for i in 0..20_000u32 {
        let pkt: Vec<u8> = if i % 2 == 0 {
            (0..1 + rng.next() as usize % 400)
                .map(|_| rng.next() as u8)
                .collect()
        } else {
            let mut p = valid[rng.next() as usize % valid.len()].clone();
            for _ in 0..=rng.next() % 4 {
                let j = rng.next() as usize % p.len();
                p[j] = rng.next() as u8;
            }
            if rng.next() % 4 == 0 {
                p.truncate(1 + rng.next() as usize % p.len());
            }
            p
        };
        let size = [120usize, 240, 480, 960, 1920, 2880][rng.next() as usize % 6];
        // Ok or Err are both fine; unwinding is a remote crash.
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            dec.decode(&pkt, size, &mut out)
        }));
        assert!(
            r.is_ok(),
            "opus-rs panicked on a hostile packet (iteration {i}, {} bytes)",
            pkt.len()
        );
    }
}
