//! FAIL-11 (row 6): `run_hardening_elevated` had exactly one caller shape —
//! the boot pass (main.rs) and the pre-update re-assert (updater_auto.rs) —
//! and both pass `ElevationTrigger::Automatic`, which the gate refuses before
//! any UAC prompt appears. There was no path back into hardening for a user
//! who actually wants it: a declined/failed attempt publishes
//! `elevation-required` (main.rs, updater_auto.rs), but nothing in the
//! frontend listened for it, and no command could re-run hardening with a
//! trigger the gate would honour.
//!
//! `retry_hardening` is that path: a `#[tauri::command]`, reachable only from
//! an explicit user gesture (a Settings action, or the "Needs administrator
//! approval — Retry" card's Retry button), that calls
//! `run_hardening_elevated` with `ElevationTrigger::UserClick`. It is the
//! ONLY hardening call site that does.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, RwLock};

use crate::elevation_gate::ElevationTrigger;
use crate::integrations::{HealthStatus, IntegrationRegistry};
use crate::supervisor::health::HealthEvent;

/// Discord Bug #8: after elevated hardening succeeds, immediately unpark
/// `fryvpn`, clear any stale "Awaiting administrator action" health state,
/// emit UI refresh events (`hardening-cleared` + `integrations-updated`), and
/// trigger an immediate `fryvpn` start + health re-check so the card transitions
/// off "Setup required" right away instead of staying stuck until the next 30s
/// supervisor cycle.
pub(crate) async fn post_hardening_unpark_and_start(
    registry: Arc<Mutex<IntegrationRegistry>>,
    last_health: Arc<RwLock<HashMap<String, HealthStatus>>>,
    last_integration_error: Arc<RwLock<HashMap<String, Option<String>>>>,
) -> Option<tokio::task::JoinHandle<()>> {
    crate::integrations::fryvpn::clear_rule_park_if_admitted();
    crate::events::emit(
        "hardening-cleared",
        serde_json::json!({ "purpose": "hardening" }),
    );

    let fryvpn = {
        let reg = registry.lock().ok()?;
        if reg.is_enabled("fryvpn") {
            reg.get("fryvpn")
        } else {
            None
        }
    };

    let Some(integration) = fryvpn else {
        crate::events::emit(
            "integrations-updated",
            serde_json::json!({ "reason": "hardening-cleared" }),
        );
        return None;
    };

    let already_healthy = last_health
        .read()
        .ok()
        .and_then(|m| m.get("fryvpn").cloned())
        .is_some_and(|h| matches!(h, HealthStatus::Healthy));

    if let Ok(mut errs) = last_integration_error.write() {
        errs.remove("fryvpn");
    }

    if already_healthy {
        crate::events::emit(
            "integrations-updated",
            serde_json::json!({ "reason": "hardening-cleared", "integration_id": "fryvpn" }),
        );
        return None;
    }

    if let Ok(mut map) = last_health.write() {
        map.insert("fryvpn".to_string(), HealthStatus::Starting);
    }
    crate::events::emit(
        "health-event",
        HealthEvent {
            integration_id: "fryvpn".to_string(),
            status: HealthStatus::Starting,
            restart_count: 0,
        },
    );
    crate::events::emit(
        "integrations-updated",
        serde_json::json!({ "reason": "hardening-cleared", "integration_id": "fryvpn" }),
    );

    Some(tokio::spawn(async move {
        match integration.start().await {
            Ok(()) => {
                let status = integration.health_check().await;
                if let Ok(mut map) = last_health.write() {
                    map.insert("fryvpn".to_string(), status.clone());
                }
                crate::events::emit(
                    "health-event",
                    HealthEvent {
                        integration_id: "fryvpn".to_string(),
                        status,
                        restart_count: 0,
                    },
                );
            }
            Err(e) => {
                let status = HealthStatus::Unhealthy(format!("Start failed: {e}"));
                tracing::warn!(error = %e, "Immediate fryDVPN start after hardening failed");
                if let Ok(mut map) = last_health.write() {
                    map.insert("fryvpn".to_string(), status.clone());
                }
                crate::events::emit(
                    "health-event",
                    HealthEvent {
                        integration_id: "fryvpn".to_string(),
                        status,
                        restart_count: 0,
                    },
                );
            }
        }
        crate::events::emit(
            "integrations-updated",
            serde_json::json!({ "reason": "hardening-cleared", "integration_id": "fryvpn" }),
        );
    }))
}

