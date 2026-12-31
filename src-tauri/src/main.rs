#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
use crate::supervisor::platform::BoundedOutput;

mod api;
mod commands;
mod config;
mod docker_watcher;
mod elevation_gate;
mod events;
mod instance;
mod integrations;
mod logging;
mod migration;
#[cfg(test)]
#[path = "nsis_hook_quoting_tests.rs"]
mod nsis_hook_quoting_tests;
mod poc;
#[cfg(test)]
#[path = "r7_r8_r9_fem_fixes_tests.rs"]
mod r7_r8_r9_fem_fixes_tests;
#[cfg(test)]
#[path = "reinstall_crash_u6_tests.rs"]
mod reinstall_crash_u6_tests;
mod security_setup;
mod storage_location;
mod supervisor;
mod system_info;
#[cfg(test)]
#[path = "update_failed_advice_tests.rs"]
mod update_failed_advice_tests;
mod updater_auto;
#[cfg(test)]
#[path = "vc_redist_bundle_tests.rs"]
mod vc_redist_bundle_tests;
#[cfg(test)]
#[path = "vc_redist_keep_copy_tests.rs"]
mod vc_redist_keep_copy_tests;
#[cfg(test)]
#[path = "vc_redist_passive_tests.rs"]
mod vc_redist_passive_tests;

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use api::client::ApiClient;
use config::store::ConfigStore;
use integrations::{HealthStatus, IntegrationRegistry};
use poc::cache::PocCache;
use supervisor::Supervisor;

/// Shared application state, managed by Tauri
pub struct AppState {
    pub config: Arc<ConfigStore>,
    pub registry: Arc<Mutex<IntegrationRegistry>>,
    pub supervisor: Arc<Mutex<Supervisor>>,
    pub api_client: Arc<ApiClient>,
    pub cached_base_reward: Arc<AtomicU64>,
    pub last_health: Arc<RwLock<HashMap<String, HealthStatus>>>,
    pub last_integration_error: Arc<RwLock<HashMap<String, Option<String>>>>,
    pub poc_cache: Arc<PocCache>,
    pub cached_reward_config: Arc<RwLock<Option<crate::api::types::RewardConfig>>>,
    pub cached_stake_tiers: Arc<RwLock<Option<HashMap<String, crate::api::types::StakeTier>>>>,
    pub cached_verified_status: Arc<RwLock<Option<crate::api::types::VerifiedStatus>>>,
    pub reporting_status: Arc<RwLock<crate::api::types::ReportingStatus>>,
    pub last_token_recovery: Arc<RwLock<Option<std::time::Instant>>>,
    /// B14: integrations whose enable is in flight — the toggle has been
    /// accepted but install/start has not finished or failed yet.
    ///
    /// Without it, a card that is mid-install is indistinguishable from one
    /// that was never enabled, which is what makes a failed enable look like a
    /// silent revert: the switch snaps back with no error anywhere.
    pub pending_enable: Arc<RwLock<std::collections::HashSet<String>>>,
}

/// BUG 12: apply one forwarded health-loop event to the shared `last_health`
/// map that `commands::integration::get_integrations` reads on every poll.
/// Factored out of the event-forwarding loop in `setup()` so the invariant —
/// every event the frontend's `health-event` listener receives must ALSO be
/// persisted, not merely broadcast once — is directly testable without
/// spinning up the whole app. Before this fix, the health loop's bounded
/// startup timeout synthesized a concrete `Unhealthy("Did not finish
/// starting…")` reason and sent it ONLY through the event channel; a poll
/// immediately after (the 30s fallback poll, or any page remount) read
/// straight from `last_health` and saw whatever the next raw `check_fn` tick
/// computed instead — typically a bare `Starting` again — so the card
/// showed the real reason for an instant and reverted to "Starting" forever
/// after.
fn record_forwarded_health_event(
    last_health: &RwLock<HashMap<String, HealthStatus>>,
    event: &supervisor::health::HealthEvent,
) {
    if let Ok(mut map) = last_health.write() {
        map.insert(event.integration_id.clone(), event.status.clone());
    }
}

/// R9: Guard `last_health` writes in the 30s health loop with a monotonic
/// hardening epoch. If a `fryvpn` `health_check()` started BEFORE hardening
/// cleared (`epoch_before != epoch_after`) and finishes afterward with a stale
/// `Awaiting administrator action` status, drop the stale write and return the
/// fresher status already stored in `last_health` so the cleared banner is
/// never resurrected.
pub(crate) fn record_polled_health_if_fresh(
    last_health: &RwLock<HashMap<String, HealthStatus>>,
    integration_id: &str,
    observed: &HealthStatus,
    epoch_before: u64,
    epoch_after: u64,
) -> HealthStatus {
    let stale_admin_park = integration_id == "fryvpn"
        && epoch_after != epoch_before
        && matches!(
            observed,
            HealthStatus::Unhealthy(reason)
                if reason.contains(integrations::code_integrity::AWAITING_ADMIN_MARKER)
        );
    if stale_admin_park {
        tracing::info!(
            epoch_before,
            epoch_after,
            "Ignoring stale pre-hardening fryDVPN health result so cleared banner is not resurrected"
        );
        return last_health
            .read()
            .ok()
            .and_then(|m| m.get(integration_id).cloned())
            .filter(|h| {
                !matches!(
                    h,
                    HealthStatus::Unhealthy(r)
                        if r.contains(integrations::code_integrity::AWAITING_ADMIN_MARKER)
                )
            })
            .unwrap_or(HealthStatus::Starting);
    }
    if let Ok(mut map) = last_health.write() {
        map.insert(integration_id.to_string(), observed.clone());
    }
    observed.clone()
}

#[cfg(test)]
mod bug12_health_persistence_tests {
    use super::*;
    use supervisor::health::HealthEvent;

    #[test]
    fn a_forwarded_event_is_persisted_into_the_polled_map() {
        let last_health: RwLock<HashMap<String, HealthStatus>> = RwLock::new(HashMap::new());
        let event = HealthEvent {
            integration_id: "titan".to_string(),
            status: HealthStatus::Unhealthy(
                "Did not finish starting within 180s — retrying".to_string(),
            ),
            restart_count: 1,
        };

        record_forwarded_health_event(&last_health, &event);

        let map = last_health.read().unwrap();
        assert_eq!(
            map.get("titan"),
            Some(&HealthStatus::Unhealthy(
                "Did not finish starting within 180s — retrying".to_string()
            ))
        );
    }

    /// The exact regression this fixes: a startup-timeout event followed
    /// immediately by a "next tick" bare `Starting` event must leave the
    /// LATEST status persisted (last-write-wins) — a poll right after the
    /// timeout event fires sees the timeout reason, matching what the
    /// live event listener already showed, not a value that reverted on
    /// its own without a real state change.
    #[test]
    fn a_later_event_for_the_same_integration_overwrites_the_earlier_one() {
        let last_health: RwLock<HashMap<String, HealthStatus>> = RwLock::new(HashMap::new());
        record_forwarded_health_event(
            &last_health,
            &HealthEvent {
                integration_id: "titan".to_string(),
                status: HealthStatus::Unhealthy(
                    "Did not finish starting within 180s — retrying".to_string(),
                ),
                restart_count: 1,
            },
        );
        record_forwarded_health_event(
            &last_health,
            &HealthEvent {
                integration_id: "titan".to_string(),
                status: HealthStatus::Healthy,
                restart_count: 1,
            },
        );
        assert_eq!(
            last_health.read().unwrap().get("titan"),
            Some(&HealthStatus::Healthy)
        );
    }

    #[test]
    fn events_for_different_integrations_do_not_clobber_each_other() {
        let last_health: RwLock<HashMap<String, HealthStatus>> = RwLock::new(HashMap::new());
        record_forwarded_health_event(
            &last_health,
            &HealthEvent {
                integration_id: "titan".to_string(),
                status: HealthStatus::Unhealthy("missing VC++ runtime".to_string()),
                restart_count: 0,
            },
        );
        record_forwarded_health_event(
            &last_health,
            &HealthEvent {
                integration_id: "mysterium".to_string(),
                status: HealthStatus::Healthy,
                restart_count: 0,
            },
        );
        let map = last_health.read().unwrap();
        assert_eq!(
            map.get("titan"),
            Some(&HealthStatus::Unhealthy("missing VC++ runtime".to_string()))
        );
        assert_eq!(map.get("mysterium"), Some(&HealthStatus::Healthy));
    }
}

/// D-03's REQUIRED MITIGATION. Total budget for stopping every enabled
/// integration on an ordinary quit, before the process exits and the kernel
/// kills whatever is left in the job object.
///
/// Bounded on purpose, and bounded in TOTAL rather than per integration: a
/// partner that will not stop must not be able to hold the whole app open, and
/// with a dozen integrations a per-partner bound would multiply.
const EXIT_GRACE_BUDGET: Duration = Duration::from_secs(10);

