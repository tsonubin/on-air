//! On-demand audio measurements and explicitly applied capture buffering.
use crate::api::{
    auth::Paired,
    error::{ApiError, JsonBody},
};
use crate::audio_benchmark::run;
use crate::state::CoreState;
use axum::{extract::State, http::StatusCode, Json};
use on_air_api::{AudioBenchmark, SetCaptureBufferRequest};
use std::sync::atomic::Ordering;

pub async fn benchmark(
    Paired: Paired,
    State(state): State<CoreState>,
) -> Result<Json<AudioBenchmark>, ApiError> {
    let guard = state
        .audio_benchmark_lock
        .clone()
        .try_lock_owned()
        .map_err(|_| ApiError::conflict("an audio check is already running"))?;
    tokio::spawn(async move {
        let _guard = guard;
        let input = state.input_sample_rate_hz();
        let output = state.output_sample_rate_hz();
        let gains = *state.eq_gains_db.lock();
        // Start passive observations before the load probe, including the
        // independent patchbay paths the old benchmark never looked at.
        let mut paths = state.patchbay.audio_states().await;
        paths.push(state.clone());
        let window = std::time::Duration::from_millis(
            u64::from(on_air_api::effective_capture_buffer(
                state.capture_buffer_ms.load(Ordering::Acquire),
            ))
            .saturating_mul(3)
            .max(5000),
        );
        let mut observers = Vec::new();
        for path in paths {
            if path.input().active_name().is_some() {
                observers.push(tokio::spawn(crate::audio_benchmark::observe_path(
                    path, window,
                )));
            }
        }
        let mut report = tokio::task::spawn_blocking(move || run(input, output, gains, 96))
            .await
            .map_err(|_| ApiError::internal("audio capacity probe stopped unexpectedly"))?
            .map_err(ApiError::internal)?;
        for observer in observers {
            report.live_paths.push(
                observer.await.map_err(|_| {
                    ApiError::internal("live audio observation stopped unexpectedly")
                })?,
            );
        }

        Ok(Json(report))
    })
    .await
    .map_err(|_| ApiError::internal("audio check stopped unexpectedly"))?
}

pub async fn set_buffer(
    Paired: Paired,
    State(state): State<CoreState>,
    JsonBody(request): JsonBody<SetCaptureBufferRequest>,
) -> Result<StatusCode, ApiError> {
    if !on_air_api::valid_capture_buffer(request.buffer_ms) {
        return Err(ApiError::validation(
            "capture buffer must be default (0) or 1–10000 ms",
        ));
    }
    tokio::spawn(async move { apply_buffer(state, request.buffer_ms).await })
        .await
        .map_err(|_| ApiError::internal("capture buffer change stopped unexpectedly"))?
}

async fn apply_buffer(state: CoreState, buffer_ms: u32) -> Result<StatusCode, ApiError> {
    let _configuration = state.config_lock.lock().await;
    if !state.service_enabled.load(Ordering::Acquire) {
        return Err(ApiError::service_paused());
    }
    let previous = state.capture_buffer_ms.swap(buffer_ms, Ordering::AcqRel);
    if previous == buffer_ms {
        return Ok(StatusCode::NO_CONTENT);
    }
    let apply = async {
        state.input().restart().await.map_err(|e| e.to_string())?;
        state.patchbay.restart_captures().await?;
        if let Some(output) = state.output().active().filter(|o| o.transport == "airplay") {
            crate::session::activate(&state, &output.transport, &output.device_id)
                .await
                .map_err(|e| e.to_string())?;
        }
        Ok::<(), String>(())
    }
    .await;
    if let Err(error) = apply {
        state.capture_buffer_ms.store(previous, Ordering::Release);
        let restore = state
            .input()
            .restart()
            .await
            .err()
            .map(|e| format!("; restoring capture also failed: {e}"))
            .unwrap_or_default();
        let patchbay_restore = state
            .patchbay
            .restart_captures()
            .await
            .err()
            .map(|e| format!("; restoring network capture also failed: {e}"))
            .unwrap_or_default();
        if let Some(output) = state.output().active().filter(|o| o.transport == "airplay") {
            let _ = crate::session::activate(&state, &output.transport, &output.device_id).await;
        }
        return Err(ApiError::internal(format!(
            "could not apply capture buffer: {error}{restore}{patchbay_restore}"
        )));
    }
    state.remember_capture_buffer(buffer_ms);
    Ok(StatusCode::NO_CONTENT)
}