/// BUG LOOP 2 (BLOCKING): the boot pass's Automatic refusal publishes into
/// `elevation_gate::blocked_reasons()` (via `run_elevated`'s own
/// `publish_block`) within microseconds of app setup — long before the
/// webview has loaded, React has mounted, or the frontend's live
/// `elevation-required` listener has registered. `events::emit` is
/// fire-and-forget with no replay, so that boot-time publish was simply
/// dropped and the Retry banner never appeared on a normal boot/update.
///
/// This is the pull half: called once on mount, it returns whatever the
/// gate is CURRENTLY holding for "hardening", so a block that happened
/// before any listener existed is not lost. No `AppState` needed —
/// `blocked_reasons()` is a free function.
#[tauri::command]
pub async fn get_hardening_status() -> Result<Option<String>, String> {
    Ok(crate::elevation_gate::blocked_reasons()
        .get("hardening")
        .cloned())
}

/// The ONLY hardening call site that may pass `UserClick`. Boot
/// (main.rs) and the pre-update re-assert (updater_auto.rs) are unchanged —
/// both still pass `Automatic`.
#[tauri::command]
pub async fn retry_hardening(state: tauri::State<'_, crate::AppState>) -> Result<(), String> {
    let config = state.config.clone();
    let registry = state.registry.clone();
    let last_health = state.last_health.clone();
    let last_integration_error = state.last_integration_error.clone();
    let res = tokio::task::block_in_place(move || {
        if crate::elevation_gate::is_elevation_in_flight() {
            return Err(
                "Another administrator prompt is still open — finish or cancel it first"
                    .to_string(),
            );
        }
        // NB: re-arm the one allowed attempt on EVERY real gesture — the
        // same pattern `toggle_integration` uses (commands/integration.rs,
        // `clear_blocked`) for every other card. Without this, a declined or
        // timed-out UAC prompt spends the current version's one attempt
        // forever, and every later Retry click this run is a silent
        // `AlreadyAttempted` no-op — exactly the B3 "retry gesture was a
        // guaranteed no-op" shape `clear_blocked` exists to prevent.
        crate::elevation_gate::clear_blocked("hardening");

        let current = env!("CARGO_PKG_VERSION");
        let exe_path = std::env::current_exe().map_err(|e| e.to_string())?;
        let install_dir = exe_path
            .parent()
            .ok_or_else(|| "could not determine the install directory".to_string())?;
        let frynode_path = install_dir.join("resources").join("frynode.exe");
        let exe_names = ["fry-edge-miner.exe", "frynode.exe"];

        match crate::security_setup::run_hardening_elevated(
            install_dir,
            &exe_names,
            &frynode_path,
            current,
            ElevationTrigger::UserClick,
        ) {
            Ok(()) => {
                crate::integrations::fryvpn::clear_rule_park_if_admitted();
                let recipe = crate::security_setup::hardening_recipe_sha(&frynode_path);
                if let Err(e) = config.update(|c| {
                    c.hardening_applied_version = Some(current.to_string());
                    c.hardening_recipe_sha = Some(recipe.clone());
                }) {
                    tracing::warn!(error = %e, "Could not persist hardening_applied_version");
                }
                Ok(())
            }
            Err(e) => {
                let manual =
                    crate::security_setup::manual_hardening_command(install_dir, &exe_names);
                tracing::warn!(
                    error = %e,
                    manual_command = %manual,
                    "User-initiated hardening retry declined or failed"
                );
                crate::events::emit(
                    "elevation-required",
                    serde_json::json!({
                        "purpose": "hardening",
                        "reason": e.to_string(),
                        "manualCommand": manual,
                    }),
                );
                Err(e.to_string())
            }
        }
    });

    if res.is_ok() {
        let _ =
            post_hardening_unpark_and_start(registry, last_health, last_integration_error).await;
    }
    res
}

#[cfg(test)]
#[path = "hardening_user_click_tests.rs"]
mod hardening_user_click_tests;

#[cfg(test)]
#[path = "hardening_retry_unpark_discord8_tests.rs"]
mod hardening_retry_unpark_discord8_tests;
