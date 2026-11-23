use std::time::Instant;

const FS: usize = 48_000;
const FRAME: usize = 480; // 10 ms @ 48 kHz

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 { self.0 ^= self.0 >> 12; self.0 ^= self.0 << 25; self.0 ^= self.0 >> 27; self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) }
    fn unit(&mut self) -> f32 { (self.next() >> 40) as f32 / (1u64 << 24) as f32 }
    fn noise(&mut self) -> f32 { (self.unit() + self.unit() + self.unit() + self.unit() - 2.0) * 1.732 } // ~unit variance
}

/// Crude speech surrogate: harmonic source with a moving f0, two formants, syllabic
/// amplitude modulation and pauses. Good enough to exercise adaptive filters and
/// noise estimators; NOT a perceptual-quality test.
fn speechlike(n: usize, seed: u64) -> Vec<f32> {
    let mut rng = Rng(seed | 1);
    let mut out = vec![0.0f32; n];
    let (mut phase, mut f0) = (0.0f32, 120.0f32);
    for i in 0..n {
        let t = i as f32 / FS as f32;
        f0 += (rng.noise() * 0.02) - (f0 - 130.0) * 0.00002;
        phase += f0 / FS as f32;
        phase -= phase.floor();
        let mut s = 0.0;
        for h in 1..=40 {
            let f = h as f32 * f0;
            let a = (-((f - 700.0) / 500.0).powi(2)).exp() + 0.5 * (-((f - 1800.0) / 700.0).powi(2)).exp() + 0.03;
            s += a / h as f32 * (2.0 * std::f32::consts::PI * h as f32 * phase).sin();
        }
        let syll = (2.0 * std::f32::consts::PI * 3.5 * t + seed as f32).sin().abs().powf(0.7);
        let pause = if (t % 2.5) > 2.0 { 0.0 } else { 1.0 }; // 0.5 s of silence every 2.5 s
        out[i] = s * syll * pause;
    }
    let peak = out.iter().fold(0.0f32, |m, x| m.max(x.abs())).max(1e-6);
    out.iter_mut().for_each(|x| *x *= 0.3 / peak);
    out
}


/// Real speech from WebRTC's own VAD test data (shipped inside the sonora-agc2 crate):
/// 24 kHz mono s16, resampled to 48 kHz with rubato. `start_s` picks a window.
fn real_speech(start_s: f32, secs: usize) -> Vec<f32> {
    use audioadapter_buffers::direct::InterleavedSlice;
    use rubato::*;
    let path = std::env::var("SPEECH_PCM").expect("set SPEECH_PCM");
    let raw = std::fs::read(path).unwrap();
    let all: Vec<f32> = raw.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0).collect();
    let from = (start_s * 24_000.0) as usize;
    let src = &all[from..from + secs * 24_000];
    let p = SincInterpolationParameters::new(128, WindowFunction::Blackman2).oversampling_factor(256).interpolation(SincInterpolationType::Quadratic);
    let mut rs = Async::<f32>::new_sinc(2.0, 1.1, &p, 240, 1, FixedAsync::Input).unwrap();
    let cap = rs.output_frames_max();
    let mut ob = vec![0.0f32; cap];
    let mut out = Vec::new();
    let mut pos = 0;
    while pos + rs.input_frames_next() <= src.len() {
        let need = rs.input_frames_next();
        let inp = InterleavedSlice::new(&src[pos..pos + need], 1, need).unwrap();
        let mut o = InterleavedSlice::new_mut(&mut ob, 1, cap).unwrap();
        let (ni, no) = rs.process_into_buffer(&inp, &mut o, None).unwrap();
        out.extend_from_slice(&ob[..no]); pos += ni;
    }
    let d = rs.output_delay(); // drop the resampler's own latency
    let mut out: Vec<f32> = out.into_iter().skip(d).collect();
    out.resize(secs * FS, 0.0);
    let peak = out.iter().fold(0.0f32, |m, x| m.max(x.abs())).max(1e-6);
    out.iter_mut().for_each(|x| *x *= 0.3 / peak);
    out
}

/// Zero out 0.5 s of every 2.5 s so there are known noise-only stretches.
fn with_pauses(mut v: Vec<f32>) -> Vec<f32> {
    for (i, x) in v.iter_mut().enumerate() { if (i as f32 / FS as f32) % 2.5 > 2.0 { *x = 0.0; } }
    v
}

fn power(x: &[f32]) -> f64 { x.iter().map(|v| (*v as f64).powi(2)).sum::<f64>() / x.len().max(1) as f64 }
fn db(r: f64) -> f64 { 10.0 * r.max(1e-30).log10() }