/// Stop every ENABLED integration through its own `stop()` before exit.
///
/// `Supervisor::shutdown` is not sufficient and never was: it iterates
/// `Supervisor.processes`, which only `start_integration` populates, and both
/// OlostepBrowser (aem.rs) and SpaceAcres (space_acres.rs) are spawned with a
/// bare `Command::spawn()` and adopted straight into the kill-on-close job. They
/// are therefore NEVER in that map, so before this existed every ordinary quit
/// closed the job handle and had the kernel TerminateProcess them — SpaceAcres
/// potentially mid-plot. That is a regression against master, where both simply
/// survived FEM's exit, and D-03 authorised putting them in the job ONLY with
/// this graceful-stop-first mitigation in the same diff.
///
/// Going through the trait rather than naming the two integrations keeps it
/// correct as partners are added: any integration that spawns outside the
/// supervisor is covered for free.
fn stop_partners_gracefully(state: &AppState) {
    let enabled: Vec<std::sync::Arc<dyn integrations::Integration>> = match state.registry.lock() {
        Ok(reg) => reg
            .list()
            .into_iter()
            .filter(|i| reg.is_enabled(i.id()))
            .collect(),
        Err(e) => {
            tracing::warn!(error = %e, "Registry lock poisoned at exit — falling back to the job object");
            return;
        }
    };
    if enabled.is_empty() {
        return;
    }

    // Driven on a worker thread and waited for with a bounded `recv_timeout`,
    // so a partner whose stop path hangs delays the quit by the budget and no
    // more. The job object is still the guarantee; this is the courtesy path.
    let (tx, rx) = std::sync::mpsc::channel();
    let count = enabled.len();
    std::thread::Builder::new()
        .name("exit-stop-partners".to_string())
        .spawn(move || {
            tauri::async_runtime::block_on(async move {
                let deadline = std::time::Instant::now() + EXIT_GRACE_BUDGET;
                for integration in enabled {
                    let remaining = deadline.saturating_duration_since(std::time::Instant::now());
                    if remaining.is_zero() {
                        tracing::warn!(
                            "Exit grace budget spent — remaining partners will be stopped by the job object"
                        );
                        break;
                    }
                    let id = integration.id().to_string();
                    // BL-1: NOT the bare `stop()`. For Pawns that means
                    // StopReason::UserDisable, which appends a §5.8 withdrawal —
                    // so every quit revoked a consent nobody withdrew and
                    // reintroduced B18 once per launch.
                    match tokio::time::timeout(remaining, integration.stop_for_exit()).await {
                        Ok(Ok(())) => tracing::info!(integration = %id, "Stopped gracefully at exit"),
                        Ok(Err(e)) => {
                            tracing::warn!(integration = %id, error = %e, "Graceful stop failed at exit")
                        }
                        Err(_) => tracing::warn!(
                            integration = %id,
                            "Graceful stop did not finish inside the exit budget"
                        ),
                    }
                }
            });
            let _ = tx.send(());
        })
        .map(|_| {
            if rx.recv_timeout(EXIT_GRACE_BUDGET + Duration::from_secs(2)).is_err() {
                tracing::warn!(
                    count,
                    "Graceful partner shutdown did not report back — exiting anyway"
                );
            }
        })
        .unwrap_or_else(|e| {
            tracing::warn!(error = %e, "Could not start the exit shutdown thread — falling back to the job object");
        });
}

