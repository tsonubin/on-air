//! A small, isolated run of the real DSP pipeline. No samples are sent to a
//! live output, and settings change only through the separate buffer action.
use crate::dsp::bridge::RateBridge;
use crate::dsp::PIPELINE_CHANNELS;
use crate::pipeline::{new_ring_buffer, spawn_processing_task};
use on_air_api::AudioBenchmark;
use parking_lot::Mutex;
use ringbuf::traits::Producer;
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::broadcast;

pub const BUFFER_OPTIONS_MS: &[u32] = on_air_api::CAPTURE_BUFFER_PRESETS_MS;
const CHUNK_FRAMES: usize = 1024;
const SAFETY_FACTOR: f64 = 3.0;

fn p95(values: &mut [f64]) -> f64 {
    values.sort_by(f64::total_cmp);
    values[(values.len() * 95).div_ceil(100).saturating_sub(1)]
}

/// Three times the observed worst round trip plus one capture quantum.
/// This is timing headroom, not a reservation of the host's CPU resources.
pub fn recommendation(worst_case_ms: f64, chunk_ms: f64) -> (u32, bool) {
    let budget = worst_case_ms * SAFETY_FACTOR + chunk_ms;
    let choice = BUFFER_OPTIONS_MS
        .iter()
        .copied()
        .skip(1)
        .find(|ms| f64::from(*ms) >= budget);
    (choice.unwrap_or(2000), choice.is_some())
}

pub fn run(
    input_hz: u32,
    output_hz: u32,
    gains: [f32; 5],
    iterations: usize,
) -> Result<AudioBenchmark, String> {
    if input_hz == 0 || output_hz == 0 || iterations < 8 {
        return Err("invalid audio benchmark configuration".into());
    }
    let (mut producer, consumer) = new_ring_buffer(CHUNK_FRAMES * 8);
    let (audio_tx, mut receiver) = broadcast::channel(8);
    let (meter_tx, _meter_rx) = broadcast::channel(8);
    let processing = spawn_processing_task(
        consumer,
        input_hz,
        input_hz,
        Arc::new(Mutex::new(gains)),
        audio_tx,
        meter_tx,
    );
    let result = (|| {
        let samples: Vec<_> = (0..CHUNK_FRAMES)
            .flat_map(|i| [(i as f32 * 0.05).sin() * 0.3; PIPELINE_CHANNELS])
            .collect();
        let mut bridge = RateBridge::new(input_hz, output_hz, 2);
        let quantum = Duration::from_secs_f64(CHUNK_FRAMES as f64 / f64::from(input_hz));
        let started = Instant::now();
        let mut deadline = started;
        let mut timings = Vec::with_capacity(iterations);
        for index in 0..iterations + 4 {
            if index >= 12 && started.elapsed() >= Duration::from_secs(3) {
                break;
            }
            if let Some(wait) = deadline.checked_duration_since(Instant::now()) {
                std::thread::sleep(wait);
            }
            let dispatched = Instant::now();
            let scheduler = dispatched.saturating_duration_since(deadline).as_secs_f64() * 1000.0;
            if producer.push_slice(&samples) != samples.len() {
                return Err(
                    "the benchmark pipeline could not keep up; reduce the sample rate and retry"
                        .into(),
                );
            }
            let pcm = loop {
                match receiver.try_recv() {
                    Ok(pcm) => break pcm,
                    Err(broadcast::error::TryRecvError::Empty)
                        if dispatched.elapsed() < Duration::from_secs(1) =>
                    {
                        std::thread::sleep(Duration::from_micros(500));
                    }
                    _ => {
                        return Err(
                            "the benchmark pipeline did not respond within one second".into()
                        )
                    }
                }
            };
            std::hint::black_box(bridge.process_l16(&pcm));
            let pipeline = dispatched.elapsed().as_secs_f64() * 1000.0;
            if index >= 4 {
                timings.push((pipeline, scheduler));
            }
            // Do not compound a temporary missed deadline into every later
            // sample. Each iteration probes a fresh scheduling interval.
            deadline = Instant::now() + quantum.saturating_sub(dispatched.elapsed());
        }
        let worst = timings.iter().map(|(p, s)| p + s).fold(0.0, f64::max);
        let (recommended, within_buffer_budget) =
            recommendation(worst, quantum.as_secs_f64() * 1000.0);
        let mut pipeline: Vec<_> = timings.iter().map(|(p, _)| *p).collect();
        let mut scheduler: Vec<_> = timings.iter().map(|(_, s)| *s).collect();
        Ok(AudioBenchmark {
            input_hz,
            output_hz,
            duration_ms: started.elapsed().as_millis() as u64,
            pipeline_p95_ms: p95(&mut pipeline),
            scheduler_p95_ms: p95(&mut scheduler),
            worst_case_ms: worst,
            recommended_buffer_ms: recommended,
            within_buffer_budget,
            live_paths: Vec::new(),
        })
    })();
    processing.stop();
    result
}