/// Best-fit gain + lag alignment, then SNR of `y` against `clean`.
fn snr_vs_clean(clean: &[f32], y: &[f32], lo: usize, hi: usize) -> (f64, isize) {
    let mut best = (f64::MIN, 0isize);
    for lag in (-1200isize..=1200).step_by(2) {
        let mut num = 0.0f64;
        for i in (lo..hi).step_by(4) {
            let j = i as isize + lag;
            if j >= 0 && (j as usize) < y.len() { num += clean[i] as f64 * y[j as usize] as f64; }
        }
        if num > best.0 { best = (num, lag); }
    }
    let lag = best.1; // refine to exact lag
    let mut bl = (f64::MIN, lag);
    for l in lag - 2..=lag + 2 {
        let mut num = 0.0;
        for i in lo..hi { let j = i as isize + l; if j >= 0 && (j as usize) < y.len() { num += clean[i] as f64 * y[j as usize] as f64; } }
        if num > bl.0 { bl = (num, l); }
    }
    let l = bl.1;
    let (mut cy, mut cc) = (0.0f64, 0.0f64);
    for i in lo..hi { let j = i as isize + l; if j >= 0 && (j as usize) < y.len() { cy += clean[i] as f64 * y[j as usize] as f64; cc += (clean[i] as f64).powi(2); } }
    let g = cy / cc.max(1e-12);
    let (mut sig, mut err) = (0.0f64, 0.0f64);
    for i in lo..hi { let j = i as isize + l; if j >= 0 && (j as usize) < y.len() { let r = g * clean[i] as f64; sig += r * r; err += (y[j as usize] as f64 - r).powi(2); } }
    (db(sig / err.max(1e-30)), l)
}

fn sonora_apm(aec: bool, ns: Option<sonora::config::NoiseSuppressionLevel>, agc: bool) -> sonora::AudioProcessing {
    use sonora::config::*;
    let cfg = Config {
        echo_canceller: aec.then(EchoCanceller::default),
        noise_suppression: ns.map(|level| NoiseSuppression { level, ..NoiseSuppression::default() }),
        gain_controller2: agc.then(|| GainController2 { adaptive_digital: Some(AdaptiveDigital::default()), ..GainController2::default() }),
        ..Default::default()
    };
    sonora::AudioProcessing::builder().config(cfg)
        .capture_config(sonora::StreamConfig::new(48_000, 1))
        .render_config(sonora::StreamConfig::new(48_000, 1)).build()
}

fn run_apm(apm: &mut sonora::AudioProcessing, far: &[f32], mic: &[f32]) -> (Vec<f32>, f64) {
    let mut out = vec![0.0f32; mic.len()];
    let mut rbuf = vec![0.0f32; FRAME];
    let t0 = Instant::now();
    for c in 0..mic.len() / FRAME {
        let r = c * FRAME..(c + 1) * FRAME;
        apm.process_render_f32(&[&far[r.clone()]], &mut [&mut rbuf[..]]).unwrap();
        let mut o = vec![0.0f32; FRAME];
        apm.process_capture_f32(&[&mic[r.clone()]], &mut [&mut o[..]]).unwrap();
        out[r].copy_from_slice(&o);
    }
    (out, t0.elapsed().as_secs_f64())
}


fn sanity_and_agc() {
    println!("\n=== Metric sanity checks ===");
    let n = 10 * FS;
    let clean = with_pauses(real_speech(2.0, 10));
    let (id, lag) = snr_vs_clean(&clean, &clean, 0, n);
    println!("  identity SNR (clean vs clean): {id:6.1} dB at lag {lag}   (must be very large)");
    let mut apm = sonora_apm(false, None, false);
    let silent = vec![0.0f32; n];
    let (y, _) = run_apm(&mut apm, &silent, &clean);
    let (pass, lag) = snr_vs_clean(&clean, &y, FS, n);
    println!("  sonora with everything off (HPF only): SNR {pass:6.1} dB at lag {lag}   (must be high)");

    println!("\n=== AGC: sonora AGC2 (adaptive digital), speech at different input levels ===");
    for peak_db in [-45.0f32, -30.0, -12.0] {
        let g = 10f32.powf(peak_db / 20.0) / 0.3; // clean peak is 0.3
        let quiet: Vec<f32> = clean.iter().map(|x| x * g).collect();
        let mut apm = sonora_apm(false, None, true);
        let (y, _) = run_apm(&mut apm, &silent, &quiet);
        // level of *active* 10 ms frames in the last 5 s (after AGC settles)
        let lvl = |v: &[f32]| { let mut r: Vec<f64> = v[5 * FS..].chunks(FRAME).map(power).filter(|p| *p > 1e-9).map(db).collect(); r.sort_by(|a, b| a.partial_cmp(b).unwrap()); r[(r.len() * 8) / 10] };
        let peak = y.iter().fold(0.0f32, |m, x| m.max(x.abs()));
        println!("  input peak {peak_db:6.1} dBFS: active-frame level in {:6.1} dB -> out {:6.1} dB   output peak {peak:.3} (limiter keeps <= 1.0)", lvl(&quiet), lvl(&y));
    }
}


