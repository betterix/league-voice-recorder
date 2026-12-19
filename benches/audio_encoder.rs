use criterion::{criterion_group, criterion_main, BatchSize, Criterion, Throughput};
use std::hint::black_box;
use league_voice_recorder::audio::AudioFinalizer;
use std::f32::consts::TAU;
use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

const SAMPLE_RATE: u32 = 48_000;
const CHANNELS: u16 = 2;
const DURATION_SECS: usize = 2;
const BYTES_PER_FRAME: usize = (CHANNELS as usize) * 2;
const TOTAL_BYTES: usize = SAMPLE_RATE as usize * DURATION_SECS * BYTES_PER_FRAME;

fn make_pcm_sine(freq_hz: f32, amp: f32) -> Vec<u8> {
    let total_frames = SAMPLE_RATE as usize * DURATION_SECS;
    let mut out = Vec::with_capacity(total_frames * BYTES_PER_FRAME);
    for i in 0..total_frames {
        let t = i as f32 / SAMPLE_RATE as f32;
        let sample = ((t * freq_hz * TAU).sin() * amp * i16::MAX as f32) as i16;
        let bytes = sample.to_le_bytes();
        // Stereo L + R
        out.extend_from_slice(&bytes);
        out.extend_from_slice(&bytes);
    }
    out
}

fn temp_path(tag: &str, ext: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    std::env::temp_dir().join(format!("lvr_bench_{}_{}.{}", tag, nanos, ext))
}

fn bench_finalize_from_files(c: &mut Criterion) {
    let disc_pcm = make_pcm_sine(440.0, 0.35);
    let mic_pcm = make_pcm_sine(220.0, 0.25);

    let mut group = c.benchmark_group("audio_encoder");
    group.throughput(Throughput::Bytes(TOTAL_BYTES as u64));
    group.sample_size(20);

    group.bench_function("finalize_from_files_2s_48k_stereo", |b| {
        b.iter_batched(
            || {
                let disc_path = temp_path("disc", "pcm");
                let mic_path = temp_path("mic", "pcm");
                let out_path = temp_path("out", "mp3");
                fs::write(&disc_path, &disc_pcm).expect("write disc pcm");
                fs::write(&mic_path, &mic_pcm).expect("write mic pcm");
                (disc_path, mic_path, out_path)
            },
            |(disc_path, mic_path, out_path)| {
                let res = AudioFinalizer::finalize_from_files(
                    black_box(&disc_path),
                    black_box(&mic_path),
                    SAMPLE_RATE,
                    CHANNELS,
                    0.0,
                    black_box(&out_path),
                );
                assert!(res.is_ok(), "finalize_from_files failed: {:?}", res);
                let _ = fs::remove_file(&out_path);
            },
            BatchSize::PerIteration,
        );
    });

    group.finish();
}

criterion_group!(benches, bench_finalize_from_files);
criterion_main!(benches);
