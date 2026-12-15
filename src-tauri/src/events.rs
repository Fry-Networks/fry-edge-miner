//! Global event dispatcher so non-Tauri modules (docker_manager, health
//! loops, PoC reporter) can emit UI events in both desktop (Tauri) and
//! headless (`fem-daemon` WebSocket) modes without threading handles through
//! every call chain.

use std::sync::OnceLock;

use serde::Serialize;
#[cfg(feature = "desktop")]
use tauri::{AppHandle, Emitter};
use tokio::sync::broadcast;

#[derive(Debug, Clone, Serialize)]
pub struct BroadcastEvent {
    pub event: String,
    pub payload: serde_json::Value,
    pub timestamp: String,
}

#[cfg(feature = "desktop")]
static HANDLE: OnceLock<AppHandle> = OnceLock::new();

static BUS: OnceLock<broadcast::Sender<BroadcastEvent>> = OnceLock::new();

fn bus() -> &'static broadcast::Sender<BroadcastEvent> {
    BUS.get_or_init(|| {
        let (tx, _rx) = broadcast::channel(128);
        tx
    })
}

#[cfg(feature = "desktop")]
pub fn set_app_handle(handle: AppHandle) {
    let _ = HANDLE.set(handle);
}

/// Subscribe to live events for headless WebSocket / SSE streaming.
#[allow(dead_code)] // Public fem_core / fem-daemon API; desktop main.rs uses Tauri Emitter
pub fn subscribe() -> broadcast::Receiver<BroadcastEvent> {
    bus().subscribe()
}

pub fn emit<S: serde::Serialize + Clone>(event: &str, payload: S) {
    if let Ok(json) = serde_json::to_value(&payload) {
        let _ = bus().send(BroadcastEvent {
            event: event.to_string(),
            payload: json,
            timestamp: chrono::Utc::now().to_rfc3339(),
        });
    }
    #[cfg(feature = "desktop")]
    if let Some(handle) = HANDLE.get() {
        if let Err(e) = handle.emit(event, payload) {
            tracing::warn!(event = event, error = %e, "Failed to emit event");
        }
    }
}