fn main() {
    let cli_args: Vec<String> = std::env::args().skip(1).collect();
    let cli_overrides =
        match instance::parse_cli_and_env_overrides(&cli_args, |k| std::env::var(k).ok()) {
            Ok(overrides) => overrides,
            Err(e) => {
                eprintln!("fry-edge-miner: invalid instance configuration: {e}");
                std::process::exit(2);
            }
        };
    let is_multi_instance = cli_overrides.instance_id.is_some();

    let mut builder = tauri::Builder::default();
    // B2: FIRST, before every other plugin. In single-instance mode (no
    // `--instance` / `FEM_INSTANCE_ID`), the cross-process guard collapses
    // duplicate launches identically to prior releases. In multi-instance mode,
    // each distinct `--instance <id>` holds its own advisory `InstanceLock`
    // under `instances/<id>/run/` so multiple isolated instances can run side
    // by side while duplicate launches of the SAME instance ID are still blocked.
    if !is_multi_instance {
        builder = builder.plugin(tauri_plugin_single_instance::init(|app, _argv, _cwd| {
            use tauri::Manager;
            if let Some(w) = app.get_webview_window("main") {
                let _ = w.unminimize();
                let _ = w.show();
                let _ = w.set_focus();
            }
        }));
    }
    let _instance_lock_slot: Arc<Mutex<Option<instance::InstanceLock>>> =
        Arc::new(Mutex::new(None));
    let setup_lock_slot = _instance_lock_slot.clone();
    builder
        .plugin(tauri_plugin_store::Builder::default().build())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_autostart::init(
            tauri_plugin_autostart::MacosLauncher::LaunchAgent,
            None,
        ))
        .setup(move |app| {
            use tauri::Manager;

            // Register the global app handle early so any module can emit UI
            // events (docker-progress, health) from this point on.
            events::set_app_handle(app.handle().clone());

            // Config store (isolated under instances/<id>/ in multi-instance mode;
            // byte-identical historic paths + roaming mirror in single-instance mode).
            let base_app_data_dir = app
                .path()
                .app_data_dir()
                .expect("failed to resolve app data dir");
            let base_app_log_dir = app
                .path()
                .app_log_dir()
                .expect("failed to resolve app log dir");

            let (config_dir, roaming_path, log_dir, instance_data_override) =
                if let Some(ref inst_id) = cli_overrides.instance_id {
                    let base_root = instance::resolve_instance_base_root(
                        &base_app_data_dir,
                        inst_id,
                        cli_overrides.config_dir.as_deref(),
                        cli_overrides.data_dir.as_deref(),
                    );
                    let rt = instance::InstanceRuntime::initialize(
                        &base_root,
                        inst_id,
                        cli_overrides.config_dir.clone(),
                        cli_overrides.data_dir.clone(),
                        cli_overrides.network.clone(),
                        cli_overrides.hostname.as_deref(),
                    )
                    .expect("failed to initialize FEM multi-instance runtime");
                    let lock = instance::InstanceLock::acquire(&rt.paths.run_dir, &rt.id)
                        .expect("FEM instance is already running");
                    if let Ok(mut guard) = setup_lock_slot.lock() {
                        *guard = Some(lock);
                    }
                    let cfg_dir = rt.paths.config_dir.clone();
                    let logs = rt.paths.log_dir.clone();
                    let data = Some(rt.paths.data_dir.to_string_lossy().into_owned());
                    instance::set_active_instance(Some(rt));
                    (cfg_dir, None, logs, data)
                } else {
                    instance::set_active_instance(None);
                    let roaming =
                        dirs::config_dir().map(|d| d.join("FryEdgeMiner").join("fem_config.json"));
                    (base_app_data_dir, roaming, base_app_log_dir, None)
                };

            let config_store = ConfigStore::new(config_dir.clone(), roaming_path);
            let config_store = Arc::new(config_store);

            // API client (initial bearer token is the configured token; per-device token applied after registration)
            let cfg = config_store.get();

            // BUG 1/4: resolve the storage root ONCE, before anything reads it.
            // Ordering is load-bearing — every `registry.register` below, the
            // SpaceAcres SSD/disk warm probe, and the startup orphan sweep all
            // call `partners_base_dir()` and must see the final value.
            let effective_storage_dir = instance_data_override
                .as_deref()
                .or(cfg.storage_dir.as_deref());
            integrations::download::init_storage_root(effective_storage_dir);
            let (bind_ip, bind_iface) = instance::active_instance()
                .map(|rt| (rt.network.bind_ip, rt.network.bind_interface.as_deref()))
                .unwrap_or((None, None));
            let api_client = Arc::new(
                ApiClient::new_with_network(
                    cfg.api_base_url.clone(),
                    cfg.effective_api_token(),
                    bind_ip,
                    bind_iface,
                )
                .unwrap_or_else(|e| {
                    eprintln!("Warning: source-bound HTTP client init failed: {e}");
                    ApiClient::new(cfg.api_base_url.clone(), cfg.effective_api_token())
                }),
            );

            // Initialize logging with scrubbing (rotating 10×5MB files in release).
            //
            // This MUST come before the startup hooks spawned below. It used to
            // sit after them, so everything those tasks logged at startup was
            // emitted with no subscriber installed and silently dropped — the
            // version-change heartbeat's own INFO line never appeared in any
            // log while the WARN it emits seconds later did, which is why a
            // token-rotation bug in that hook survived several releases.
            logging::init_logging(&log_dir)
                .unwrap_or_else(|e| eprintln!("Warning: failed to initialize logging: {}", e));

            // Restore the user's debug-logging choice. The sink is always
            // installed; this is what decides whether it writes. Must happen
            // after init_logging, which is what creates the sink.
            logging::debug_sink::set_enabled(config_store.get().debug_logging_enabled);

            // B15: children INHERIT the process error mode, so this is what
            // turns a partner's loader failure ("titan-edge.exe - Bad Image …
            // goworkerd.dll … Error status 0xc0e90002") into an exit code FEM
            // can put on the card, instead of a system-modal dialog sitting on
            // the user's desktop with nothing to dismiss it. The per-thread
            // guard in `spawn_bounded` only ever covered FEM's own
            // CreateProcess call. After init_logging so the call is logged,
            // and before anything can start a partner.
            supervisor::process::suppress_process_hard_errors();
            tracing::info!("Loader hard-error dialogs suppressed for FEM and its children");

            // BUG 10/RC4: finish a half-done registration FIRST. The two hooks
            // below both match on (miner_key, install_id) and return early
            // without an install_id, so on a half-registered device they can
            // never make progress until this has run.
            {
                let rc_config = config_store.clone();
                let rc_api = api_client.clone();
                tauri::async_runtime::spawn(async move {
                    commands::device::attempt_registration_completion(&rc_config, &rc_api).await;
                });
            }

            // Device token auto-migration (fire-and-forget, fail-safe)
            {
                let mig_config = config_store.clone();
                let mig_client = api_client.clone();
                tauri::async_runtime::spawn(async move {
                    commands::device::attempt_device_token_migration(&mig_config, &mig_client).await;
                });
            }

            // BUG 11/12: if the installed app version changed since the last
            // report, tell the server right away instead of waiting for the
            // next periodic PoC tick (fire-and-forget, fail-safe — a failure
            // here just means the periodic tick catches it later).
            {
                let ver_config = config_store.clone();
                let ver_client = api_client.clone();
                tauri::async_runtime::spawn(async move {
                    commands::device::attempt_version_change_heartbeat(
                        &ver_config,
                        &ver_client,
                        env!("CARGO_PKG_VERSION"),
                    )
                    .await;
                });
            }

            // Process supervisor (created before registry — MysteriumIntegration needs Arc<Mutex<Supervisor>>)
            let supervisor = Arc::new(Mutex::new(Supervisor::new(log_dir.clone())));

            // R7: Production FEM runs off-chain no-ALGO mode by default so users
            // never need to send ALGO anywhere to mine (override only via
            // explicit FEM_LEGACY_ONCHAIN_DVPN_GATE=1).
            let offchain_no_algo = integrations::fryvpn::production_offchain_no_algo_default();
            integrations::fryvpn::set_offchain_no_algo_mode(offchain_no_algo);
            tracing::info!(
                offchain_no_algo,
                "Configured Fry dVPN off-chain no-ALGO mode"
            );

            // Integration registry
            let mut registry = IntegrationRegistry::new();
            registry.register(Arc::new(integrations::mysterium::MysteriumIntegration {
                api_client: api_client.clone(),
                config: config_store.clone(),
                supervisor: supervisor.clone(),
                log_dir: log_dir.clone(),
            }));
            registry.register(Arc::new(integrations::storj::StorjIntegration));
            registry.register(Arc::new(integrations::diiisco::DiiiscoIntegration {
                api_client: api_client.clone(),
                config: config_store.clone(),
            }));
            registry.register(Arc::new(integrations::space_acres::SpaceAcresIntegration::default()));
            registry.register(Arc::new(integrations::aem::AemIntegration::default()));
            registry.register(Arc::new(integrations::fryvpn::FryVpnIntegration {
                config: config_store.clone(),
                api_client: api_client.clone(),
                supervisor: supervisor.clone(),
                log_dir: log_dir.clone(),
            }));
            registry.register(Arc::new(integrations::sentinel::SentinelIntegration));
            registry.register(Arc::new(integrations::titan::TitanIntegration {
                supervisor: supervisor.clone(),
                log_dir: log_dir.clone(),
            }));
            // filecoin_checker retired — see integrations/mod.rs for why.
            registry.register(Arc::new(integrations::iagon::IagonIntegration {
                supervisor: supervisor.clone(),
            }));
            registry.register(Arc::new(integrations::pawns::PawnsIntegration {
                api_client: api_client.clone(),
                config: config_store.clone(),
            }));

            // Warm the SpaceAcres SSD probe before anything can call
            // check_requirements() on a hot path. The first probe spawns up to
            // two PowerShell processes, and check_requirements() runs inside
            // available_count() under the registry mutex — a cold probe there
            // would freeze the UI and stall the PoC reporter behind the lock.
            integrations::space_acres::warm_ssd_probe();

            // BUG 4c: sweep leftover untracked copies of purely
            // supervisor-managed binaries (Myst, Titan) before startup
            // recovery below starts a fresh one — see
            // `updater_auto::STARTUP_ORPHAN_IMAGES` for why SpaceAcres and
            // Olostep are excluded (adopt, don't kill).
            updater_auto::kill_startup_orphans();

            // BUG 1/2: if the PREVIOUS launch of this app was in the middle
            // of an update, confirm it actually landed. Must run before
            // anything else assumes a settled state.
            updater_auto::check_update_outcome_on_launch(&config_dir, env!("CARGO_PKG_VERSION"));

            // BUG 1/2 (part d): one-time elevated Defender exclusion +
            // frynode firewall hardening, once per version. Fire-and-forget —
            // a UAC prompt must never block app boot, and a decline/failure
            // just leaves the manual command logged for the operator.
            {
                let hardening_config = config_store.clone();
                let hardening_cfg = cfg.clone();
                tauri::async_runtime::spawn(async move {
                    tokio::task::block_in_place(|| {
                        let current = env!("CARGO_PKG_VERSION");
                        let Ok(exe_path) = std::env::current_exe() else { return };
                        let Some(install_dir) = exe_path.parent() else { return };
                        let frynode_path = install_dir.join("resources").join("frynode.exe");
                        // A2: verified on every launch. Prompt only when the
                        // recipe changed or a rule is missing or altered; a new
                        // version with the same recipe and intact rules just
                        // refreshes the stamp.
                        let (decision, recipe) = security_setup::check_hardening(
                            &frynode_path,
                            hardening_cfg.hardening_applied_version.as_deref(),
                            hardening_cfg.hardening_recipe_sha.as_deref(),
                            current,
                        );
                        match decision {
                            security_setup::HardeningDecision::Skip => return,
                            security_setup::HardeningDecision::RefreshStamp => {
                                if let Err(e) = hardening_config.update(|c| {
                                    c.hardening_applied_version = Some(current.to_string());
                                    c.hardening_recipe_sha = Some(recipe.clone());
                                }) {
                                    tracing::warn!(error = %e, "Could not refresh the hardening stamp");
                                }
                                return;
                            }
                            security_setup::HardeningDecision::Run => {}
                        }
                        let exe_names = ["fry-edge-miner.exe", "frynode.exe"];
                        // B3: boot is not a user action, so this is
                        // `Automatic` — the gate suppresses it and FEM raises
                        // no UAC prompt at startup. The path was already
                        // best-effort with a non-fatal decline branch, so
                        // nothing new can break here; FEM simply ships
                        // unhardened until the user asks for it.
                        match security_setup::run_hardening_elevated(
                            install_dir,
                            &exe_names,
                            &frynode_path,
                            current,
                            crate::elevation_gate::ElevationTrigger::Automatic,
                        ) {
                            Ok(()) => {
                                if let Err(e) = hardening_config.update(|c| {
                                    c.hardening_applied_version = Some(current.to_string());
                                    c.hardening_recipe_sha = Some(recipe.clone());
                                }) {
                                    tracing::warn!(error = %e, "Could not persist hardening_applied_version");
                                }
                            }
                            Err(e) => {
                                let manual = security_setup::manual_hardening_command(install_dir, &exe_names);
                                tracing::warn!(
                                    error = %e,
                                    manual_command = %manual,
                                    "Elevated hardening setup declined or failed — run the manual command as Administrator to apply it yourself"
                                );
                                // B3 defect 4: the log line was the ONLY record
                                // of this. Surface it so the user can see that
                                // hardening is waiting on them.
                                crate::events::emit(
                                    "elevation-required",
                                    serde_json::json!({
                                        "purpose": "hardening",
                                        "reason": e.to_string(),
                                        "manualCommand": manual,
                                    }),
                                );
                            }
                        }
                    });
                });
            }

            // Restore enabled states from config. See BUG 4a in
            // `IntegrationRegistry::restore_enabled_states`: a boot-time
            // `check_requirements()` failure no longer force-disables — it
            // only logs, so the health loop keeps retrying automatically.
            registry.restore_enabled_states(&cfg.integrations_enabled);

            // One-time Presearch cleanup (integration removed — project shut down):
            // best-effort remove any orphaned Docker containers/volume an older FEM
            // created, then drop the stale enabled key. The key's presence marks the
            // cleanup as pending; every step swallows errors (Docker may be absent,
            // containers may not exist) and never blocks boot.
            if cfg.integrations_enabled.contains_key("presearch") {
                let cleanup_config = config_store.clone();
                tauri::async_runtime::spawn(async move {
                    tokio::task::block_in_place(|| {
                        let cfg = cleanup_config.get();
                        let mut names = vec![
                            "presearch-node".to_string(),
                            "presearch-node-unknown".to_string(),
                        ];
                        if let Some(key) = cfg.miner_key.as_ref() {
                            let lower = key.to_lowercase();
                            let suffix = lower[lower.len().saturating_sub(8)..].to_string();
                            names.push(format!("presearch-{}", suffix));
                        }
                        for name in names {
                            let _ = crate::integrations::docker_manager::docker_command()
                                .args(["rm", "-f", &name])
                                .output_bounded(crate::supervisor::platform::PROBE_TIMEOUT);
                        }
                        let _ = crate::integrations::docker_manager::docker_command()
                            .args(["volume", "rm", "presearch-node-storage"])
                            .output_bounded(crate::supervisor::platform::PROBE_TIMEOUT);
                    });
                    if let Err(e) = cleanup_config.update(|c| {
                        c.integrations_enabled.remove("presearch");
                    }) {
                        tracing::warn!(error = %e, "Could not drop stale presearch config key");
                    } else {
                        tracing::info!("Presearch cleanup complete — stale config key dropped");
                    }
                });
            }

            let last_health = Arc::new(RwLock::new(HashMap::<String, HealthStatus>::new()));
            let last_integration_error =
                Arc::new(RwLock::new(HashMap::<String, Option<String>>::new()));

            // Startup re-install + auto-start moved to an async recovery task
            // below — it must never block app boot (a Docker-dependent
            // integration could otherwise trigger a 500MB download + UAC
            // prompt inside setup, freezing the UI on grey placeholders).

            let integration_count = registry.total_count();
            let registry = Arc::new(Mutex::new(registry));

            // R9: Register shared unpark context so external/manual PowerShell
            // firewall admission detected by `get_hardening_status` or the 30s
            // health loop immediately clears `last_health["fryvpn"]` and starts
            // fryDVPN without changing `get_hardening_status`'s Gate 1 signature.
            commands::hardening::register_unpark_context(
                registry.clone(),
                last_health.clone(),
                last_integration_error.clone(),
            );

            let cached_base_reward = Arc::new(AtomicU64::new(0));
            let cached_reward_config = Arc::new(RwLock::new(None::<crate::api::types::RewardConfig>));
            let cached_stake_tiers: Arc<RwLock<Option<HashMap<String, crate::api::types::StakeTier>>>> = Arc::new(RwLock::new(None));
            let cached_verified_status: Arc<RwLock<Option<crate::api::types::VerifiedStatus>>> = Arc::new(RwLock::new(None));
            let poc_cache = Arc::new(PocCache::new(&config_dir));

            // --- Health monitoring: auto-restart with exponential backoff ---
            {
                use integrations::HealthStatus;
                use supervisor::health::{health_check_loop, HealthCheckConfig, HealthEvent};
                use tokio::sync::mpsc;

                let (health_tx, mut health_rx) = mpsc::channel::<HealthEvent>(64);

                let integration_ids: Vec<String> = {
                    let reg = registry.lock().unwrap();
                    reg.list().iter().map(|i| i.id().to_string()).collect()
                };

                for id in integration_ids {
                    let check_registry = registry.clone();
                    let restart_registry = registry.clone();
                    let enabled_registry = registry.clone();
                    let id_check = id.clone();
                    let id_restart = id.clone();
                    let id_enabled = id.clone();
                    let tx = health_tx.clone();

                    let last_health_check = last_health.clone();

                    let check_fn = move || {
                        // B1: clone the handle out and DROP the registry guard
                        // before blocking. Holding this std::sync::Mutex across
                        // block_in_place + block_on meant one slow probe (aem
                        // shells out to tasklist) blocked get_integrations,
                        // get_reward_summary and every other integration's
                        // health loop — 10 integrations on a 30s tick held it
                        // near-continuously. Same Arc-clone idiom as
                        // commands/integration.rs.
                        let (enabled, integration) = {
                            let reg = check_registry.lock().unwrap();
                            (reg.is_enabled(&id_check), reg.get(&id_check))
                        };
                        let epoch_before = commands::hardening::current_hardening_epoch();
                        let health = if !enabled {
                            HealthStatus::Stopped
                        } else {
                            match integration {
                                Some(integration) => tokio::task::block_in_place(|| {
                                    tokio::runtime::Handle::current()
                                        .block_on(integration.health_check())
                                }),
                                None => HealthStatus::Unknown,
                            }
                        };
                        let epoch_after = commands::hardening::current_hardening_epoch();
                        record_polled_health_if_fresh(
                            &last_health_check,
                            &id_check,
                            &health,
                            epoch_before,
                            epoch_after,
                        )
                    };

                    let restart_fn = move || {
                        // BUG 1/2: once an update install is underway,
                        // release_install_tree has already stopped this
                        // process on purpose — restarting it here would race
                        // download_and_install's file replacement. See
                        // `updater_auto::UPDATE_IN_PROGRESS`.
                        if crate::updater_auto::restarts_suspended() {
                            tracing::info!(
                                id = id_restart.as_str(),
                                "Restart skipped — an update install is in progress"
                            );
                            return false;
                        }
                        // B1: guard dropped before the blocking stop/start, for
                        // the same reason as check_fn above.
                        let integration = {
                            let reg = restart_registry.lock().unwrap();
                            reg.get(&id_restart)
                        };
                        match integration {
                            Some(integration) => {
                                // B6: an integration whose requirements this
                                // machine cannot currently meet — an Algorand
                                // wallet that has not been provisioned yet, a
                                // disk that is too small — fails start() every
                                // single time. Restarting it burns the budget
                                // and re-raises an error the user has already
                                // been shown as `unavailable_reason`.
                                if let Err(reason) = integration.check_requirements() {
                                    tracing::info!(
                                        id = id_restart.as_str(),
                                        reason = %reason,
                                        "Restart skipped — integration is unavailable on this machine"
                                    );
                                    return false;
                                }
                                // B18: a SUPERVISOR restart is not the user
                                // withdrawing consent. `stop()` records a
                                // withdrawal for Pawns, so every automatic
                                // restart silently revoked it — the mechanism
                                // behind "Pawns keeps resetting the consent
                                // every hour or two". The trait method exists
                                // and Pawns overrides it; this is the call site
                                // that makes it do anything.
                                let _ = tokio::task::block_in_place(|| {
                                    tokio::runtime::Handle::current()
                                        .block_on(integration.stop_for_restart())
                                });
                                tokio::task::block_in_place(|| {
                                    tokio::runtime::Handle::current()
                                        .block_on(integration.start())
                                })
                                .is_ok()
                            }
                            None => false,
                        }
                    };

                    let enabled_fn = move || {
                        enabled_registry
                            .lock()
                            .map(|reg| reg.is_enabled(&id_enabled))
                            .unwrap_or(false)
                    };

                    tauri::async_runtime::spawn(health_check_loop(
                        id,
                        HealthCheckConfig::default(),
                        check_fn,
                        restart_fn,
                        enabled_fn,
                        tx,
                    ));
                }

                // Drop the original sender so the channel closes when all loops exit
                drop(health_tx);

                // Forward health events to frontend
                //
                // BUG 12 (generic "STARTING only" card — no failure reason
                // survives a refresh): `health_check_loop`'s bounded-startup
                // timeout (`RecoveryAction::StartupTimedOut`) synthesizes a
                // concrete `Unhealthy("Did not finish starting…")` status and
                // sends it ONLY through this event channel — it was never
                // written into `last_health`, the SAME map
                // `commands::integration::get_integrations` reads on every
                // poll. The frontend's live `health-event` listener showed
                // the reason for a moment, then the very next 30s fallback
                // poll (or any page remount) overwrote it with whatever
                // `check_fn`'s own next tick computed — typically a bare
                // `Starting` again, since the timeout is what RESET the
                // starting-ticks counter. The card was correct for an
                // instant and wrong forever after. Persist every forwarded
                // event into `last_health` too, so a poll always sees the
                // same status the event stream already pushed — closes the
                // gap for every integration generically, not just the ones
                // with their own dead-process reason fix (BUG 6/8/9/10).
                let app_handle = app.handle().clone();
                let forwarded_health = last_health.clone();
                tauri::async_runtime::spawn(async move {
                    use tauri::Emitter;
                    while let Some(event) = health_rx.recv().await {
                        record_forwarded_health_event(&forwarded_health, &event);
                        if let Err(e) = app_handle.emit("health-event", &event) {
                            tracing::warn!(error = %e, "Failed to emit health event");
                        }
                    }
                });
            }

            // --- Startup recovery (async — never blocks app boot) ---
            // Re-install enabled-but-missing integrations, then start enabled
            // ones. Docker-dependent integrations are deferred (with a visible
            // reason) unless the engine is already Ready: a Docker download or
            // UAC install must only ever happen on an explicit user toggle.
            {
                let startup_registry = registry.clone();
                let startup_health = last_health.clone();
                tauri::async_runtime::spawn(async move {
                    use integrations::docker_manager::{docker_status, status_user_message, DockerStatus};

                    let ids: Vec<String> = {
                        let reg = startup_registry.lock().unwrap();
                        reg.list()
                            .iter()
                            .map(|i| i.id().to_string())
                            .filter(|id| reg.is_enabled(id))
                            .collect()
                    };

                    for id in ids {
                        let integration = {
                            let reg = startup_registry.lock().unwrap();
                            match reg.get(&id) {
                                Some(i) => i,
                                None => continue,
                            }
                        };

                        if integration.requires_docker() {
                            let status = tokio::task::block_in_place(docker_status);
                            if status != DockerStatus::Ready {
                                tracing::info!(id = id.as_str(), ?status, "Startup: Docker not ready — deferring integration");
                                if let Ok(mut map) = startup_health.write() {
                                    map.insert(id.clone(), HealthStatus::Unhealthy(status_user_message(status)));
                                }
                                continue;
                            }
                        }

                        let installed =
                            tokio::task::block_in_place(|| integration.installed_version()).is_some();
                        if !installed {
                            tracing::info!(id = id.as_str(), "Startup: enabled but not installed — attempting install");
                            if let Err(e) = integration.install().await {
                                tracing::warn!(id = id.as_str(), error = %e, "Startup re-install failed — will retry next launch");
                                if let Ok(mut map) = startup_health.write() {
                                    map.insert(id.clone(), HealthStatus::Unhealthy(format!("Install failed: {}", e)));
                                }
                                continue;
                            }
                            tracing::info!(id = id.as_str(), "Startup re-install succeeded");
                        }

                        match integration.start().await {
                            Ok(()) => {
                                tracing::info!(id = id.as_str(), "Startup: integration started");
                                if let Ok(mut map) = startup_health.write() {
                                    map.insert(id.clone(), HealthStatus::Starting);
                                }
                            }
                            Err(e) => {
                                tracing::warn!(id = id.as_str(), error = %e, "Startup start failed");
                                if let Ok(mut map) = startup_health.write() {
                                    map.insert(id.clone(), HealthStatus::Unhealthy(format!("Start failed: {}", e)));
                                }
                            }
                        }
                    }
                    tracing::info!("Startup recovery pass complete");
                });
            }

            // --- Docker watcher (async — monitors Docker state and auto-heals deferred integrations) ---
            {
                let watcher_registry = registry.clone();
                let watcher_config = config_store.clone();
                let watcher_health = last_health.clone();
                let watcher_error = Arc::new(RwLock::new(HashMap::<String, Option<String>>::new()));
                tauri::async_runtime::spawn(docker_watcher::spawn_docker_watcher(
                    watcher_registry,
                    watcher_config,
                    watcher_health,
                    watcher_error,
                ));
            }

            // --- Auto-updater (async — checks for updates every 6 hours) ---
            {
                let updater_config = config_store.clone();
                let updater_app = app.handle().clone();
                // B7: the updater needs the supervisor so it can release the
                // partner binaries (frynode.exe et al) before overwriting the
                // install tree.
                let updater_supervisor = supervisor.clone();
                tauri::async_runtime::spawn(updater_auto::spawn_auto_updater(
                    updater_app,
                    updater_config,
                    updater_supervisor,
                ));
            }

            let reporting_status = Arc::new(RwLock::new(crate::api::types::ReportingStatus {
                registered: cfg.miner_key.is_some(),
                key_auto_generated_unregistered: cfg.key_auto_generated_unregistered,
                unregistered_key: cfg.key_auto_generated_unregistered,
                unregistered_key_reason: if cfg.key_auto_generated_unregistered {
                    Some(
                        "Migration generated a temporary unregistered FEM key. Copy your migrated FEM- key from dashboard.frynetworks.com into Settings -> Device Identity."
                            .to_string(),
                    )
                } else {
                    None
                },
                ..Default::default()
            }));

            // B6: reconcile OS autostart with the persisted setting at startup.
            {
                use tauri_plugin_autostart::ManagerExt;
                let autolaunch = app.autolaunch();
                let want = cfg.start_on_boot;
                let result = if want {
                    autolaunch.enable()
                } else if autolaunch.is_enabled().unwrap_or(false) {
                    autolaunch.disable()
                } else {
                    Ok(())
                };
                match result {
                    Ok(_) => tracing::info!(start_on_boot = want, "Autostart reconciled"),
                    Err(e) => tracing::warn!(error = %e, "Autostart reconcile failed"),
                }
            }

            // B7: purge legacy PyInstaller _MEI* temp dirs from the pre-Tauri
            // FEM era — stale caches confused key/wallet recovery.
            #[cfg(target_os = "windows")]
            tauri::async_runtime::spawn(async move {
                let Ok(tmp) = std::env::var("TEMP") else { return };
                let Ok(entries) = std::fs::read_dir(&tmp) else { return };
                let mut purged = 0u32;
                for entry in entries.flatten() {
                    let name = entry.file_name().to_string_lossy().to_string();
                    if name.starts_with("_MEI") && entry.path().is_dir() {
                        match std::fs::remove_dir_all(entry.path()) {
                            Ok(_) => purged += 1,
                            Err(e) => tracing::debug!(dir = name.as_str(), error = %e, "_MEI purge skipped (in use?)"),
                        }
                    }
                }
                if purged > 0 {
                    tracing::info!(purged = purged, "Legacy _MEI* temp dirs removed");
                }
            });

            // Pawns consent-log retention: superseded entries older than two
            // years move to consent-log-archive.jsonl. Once per launch, before
            // the UI can toggle anything; best effort, never blocks startup.
            tauri::async_runtime::spawn(async {
                crate::integrations::pawns::PawnsIntegration::rotate_consent_log();
            });

            // 401 token-recovery cooldown, shared with the reporting loop.
            let last_token_recovery: Arc<RwLock<Option<std::time::Instant>>> =
                Arc::new(RwLock::new(None));
            // R8: Shared monotonic next-due deadline coordinating lease renewal
            // across the PoC tick and the dedicated TTL-aware scheduler so there
            // is never a dual-loop race, unjittered 60s herd, or Revoked spam.
            let initial_lease_seed = cfg
                .install_id
                .clone()
                .unwrap_or_else(|| "boot".to_string());
            let initial_lease_delay = Duration::from_secs(5)
                + commands::device::compute_renewal_jitter(
                    &initial_lease_seed,
                    Duration::from_secs(25),
                );
            let next_lease_due: Arc<RwLock<std::time::Instant>> = Arc::new(RwLock::new(
                std::time::Instant::now() + initial_lease_delay,
            ));

            // PoC reporter + lease renewal timer (every 10 minutes)
            let poc_config = config_store.clone();
            let poc_registry = registry.clone();
            let poc_client = api_client.clone();
            let poc_base_reward = cached_base_reward.clone();
            let poc_reward_config = cached_reward_config.clone();
            let poc_stake_tiers = cached_stake_tiers.clone();
            let poc_verified_status = cached_verified_status.clone();
            let poc_cache_loop = poc_cache.clone();
            let poc_reporting = reporting_status.clone();
            let poc_recovery_at = last_token_recovery.clone();
            let poc_next_lease_due = next_lease_due.clone();
            // Commit 3: registration-retry cooldown, same idiom as the 401 one.
            let last_registration_completion: Arc<RwLock<Option<std::time::Instant>>> =
                Arc::new(RwLock::new(None));
            let poc_registration_at = last_registration_completion.clone();
            tauri::async_runtime::spawn(async move {
                // Verify runtime supports block_in_place — panics at first poll if
                // current_thread, not 10 min later in the reward path. Same worker
                // context as compute_health_map.
                tokio::task::block_in_place(|| {});

                let mut interval = tokio::time::interval(Duration::from_secs(60));
                // Failed slot submissions retained for retry once the API is
                // reachable again (in-memory, bounded — see retry_queue.rs).
                let mut retry_queue = poc::retry_queue::PocRetryQueue::new();
                // Consecutive hardware-PUT 401s — feeds the stranded-token
                // recovery path (device with no local device token whose
                // miner_key has a server-side token bound to another install).
                let mut consecutive_401s: u32 = 0;
                loop {
                    interval.tick().await;
                    let cfg = poc_config.get();

                    // Commit 3: a half-registered device (miner_key present,
                    // install_id missing) reconciles here, not only at startup.
                    // Deliberately OUTSIDE the PoC-submission block below: its
                    // problem has nothing to do with whether the PoC POST
                    // succeeded, and the 401-recovery path only runs on failure.
                    if commands::device::should_attempt_registration_completion(
                        cfg.miner_key.is_some(),
                        cfg.install_id.is_some(),
                        *poc_registration_at.read().unwrap(),
                        std::time::Instant::now(),
                        commands::device::REGISTRATION_RETRY_COOLDOWN,
                    ) {
                        *poc_registration_at.write().unwrap() = Some(std::time::Instant::now());
                        let completed = commands::device::attempt_registration_completion(
                            &poc_config,
                            &poc_client,
                        )
                        .await;
                        let unreg_reason =
                            commands::device::take_last_registration_unregistered_reason();
                        if completed {
                            let mut st = poc_reporting.write().unwrap();
                            st.unregistered_key = false;
                            st.unregistered_key_reason = None;
                            st.key_auto_generated_unregistered = false;
                        } else if let Some(reason) = unreg_reason {
                            let mut st = poc_reporting.write().unwrap();
                            st.unregistered_key = true;
                            st.unregistered_key_reason = Some(reason);
                        }
                    }

                    if let Some(ref key) = cfg.miner_key {
                        // --- PoC submission (wrapped in {"document": ...}) ---
                        let tick_at = chrono::Utc::now();
                        let health_map = poc::reporter::compute_health_map(&poc_registry);
                        let doc = {
                            let reg = poc_registry.lock().unwrap();
                            poc::reporter::build_poc_doc_at(key, &reg, &health_map, tick_at)
                        };
                        let wrapped = api::types::PocDocumentWrapper { document: doc };
                        // B2 + R39: retry once after a short delay (unless clearly
                        // rejected as unregistered), then classify the backend verdict
                        // so unregistered keys NEVER appear Active / increment 1..144.
                        let mut poc_result = poc_client
                            .put_json_text(&format!("/PoC/{}/hardware", key), &wrapped)
                            .await;
                        let mut verdict = poc::reporter::classify_poc_response(&poc_result);
                        if !verdict.accepted && !verdict.unregistered_key {
                            if let Err(ref e) = poc_result {
                                tracing::warn!(error = %e, "PoC submission failed — retrying once");
                            } else if let Some(ref reason) = verdict.rejection_reason {
                                tracing::warn!(reason = %reason, "PoC submission rejected in 2xx response — retrying once");
                            }
                            tokio::time::sleep(Duration::from_secs(5)).await;
                            poc_result = poc_client
                                .put_json_text(&format!("/PoC/{}/hardware", key), &wrapped)
                                .await;
                            verdict = poc::reporter::classify_poc_response(&poc_result);
                        }
                        {
                            let mut st = poc_reporting.write().unwrap();
                            st.registered = true;
                            st.key_auto_generated_unregistered = cfg.key_auto_generated_unregistered;
                            st.last_tick_at = Some(chrono::Utc::now().to_rfc3339());
                            if verdict.accepted {
                                st.last_poc_ok_at = Some(chrono::Utc::now().to_rfc3339());
                                st.last_poc_error = None;
                                st.consecutive_poc_failures = 0;
                                st.unregistered_key = false;
                                st.unregistered_key_reason = None;
                                st.key_auto_generated_unregistered = false;
                            } else if verdict.unregistered_key {
                                let reason = verdict
                                    .unregistered_key_reason
                                    .clone()
                                    .unwrap_or_else(|| "UNREGISTERED_KEY".to_string());
                                st.unregistered_key = true;
                                st.unregistered_key_reason = Some(reason.clone());
                                st.last_poc_error = Some(reason.clone());
                                st.consecutive_poc_failures =
                                    st.consecutive_poc_failures.saturating_add(1);
                                tracing::warn!(
                                    reason = %reason,
                                    failures = st.consecutive_poc_failures,
                                    "PoC rejected: unregistered miner key"
                                );
                            } else if let Err(ref e) = poc_result {
                                st.last_poc_error = Some(e.to_string());
                                st.consecutive_poc_failures =
                                    st.consecutive_poc_failures.saturating_add(1);
                                tracing::warn!(error = %e, failures = st.consecutive_poc_failures, "PoC submission failed after retry");
                            } else {
                                let reason = verdict
                                    .rejection_reason
                                    .clone()
                                    .unwrap_or_else(|| "PoC submission rejected by backend".to_string());
                                st.last_poc_error = Some(reason.clone());
                                st.consecutive_poc_failures =
                                    st.consecutive_poc_failures.saturating_add(1);
                                tracing::warn!(reason = %reason, failures = st.consecutive_poc_failures, "PoC submission rejected after retry");
                            }
                        }
                        if verdict.accepted && cfg.key_auto_generated_unregistered {
                            let _ = poc_config.update(|c| {
                                c.key_auto_generated_unregistered = false;
                            });
                        }
                        // --- 401 recovery: the server no longer recognises this
                        // device token. Clear it, re-register on the shared token,
                        // and retry this tick's submission once.
                        let poc_err_status = poc_result
                            .as_ref()
                            .err()
                            .and_then(commands::device::api_error_status);
                        let poc_explicit_revocation = poc_result.as_ref().err().is_some_and(|e| {
                            let (status, raw_body) = commands::device::api_error_status_and_body(e);
                            matches!(
                                commands::device::classify_auth_rejection(status, &raw_body),
                                commands::device::AuthRejectionKind::ExplicitRevocation(_)
                            )
                        });
                        if poc_err_status == Some(401) && !poc_explicit_revocation {
                            consecutive_401s = consecutive_401s.saturating_add(1);
                        } else {
                            consecutive_401s = 0;
                        }
                        let should_recover_poc = if poc_explicit_revocation {
                            false
                        } else if let Ok(mut guard) = poc_recovery_at.write() {
                            let now = std::time::Instant::now();
                            let eligible = commands::device::should_attempt_rejection_recovery(
                                poc_err_status,
                                cfg.device_token.is_some(),
                                *guard,
                                now,
                                commands::device::TOKEN_RECOVERY_COOLDOWN,
                            ) || commands::device::should_attempt_stranded_recovery(
                                poc_err_status,
                                cfg.device_token.is_some(),
                                consecutive_401s,
                                *guard,
                                now,
                                commands::device::TOKEN_RECOVERY_COOLDOWN,
                            );
                            if eligible {
                                *guard = Some(now);
                            }
                            eligible
                        } else {
                            false
                        };
                        if should_recover_poc {
                            // An attempt consumes the 401-run evidence — the
                            // stranded path must re-earn 3 consecutive 401s
                            // before the next attempt (cooldown also applies).
                            consecutive_401s = 0;
                            if commands::device::attempt_token_recovery(
                                &poc_config,
                                &poc_client,
                                cfg.device_token.as_deref(),
                            )
                            .await
                            {
                                poc_result = poc_client
                                    .put_json_text(&format!("/PoC/{}/hardware", key), &wrapped)
                                    .await;
                                verdict = poc::reporter::classify_poc_response(&poc_result);
                                {
                                    let mut st = poc_reporting.write().unwrap();
                                    if verdict.accepted {
                                        st.last_poc_ok_at = Some(chrono::Utc::now().to_rfc3339());
                                        st.last_poc_error = None;
                                        st.consecutive_poc_failures = 0;
                                        st.unregistered_key = false;
                                        st.unregistered_key_reason = None;
                                        st.key_auto_generated_unregistered = false;
                                        tracing::info!(
                                            "PoC submission recovered after token refresh"
                                        );
                                    } else if verdict.unregistered_key {
                                        let reason = verdict
                                            .unregistered_key_reason
                                            .clone()
                                            .unwrap_or_else(|| "UNREGISTERED_KEY".to_string());
                                        st.unregistered_key = true;
                                        st.unregistered_key_reason = Some(reason.clone());
                                        st.last_poc_error = Some(reason);
                                        tracing::warn!(
                                            "PoC still rejected as unregistered key after token recovery"
                                        );
                                    } else if let Err(ref e) = poc_result {
                                        st.last_poc_error = Some(e.to_string());
                                        tracing::warn!(error = %e, "PoC submission still failing after token recovery");
                                    } else {
                                        let reason = verdict
                                            .rejection_reason
                                            .clone()
                                            .unwrap_or_else(|| "PoC submission rejected after token recovery".to_string());
                                        st.last_poc_error = Some(reason.clone());
                                        tracing::warn!(reason = %reason, "PoC submission still rejected after token recovery");
                                    }
                                }
                                if verdict.accepted && cfg.key_auto_generated_unregistered {
                                    let _ = poc_config.update(|c| {
                                        c.key_auto_generated_unregistered = false;
                                    });
                                }
                            }
                        }

                        // R39 + R6: ONLY record a local PoC slot hit (1..144) when the
                        // backend actually accepted the PoC submission, pinned to the
                        // exact UTC instant the slot was built for.
                        if let Some(slot) = wrapped.document.slots.first() {
                            if let Err(e) = poc::reporter::record_poc_slot_if_accepted_at(
                                &poc_cache_loop,
                                tick_at,
                                slot,
                                &verdict,
                            ) {
                                tracing::warn!(error = %e, "PoC slot cache append failed");
                            }
                        }

                        // --- Retry queue: keep transiently failed slots, backfill on recovery ---
                        let today = poc::reporter::utc_date_key(tick_at);
                        if !verdict.accepted {
                            if !verdict.unregistered_key {
                                let slot_number = wrapped
                                    .document
                                    .slots
                                    .first()
                                    .map(|s| s.slot_number)
                                    .unwrap_or_else(|| poc::reporter::slot_number_for(tick_at));
                                retry_queue.push(&today, slot_number, wrapped.document.clone());
                                tracing::info!(
                                    queued = retry_queue.len(),
                                    slot = slot_number,
                                    "PoC slot queued for retry"
                                );
                            }
                        } else {
                            // Current slot first (heartbeat freshness), then a
                            // bounded backlog drain; stop at the first failure.
                            if !retry_queue.is_empty() {
                                let batch = retry_queue.take_batch(&today, 12);
                                let mut resubmitted = 0usize;
                                let mut batch_iter = batch.into_iter();
                                while let Some(entry) = batch_iter.next() {
                                    let rewrapped = api::types::PocDocumentWrapper {
                                        document: entry.doc.clone(),
                                    };
                                    let retry_res = poc_client
                                        .put_json_text(&format!("/PoC/{}/hardware", key), &rewrapped)
                                        .await;
                                    let retry_verdict = if let Some(slot) = entry.doc.slots.first() {
                                        match poc::reporter::record_backlog_slot_if_accepted(
                                            &poc_cache_loop,
                                            &entry.utc_date,
                                            slot,
                                            &retry_res,
                                        ) {
                                            Ok(v) => v,
                                            Err(e) => {
                                                tracing::warn!(error = %e, slot = entry.slot_number, "PoC backlog cache append failed");
                                                poc::reporter::classify_poc_response(&retry_res)
                                            }
                                        }
                                    } else {
                                        poc::reporter::classify_poc_response(&retry_res)
                                    };
                                    if retry_verdict.accepted {
                                        resubmitted += 1;
                                    } else {
                                        tracing::warn!(
                                            slot = entry.slot_number,
                                            reason = ?retry_verdict.rejection_reason,
                                            "Backlog resubmit rejected or failed — keeping remaining batch for next tick"
                                        );
                                        if !retry_verdict.unregistered_key {
                                            retry_queue.requeue(entry);
                                        }
                                        for remaining in batch_iter {
                                            retry_queue.requeue(remaining);
                                        }
                                        break;
                                    }
                                }
                                if resubmitted > 0 {
                                    tracing::info!(
                                        resubmitted,
                                        remaining = retry_queue.len(),
                                        "PoC backlog slots resubmitted"
                                    );
                                }
                            }
                        }

                        // --- R8: Coordinated lease renewal fallback (guarded by shared
                        // `next_lease_due` owned by the TTL+jitter scheduler below so
                        // there is never a dual-loop race or unjittered 60s herd). ---
                        if let Some(ref install_id) = cfg.install_id {
                            let due_now = poc_next_lease_due
                                .write()
                                .map(|mut due| {
                                    let now = std::time::Instant::now();
                                    if now >= *due {
                                        // Reserve slot while renewing so Loop 2 does not collide.
                                        *due = now + Duration::from_secs(60);
                                        true
                                    } else {
                                        false
                                    }
                                })
                                .unwrap_or(false);
                            if due_now {
                                let outcome =
                                    commands::device::renew_or_acquire_lease_with_recovery(
                                        &poc_config,
                                        &poc_client,
                                        key,
                                        install_id,
                                        &poc_recovery_at,
                                    )
                                    .await;
                                let (active, err_msg, next_sleep) = match outcome {
                                    commands::device::LeaseRenewalOutcome::Active {
                                        ttl_seconds,
                                        ..
                                    } => (
                                        true,
                                        None,
                                        commands::device::next_lease_renewal_delay(
                                            ttl_seconds,
                                            900,
                                            install_id,
                                        ),
                                    ),
                                    commands::device::LeaseRenewalOutcome::Revoked(msg) => {
                                        (false, Some(msg), Duration::from_secs(600))
                                    }
                                    commands::device::LeaseRenewalOutcome::TransientError(msg) => (
                                        false,
                                        Some(msg),
                                        commands::device::next_lease_renewal_delay(
                                            Some(90),
                                            90,
                                            install_id,
                                        ),
                                    ),
                                };
                                if let Ok(mut due) = poc_next_lease_due.write() {
                                    *due = std::time::Instant::now() + next_sleep;
                                }
                                if let Ok(mut st) = poc_reporting.write() {
                                    st.lease_active = active;
                                    st.lease_error = err_msg;
                                }
                            }
                        }

                        // Surface the fresh snapshot to the UI every tick (B2 + Bug #7),
                        // even before `install_id` is present so PoC failures never go silent.
                        let snapshot = poc_reporting.read().unwrap().clone();
                        crate::events::emit("reporting-status", snapshot);

                        // Refresh base_reward AND reward config from /versions/FEM
                        // (PoC.versions is the single source of truth for reward config)
                        // NOTE: ZEUS00 hardwareapi /versions must handle "linux" platform — verify when Linux E2E phase starts
                        match api::versions::check_version(&poc_client, "FEM", std::env::consts::OS).await {
                            Ok(info) => {
                                let clean_info_base = info
                                    .base_reward
                                    .map(crate::commands::rewards::sanitize_non_negative)
                                    .filter(|v| *v > 0.0);
                                if let Some(br) = clean_info_base {
                                    poc_base_reward.store(br.to_bits(), Ordering::Relaxed);
                                }
                                // Build RewardConfig from version response (supports both
                                // multi-token FRY 2.0 `reward_tokens` and legacy scalar fields).
                                if let Some(reward_cfg) =
                                    crate::commands::rewards::build_reward_config_from_version(&info)
                                {
                                    let clean_cfg_base = crate::commands::rewards::sanitize_non_negative(
                                        reward_cfg.reward_amount,
                                    );
                                    if clean_info_base.is_none() && clean_cfg_base > 0.0 {
                                        poc_base_reward
                                            .store(clean_cfg_base.to_bits(), Ordering::Relaxed);
                                    }
                                    if let Ok(mut cache) = poc_reward_config.write() {
                                        *cache = Some(reward_cfg);
                                    }
                                }
                                // Cache stake_tiers from the same response —
                                // no second /versions/FEM round-trip per tick.
                                if let Some(tiers) = info.stake_tiers {
                                    if let Ok(mut cache) = poc_stake_tiers.write() {
                                        *cache = Some(tiers);
                                    }
                                }
                            }
                            Err(e) => {
                                tracing::debug!(error = %e, "version fetch failed, using cached/default");
                            }
                        }

                        // Every 5th tick (~5 min): refresh verification + staking status
                        static VERIFIED_COUNTER: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
                        let count = VERIFIED_COUNTER.fetch_add(1, Ordering::Relaxed);
                        if count.is_multiple_of(5) {
                            if let Some(ref key) = cfg.miner_key {
                                match api::credentials::get_verified_status(&poc_client, key).await {
                                    Ok(status) => {
                                        if let Ok(mut cache) = poc_verified_status.write() {
                                            *cache = Some(status);
                                        }
                                    }
                                    Err(e) => {
                                        tracing::debug!(error = %e, "verified status fetch failed");
                                    }
                                }
                            }
                        }
                    }
                }
            });

            // R8: Proactive TTL-aware background lease + token renewal scheduler
            // with deterministic per-node jitter, coordinated with Loop 1 via
            // `next_lease_due` so multi-PC fleets stay enrolled and mining
            // indefinitely across sleep/wake or PoC stalls without dual-loop races.
            {
                let renew_config = config_store.clone();
                let renew_client = api_client.clone();
                let renew_reporting = reporting_status.clone();
                let renew_recovery_at = last_token_recovery.clone();
                let renew_next_due = next_lease_due.clone();
                tauri::async_runtime::spawn(async move {
                    loop {
                        let wait_for = renew_next_due
                            .read()
                            .map(|due| due.saturating_duration_since(std::time::Instant::now()))
                            .unwrap_or(Duration::from_secs(30));
                        if !wait_for.is_zero() {
                            tokio::time::sleep(wait_for).await;
                        }
                        let claimed = renew_next_due
                            .write()
                            .map(|mut due| {
                                let now = std::time::Instant::now();
                                if now >= *due {
                                    *due = now + Duration::from_secs(60);
                                    true
                                } else {
                                    false
                                }
                            })
                            .unwrap_or(false);
                        if !claimed {
                            continue;
                        }
                        let cfg = renew_config.get();
                        let (Some(key), Some(install_id)) = (cfg.miner_key, cfg.install_id) else {
                            if let Ok(mut due) = renew_next_due.write() {
                                *due = std::time::Instant::now() + Duration::from_secs(60);
                            }
                            continue;
                        };
                        let outcome = commands::device::renew_or_acquire_lease_with_recovery(
                            &renew_config,
                            &renew_client,
                            &key,
                            &install_id,
                            &renew_recovery_at,
                        )
                        .await;
                        let (active, err_msg, next_sleep) = match outcome {
                            commands::device::LeaseRenewalOutcome::Active {
                                ttl_seconds,
                                token_rotated,
                                ..
                            } => {
                                tracing::debug!(
                                    miner_key = key.as_str(),
                                    ttl = ?ttl_seconds,
                                    token_rotated,
                                    "Lease active"
                                );
                                (
                                    true,
                                    None,
                                    commands::device::next_lease_renewal_delay(
                                        ttl_seconds,
                                        900,
                                        &install_id,
                                    ),
                                )
                            }
                            commands::device::LeaseRenewalOutcome::Revoked(msg) => {
                                // Retain safe manual fallback: explicit 600s backoff.
                                (false, Some(msg), Duration::from_secs(600))
                            }
                            commands::device::LeaseRenewalOutcome::TransientError(msg) => (
                                false,
                                Some(msg),
                                commands::device::next_lease_renewal_delay(
                                    Some(90),
                                    90,
                                    &install_id,
                                ),
                            ),
                        };
                        if let Ok(mut due) = renew_next_due.write() {
                            *due = std::time::Instant::now() + next_sleep;
                        }
                        let snapshot = {
                            let mut st = renew_reporting.write().unwrap();
                            st.lease_active = active;
                            st.lease_error = err_msg;
                            st.clone()
                        };
                        crate::events::emit("reporting-status", snapshot);
                    }
                });
            }

            // Manage shared state
            app.manage(AppState {
                reporting_status,
                config: config_store,
                registry,
                supervisor,
                api_client,
                cached_base_reward,
                last_health,
                last_integration_error,
                poc_cache,
                cached_reward_config,
                cached_stake_tiers,
                cached_verified_status,
                last_token_recovery,
                pending_enable: Arc::new(RwLock::new(std::collections::HashSet::new())),
            });

            tracing::info!("FEM initialized — {integration_count} integrations registered");
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::debug::export_debug_bundle,
            commands::debug::get_debug_log_path,
            commands::debug::toggle_debug_logging,
            commands::integration::get_integrations,
            commands::integration::install_integration,
            commands::integration::toggle_integration,
            commands::integration::force_reinstall_integration,
            commands::consent::check_consent,
            commands::consent::grant_consent,
            commands::consent::revoke_consent,
            commands::device::get_device_info,
            commands::device::register_device,
            commands::device::deregister_device,
            commands::device::switch_miner_key_local,
            commands::device::set_device_name,
            commands::device::get_reporting_status,
            commands::rewards::get_reward_summary,
            commands::rewards::get_poc_slots,
            commands::settings::get_settings,
            commands::settings::get_config_paths,
            commands::settings::save_settings,
            commands::settings::set_wallet_address,
            commands::settings::get_storage_location,
            commands::settings::set_storage_location,
            commands::system::get_system_status,
            commands::migration::check_migration,
            commands::partner_secret::set_partner_secret,
            commands::migration::run_migration,
            commands::updates::check_updates,
            commands::updates::install_update,
            commands::hardening::retry_hardening,
            commands::hardening::get_hardening_status,
            commands::hardening::get_manual_hardening_command,
        ])
        .build(tauri::generate_context!())
        .expect("error while running FEM")
        .run(|app, event| {
            // B4/D-03: the job object is the GUARANTEE — it kills every partner
            // whenever FEM's last handle to it goes away, including under
            // TerminateProcess. This is the courtesy path that makes an abrupt
            // kill happen only when FEM itself dies abnormally: on a normal
            // quit the partners get their own graceful stop first, so a
            // Subspace farmer is not hard-killed mid-plot and a browser window
            // is not yanked out from under the user.
            if let tauri::RunEvent::ExitRequested { .. } = event {
                use tauri::Manager;
                if let Some(state) = app.try_state::<AppState>() {
                    stop_partners_gracefully(&state);
                    match state.supervisor.lock() {
                        Ok(mut sup) => sup.shutdown(),
                        Err(e) => {
                            tracing::warn!(error = %e, "Supervisor lock poisoned at exit — partners will be stopped by the job object instead");
                        }
                    }
                }
            }
        })
}