fn debug_ns() {
    let n = 10 * FS;
    let clean = with_pauses(real_speech(2.0, 10));
    let silent = vec![0.0f32; n];
    let mut apm = sonora_apm(false, Some(sonora::config::NoiseSuppressionLevel::Moderate), false);
    let (y, _) = run_apm(&mut apm, &silent, &clean);
    println!("sonora NS(Moderate) on CLEAN speech:");
    for lag in [0isize, 160, 480, 580] {
        let (mut cy, mut cc, mut yy) = (0.0f64, 0.0f64, 0.0f64);
        for i in FS..n - 1300 { let j = (i as isize + lag) as usize; cy += clean[i] as f64 * y[j] as f64; cc += (clean[i] as f64).powi(2); yy += (y[j] as f64).powi(2); }
        println!("  lag {lag:4}: correlation {:.4}  gain {:.3}  power ratio out/in {:.3}", cy / (cc.sqrt() * yy.sqrt()), cy / cc, yy / cc);
    }
    println!("  snr_vs_clean says: {:?}", snr_vs_clean(&clean, &y, FS, n));
    // same for nnnoiseless on clean
    let mut st = nnnoiseless::DenoiseState::new();
    let scaled: Vec<f32> = clean.iter().map(|x| x * 32768.0).collect();
    let mut z = vec![0.0f32; n];
    for c in 0..n / FRAME { st.process_frame(&mut z[c * FRAME..(c + 1) * FRAME], &scaled[c * FRAME..(c + 1) * FRAME]); }
    z.iter_mut().for_each(|x| *x /= 32768.0);
    println!("nnnoiseless on CLEAN speech: snr_vs_clean {:?}", snr_vs_clean(&clean, &z, FS, n));
    for lag in [0isize, 477, 480] {
        let (mut cy, mut cc, mut yy) = (0.0f64, 0.0f64, 0.0f64);
        for i in FS..n - 1300 { let j = (i as isize + lag) as usize; cy += clean[i] as f64 * z[j] as f64; cc += (clean[i] as f64).powi(2); yy += (z[j] as f64).powi(2); }
        println!("  lag {lag:4}: correlation {:.4}  gain {:.3}  power ratio out/in {:.3}", cy / (cc.sqrt() * yy.sqrt()), cy / cc, yy / cc);
    }
}


fn delay_test() {
    println!("\n=== Algorithmic delay (white noise in, cross-correlation peak out), 48 kHz ===");
    let n = 4 * FS;
    let mut rng = Rng(5);
    let x: Vec<f32> = (0..n).map(|_| 0.1 * rng.noise()).collect();
    let silent = vec![0.0f32; n];
    let lag_of = |y: &[f32]| { let (mut best, mut bl) = (f64::MIN, 0isize);
        for lag in 0isize..1500 { let mut c = 0.0f64; for i in (FS..n - 1500).step_by(2) { c += x[i] as f64 * y[i + lag as usize] as f64; } if c.abs() > best { best = c.abs(); bl = lag; } } bl };
    use sonora::config::NoiseSuppressionLevel as L;
    for (name, aec, ns, agc) in [("nothing enabled", false, None, false), ("AEC only", true, None, false), ("NS only (Moderate)", false, Some(L::Moderate), false), ("AGC2 only", false, None, true), ("AEC+NS+AGC2", true, Some(L::Moderate), true)] {
        let mut apm = sonora_apm(aec, ns, agc);
        let (y, _) = run_apm(&mut apm, &silent, &x);
        let l = lag_of(&y);
        println!("  sonora {name:20} delay {l:4} samples = {:5.2} ms", l as f64 * 1000.0 / FS as f64);
    }
    let mut st = nnnoiseless::DenoiseState::new();
    let scaled: Vec<f32> = x.iter().map(|v| v * 32768.0).collect();
    let mut y = vec![0.0f32; n];
    for c in 0..n / FRAME { st.process_frame(&mut y[c * FRAME..(c + 1) * FRAME], &scaled[c * FRAME..(c + 1) * FRAME]); }
    let l = lag_of(&y);
    println!("  nnnoiseless                   delay {l:4} samples = {:5.2} ms", l as f64 * 1000.0 / FS as f64);
}

fn aec_test() {
    println!("\n=== AEC: sonora (WebRTC AEC3 port), 10 s, 48 kHz mono ===");
    let n = 10 * FS;
    let far = real_speech(1.0, 10);
    let near_full = real_speech(7.0, 10);
    // Echo path: 20 ms bulk delay, direct + 3 decaying reflections, then mild loudspeaker nonlinearity.
    let taps: [(usize, f32); 4] = [(960, 0.6), (1100, 0.25), (1500, 0.12), (2300, 0.06)];
    let mut echo = vec![0.0f32; n];
    for i in 0..n { let mut s = 0.0; for (d, g) in taps { if i >= d { s += g * far[i - d]; } } echo[i] = (2.0 * s).tanh() / 2.0; }
    let mut near = vec![0.0f32; n];
    for i in 7 * FS..n { near[i] = 0.5 * near_full[i]; } // double talk from 7 s
    let mic: Vec<f32> = (0..n).map(|i| echo[i] + near[i]).collect();
    let mut apm = sonora_apm(true, None, false);
    let (y, secs) = run_apm(&mut apm, &far, &mic);
    let (a, b) = (4 * FS, 7 * FS); // converged, near-end silent
    let erle = db(power(&echo[a..b]) / power(&y[a..b]));
    let early = db(power(&echo[FS..3 * FS]) / power(&y[FS..3 * FS]));
    let (s0, s1) = (7 * FS, n);
    let (mut best, mut blag) = (f64::MIN, 0isize);
    for lag in -1200isize..=1200 { let (mut cy, mut cc, mut yy) = (0.0f64, 0.0f64, 0.0f64);
        for i in (s0..s1).step_by(3) { let j = (i as isize + lag) as usize; if j < n { cy += near[i] as f64 * y[j] as f64; cc += (near[i] as f64).powi(2); yy += (y[j] as f64).powi(2); } }
        let rho = cy / (cc.sqrt() * yy.sqrt()).max(1e-12); if rho > best { best = rho; blag = lag; } }
    let (mut yy, mut nn) = (0.0f64, 0.0f64);
    for i in s0..s1 { yy += (y[i] as f64).powi(2); nn += (near[i] as f64).powi(2); }
    let (snr, lag) = (best, blag);
    println!("  echo reduction (ERLE) first 1-3 s (converging): {early:5.1} dB");
    println!("  echo reduction (ERLE) 4-7 s (converged):        {erle:5.1} dB");
    println!("  double-talk (7-10 s): near-end vs output correlation {snr:.3} at lag {lag}; output/near-end power {:.1} dB   (echo still playing)", db(yy / nn));
    println!("  speed: {:.2} s for 10 s of audio  => real-time factor {:.3} (lower is better; <1 required)", secs, secs / 10.0);
}

