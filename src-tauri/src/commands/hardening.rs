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
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};

#[cfg(feature = "desktop")]
use crate::elevation_gate::ElevationTrigger;
use crate::integrations::{HealthStatus, IntegrationRegistry};
use crate::supervisor::health::HealthEvent;

/// R9: Monotonic epoch bumped whenever Windows Firewall hardening clears
/// (either via Retry or external manual PowerShell). The 30s health loop
/// snapshots this epoch before calling `health_check()` and refuses to let a
/// stale pre-hardening `Awaiting administrator action` result overwrite
/// `last_health` after hardening succeeded.
static HARDENING_EPOCH: AtomicU64 = AtomicU64::new(0);

#[derive(Clone)]
struct UnparkContext {
    registry: Arc<Mutex<IntegrationRegistry>>,
    last_health: Arc<RwLock<HashMap<String, HealthStatus>>>,
    last_integration_error: Arc<RwLock<HashMap<String, Option<String>>>>,
}

static UNPARK_CONTEXT: OnceLock<UnparkContext> = OnceLock::new();

/// R9: Register shared app state once at startup so external/manual PowerShell
/// firewall admission detected by `get_hardening_status` or the 30s health loop
/// can immediately clear `last_health["fryvpn"]` and start `fryvpn` without
/// changing `get_hardening_status`'s zero-argument Gate 1 signature.
pub fn register_unpark_context(
    registry: Arc<Mutex<IntegrationRegistry>>,
    last_health: Arc<RwLock<HashMap<String, HealthStatus>>>,
    last_integration_error: Arc<RwLock<HashMap<String, Option<String>>>>,
) {
    let _ = UNPARK_CONTEXT.set(UnparkContext {
        registry,
        last_health,
        last_integration_error,
    });
}

pub(crate) fn current_hardening_epoch() -> u64 {
    HARDENING_EPOCH.load(Ordering::SeqCst)
}

pub(crate) fn advance_hardening_epoch() -> u64 {
    HARDENING_EPOCH.fetch_add(1, Ordering::SeqCst) + 1
}

/// R9: Auto-clear hardening state whenever Windows Firewall rules for frynode
/// are confirmed `Admitted` (whether via Retry OR external manual PowerShell).
/// Clears `PARKED_RULE_REASON`, `elevation_gate`, and `last_health["fryvpn"]`
/// (only when `fryvpn` is enabled) BEFORE advancing `HARDENING_EPOCH`, then
/// triggers immediate `fryvpn` start when the app's `UnparkContext` is
/// registered. Returns `true` iff an immediate unpark start task was spawned
/// for an enabled `fryvpn`.
pub(crate) fn on_firewall_rule_admitted() -> bool {
    crate::elevation_gate::clear_blocked("hardening");
    crate::integrations::fryvpn::clear_rule_park_if_admitted();

    if let Some(ctx) = UNPARK_CONTEXT.get().cloned() {
        let fryvpn_enabled = ctx
            .registry
            .lock()
            .ok()
            .is_some_and(|reg| reg.is_enabled("fryvpn"));
        if let Ok(mut errs) = ctx.last_integration_error.write() {
            errs.remove("fryvpn");
        }
        if fryvpn_enabled {
            let already_healthy = ctx
                .last_health
                .read()
                .ok()
                .and_then(|m| m.get("fryvpn").cloned())
                .is_some_and(|h| matches!(h, HealthStatus::Healthy));
            if !already_healthy {
                if let Ok(mut map) = ctx.last_health.write() {
                    map.insert("fryvpn".to_string(), HealthStatus::Starting);
                }
            }
        }
        let epoch = advance_hardening_epoch();
        if fryvpn_enabled {
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn(async move {
                    let _ = post_hardening_unpark_and_start(
                        ctx.registry,
                        ctx.last_health,
                        ctx.last_integration_error,
                    )
                    .await;
                });
                return true;
            }
        }
        crate::events::emit(
            "hardening-cleared",
            serde_json::json!({ "purpose": "hardening", "epoch": epoch }),
        );
        crate::events::emit(
            "integrations-updated",
            serde_json::json!({ "reason": "hardening-cleared", "integration_id": "fryvpn" }),
        );
        return false;
    }

    let epoch = advance_hardening_epoch();
    crate::events::emit(
        "hardening-cleared",
        serde_json::json!({ "purpose": "hardening", "epoch": epoch }),
    );
    crate::events::emit(
        "integrations-updated",
        serde_json::json!({ "reason": "hardening-cleared", "integration_id": "fryvpn" }),
    );
    false
}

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
    crate::elevation_gate::clear_blocked("hardening");
    crate::integrations::fryvpn::clear_rule_park_if_admitted();

    let fryvpn = {
        let reg = registry.lock().ok()?;
        if reg.is_enabled("fryvpn") {
            reg.get("fryvpn")
        } else {
            None
        }
    };

    let Some(integration) = fryvpn else {
        let epoch = advance_hardening_epoch();
        crate::events::emit(
            "hardening-cleared",
            serde_json::json!({ "purpose": "hardening", "epoch": epoch }),
        );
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
        let epoch = advance_hardening_epoch();
        crate::events::emit(
            "hardening-cleared",
            serde_json::json!({ "purpose": "hardening", "epoch": epoch }),
        );
        crate::events::emit(
            "integrations-updated",
            serde_json::json!({ "reason": "hardening-cleared", "integration_id": "fryvpn" }),
        );
        return None;
    }

    // R9 (H2 / Critic H1): write `HealthStatus::Starting` into `last_health`
    // BEFORE advancing `HARDENING_EPOCH` so any concurrent `check_fn` seeing
    // the new epoch reads `Starting` rather than the pre-hardening park string.
    if let Ok(mut map) = last_health.write() {
        map.insert("fryvpn".to_string(), HealthStatus::Starting);
    }
    let epoch = advance_hardening_epoch();
    crate::events::emit(
        "hardening-cleared",
        serde_json::json!({ "purpose": "hardening", "epoch": epoch }),
    );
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
/// R9: testable core of `get_hardening_status` with injected rule-admitted probe.
/// When a `"hardening"` block is held in `elevation_gate` but the Windows
/// Firewall rules are already admitted (e.g. user ran manual PowerShell),
/// auto-clears `elevation_gate` + `PARKED_RULE_REASON`, advances
/// `HARDENING_EPOCH`, emits `"hardening-cleared"`, and returns `Ok(None)`.
#[cfg_attr(not(test), allow(dead_code))]
pub async fn get_hardening_status_with_probe(
    rules_admitted: bool,
) -> Result<Option<String>, String> {
    let blocked = crate::elevation_gate::blocked_reasons()
        .get("hardening")
        .cloned();
    if blocked.is_some() && rules_admitted {
        on_firewall_rule_admitted();
        return Ok(None);
    }
    Ok(blocked)
}

