use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use on_air_core::{
    audio_benchmark::{recommendation, run},
    state::CoreState,
};
use tower::ServiceExt;

#[test]
fn recommendation_leaves_three_times_observed_stalls_plus_one_quantum() {
    assert_eq!(recommendation(0.0, 23.0), (500, true));
    assert_eq!(recommendation(100.0, 23.0), (500, true));
    assert_eq!(recommendation(200.0, 23.0), (1000, true));
    assert_eq!(recommendation(400.0, 23.0), (2000, true));
    assert_eq!(recommendation(700.0, 23.0), (2000, false));
}

#[test]
fn capture_buffer_is_applied_in_frames_and_respects_backend_limits() {
    use cpal::{BufferSize, SupportedBufferSize};
    use on_air_core::pipeline::capture::capture_buffer_size;
    let supported = SupportedBufferSize::Range {
        min: 128,
        max: 8192,
    };
    assert_eq!(
        capture_buffer_size(48_000, 100, &supported),
        BufferSize::Fixed(4800)
    );
    assert_eq!(
        capture_buffer_size(48_000, 400, &supported),
        BufferSize::Fixed(8192)
    );
    assert_eq!(
        capture_buffer_size(48_000, 0, &supported),
        BufferSize::Fixed(8192)
    );
    assert_eq!(
        capture_buffer_size(48_000, 100, &SupportedBufferSize::Unknown),
        BufferSize::Fixed(4800)
    );
}

#[test]
fn the_real_pipeline_check_returns_measurements_without_hardware() {
    let report = run(44_100, 48_000, [2.0, 0.0, 0.0, 0.0, -2.0], 8).unwrap();
    assert_eq!(report.input_hz, 44_100);
    assert_eq!(report.output_hz, 48_000);
    assert!(report.duration_ms > 0);
    assert!(report.pipeline_p95_ms.is_finite());
    assert!(report.scheduler_p95_ms >= 0.0);
    assert!([500, 1000, 2000].contains(&report.recommended_buffer_ms));
}

fn buffer_request(ms: u32) -> Request<Body> {
    Request::put("/api/audio/buffer")
        .header("content-type", "application/json")
        .body(Body::from(format!("{{\"buffer_ms\":{ms}}}")))
        .unwrap()
}

#[tokio::test]
async fn changing_buffer_keeps_the_input_selected_and_rejects_invalid_values() {
    let state = CoreState::new_mock().await;
    state.input().activate("Mock Monitor").await.unwrap();
    let app = on_air_core::build_router(state.clone());
    for ms in [50, 200, 400, 500, 1000, 2000, 750, 10_000, 0] {
        let response = app.clone().oneshot(buffer_request(ms)).await.unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        assert_eq!(on_air_core::status_for(&state).capture_buffer_ms, Some(ms));
        assert_eq!(state.input().active_name().as_deref(), Some("Mock Monitor"));
    }
    let response = app.oneshot(buffer_request(10_001)).await.unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(on_air_core::status_for(&state).capture_buffer_ms, Some(0));
}

#[tokio::test]
async fn a_benchmark_never_changes_the_live_buffer_or_publishes_synthetic_audio() {
    let state = CoreState::new_mock().await;
    let mut live_audio = state.audio_tx.subscribe();
    let app = on_air_core::build_router(state.clone());
    app.clone().oneshot(buffer_request(100)).await.unwrap();
    let response = app
        .oneshot(
            Request::post("/api/audio/benchmark")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(on_air_core::status_for(&state).capture_buffer_ms, Some(100));
    assert!(matches!(
        live_audio.try_recv(),
        Err(tokio::sync::broadcast::error::TryRecvError::Empty)
    ));
}

#[tokio::test]
async fn capture_buffer_survives_core_restart() {
    let folder = std::env::temp_dir().join(format!("on-air-buffer-test-{}", std::process::id()));
    let path = folder.join("settings.json");
    let state = CoreState::new_persistent(&path);
    let response = on_air_core::build_router(state.clone())
        .oneshot(buffer_request(200))
        .await
        .unwrap();
    // Production routers require connection metadata for loopback trust.
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let request = buffer_request(200);
    let mut request = request;
    request.extensions_mut().insert(axum::extract::ConnectInfo(
        "127.0.0.1:1234".parse::<std::net::SocketAddr>().unwrap(),
    ));
    let response = on_air_core::build_router(state.clone())
        .oneshot(request)
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    state.shutdown().await;
    let restored = CoreState::new_persistent(&path);
    assert_eq!(
        on_air_core::status_for(&restored).capture_buffer_ms,
        Some(200)
    );
    std::fs::remove_dir_all(folder).unwrap();
}

#[tokio::test]
async fn live_observation_distinguishes_a_stalled_source_from_dsp_capacity() {
    let state = CoreState::new_mock().await;
    state.input().activate("Mock Monitor").await.unwrap();
    let stalled = on_air_core::audio_benchmark::observe_path(
        state.clone(),
        std::time::Duration::from_millis(50),
    )
    .await;
    assert_eq!(stalled.pcm_frames, 0);
    assert!(stalled.issues.iter().any(|issue| issue.contains("no PCM")));
    let tx = state.audio_tx.clone();
    let publisher = tokio::spawn(async move {
        for _ in 0..8 {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            let _ = tx.send(bytes::Bytes::from(vec![0; 480 * 4]));
        }
    });
    let live =
        on_air_core::audio_benchmark::observe_path(state, std::time::Duration::from_millis(100))
            .await;
    publisher.await.unwrap();
    assert_eq!(live.pcm_frames, 3840);
    assert_eq!(live.pcm_chunks, 8);
    assert!(live.issues.is_empty(), "{:?}", live.issues);
    assert!(live.max_gap_ms < 70.0);
}