fn ns_test() {
    println!("\n=== NS on real speech: paired test (clean vs clean+added noise through the SAME processor) ===");
    println!("    The recording has its own background noise, so 'clean' is not a valid reference; instead we measure");
    println!("    how much of the *added* noise survives: SNR(processed noisy vs processed clean), and how much the");
    println!("    processor alters speech that is already clean.");
    let n = 10 * FS;
    let clean = with_pauses(real_speech(2.0, 10));
    let act = clean.chunks(FRAME).map(power).filter(|p| *p > 1e-6).collect::<Vec<_>>();
    let sp = act.iter().sum::<f64>() / act.len().max(1) as f64;
    let target = sp / 10.0; // added noise 10 dB below active-speech power
    let mut rng = Rng(99);
    let mk = |kind: &str, rng: &mut Rng| -> Vec<f32> {
        let mut v: Vec<f32> = match kind {
            "stationary" => (0..n).map(|_| rng.noise()).collect(),
            _ => { let mut v = vec![0.0f32; n]; let mut env = 0.0f32;
                   for x in v.iter_mut() { if rng.unit() < 0.0004 { env = 1.0; } env *= 0.9992; *x = env * rng.noise(); } v }
        };
        let k = (target / power(&v).max(1e-12)).sqrt() as f32; v.iter_mut().for_each(|x| *x *= k); v
    };
    let pause = 2 * FS + FS / 10..2 * FS + FS * 4 / 10;
    type Proc = Box<dyn Fn(&[f32]) -> (Vec<f32>, f64)>;
    let sonora_proc = |lvl| -> Proc { Box::new(move |x: &[f32]| { let mut apm = sonora_apm(false, Some(lvl), false); let silent = vec![0.0f32; x.len()]; run_apm(&mut apm, &silent, x) }) };
    let nn_proc: Proc = Box::new(|x: &[f32]| {
        let mut st = nnnoiseless::DenoiseState::new();
        let scaled: Vec<f32> = x.iter().map(|v| v * 32768.0).collect();
        let mut y = vec![0.0f32; x.len()];
        let t0 = Instant::now();
        for c in 0..x.len() / FRAME { st.process_frame(&mut y[c * FRAME..(c + 1) * FRAME], &scaled[c * FRAME..(c + 1) * FRAME]); }
        let secs = t0.elapsed().as_secs_f64();
        y.iter_mut().for_each(|v| *v /= 32768.0);
        (y, secs)
    });
    use sonora::config::NoiseSuppressionLevel as L;
    let procs: Vec<(&str, Proc)> = vec![("sonora Low", sonora_proc(L::Low)), ("sonora Moderate", sonora_proc(L::Moderate)), ("sonora High", sonora_proc(L::High)), ("sonora VeryHigh", sonora_proc(L::VeryHigh)), ("nnnoiseless", nn_proc)];
    for kind in ["stationary", "non-stationary"] {
        let noise = mk(kind, &mut rng);
        let noisy: Vec<f32> = clean.iter().zip(&noise).map(|(c, w)| c + w).collect();
        println!("  [{kind} noise, added at 10 dB below speech]  pause floor before: {:6.1} dB", db(power(&noisy[pause.clone()])));
        for (name, f) in &procs {
            let (a, _) = f(&clean);
            let (b, secs) = f(&noisy);
            // surviving added noise: processed-noisy vs processed-clean, no delay between them (same processor)
            let (resid, lag) = snr_vs_clean(&a, &b, FS, n);
            // alteration of already-clean speech
            let active = |v: &[f32]| v.chunks(FRAME).map(power).filter(|p| *p > 1e-6).sum::<f64>();
            let kept = db(active(&a) / active(&clean));
            println!("     {name:16} added-noise SNR after: {resid:5.1} dB (was 10.0)  pause floor {:6.1} dB  clean-speech level change {kept:5.1} dB  RTF {:.4}  (lag {lag})", db(power(&b[pause.clone()])), secs / 10.0);
        }
    }
}

