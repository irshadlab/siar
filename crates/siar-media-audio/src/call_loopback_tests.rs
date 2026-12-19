//! End to end, headless: fake mic → capture thread → Opus encode pipeline → (lossy "network")
//! → Opus decode pipeline → render thread → fake speaker queue. Uses the real `siar-calls`
//! pipelines, so the glue contract (blocking sink/source over tokio channels) is exercised as
//! production code will use it.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use siar_calls::pipeline::{spawn_audio_decode_pipeline, spawn_audio_encode_pipeline};
use siar_media_core::{AudioDecoder, AudioEncoder};
use tokio_util::sync::CancellationToken;

use crate::call_audio::{CallAudioCapture, CallAudioRender, CHUNK_SAMPLES};
use crate::call_threads::run_call_audio;
use crate::capture::SharedPcmBuffer;
use crate::dsp::{FrontEndConfig, NoiseSuppression, ReferenceTap};
use crate::opus_codec::{AudioChannels, OpusDecoder, OpusEncoder};
use crate::playback::PlaybackQueue;

fn plain() -> FrontEndConfig {
    FrontEndConfig {
        high_pass: false,
        echo_cancellation: false,
        noise_suppression: NoiseSuppression::Off,
        auto_gain: false,
    }
}

/// `drop_every`: 0 = lossless, n = the network eats every n-th packet.
async fn run_call(drop_every: u64) -> (u64, u64, f64) {
    let shutdown = CancellationToken::new();
    let mut enc = OpusEncoder::new(48_000, AudioChannels::Mono, 24_000).unwrap();
    enc.tune_for_call(if drop_every > 0 { 15 } else { 0 }).unwrap();
    let dec = OpusDecoder::new(48_000, AudioChannels::Mono).unwrap();

    let encode = spawn_audio_encode_pipeline(Box::new(enc) as Box<dyn AudioEncoder>, 32, 32, shutdown.clone());
    let decode = spawn_audio_decode_pipeline(Box::new(dec) as Box<dyn AudioDecoder>, 32, 32, shutdown.clone());
    let (enc_in, mut enc_out) = (encode.input, encode.output);
    let (dec_in, mut dec_out) = (decode.input, decode.output);

    let tap = ReferenceTap::new();
    let queue = PlaybackQueue::new();
    let mic = SharedPcmBuffer::new();
    let (render, drift) = CallAudioRender::new(48_000, 1, tap.clone()).unwrap();
    let cap = CallAudioCapture::new(48_000, 1, plain(), tap, drift).unwrap();

    let sent = Arc::new(AtomicU64::new(0));
    let sent_w = Arc::clone(&sent);
    let sink = move |chunk: Vec<i16>| {
        if enc_in.blocking_send(chunk).is_ok() {
            sent_w.fetch_add(1, Ordering::Relaxed);
        }
    };
    // Decoded PCM arrives on a tokio channel; the render thread polls it without a runtime.
    let source = move |wait: Duration| match dec_out.try_recv() {
        Ok(pcm) => Some(pcm),
        Err(_) => {
            std::thread::sleep(wait);
            None
        }
    };
    let mut threads = run_call_audio(cap, mic.clone(), 480, sink, render, queue.clone(), 48_000, source);

    // "network": forward encoded packets, optionally dropping some, asking for FEC after a loss.
    let net = tokio::spawn(async move {
        let (mut n, mut lost_prev) = (0u64, false);
        let mut delivered = 0u64;
        while let Some(frame) = enc_out.recv().await {
            n += 1;
            if drop_every > 0 && n % drop_every == 0 {
                lost_prev = true;
                continue;
            }
            if lost_prev {
                // recover the lost frame from this packet's FEC, then decode the packet itself
                if dec_in.send((frame.data.clone(), true)).await.is_err() {
                    break;
                }
                delivered += 1;
                lost_prev = false;
            }
            if dec_in.send((frame.data, false)).await.is_err() {
                break;
            }
            delivered += 1;
        }
        delivered
    });

    // 1 s of 440 Hz "speech" at 10 ms device reads, paced roughly in real time.
    for step in 0..100usize {
        let pcm: Vec<i16> = (0..480)
            .map(|i| {
                let t = (step * 480 + i) as f32 / 48_000.0;
                ((t * 440.0 * std::f32::consts::TAU).sin() * 0.3 * 32767.0) as i16
            })
            .collect();
        mic.push(&pcm);
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline && queue.buffered_samples() < 30 * CHUNK_SAMPLES {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    threads.stop();
    shutdown.cancel();
    drop(sent);
    let delivered = net.abort_handle();
    delivered.abort();

    let out = queue.drain_all();
    let got = out.len();
    let rms = (out.iter().map(|s| f64::from(*s).powi(2)).sum::<f64>() / got.max(1) as f64).sqrt();
    (got as u64 / CHUNK_SAMPLES as u64, got as u64, rms)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn lossless_call_delivers_audible_audio() {
    let (frames, _got, rms) = run_call(0).await;
    assert!(frames >= 30, "only {frames} frames reached the speaker queue");
    assert!(rms > 1000.0, "audio is near-silent at the speaker (rms {rms})");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn call_survives_ten_percent_packet_loss_with_fec() {
    let (frames, _got, rms) = run_call(10).await;
    assert!(frames >= 28, "only {frames} frames reached the speaker queue under loss");
    assert!(rms > 1000.0, "audio is near-silent under loss (rms {rms})");
}