/// Commit 3: proof that the registration reconciler is actually WIRED to the
/// PoC tick, not merely defined.
///
/// The pure predicate has had full unit coverage since v0.4.30 (fires after the
/// cooldown, does not fire before it, does not fire when complete or
/// unregistered) — re-running those proves nothing about whether anything calls
/// it. It was dead code for two releases precisely because the predicate was
/// tested and the call site was missing.
///
/// The tick loop cannot be unit-tested (it never returns and owns real I/O), so
/// this asserts on source. Two traps the first version of this test fell into,
/// both now closed:
///   1. it matched its OWN assertion literals, because this file is what it
///      scans — needles are therefore assembled at runtime from fragments;
///   2. it matched the STARTUP call, which already existed and is not what this
///      commit adds — the search is therefore scoped to the PoC tick region.
#[cfg(test)]
mod c3_reconciler_wiring_tests {
    fn code_only(src: &str) -> String {
        src.lines()
            .map(|l| l.split("//").next().unwrap_or(""))
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Everything from the PoC loop's own state binding onwards, with this test
    /// module itself excluded. The startup reconciler call sits far above this
    /// marker, so it cannot satisfy the assertions below.
    fn poc_tick_region() -> String {
        let code = code_only(include_str!("main.rs"));
        let start = code
            .find("let poc_recovery_at")
            .expect("the PoC loop binds poc_recovery_at");
        let end = code
            .find("mod c3_reconciler_wiring_tests")
            .unwrap_or(code.len());
        assert!(end > start, "test module must sit after the PoC loop");
        code[start..end].to_string()
    }

    #[test]
    fn the_poc_tick_drives_the_registration_reconciler() {
        let region = poc_tick_region();
        let gate = format!("should_attempt_registration{}completion", '_');
        let call = format!("attempt_registration{}completion(", '_');
        assert!(
            region.contains(&gate),
            "the PoC tick must consult the retry gate, or a half-registered device \
             only ever reconciles at startup"
        );
        assert!(
            region.contains(&call),
            "the PoC tick must actually call the reconciler"
        );
    }

    /// The gate must be consulted BEFORE the reconciler runs, or the cooldown is
    /// decorative and every tick POSTs.
    #[test]
    fn the_retry_is_rate_limited_by_the_gate() {
        let region = poc_tick_region();
        let gate = format!("should_attempt_registration{}completion", '_');
        let call = format!("attempt_registration{}completion(", '_');
        let gate_at = region
            .find(&gate)
            .expect("gate must be referenced in the tick");
        let call_at = region
            .rfind(&call)
            .expect("reconciler must be called in the tick");
        assert!(
            gate_at < call_at,
            "the cooldown gate must be evaluated before the reconciler is invoked"
        );
    }
}

/// B1: the CRT linkage of the shipped Windows binary, and the gate that proves
/// it, are both load-bearing and both invisible from the Rust source — so they
/// are asserted here rather than left to a reviewer to notice.
///
/// v0.4.28 and v0.4.29 imported no CRT DLL. From v0.4.30 the release binary
/// imported VCRUNTIME140.dll and VCRUNTIME140_1.dll, and every user without the
/// VC++ redistributable got "VCRUNTIME140_1.dll was not found" and could not
/// start the app. The linkage was never stated anywhere, so it drifted in
/// silence across a release boundary with the same rustc, the same Cargo.lock
/// and the same [profile.release]. Deleting either the pin or the gate would
/// re-open exactly that door.
#[cfg(test)]
mod b1_crt_linkage_tests {
    const CARGO_CONFIG: &str = include_str!("../.cargo/config.toml");
    const BUILD_WORKFLOW: &str = include_str!("../../.github/workflows/build.yml");