fn resample_test() {
    use audioadapter_buffers::direct::InterleavedSlice;
    use rubato::*;
    println!("\n=== Resampling: rubato 5.1 (async sinc vs poly), 1 kHz tone, 10 s ===");
    for (from, to) in [(44_100usize, 48_000usize), (16_000, 48_000), (48_000, 16_000), (48_000, 44_100)] {
        for (name, sinc) in [("sinc", true), ("poly(septic)", false)] {
            let chunk = from / 100; // 10 ms
            let ratio = to as f64 / from as f64;
            let mut rs: Box<dyn Resampler<f32>> = if sinc {
                let p = SincInterpolationParameters::new(128, WindowFunction::Blackman2).oversampling_factor(256).interpolation(SincInterpolationType::Quadratic);
                Box::new(Async::<f32>::new_sinc(ratio, 1.1, &p, chunk, 1, FixedAsync::Input).unwrap())
            } else {
                Box::new(Async::<f32>::new_poly(ratio, 1.1, PolynomialDegree::Septic, chunk, 1, FixedAsync::Input).unwrap())
            };
            let n_in = from * 10;
            let input: Vec<f32> = (0..n_in).map(|i| 0.5 * (2.0 * std::f32::consts::PI * 1000.0 * i as f32 / from as f32).sin()).collect();
            let cap = rs.output_frames_max();
            let mut out_all: Vec<f32> = Vec::new();
            let mut outbuf = vec![0.0f32; cap];
            let t0 = Instant::now();
            let mut pos = 0;
            while pos + rs.input_frames_next() <= n_in {
                let need = rs.input_frames_next();
                let inp = InterleavedSlice::new(&input[pos..pos + need], 1, need).unwrap();
                let mut o = InterleavedSlice::new_mut(&mut outbuf, 1, cap).unwrap();
                let (ni, no) = rs.process_into_buffer(&inp, &mut o, None).unwrap();
                out_all.extend_from_slice(&outbuf[..no]); pos += ni;
            }
            let secs = t0.elapsed().as_secs_f64();
            // Fit amplitude/phase of a 1 kHz sine over the middle, report SNR of the residual.
            let (lo, hi) = (to / 2, out_all.len() - to / 2);
            let w = 2.0 * std::f64::consts::PI * 1000.0 / to as f64;
            let (mut sc, mut ss, mut cc, mut s2, mut ysc, mut yss) = (0.0, 0.0, 0.0, 0.0, 0.0, 0.0);
            for i in lo..hi { let (s, c) = ((w * i as f64).sin(), (w * i as f64).cos()); let y = out_all[i] as f64; ysc += y * c; yss += y * s; sc += s * s; cc += c * c; s2 += y * y; ss += 0.0; }
            let (a, b) = (yss / sc, ysc / cc);
            let sig = (a * a * sc + b * b * cc) / (hi - lo) as f64;
            let tot = s2 / (hi - lo) as f64;
            let snr = db(sig / (tot - sig).max(1e-30));
            println!("  {from:>5}->{to:>5} {name:13} residual SNR {snr:6.1} dB   RTF {:.4}", secs / 10.0);
            let _ = ss;
        }
    }
    // clock-drift adjustment: +/- 100 ppm accepted, output count tracks the ratio
    let p = SincInterpolationParameters::new(128, WindowFunction::Blackman2).oversampling_factor(256).interpolation(SincInterpolationType::Quadratic);
    let mut rs = Async::<f32>::new_sinc(1.0, 1.1, &p, 480, 1, FixedAsync::Input).unwrap();
    let ok = rs.set_resample_ratio_relative(1.0001, false).is_ok() && rs.set_resample_ratio_relative(0.9999, false).is_ok();
    println!("  clock-drift ratio adjust (+/-100 ppm) accepted: {ok}");
}

