use crate::api::auth::Authorized;
use crate::state::CoreState;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, State};
use axum::response::Response;
use serde::Deserialize;
use std::time::Duration;

/// Keep-alive interval for the `{"type":"Heartbeat"}` text frame; clients
/// treat a long silence as a dead socket. A text frame (not a protocol ping)
/// because browsers and React Native never surface pings to the app.
pub const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(10);

pub use crate::events::WsEvent;

/// Authorized rather than Paired: a client connected while the service is
/// paused must still hear `ServiceStateChanged` when it comes back on.
#[derive(Deserialize)]
pub struct EventOptions {
    #[serde(default = "meter_default")]
    meter: bool,
}
fn meter_default() -> bool {
    true
}

pub async fn ws_handler(
    Authorized: Authorized,
    ws: WebSocketUpgrade,
    State(state): State<CoreState>,
    Query(options): Query<EventOptions>,
) -> Response {
    ws.on_upgrade(move |socket| handle_socket(socket, state, options.meter))
}

async fn handle_socket(mut socket: WebSocket, state: CoreState, metering: bool) {
    let mut meter = metering.then(|| state.meter_tx.subscribe());
    let mut rx = state.ws_tx.subscribe();
    let mut heartbeat = tokio::time::interval_at(
        tokio::time::Instant::now() + HEARTBEAT_INTERVAL,
        HEARTBEAT_INTERVAL,
    );
    heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            event = rx.recv() => {
                let event = match event {
                    Ok(event) => event,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                };
                if send_event(&mut socket, &event).await.is_err() {
                    break;
                }
            }
            level = async {
                match meter.as_mut() {
                    Some(rx) => rx.recv().await,
                    None => std::future::pending().await,
                }
            } => {
                if let Ok(event) = level {
                    if send_event(&mut socket, &event).await.is_err() { break; }
                }
            }
            _ = heartbeat.tick() => {
                if send_event(&mut socket, &WsEvent::Heartbeat).await.is_err() {
                    break;
                }
            }
            msg = socket.recv() => {
                match msg {
                    None | Some(Err(_)) => break,
                    Some(Ok(Message::Close(_))) => break,
                    Some(Ok(Message::Text(text))) => {
                        if let Ok(command) = serde_json::from_str::<serde_json::Value>(&text) {
                            if command["type"] == "SetMeter" {
                                if let Some(enabled) = command["enabled"].as_bool() {
                                    meter = enabled.then(|| state.meter_tx.subscribe());
                                }
                            }
                        }
                    }
                    Some(Ok(_)) => {}
                }
            }
        }
    }
}

async fn send_event(socket: &mut WebSocket, event: &WsEvent) -> Result<(), ()> {
    let Ok(text) = serde_json::to_string(event) else {
        return Ok(());
    };
    socket
        .send(Message::Text(text.into()))
        .await
        .map_err(|_| ())
}