    /// Strip line comments so the prose explaining the pin can never be what
    /// satisfies the assertion — the same guard the other source-scan tests use.
    fn code_only(src: &str) -> String {
        src.lines()
            .map(|l| l.split('#').next().unwrap_or(""))
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn the_windows_target_pins_a_static_crt() {
        let code = code_only(CARGO_CONFIG);
        let target = code
            .find("[target.x86_64-pc-windows-msvc]")
            .expect("src-tauri/.cargo/config.toml must carry a table for the shipped target");
        let pin = code
            .find("target-feature=+crt-static")
            .expect("the shipped Windows target must link the CRT statically");
        assert!(
            target < pin,
            "the +crt-static flag must sit under the x86_64-pc-windows-msvc table, \
             not under some other target"
        );
    }

    #[test]
    fn the_release_workflow_runs_the_crt_import_gate_before_it_uploads_anything() {
        let gate = BUILD_WORKFLOW
            .find("check_crt_imports.py")
            .expect("build.yml must run the CRT-import gate");
        let first_upload = BUILD_WORKFLOW
            .find("upload-artifact")
            .expect("build.yml must still upload the installer");
        assert!(
            gate < first_upload,
            "the CRT-import gate must run BEFORE the first upload, or a binary that \
             reproduces the bug is published anyway"
        );
    }

    /// The one workflow step the gate command lives in.
    ///
    /// Slicing to EOF instead made the bundle assertion below VACUOUS: the
    /// needle `target/release/bundle` also occurs in the NSIS upload globs
    /// further down the file, so the gate could stop scanning the bundle
    /// entirely and the test stayed green. The bundle is where the installer
    /// lives — the exact artifact that reproduces VCRUNTIME140_1.dll for a user
    /// — so that was the one argument it could least afford not to pin.
    fn crt_gate_step() -> &'static str {
        let at = BUILD_WORKFLOW
            .find("check_crt_imports.py")
            .expect("build.yml must run the CRT-import gate");
        let end = BUILD_WORKFLOW[at..]
            .find("\n      - name:")
            .map(|e| at + e)
            .unwrap_or(BUILD_WORKFLOW.len());
        let step = &BUILD_WORKFLOW[at..end];
        // Self-check: if a future edit lets this slice swallow the following
        // steps again, fail HERE rather than quietly weakening every assertion
        // that reads it.
        assert!(
            step.len() < 1000,
            "the gate-step slice has widened to {} bytes — it must cover ONE step, \
             or the assertions over it can be satisfied by an unrelated step",
            step.len()
        );
        assert!(
            !step.contains("upload-artifact"),
            "the gate-step slice has run into the upload steps: {step}"
        );
        step
    }