fn opus_test() {
    use opus::{Application, Channels};
    println!("\n=== Opus: opus-rs (pure Rust) vs libopus (opus 0.4 crate), 48 kHz mono VoIP 24 kbps, 10 s ===");
    let n = 10 * FS;
    let pcm = real_speech(1.5, 10);
    let frame = 960; // 20 ms
    let bitrate = 24_000;
    // libopus encode -> libopus decode (reference)
    let mut lenc = opus::Encoder::new(48_000, Channels::Mono, Application::Voip).unwrap();
    lenc.set_bitrate(opus::Bitrate::Bits(bitrate)).unwrap();
    let mut ldec = opus::Decoder::new(48_000, Channels::Mono).unwrap();
    // opus-rs
    let mut renc = opus_rs::OpusEncoder::new(48_000, 1, opus_rs::Application::Voip).unwrap();
    renc.bitrate_bps = bitrate as i32;
    let mut rdec = opus_rs::OpusDecoder::new(48_000, 1).unwrap();

    let (mut l_l, mut r_r, mut r_l, mut l_r) = (vec![], vec![], vec![], vec![]);
    let (mut t_lenc, mut t_renc, mut t_ldec, mut t_rdec) = (0.0, 0.0, 0.0, 0.0);
    let (mut bytes_l, mut bytes_r) = (0usize, 0usize);
    let mut pk = vec![0u8; 1500];
    let mut outf = vec![0.0f32; frame];
    for c in 0..n / frame {
        let f = &pcm[c * frame..(c + 1) * frame];
        // libopus encoder
        let t = Instant::now(); let nl = lenc.encode_float(f, &mut pk).unwrap(); t_lenc += t.elapsed().as_secs_f64();
        let lp = pk[..nl].to_vec(); bytes_l += nl;
        // opus-rs encoder
        let t = Instant::now(); let nr = renc.encode(f, frame, &mut pk).unwrap(); t_renc += t.elapsed().as_secs_f64();
        let rp = pk[..nr].to_vec(); bytes_r += nr;
        // decoders: each decodes both streams (interop matrix)
        let t = Instant::now(); let k = ldec.decode_float(&lp, &mut outf, false).unwrap(); t_ldec += t.elapsed().as_secs_f64(); l_l.extend_from_slice(&outf[..k]);
        let mut ldec2_buf = vec![0.0f32; frame];
        let _ = &mut ldec2_buf;
        let t = Instant::now(); let k = rdec.decode(&rp, frame, &mut outf).unwrap(); t_rdec += t.elapsed().as_secs_f64(); r_r.extend_from_slice(&outf[..k]);
        let _ = (&mut r_l, &mut l_r);
    }
    // cross-decode: opus-rs packets through libopus and libopus packets through opus-rs
    let mut ldec_x = opus::Decoder::new(48_000, Channels::Mono).unwrap();
    let mut rdec_x = opus_rs::OpusDecoder::new(48_000, 1).unwrap();
    let mut renc2 = opus_rs::OpusEncoder::new(48_000, 1, opus_rs::Application::Voip).unwrap(); renc2.bitrate_bps = bitrate as i32;
    let mut lenc2 = opus::Encoder::new(48_000, Channels::Mono, Application::Voip).unwrap(); lenc2.set_bitrate(opus::Bitrate::Bits(bitrate)).unwrap();
    let (mut rl_ok, mut lr_ok) = (0, 0);
    for c in 0..n / frame {
        let f = &pcm[c * frame..(c + 1) * frame];
        let nr = renc2.encode(f, frame, &mut pk).unwrap();
        if let Ok(k) = ldec_x.decode_float(&pk[..nr], &mut outf, false) { r_l.extend_from_slice(&outf[..k]); rl_ok += 1; }
        let nl = lenc2.encode_float(f, &mut pk).unwrap();
        if let Ok(k) = rdec_x.decode(&pk[..nl], frame, &mut outf) { l_r.extend_from_slice(&outf[..k]); lr_ok += 1; }
    }
    let tot = (n / frame) as i32;
    let q = |dec: &Vec<f32>| if dec.len() > FS { snr_vs_clean(&pcm, dec, FS, n.min(dec.len() - 1300)).0 } else { f64::NAN };
    println!("  libopus  enc -> libopus  dec : SNR {:5.1} dB  bytes {bytes_l}", q(&l_l));
    println!("  opus-rs  enc -> opus-rs  dec : SNR {:5.1} dB  bytes {bytes_r}", q(&r_r));
    println!("  opus-rs  enc -> libopus  dec : decoded {rl_ok}/{tot} frames, SNR {:5.1} dB   <-- wire compatibility", q(&r_l));
    println!("  libopus  enc -> opus-rs  dec : decoded {lr_ok}/{tot} frames, SNR {:5.1} dB   <-- wire compatibility", q(&l_r));
    println!("  speed (RTF): libopus enc {:.4} dec {:.4} | opus-rs enc {:.4} dec {:.4}", t_lenc / 10.0, t_ldec / 10.0, t_renc / 10.0, t_rdec / 10.0);
}


