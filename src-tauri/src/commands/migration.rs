use serde::Serialize;

use crate::migration;

#[derive(Debug, Clone, Serialize)]
pub struct MigrationInfo {
    pub found_keys: Vec<migration::DetectedMinerKey>,
    pub wallet: Option<String>,
    pub suggested_integrations: Vec<String>,
    pub key_auto_generated_unregistered: bool,
    pub linked_legacy_keys: Vec<String>,
}

#[cfg(feature = "desktop")]
#[tauri::command]
pub async fn check_migration() -> Result<Option<MigrationInfo>, String> {
    let installation = migration::detect_fryhub();

    match installation {
        Some(inst) => {
            let plan = migration::plan_migration(&inst, None);
            Ok(Some(MigrationInfo {
                found_keys: inst.found_keys,
                wallet: inst.wallet,
                suggested_integrations: plan.integrations,
                key_auto_generated_unregistered: plan.key_auto_generated_unregistered,
                linked_legacy_keys: plan.linked_legacy_keys,
            }))
        }
        None => Ok(None),
    }
}

#[cfg(feature = "desktop")]
#[tauri::command]
pub async fn run_migration(
    wallet: String,
    state: tauri::State<'_, crate::AppState>,
) -> Result<migration::MigrationResult, String> {
    let installation = migration::detect_fryhub().ok_or("No FryHub installation detected")?;

    let plan = migration::plan_migration(&installation, Some(wallet.clone()));

    // Update config with new FEM key, wallet, and R39/R40 migration metadata
    state
        .config
        .update(|cfg| {
            cfg.miner_key = Some(plan.fem_key.clone());
            cfg.wallet_address = Some(wallet);
            cfg.key_auto_generated_unregistered = plan.key_auto_generated_unregistered;
            cfg.linked_legacy_keys = plan.linked_legacy_keys.clone();
            for integration_id in &plan.integrations {
                cfg.integrations_enabled
                    .insert(integration_id.clone(), true);
            }
        })
        .map_err(|e| e.to_string())?;

    if plan.key_auto_generated_unregistered {
        let mut st = state.reporting_status.write().unwrap();
        st.key_auto_generated_unregistered = true;
        st.unregistered_key = true;
        st.unregistered_key_reason = Some(
            "Migration could not find a registered legacy miner key and generated a temporary unregistered FEM key. Copy your migrated FEM- key from dashboard.frynetworks.com into Settings -> Device Identity.".to_string(),
        );
        crate::events::emit("reporting-status", st.clone());
    }

    // Enable mapped integrations in registry
    {
        let mut registry = state.registry.lock().map_err(|e| e.to_string())?;
        for integration_id in &plan.integrations {
            registry.set_enabled(integration_id, true);
        }
    }

    let result = migration::execute_migration(&plan);

    tracing::info!(
        fem_key = result.fem_key,
        integrations = ?result.enabled_integrations,
        "Migration completed"
    );

    // Non-fatal: notify hardwareapi to deactivate old miner keys.
    // Fire-and-forget — local migration already succeeded.
    {
        let api = state.api_client.clone();
        let fem_key = result.fem_key.clone();
        let old_keys = result.migrated_keys.clone();
        tauri::async_runtime::spawn(async move {
            match crate::api::migration::notify_migration(&api, &fem_key, &old_keys).await {
                Ok(()) => tracing::info!(fem_key = %fem_key, "Old keys deactivated on backend"),
                Err(e) => {
                    tracing::warn!(fem_key = %fem_key, error = %e, "Old key deactivation failed (non-fatal)")
                }
            }
        });
    }

    Ok(result)
}