    /// The gate is only worth anything if it covers the binary that actually
    /// failed on users' machines, not just the installer wrapper around it.
    #[test]
    fn the_gate_covers_the_app_binary_the_bundle_and_the_bundled_resources() {
        let step = crt_gate_step();
        for target in [
            "target/release/fry-edge-miner.exe",
            "target/release/bundle",
            "src-tauri/resources",
        ] {
            assert!(
                step.contains(target),
                "the CRT-import gate must scan {target}"
            );
        }
    }

    /// The root cause itself: from v0.4.30 the test pass shared the release
    /// target directory, and the release link stopped being decided by the
    /// release build alone.
    #[test]
    fn the_test_pass_does_not_share_the_release_target_directory() {
        // Scoped to the step that runs the gates. File-wide anchors would let a
        // second `cd src-tauri` / export pair somewhere else in the workflow
        // satisfy this by accident — the same defect that made the bundle
        // assertion above vacuous.
        let at = BUILD_WORKFLOW
            .find("cargo test --release")
            .expect("build.yml must still run the Rust tests");
        let step_start = BUILD_WORKFLOW[..at]
            .rfind("      - name:")
            .expect("the tests must run inside a named step");
        let step = &BUILD_WORKFLOW[step_start..at];
        let export = step
            .rfind("CARGO_TARGET_DIR")
            .expect("the gates must run in their own target directory");
        let cd = step
            .rfind("cd src-tauri")
            .expect("the gates still run from src-tauri");
        assert!(
            cd < export,
            "CARGO_TARGET_DIR must be set after the step enters src-tauri, so the \
             path it names is the one cargo actually uses"
        );
    }
}

/// B2: georgeparis "Rebooted one of my FEM devices and found 2 instances of FEM
/// running on the one PC", with `fem_config.corrupt.1789183854` sitting next to
/// the config. Two FEM processes mean two ConfigStores writing the same file,
/// two Supervisors spawning a second frynode/titan/mysterium, two PoC reporters,
/// and both truncating the same partner log.
///
/// `fn main` owns real I/O and never returns, so the wiring is asserted against
/// source. Needles are assembled at runtime from fragments because this file is
/// what the test scans — a verbatim literal would match the test's own body and
/// pass forever.
#[cfg(test)]
mod b2_single_instance_wiring_tests {
    fn code_only(src: &str) -> String {
        src.lines()
            .map(|l| l.split("//").next().unwrap_or(""))
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn the_app_registers_a_single_instance_guard_before_any_other_plugin() {
        let code = code_only(include_str!("main.rs"));
        let guard = format!("tauri_plugin_single{}instance::init(", '_');
        let store = format!("tauri_plugin{}store::Builder", '_');
        let guard_at = code.find(&guard).expect(
            "main() must register the single-instance plugin, or a second launch \
             becomes a second full FEM process",
        );
        let store_at = code
            .find(&store)
            .expect("main() must still register the store plugin");
        assert!(
            guard_at < store_at,
            "the single-instance guard must be the FIRST plugin registered: a \
             duplicate process must discover it is a duplicate before it builds a \
             second ConfigStore over the same fem_config.json"
        );
    }

    #[test]
    fn the_single_instance_plugin_is_an_actual_dependency() {
        let manifest = include_str!("../Cargo.toml");
        let crate_name = format!("tauri-plugin-single{}instance", '-');
        assert!(
            manifest.contains(&crate_name),
            "src-tauri/Cargo.toml must depend on the single-instance plugin — the \
             wiring above does not compile without it"
        );
    }

    /// The duplicate process must hand focus to the instance already running,
    /// not exit silently: a user who double-clicks the shortcut has to see the
    /// window they asked for.
    #[test]
    fn the_duplicate_launch_surfaces_the_window_that_is_already_running() {
        let code = code_only(include_str!("main.rs"));
        let guard = format!("tauri_plugin_single{}instance::init(", '_');
        let at = code.find(&guard).expect("guard must be registered");
        let body = &code[at..];
        let end = body
            .find(".plugin(tauri_plugin_store")
            .expect("the store plugin still follows the guard");
        let callback = &body[..end];
        for needle in ["get_webview_window", "set_focus", "unminimize"] {
            assert!(
                callback.contains(needle),
                "the single-instance callback must call {needle}, or a second \
                 launch looks to the user like nothing happened"
            );
        }
    }
}