fn opus_conformance() {
    use opus::{Application, Channels};
    println!("\n=== Opus conformance & call features: opus-rs vs libopus ===");
    let n = 10 * FS;
    let pcm = real_speech(1.5, 10);
    let mut pk = vec![0u8; 1500];
    let mut o_l = vec![0.0f32; 2880];
    let mut o_r = vec![0.0f32; 2880];
    let diff = |a: &[f32], b: &[f32]| -> (f64, f32) {
        let (mut e, mut s, mut mx) = (0.0f64, 0.0f64, 0.0f32);
        for (x, y) in a.iter().zip(b) { e += (*x as f64 - *y as f64).powi(2); s += (*x as f64).powi(2); mx = mx.max((x - y).abs()); }
        (db(s / e.max(1e-30)), mx)
    };
    // 1. Decoder conformance on libopus-encoded packets, several modes and frame sizes.
    for (label, app, kbps, ms) in [("VoIP 24k 20ms", Application::Voip, 24_000, 20usize), ("VoIP 16k 10ms", Application::Voip, 16_000, 10), ("VoIP 32k 40ms", Application::Voip, 32_000, 40), ("VoIP 32k 60ms", Application::Voip, 32_000, 60), ("Audio 64k 20ms", Application::Audio, 64_000, 20), ("LowDelay 48k 10ms", Application::LowDelay, 48_000, 10)] {
        let frame = FS * ms / 1000;
        let mut enc = opus::Encoder::new(48_000, Channels::Mono, app).unwrap(); enc.set_bitrate(opus::Bitrate::Bits(kbps)).unwrap();
        let mut dl = opus::Decoder::new(48_000, Channels::Mono).unwrap();
        let mut dr = opus_rs::OpusDecoder::new(48_000, 1).unwrap();
        let (mut worst_snr, mut worst_max, mut frames, mut errs) = (f64::MAX, 0.0f32, 0, 0);
        for c in 0..n / frame {
            let nb = enc.encode_float(&pcm[c * frame..(c + 1) * frame], &mut pk).unwrap();
            let kl = dl.decode_float(&pk[..nb], &mut o_l, false).unwrap();
            match dr.decode(&pk[..nb], frame, &mut o_r) {
                Ok(kr) if kr == kl => { if c > 5 { let (snr, mx) = diff(&o_l[..kl], &o_r[..kr]); worst_snr = worst_snr.min(snr); worst_max = worst_max.max(mx); } frames += 1; }
                _ => errs += 1,
            }
        }
        println!("  decoder, libopus-made packets, {label:18}: {frames} frames ok, {errs} errors; worst-frame agreement with libopus {worst_snr:6.1} dB, max sample diff {worst_max:.5}");
    }
    // 2. Packet-loss concealment: drop every 8th packet, decode both ways, compare outputs.
    {
        let frame = 960;
        let mut enc = opus::Encoder::new(48_000, Channels::Mono, Application::Voip).unwrap(); enc.set_bitrate(opus::Bitrate::Bits(24_000)).unwrap();
        let mut dl = opus::Decoder::new(48_000, Channels::Mono).unwrap();
        let mut dr = opus_rs::OpusDecoder::new(48_000, 1).unwrap();
        let (mut lost, mut ok, mut worst) = (0, 0, f64::MAX);
        for c in 0..n / frame {
            let nb = enc.encode_float(&pcm[c * frame..(c + 1) * frame], &mut pk).unwrap();
            let lose = c > 10 && c % 8 == 0;
            let pkt: &[u8] = if lose { &[] } else { &pk[..nb] };
            let kl = dl.decode_float(pkt, &mut o_l[..frame], false).unwrap();
            let r = dr.decode(pkt, frame, &mut o_r);
            if lose { lost += 1; if let Ok(kr) = r { if kr == kl { ok += 1; worst = worst.min(diff(&o_l[..kl], &o_r[..kr]).0); } } }
        }
        println!("  PLC: {ok}/{lost} concealed frames produced by opus-rs, worst agreement with libopus's concealment {worst:.1} dB");
    }
    // 3. In-band FEC: encode with FEC on, lose packet k, recover it from packet k+1 (decode_fec / fec=true).
    for (enc_name, rs_enc) in [("libopus", false), ("opus-rs", true)] {
        let frame = 960;
        let mut lenc = opus::Encoder::new(48_000, Channels::Mono, Application::Voip).unwrap(); lenc.set_bitrate(opus::Bitrate::Bits(24_000)).unwrap(); lenc.set_inband_fec(true).unwrap(); lenc.set_packet_loss_perc(20).unwrap();
        let mut renc = opus_rs::OpusEncoder::new(48_000, 1, opus_rs::Application::Voip).unwrap(); renc.bitrate_bps = 24_000; renc.use_inband_fec = true; renc.packet_loss_perc = 20;
        let mut packets: Vec<Vec<u8>> = Vec::new();
        for c in 0..n / frame {
            let f = &pcm[c * frame..(c + 1) * frame];
            let nb = if rs_enc { renc.encode(f, frame, &mut pk).unwrap() } else { lenc.encode_float(f, &mut pk).unwrap() };
            packets.push(pk[..nb].to_vec());
        }
        let mut dl = opus::Decoder::new(48_000, Channels::Mono).unwrap();
        let mut dr = opus_rs::OpusDecoder::new(48_000, 1).unwrap();
        let (mut tried, mut rec_l, mut rec_r, mut agree) = (0, 0, 0, f64::MAX);
        for k in 11..packets.len() - 1 {
            // sync decoders on packet k-1, then "lose" packet k and recover from k+1's FEC data.
            let _ = dl.decode_float(&packets[k - 1], &mut o_l[..frame], false);
            let _ = dr.decode(&packets[k - 1], frame, &mut o_r);
            if k % 40 != 0 { continue; }
            tried += 1;
            let a = dl.decode_float(&packets[k + 1], &mut o_l[..frame], true);
            let b = dr.decode_fec(&packets[k + 1], frame, &mut o_r);
            if let Ok(kl) = a { rec_l += 1; if let Ok(kr) = b { rec_r += 1; if kl == kr { agree = agree.min(diff(&o_l[..kl], &o_r[..kr]).0); } } }
            // resync both decoders on the true next packet for the following iteration
            let _ = dl.decode_float(&packets[k], &mut o_l[..frame], false);
            let _ = dr.decode(&packets[k], frame, &mut o_r);
        }
        println!("  FEC, packets made by {enc_name:8}: recovery attempted {tried}x -> libopus decoder ok {rec_l}, opus-rs decoder ok {rec_r}, worst agreement {agree:.1} dB");
    }
    // 4. DTX: silence should shrink to <=2-byte packets and still decode in both.
    {
        let frame = 960;
        let mut renc = opus_rs::OpusEncoder::new(48_000, 1, opus_rs::Application::Voip).unwrap(); renc.bitrate_bps = 24_000; renc.set_dtx(true);
        let mut lenc = opus::Encoder::new(48_000, Channels::Mono, Application::Voip).unwrap(); lenc.set_bitrate(opus::Bitrate::Bits(24_000)).unwrap(); lenc.set_dtx(true).unwrap();
        let silence = vec![0.0f32; frame];
        let (mut max_r, mut max_l) = (0, 0);
        for c in 0..60 {
            let f = if c < 10 { &pcm[c * frame..(c + 1) * frame] } else { &silence[..] };
            let nr = renc.encode(f, frame, &mut pk).unwrap(); let nl = lenc.encode_float(f, &mut pk).unwrap();
            if c > 40 { max_r = max_r.max(nr); max_l = max_l.max(nl); }
        }
        println!("  DTX: after 30 s... steady silence packet size: libopus {max_l} B, opus-rs {max_r} B (<=2 B means the encoder is really skipping)");
    }
}