/// Observe active PCM independently of the synthetic capacity probe. This
/// never activates a receiver or changes capture settings.
pub async fn observe_path(
    state: crate::state::CoreState,
    duration: Duration,
) -> on_air_api::AudioPathCheck {
    use std::sync::atomic::Ordering;
    let input = state.input().active_name().unwrap_or_default();
    let identity = state.output().snapshot().identity;
    let initial_sent = state.stream_progress.load(Ordering::Acquire);
    let initial_dropped = state.stream_lagged_chunks.load(Ordering::Acquire);
    let mut receiver = state.audio_tx.subscribe();
    let started = tokio::time::Instant::now();
    let deadline = started + duration;
    let mut last_pcm = started;
    let mut report = on_air_api::AudioPathCheck {
        input,
        output: identity.as_ref().map(|o| o.device_name.clone()),
        transport: identity.map(|o| o.transport),
        duration_ms: 0,
        pcm_frames: 0,
        pcm_chunks: 0,
        max_gap_ms: 0.0,
        observer_lagged_chunks: 0,
        stream_lagged_chunks: 0,
        stream_chunks: 0,
        stream_clients: 0,
        issues: Vec::new(),
    };
    loop {
        match tokio::time::timeout_at(deadline, receiver.recv()).await {
            Ok(Ok(pcm)) => {
                let now = tokio::time::Instant::now();
                report.max_gap_ms = report
                    .max_gap_ms
                    .max((now - last_pcm).as_secs_f64() * 1000.0);
                last_pcm = now;
                report.pcm_chunks += 1;
                report.pcm_frames += (pcm.len() / 4) as u64;
            }
            Ok(Err(broadcast::error::RecvError::Lagged(chunks))) => {
                report.observer_lagged_chunks += chunks
            }
            _ => break,
        }
    }
    report.duration_ms = started.elapsed().as_millis() as u64;
    report.max_gap_ms = report
        .max_gap_ms
        .max(last_pcm.elapsed().as_secs_f64() * 1000.0);
    report.stream_chunks = state
        .stream_progress
        .load(Ordering::Acquire)
        .saturating_sub(initial_sent);
    report.stream_lagged_chunks = state
        .stream_lagged_chunks
        .load(Ordering::Acquire)
        .saturating_sub(initial_dropped);
    report.stream_clients = state.stream_clients.load(Ordering::Acquire);
    if report.pcm_chunks == 0 {
        report
            .issues
            .push("Active capture produced no PCM during this observation".into());
    }
    if report.observer_lagged_chunks > 0 {
        report
            .issues
            .push("The diagnostic observer fell behind; its timing sample is incomplete".into());
    }
    if report.stream_lagged_chunks > 0 {
        report
            .issues
            .push("A radio reader fell behind and lost PCM chunks".into());
    }
    let output = state.output().snapshot();
    if let Some(error) = output.error {
        report.issues.push(error);
    }
    if report
        .transport
        .as_deref()
        .is_some_and(|t| matches!(t, "airplay" | "sonos"))
        && report.stream_chunks == 0
    {
        report
            .issues
            .push("The network output did not consume audio during this observation".into());
    }
    report
}