/// R9 (H3): read-only command returning the Administrator PowerShell fallback
/// command for the currently installed frynode binary, so boot-mounted
/// hardening banners (which only pull `Option<String>` via `get_hardening_status`)
/// can still display the manual fallback command on timeout or UAC failure.
#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn get_manual_hardening_command() -> Result<String, String> {
    let exe_path = std::env::current_exe().map_err(|e| e.to_string())?;
    let install_dir = exe_path
        .parent()
        .ok_or_else(|| "could not determine the install directory".to_string())?;
    let exe_names = ["fry-edge-miner.exe", "frynode.exe"];
    Ok(crate::security_setup::manual_hardening_command(
        install_dir,
        &exe_names,
    ))
}

#[cfg_attr(feature = "desktop", tauri::command)]
pub async fn get_hardening_status() -> Result<Option<String>, String> {
    let blocked = crate::elevation_gate::blocked_reasons()
        .get("hardening")
        .cloned();
    if blocked.is_none() {
        return Ok(None);
    }
    #[cfg(target_os = "windows")]
    {
        let admitted = tokio::task::spawn_blocking(
            crate::integrations::fryvpn::is_current_frynode_rule_admitted,
        )
        .await
        .unwrap_or(false);
        if admitted {
            on_firewall_rule_admitted();
            return Ok(None);
        }
    }
    Ok(blocked)
}

/// The ONLY hardening call site that may pass `UserClick`. Boot
/// (main.rs) and the pre-update re-assert (updater_auto.rs) are unchanged —
/// both still pass `Automatic`.
#[cfg(feature = "desktop")]
#[tauri::command]
pub async fn retry_hardening(state: tauri::State<'_, crate::AppState>) -> Result<(), String> {
    let config = state.config.clone();
    let registry = state.registry.clone();
    let last_health = state.last_health.clone();
    let last_integration_error = state.last_integration_error.clone();
    let registry_for_block = registry.clone();
    let last_health_for_block = last_health.clone();
    let last_error_for_block = last_integration_error.clone();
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
                crate::elevation_gate::clear_blocked("hardening");
                crate::integrations::fryvpn::clear_rule_park_if_admitted();
                let fryvpn_enabled = registry_for_block
                    .lock()
                    .ok()
                    .is_some_and(|reg| reg.is_enabled("fryvpn"));
                if let Ok(mut errs) = last_error_for_block.write() {
                    errs.remove("fryvpn");
                }
                if fryvpn_enabled {
                    let already_healthy = last_health_for_block
                        .read()
                        .ok()
                        .and_then(|m| m.get("fryvpn").cloned())
                        .is_some_and(|h| matches!(h, HealthStatus::Healthy));
                    if !already_healthy {
                        if let Ok(mut map) = last_health_for_block.write() {
                            map.insert("fryvpn".to_string(), HealthStatus::Starting);
                        }
                    }
                }
                advance_hardening_epoch();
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