fn opus_fuzz() {
    use opus::{Application, Channels};
    println!("\n=== opus-rs decoder robustness: hostile packets (panics would be a remote crash) ===");
    let pcm = real_speech(1.5, 10);
    let frame = 960;
    let mut enc = opus::Encoder::new(48_000, Channels::Mono, Application::Voip).unwrap(); enc.set_bitrate(opus::Bitrate::Bits(24_000)).unwrap();
    let mut valid: Vec<Vec<u8>> = Vec::new(); let mut pk = vec![0u8; 1500];
    for c in 0..300 { let nb = enc.encode_float(&pcm[c * frame..(c + 1) * frame], &mut pk).unwrap(); valid.push(pk[..nb].to_vec()); }
    let mut rng = Rng(0xC0FFEE);
    let (mut ok, mut err, mut panics) = (0u32, 0u32, 0u32);
    let mut out = vec![0.0f32; 5760];
    std::panic::set_hook(Box::new(|_| {})); // silence the default panic print
    let t0 = Instant::now();
    let mut dec = opus_rs::OpusDecoder::new(48_000, 1).unwrap();
    for i in 0..300_000u32 {
        let pkt: Vec<u8> = if i % 2 == 0 {
            let len = 1 + (rng.next() % 400) as usize;
            (0..len).map(|_| rng.next() as u8).collect()
        } else {
            let mut p = valid[(rng.next() as usize) % valid.len()].clone();
            for _ in 0..=(rng.next() % 4) { let j = (rng.next() as usize) % p.len(); p[j] = rng.next() as u8; }
            if rng.next() % 4 == 0 { p.truncate(1 + (rng.next() as usize) % p.len()); }
            p
        };
        let frame_size = [120usize, 240, 480, 960, 1920, 2880][(rng.next() % 6) as usize];
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| dec.decode(&pkt, frame_size, &mut out)));
        match r { Ok(Ok(_)) => ok += 1, Ok(Err(_)) => err += 1, Err(_) => { panics += 1; dec = opus_rs::OpusDecoder::new(48_000, 1).unwrap(); } }
    }
    println!("  300,000 hostile packets in {:.1} s: decoded {ok}, rejected {err}, PANICS {panics}", t0.elapsed().as_secs_f64());
}


fn aec3_crate_test() {
    use aec3::nodes::audio::AudioFormat;
    use aec3::pipelines::linear;
    println!("\n=== AEC: aec3 crate (graph pipeline), same data as the sonora AEC test ===");
    let n = 10 * FS;
    let far = real_speech(1.0, 10);
    let near_full = real_speech(7.0, 10);
    let taps: [(usize, f32); 4] = [(960, 0.6), (1100, 0.25), (1500, 0.12), (2300, 0.06)];
    let mut echo = vec![0.0f32; n];
    for i in 0..n { let mut s = 0.0; for (d, g) in taps { if i >= d { s += g * far[i - d]; } } echo[i] = (2.0 * s).tanh() / 2.0; }
    let mut near = vec![0.0f32; n];
    for i in 7 * FS..n { near[i] = 0.5 * near_full[i]; }
    let mic: Vec<f32> = (0..n).map(|i| echo[i] + near[i]).collect();
    let fmt = AudioFormat::ten_ms(48_000, 1);
    let mut p = linear::builder(fmt, fmt).enable_noise_suppression(false).enable_gain_controller2(false).build().expect("build");
    let mut y = vec![0.0f32; n];
    let t0 = Instant::now();
    let mut produced = 0usize;
    for c in 0..n / FRAME {
        let r = c * FRAME..(c + 1) * FRAME;
        p.handle_render_frame(&far[r.clone()]).unwrap();
        let mut o = vec![0.0f32; FRAME];
        if p.process_capture_frame(&mic[r.clone()], &mut o).unwrap() { produced += 1; y[r].copy_from_slice(&o); }
    }
    let secs = t0.elapsed().as_secs_f64();
    let erle = |a: usize, b: usize| db(power(&echo[a..b]) / power(&y[a..b]));
    println!("  frames produced {produced}/{}  ERLE 1-3 s {:5.1} dB  4-7 s {:5.1} dB   RTF {:.4}", n / FRAME, erle(FS, 3 * FS), erle(4 * FS, 7 * FS), secs / 10.0);
}

fn main() {
    let which = std::env::args().nth(1).unwrap_or_else(|| "all".into());
    if which == "debug" { debug_ns(); }
    if which == "all" || which == "delay" { delay_test(); }
    if which == "all" || which == "sanity" { sanity_and_agc(); }
    if which == "all" || which == "aec" { aec_test(); }
    if which == "all" || which == "ns" { ns_test(); }
    if which == "all" || which == "resample" { resample_test(); }
    if which == "all" || which == "opus" { opus_test(); }
    if which == "all" || which == "aec3" { aec3_crate_test(); }
    if which == "all" || which == "opusfuzz" { opus_fuzz(); }
    if which == "all" || which == "opusx" { opus_conformance(); }
}
