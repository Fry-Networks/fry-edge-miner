//! R12: Headless Rust daemon (`fem-daemon`) HTTP + WebSocket UI server &
//! supervisor/PoC runtime for native Linux (`x86_64`, `aarch64`, `armv7`) and
//! multi-arch Docker containers — zero X11, zero WebKitGTK, zero D-Bus.

use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use tracing::{info, warn};

use crate::api::client::ApiClient;
use crate::api::types::{PocDocumentWrapper, ReportingStatus};
use crate::commands::rewards::load_poc_slots_for_date;
use crate::config::store::ConfigStore;
use crate::config::FemConfig;
use crate::integrations::aem::AemIntegration;
use crate::integrations::diiisco::DiiiscoIntegration;
use crate::integrations::fryvpn::FryVpnIntegration;
use crate::integrations::iagon::IagonIntegration;
use crate::integrations::mysterium::MysteriumIntegration;
use crate::integrations::pawns::PawnsIntegration;
use crate::integrations::platform_matrix::{
    capability_matrix, PartnerCapabilityRow, TargetArch, TargetOs,
};
use crate::integrations::sentinel::SentinelIntegration;
use crate::integrations::space_acres::SpaceAcresIntegration;
use crate::integrations::storj::StorjIntegration;
use crate::integrations::titan::TitanIntegration;
use crate::integrations::{
    HealthStatus, Integration, IntegrationRegistry, IntegrationStatus, LifecycleState,
};
use crate::poc::cache::PocCache;
use crate::poc::reporter::{
    build_poc_doc_at, classify_poc_response, compute_health_map, record_backlog_slot_if_accepted,
    record_poc_slot_if_accepted_at, slot_number_for, utc_date_key,
};
use crate::poc::retry_queue::PocRetryQueue;
use crate::supervisor::Supervisor;
use crate::AppState;

/// Configuration for the headless `fem-daemon` runtime.
#[derive(Debug, Clone)]
pub struct DaemonConfig {
    pub bind_addr: String,
    pub config_dir: PathBuf,
    pub data_dir: Option<PathBuf>,
    pub ui_dir: PathBuf,
    pub dry_run_poc: bool,
    pub autostart_partners: bool,
}

impl DaemonConfig {
    pub fn default_config_dir() -> PathBuf {
        if let Ok(v) = std::env::var("FEM_CONFIG_DIR") {
            let trimmed = v.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed);
            }
        }
        dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from("/var/lib/fry-edge-miner"))
            .join("FryEdgeMiner")
    }

    pub fn default_ui_dir() -> PathBuf {
        if let Ok(v) = std::env::var("FEM_UI_DIR") {
            let trimmed = v.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed);
            }
        }
        let installed = PathBuf::from("/usr/share/fry-edge-miner/ui");
        if installed.exists() {
            return installed;
        }
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                let beside = dir.join("ui");
                if beside.exists() {
                    return beside;
                }
                let parent_ui = dir.parent().map(|p| p.join("ui"));
                if let Some(p) = parent_ui.filter(|p| p.exists()) {
                    return p;
                }
            }
        }
        PathBuf::from("dist")
    }
}

/// Optional multi-instance overrides passed alongside `DaemonConfig` without
/// breaking single-instance `DaemonConfig` struct literals.
#[derive(Debug, Clone, Default)]
pub struct DaemonInstanceOptions {
    pub instance_id: Option<String>,
    pub network: crate::instance::InstanceNetwork,
    pub hostname: Option<String>,
}

#[derive(Clone)]
pub struct DaemonApp {
    pub state: Arc<AppState>,
    pub ui_dir: PathBuf,
    pub dry_run_poc: bool,
    pub autostart_partners: bool,
    pub instance: Option<crate::instance::InstanceRuntime>,
    _instance_lock: Arc<Option<crate::instance::InstanceLock>>,
    shutdown_tx: Arc<watch::Sender<bool>>,
}

impl DaemonApp {
    pub fn subscribe_shutdown(&self) -> watch::Receiver<bool> {
        self.shutdown_tx.subscribe()
    }

    pub fn trigger_shutdown(&self) {
        let _ = self.shutdown_tx.send(true);
    }
}

/// C2: Scrubbed read-only configuration DTO served by `GET /api/config`.
/// Never exposes raw `miner_key`, `linked_legacy_keys`, `install_id`,
/// `device_token`, `api_token`, `wallet_address`, or arbitrary `extra` fields.
#[derive(Debug, Serialize)]
pub struct DaemonConfigView {
    pub miner_key_present: bool,
    pub miner_key_masked: Option<String>,
    pub wallet_configured: bool,
    pub install_id_present: bool,
    pub initial_setup_done: bool,
    pub integrations_enabled: HashMap<String, bool>,
    pub api_base_url: String,
    pub auto_update: bool,
    pub config_warning: Option<String>,
    pub storage_dir: Option<String>,
    pub storage_dir_active: String,
    pub debug_logging_enabled: bool,
    pub key_auto_generated_unregistered: bool,
    pub linked_legacy_keys_count: usize,
}

fn mask_miner_key(key: &str) -> String {
    let trimmed = key.trim();
    let chars: Vec<char> = trimmed.chars().collect();
    if chars.len() <= 4 {
        return "FEM-…****".to_string();
    }
    let suffix: String = chars[chars.len() - 4..].iter().collect();
    format!("FEM-…{suffix}")
}

impl DaemonConfigView {
    fn from_config(cfg: &FemConfig, warning: Option<String>) -> Self {
        Self {
            miner_key_present: cfg.miner_key.is_some(),
            miner_key_masked: cfg.miner_key.as_deref().map(mask_miner_key),
            wallet_configured: cfg
                .wallet_address
                .as_deref()
                .is_some_and(|w| !w.trim().is_empty()),
            install_id_present: cfg.install_id.is_some(),
            initial_setup_done: cfg.initial_setup_done,
            integrations_enabled: cfg.integrations_enabled.clone(),
            api_base_url: cfg.api_base_url.clone(),
            auto_update: cfg.auto_update,
            config_warning: warning,
            storage_dir: cfg.storage_dir.clone(),
            storage_dir_active: crate::integrations::download::partners_base_dir()
                .to_string_lossy()
                .into_owned(),
            debug_logging_enabled: cfg.debug_logging_enabled,
            key_auto_generated_unregistered: cfg.key_auto_generated_unregistered,
            linked_legacy_keys_count: cfg.linked_legacy_keys.len(),
        }
    }
}

#[derive(Debug, Serialize)]
pub struct HealthResponse {
    pub status: &'static str,
    pub service: &'static str,
    pub version: &'static str,
    pub os: &'static str,
    pub arch: &'static str,
    pub dry_run_poc: bool,
    pub registered: bool,
    pub miner_key_present: bool,
    pub integrations_total: u32,
    pub integrations_available: u32,
    pub utc_date: String,
    pub utc_slot: u32,
    pub ui_available: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instance_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mac_address: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bind_ip: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hostname: Option<String>,
    pub keychain_service: String,
}

#[derive(Debug, Serialize)]
pub struct InstanceView {
    pub multi_instance: bool,
    pub instance_id: Option<String>,
    pub machine_id: Option<String>,
    pub hardware_uuid: Option<String>,
    pub hostname: Option<String>,
    pub serial_number: Option<String>,
    pub telemetry_id: Option<String>,
    pub mac_address: Option<String>,
    pub bind_ip: Option<String>,
    pub bind_interface: Option<String>,
    pub external_ip: Option<String>,
    pub docker_network: Option<String>,
    pub keychain_service: String,
    pub config_dir: String,
    pub data_dir: String,
    pub ports: crate::instance::InstancePorts,
}

#[derive(Debug, Serialize)]
pub struct CapabilitiesResponse {
    pub os: TargetOs,
    pub arch: TargetArch,
    pub partners: Vec<PartnerCapabilityRow>,
}

#[derive(Debug, Deserialize)]
pub struct PocSlotsQuery {
    pub date: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct ToggleRequest {
    pub enabled: bool,
}

/// Initialize the headless `AppState` and register all FEM partner integrations.
pub fn init_daemon_app(cfg: &DaemonConfig) -> anyhow::Result<DaemonApp> {
    init_daemon_app_with_instance(cfg, None)
}

/// Initialize the headless `AppState` with optional R23 multi-instance isolation.
pub fn init_daemon_app_with_instance(
    cfg: &DaemonConfig,
    instance_opts: Option<&DaemonInstanceOptions>,
) -> anyhow::Result<DaemonApp> {
    let (resolved_instance, instance_lock, effective_config_dir, effective_log_dir, effective_data) =
        if let Some(id) = instance_opts.and_then(|o| o.instance_id.as_deref()) {
            // Avoid nesting `instances/<id>/instances/<id>` when callers pass
            // `--config-dir <root>/instances/<id>/config`.
            let parent = cfg
                .config_dir
                .parent()
                .map(|p| p.to_path_buf())
                .unwrap_or_else(|| cfg.config_dir.clone());
            let base_root = if parent.file_name().and_then(|n| n.to_str()) == Some(id)
                && parent
                    .parent()
                    .and_then(|p| p.file_name())
                    .and_then(|n| n.to_str())
                    == Some("instances")
            {
                parent
                    .parent()
                    .and_then(|p| p.parent())
                    .map(|p| p.to_path_buf())
                    .unwrap_or(parent)
            } else {
                parent
            };
            let opts = instance_opts.unwrap();
            let rt = crate::instance::InstanceRuntime::initialize(
                &base_root,
                id,
                Some(cfg.config_dir.clone()),
                cfg.data_dir.clone(),
                opts.network.clone(),
                opts.hostname.as_deref(),
            )?;
            let lock = crate::instance::InstanceLock::acquire(&rt.paths.run_dir, &rt.id)?;
            let cfg_dir = rt.paths.config_dir.clone();
            let log_dir = rt.paths.log_dir.clone();
            let data_dir = Some(rt.paths.data_dir.clone());
            (Some(rt), Some(lock), cfg_dir, log_dir, data_dir)
        } else {
            let cfg_dir = cfg.config_dir.clone();
            let log_dir = cfg.config_dir.join("logs");
            (None, None, cfg_dir, log_dir, cfg.data_dir.clone())
        };

    std::fs::create_dir_all(&effective_config_dir)?;
    std::fs::create_dir_all(&effective_log_dir)?;

    let config_store = Arc::new(ConfigStore::new(effective_config_dir.clone(), None));
    let loaded = config_store.get();

    // Respect explicit data_dir override (validated via POSIX/platform rules) or saved storage_dir.
    let effective_storage = effective_data
        .as_ref()
        .map(|p| p.to_string_lossy().into_owned())
        .or_else(|| loaded.storage_dir.clone());
    if let Some(ref custom_dir) = effective_storage {
        let install_dir = std::env::current_exe()
            .ok()
            .and_then(|e| e.parent().map(|d| d.to_path_buf()))
            .unwrap_or_default();
        if let Err(err) =
            crate::storage_location::validate_pure_for_platform(custom_dir, &install_dir)
        {
            warn!(
                path = custom_dir.as_str(),
                reason = %err.platform_message(),
                "Configured data dir failed validation — falling back to default"
            );
            crate::integrations::download::init_storage_root(None);
        } else {
            crate::integrations::download::init_storage_root(Some(custom_dir));
        }
    } else {
        crate::integrations::download::init_storage_root(None);
    }

    // R7: Enable off-chain zero-ALGO mining mode by default on production startups.
    crate::integrations::fryvpn::set_offchain_no_algo_mode(
        crate::integrations::fryvpn::production_offchain_no_algo_default(),
    );

    let (bind_ip, bind_iface) = resolved_instance
        .as_ref()
        .map(|rt| (rt.network.bind_ip, rt.network.bind_interface.as_deref()))
        .unwrap_or((None, None));
    let api_client = Arc::new(
        ApiClient::new_with_network(
            loaded.api_base_url.clone(),
            loaded.effective_api_token(),
            bind_ip,
            bind_iface,
        )
        .unwrap_or_else(|e| {
            warn!(error = %e, "Source-bound HTTP client init failed — falling back to default client");
            ApiClient::new(loaded.api_base_url.clone(), loaded.effective_api_token())
        }),
    );
    let supervisor = Arc::new(Mutex::new(Supervisor::new(effective_log_dir.clone())));
    let poc_cache = Arc::new(PocCache::new(&effective_config_dir));

    let mut reg = IntegrationRegistry::new();
    reg.register(Arc::new(FryVpnIntegration {
        config: config_store.clone(),
        api_client: api_client.clone(),
        supervisor: supervisor.clone(),
        log_dir: effective_log_dir.clone(),
    }));
    reg.register(Arc::new(AemIntegration::default()));
    reg.register(Arc::new(MysteriumIntegration {
        api_client: api_client.clone(),
        config: config_store.clone(),
        supervisor: supervisor.clone(),
        log_dir: effective_log_dir.clone(),
    }));
    reg.register(Arc::new(DiiiscoIntegration {
        api_client: api_client.clone(),
        config: config_store.clone(),
    }));
    reg.register(Arc::new(SpaceAcresIntegration::default()));
    reg.register(Arc::new(TitanIntegration {
        supervisor: supervisor.clone(),
        log_dir: effective_log_dir.clone(),
    }));
    reg.register(Arc::new(IagonIntegration {
        supervisor: supervisor.clone(),
    }));
    reg.register(Arc::new(StorjIntegration));
    reg.register(Arc::new(PawnsIntegration {
        api_client: api_client.clone(),
        config: config_store.clone(),
    }));
    reg.register(Arc::new(SentinelIntegration));

    // H3: Use restore_enabled_states so unknown/retired legacy keys (e.g. "presearch")
    // are never inserted into the live registry.
    reg.restore_enabled_states(&loaded.integrations_enabled);

    let registry = Arc::new(Mutex::new(reg));
    let reporting_status = Arc::new(RwLock::new(ReportingStatus {
        registered: loaded.miner_key.is_some(),
        key_auto_generated_unregistered: loaded.key_auto_generated_unregistered,
        unregistered_key: loaded.key_auto_generated_unregistered,
        ..Default::default()
    }));

    let state = Arc::new(AppState {
        config: config_store,
        registry,
        supervisor,
        api_client,
        cached_base_reward: Arc::new(AtomicU64::new(0)),
        last_health: Arc::new(RwLock::new(HashMap::new())),
        last_integration_error: Arc::new(RwLock::new(HashMap::new())),
        poc_cache,
        cached_reward_config: Arc::new(RwLock::new(None)),
        cached_stake_tiers: Arc::new(RwLock::new(None)),
        cached_verified_status: Arc::new(RwLock::new(None)),
        reporting_status,
        last_token_recovery: Arc::new(RwLock::new(None)),
        pending_enable: Arc::new(RwLock::new(HashSet::new())),
    });

    let (shutdown_tx, _rx) = watch::channel(false);

    Ok(DaemonApp {
        state,
        ui_dir: cfg.ui_dir.clone(),
        dry_run_poc: cfg.dry_run_poc,
        autostart_partners: cfg.autostart_partners,
        instance: resolved_instance,
        _instance_lock: Arc::new(instance_lock),
        shutdown_tx: Arc::new(shutdown_tx),
    })
}

/// Build the Axum HTTP + WebSocket + static UI router.
pub fn build_router(app: DaemonApp) -> Router {
    Router::new()
        .route("/health", get(handle_health))
        .route("/api/health", get(handle_health))
        .route("/api/instance", get(handle_instance))
        .route("/api/capabilities", get(handle_capabilities))
        .route("/api/config", get(handle_config))
        .route("/api/integrations", get(handle_integrations))
        .route(
            "/api/integrations/{id}/toggle",
            post(handle_toggle_integration),
        )
        .route("/api/poc/slots", get(handle_poc_slots))
        .route("/api/reporting", get(handle_reporting))
        .route("/ws", get(handle_ws))
        .route("/", get(handle_ui_root))
        .route("/{*path}", get(handle_ui_asset))
        .with_state(app)
}

async fn handle_health(State(app): State<DaemonApp>) -> Json<HealthResponse> {
    let cfg = app.state.config.get();
    // M4: Snapshot integration Arcs under a short lock and evaluate
    // `check_requirements()` on a blocking thread so the mutex is never held
    // across host probes or tokio worker threads.
    let handles: Vec<Arc<dyn Integration>> = app
        .state
        .registry
        .lock()
        .map(|r| r.list())
        .unwrap_or_default();
    let total = handles.len() as u32;
    let available = tokio::task::spawn_blocking(move || {
        handles
            .iter()
            .filter(|i| i.check_requirements().is_ok())
            .count() as u32
    })
    .await
    .unwrap_or(0);

    let now = chrono::Utc::now();
    let ui_available = tokio::fs::metadata(app.ui_dir.join("index.html"))
        .await
        .map(|m| m.is_file())
        .unwrap_or(false);

    Json(HealthResponse {
        status: "ok",
        service: "fem-daemon",
        version: env!("CARGO_PKG_VERSION"),
        os: std::env::consts::OS,
        arch: std::env::consts::ARCH,
        dry_run_poc: app.dry_run_poc,
        registered: cfg.miner_key.is_some() && cfg.install_id.is_some(),
        miner_key_present: cfg.miner_key.is_some(),
        integrations_total: total,
        integrations_available: available,
        utc_date: utc_date_key(now),
        utc_slot: slot_number_for(now),
        ui_available,
        instance_id: app.instance.as_ref().map(|i| i.id.clone()),
        mac_address: app
            .instance
            .as_ref()
            .map(|i| i.identity.mac_address.clone()),
        bind_ip: app
            .instance
            .as_ref()
            .and_then(|i| i.network.bind_ip.map(|ip| ip.to_string())),
        hostname: app.instance.as_ref().map(|i| i.identity.hostname.clone()),
        keychain_service: app
            .instance
            .as_ref()
            .map(|i| i.identity.keychain_service.clone())
            .unwrap_or_else(|| crate::instance::DEFAULT_KEYCHAIN_SERVICE.to_string()),
    })
}

async fn handle_instance(State(app): State<DaemonApp>) -> Json<InstanceView> {
    if let Some(ref rt) = app.instance {
        Json(InstanceView {
            multi_instance: true,
            instance_id: Some(rt.id.clone()),
            machine_id: Some(rt.identity.machine_id.clone()),
            hardware_uuid: Some(rt.identity.hardware_uuid.clone()),
            hostname: Some(rt.identity.hostname.clone()),
            serial_number: Some(rt.identity.serial_number.clone()),
            telemetry_id: Some(rt.identity.telemetry_id.clone()),
            mac_address: Some(rt.identity.mac_address.clone()),
            bind_ip: rt.network.bind_ip.map(|ip| ip.to_string()),
            bind_interface: rt.network.bind_interface.clone(),
            external_ip: rt.network.external_ip.clone(),
            docker_network: rt.network.docker_network.clone(),
            keychain_service: rt.identity.keychain_service.clone(),
            config_dir: rt.paths.config_dir.to_string_lossy().into_owned(),
            data_dir: rt.paths.data_dir.to_string_lossy().into_owned(),
            ports: rt.ports,
        })
    } else {
        let cfg_dir = app
            .state
            .config
            .primary_path()
            .parent()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        Json(InstanceView {
            multi_instance: false,
            instance_id: None,
            machine_id: None,
            hardware_uuid: None,
            hostname: crate::instance::effective_hostname_for(None),
            serial_number: None,
            telemetry_id: None,
            mac_address: None,
            bind_ip: None,
            bind_interface: None,
            external_ip: None,
            docker_network: None,
            keychain_service: crate::instance::DEFAULT_KEYCHAIN_SERVICE.to_string(),
            config_dir: cfg_dir,
            data_dir: crate::integrations::download::partners_base_dir()
                .to_string_lossy()
                .into_owned(),
            ports: crate::instance::InstancePorts::for_instance(None),
        })
    }
}

async fn handle_capabilities() -> Json<CapabilitiesResponse> {
    let os = TargetOs::current();
    let arch = TargetArch::current();
    Json(CapabilitiesResponse {
        os,
        arch,
        partners: capability_matrix(os, arch),
    })
}

async fn handle_config(State(app): State<DaemonApp>) -> Json<DaemonConfigView> {
    let cfg = app.state.config.get();
    let warning = app.state.config.load_warning();
    Json(DaemonConfigView::from_config(&cfg, warning))
}

async fn handle_integrations(
    State(app): State<DaemonApp>,
) -> Result<Json<Vec<IntegrationStatus>>, (StatusCode, String)> {
    // M4: Snapshot Arc handles + enabled state under a short lock, then drop
    // the lock before running sync probes (`check_requirements`/`installed_version`).
    let snapshot: Vec<(Arc<dyn Integration>, bool)> = {
        let reg = app
            .state
            .registry
            .lock()
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        reg.list()
            .into_iter()
            .map(|i| {
                let en = reg.is_enabled(i.id());
                (i, en)
            })
            .collect()
    };

    let last_health = app
        .state
        .last_health
        .read()
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .clone();
    let last_err = app
        .state
        .last_integration_error
        .read()
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .clone();

    let out = tokio::task::spawn_blocking(move || {
        let mut list = Vec::with_capacity(snapshot.len());
        for (i, enabled) in snapshot {
            let id = i.id().to_string();
            let unavailable_reason = i.check_requirements().err();
            let health = last_health
                .get(&id)
                .cloned()
                .unwrap_or(HealthStatus::Stopped);
            let lifecycle = if !enabled {
                LifecycleState::Disabled
            } else {
                match &health {
                    HealthStatus::Healthy => LifecycleState::Running,
                    HealthStatus::Installing => LifecycleState::Installing,
                    HealthStatus::Starting => LifecycleState::Starting,
                    HealthStatus::Unhealthy(_) => LifecycleState::Unhealthy,
                    HealthStatus::Stopped | HealthStatus::Unknown => LifecycleState::Disabled,
                }
            };
            list.push(IntegrationStatus {
                id: id.clone(),
                display_name: i.display_name().to_string(),
                enabled,
                health,
                lifecycle,
                version: i.installed_version(),
                poc_contribution: 0.0,
                tier: crate::integrations::tier_for(&id),
                requires_docker: i.requires_docker(),
                error: last_err.get(&id).cloned().flatten(),
                unavailable_reason,
            });
        }
        list.sort_by(|a, b| a.id.cmp(&b.id));
        list
    })
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    Ok(Json(out))
}

async fn handle_toggle_integration(
    State(app): State<DaemonApp>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<ToggleRequest>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let integration = {
        let reg = app.state.registry.lock().map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": e.to_string() })),
            )
        })?;
        reg.get(&id).ok_or_else(|| {
            (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({ "error": format!("unknown integration '{id}'") })),
            )
        })?
    };

    if req.enabled {
        let check_target = integration.clone();
        let req_check = tokio::task::spawn_blocking(move || check_target.check_requirements())
            .await
            .map_err(|e| {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({ "error": e.to_string() })),
                )
            })?;
        if let Err(reason) = req_check {
            return Err((
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({
                    "id": id,
                    "enabled": false,
                    "error": reason,
                })),
            ));
        }
    }

    if let Ok(mut reg) = app.state.registry.lock() {
        reg.set_enabled(&id, req.enabled);
    }
    let _ = app.state.config.update(|c| {
        c.integrations_enabled.insert(id.clone(), req.enabled);
    });

    // H3: Drive actual partner lifecycle when not in dry-run mode.
    let mut lifecycle_error: Option<String> = None;
    if !app.dry_run_poc {
        if req.enabled {
            if let Ok(mut map) = app.state.last_health.write() {
                map.insert(id.clone(), HealthStatus::Starting);
            }
            match tokio::time::timeout(Duration::from_secs(60), integration.start_for_user()).await
            {
                Ok(Ok(())) => {
                    let health = integration.health_check().await;
                    if let Ok(mut map) = app.state.last_health.write() {
                        map.insert(id.clone(), health);
                    }
                    if let Ok(mut errs) = app.state.last_integration_error.write() {
                        errs.insert(id.clone(), None);
                    }
                }
                Ok(Err(e)) => {
                    let msg = e.to_string();
                    warn!(integration = %id, error = %msg, "Partner start failed");
                    if let Ok(mut map) = app.state.last_health.write() {
                        map.insert(id.clone(), HealthStatus::Unhealthy(msg.clone()));
                    }
                    if let Ok(mut errs) = app.state.last_integration_error.write() {
                        errs.insert(id.clone(), Some(msg.clone()));
                    }
                    lifecycle_error = Some(msg);
                }
                Err(_) => {
                    let msg = format!("Timed out starting {id}");
                    warn!(integration = %id, "{msg}");
                    if let Ok(mut map) = app.state.last_health.write() {
                        map.insert(id.clone(), HealthStatus::Unhealthy(msg.clone()));
                    }
                    if let Ok(mut errs) = app.state.last_integration_error.write() {
                        errs.insert(id.clone(), Some(msg.clone()));
                    }
                    lifecycle_error = Some(msg);
                }
            }
        } else {
            if let Err(e) =
                tokio::time::timeout(Duration::from_secs(30), integration.stop_for_disable()).await
            {
                warn!(integration = %id, error = %e, "Partner disable stop timed out");
            }
            if let Ok(mut map) = app.state.last_health.write() {
                map.insert(id.clone(), HealthStatus::Stopped);
            }
            if let Ok(mut errs) = app.state.last_integration_error.write() {
                errs.insert(id.clone(), None);
            }
        }
    }

    Ok(Json(serde_json::json!({
        "id": id,
        "enabled": req.enabled,
        "error": lifecycle_error,
    })))
}

async fn handle_poc_slots(
    State(app): State<DaemonApp>,
    Query(q): Query<PocSlotsQuery>,
) -> Result<Json<Vec<crate::poc::PocSlot>>, (StatusCode, String)> {
    // C1: Strictly validate YYYY-MM-DD before touching the filesystem.
    if let Some(ref date) = q.date {
        if !PocCache::is_valid_utc_date_key(date) {
            return Err((
                StatusCode::BAD_REQUEST,
                "invalid date parameter: expected YYYY-MM-DD".to_string(),
            ));
        }
    }
    load_poc_slots_for_date(&app.state.poc_cache, q.date)
        .map(Json)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))
}

async fn handle_reporting(
    State(app): State<DaemonApp>,
) -> Result<Json<ReportingStatus>, (StatusCode, String)> {
    app.state
        .reporting_status
        .read()
        .map(|s| Json(s.clone()))
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))
}

async fn handle_ws(State(app): State<DaemonApp>, ws: WebSocketUpgrade) -> Response {
    let shutdown_rx = app.subscribe_shutdown();
    ws.on_upgrade(move |socket| handle_ws_socket(socket, shutdown_rx))
}

async fn handle_ws_socket(mut socket: WebSocket, mut shutdown_rx: watch::Receiver<bool>) {
    if *shutdown_rx.borrow() {
        let _ = socket.send(Message::Close(None)).await;
        return;
    }

    let hello = serde_json::json!({
        "event": "connected",
        "payload": {
            "service": "fem-daemon",
            "version": env!("CARGO_PKG_VERSION"),
            "os": std::env::consts::OS,
            "arch": std::env::consts::ARCH,
        },
        "timestamp": chrono::Utc::now().to_rfc3339(),
    });
    if socket
        .send(Message::Text(hello.to_string().into()))
        .await
        .is_err()
    {
        return;
    }

    let mut rx = crate::events::subscribe();
    loop {
        tokio::select! {
            // H1: Exit promptly on daemon shutdown so graceful shutdown never hangs.
            res = shutdown_rx.changed() => {
                if res.is_err() || *shutdown_rx.borrow() {
                    let _ = socket.send(Message::Close(None)).await;
                    break;
                }
            }
            evt = rx.recv() => {
                match evt {
                    Ok(ev) => {
                        if let Ok(text) = serde_json::to_string(&ev) {
                            if socket.send(Message::Text(text.into())).await.is_err() {
                                break;
                            }
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
            incoming = socket.recv() => {
                match incoming {
                    Some(Ok(Message::Ping(data))) => {
                        if socket.send(Message::Pong(data)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Err(_)) => break,
                    _ => {}
                }
            }
        }
    }
}

async fn handle_ui_root(State(app): State<DaemonApp>) -> Response {
    serve_ui_file(&app.ui_dir, "index.html").await
}

async fn handle_ui_asset(
    State(app): State<DaemonApp>,
    AxumPath(path): AxumPath<String>,
) -> Response {
    let trimmed = path.trim_start_matches('/');
    if trimmed.is_empty() {
        return serve_ui_file(&app.ui_dir, "index.html").await;
    }
    if !is_safe_relative_asset_path(trimmed) {
        return (StatusCode::BAD_REQUEST, "Invalid asset path").into_response();
    }
    let candidate = app.ui_dir.join(trimmed);
    if tokio::fs::metadata(&candidate)
        .await
        .map(|m| m.is_file())
        .unwrap_or(false)
    {
        return serve_ui_file(&app.ui_dir, trimmed).await;
    }
    // SPA fallback for top-level routes only (not missing /assets/* or /api/*)
    if !trimmed.starts_with("assets/") && !trimmed.starts_with("api/") && !trimmed.contains('.') {
        return serve_ui_file(&app.ui_dir, "index.html").await;
    }
    (StatusCode::NOT_FOUND, "Not found").into_response()
}

pub fn is_safe_relative_asset_path(rel: &str) -> bool {
    if rel.contains('\0') || rel.contains('\\') {
        return false;
    }
    let p = Path::new(rel);
    if p.is_absolute() {
        return false;
    }
    for comp in p.components() {
        match comp {
            Component::Normal(_) => {}
            _ => return false,
        }
    }
    true
}

fn content_type_for(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("html") => "text/html; charset=utf-8",
        Some("js") | Some("mjs") => "application/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("ico") => "image/x-icon",
        Some("json") => "application/json; charset=utf-8",
        Some("otf") => "font/otf",
        Some("woff2") => "font/woff2",
        Some("woff") => "font/woff",
        _ => "application/octet-stream",
    }
}

async fn serve_ui_file(ui_dir: &Path, rel: &str) -> Response {
    if !is_safe_relative_asset_path(rel) {
        return (StatusCode::BAD_REQUEST, "Invalid asset path").into_response();
    }
    let Ok(root_canon) = tokio::fs::canonicalize(ui_dir).await else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            "UI assets directory not present (build frontend with `npm run build`)",
        )
            .into_response();
    };
    let candidate = root_canon.join(rel);
    let Ok(file_canon) = tokio::fs::canonicalize(&candidate).await else {
        return (StatusCode::NOT_FOUND, "Not found").into_response();
    };
    if !file_canon.starts_with(&root_canon) {
        return (StatusCode::FORBIDDEN, "Forbidden").into_response();
    }
    match tokio::fs::read(&file_canon).await {
        Ok(bytes) => (
            StatusCode::OK,
            [(header::CONTENT_TYPE, content_type_for(&file_canon))],
            bytes,
        )
            .into_response(),
        Err(_) => (StatusCode::NOT_FOUND, "Not found").into_response(),
    }
}

/// H3: Auto-start saved & platform-supported partners on boot when
/// `autostart_partners && !dry_run_poc`, plus periodic health refresh.
pub fn spawn_partner_lifecycle_tasks(app: DaemonApp) -> Option<tokio::task::JoinHandle<()>> {
    if !app.autostart_partners || app.dry_run_poc {
        return None;
    }
    Some(tokio::spawn(async move {
        let mut shutdown_rx = app.subscribe_shutdown();
        let enabled_partners: Vec<Arc<dyn Integration>> = app
            .state
            .registry
            .lock()
            .map(|reg| {
                reg.list()
                    .into_iter()
                    .filter(|i| reg.is_enabled(i.id()))
                    .collect()
            })
            .unwrap_or_default();

        for integration in enabled_partners {
            let id = integration.id().to_string();
            let check_target = integration.clone();
            let eligible = tokio::task::spawn_blocking(move || check_target.check_requirements())
                .await
                .unwrap_or_else(|e| Err(e.to_string()));
            if let Err(reason) = eligible {
                warn!(integration = %id, reason = %reason, "Skipping partner autostart (unsupported/requirements unmet)");
                continue;
            }
            if let Ok(mut map) = app.state.last_health.write() {
                map.insert(id.clone(), HealthStatus::Starting);
            }
            match tokio::time::timeout(Duration::from_secs(60), integration.start()).await {
                Ok(Ok(())) => {
                    let health = integration.health_check().await;
                    if let Ok(mut map) = app.state.last_health.write() {
                        map.insert(id.clone(), health);
                    }
                    info!(integration = %id, "Auto-started partner");
                }
                Ok(Err(e)) => {
                    warn!(integration = %id, error = %e, "Partner autostart failed");
                    if let Ok(mut map) = app.state.last_health.write() {
                        map.insert(id.clone(), HealthStatus::Unhealthy(e.to_string()));
                    }
                }
                Err(_) => {
                    warn!(integration = %id, "Partner autostart timed out");
                    if let Ok(mut map) = app.state.last_health.write() {
                        map.insert(
                            id.clone(),
                            HealthStatus::Unhealthy("Autostart timed out".to_string()),
                        );
                    }
                }
            }
        }

        let mut interval = tokio::time::interval(Duration::from_secs(30));
        loop {
            tokio::select! {
                res = shutdown_rx.changed() => {
                    if res.is_err() || *shutdown_rx.borrow() {
                        break;
                    }
                }
                _ = interval.tick() => {
                    let health_map = compute_health_map(&app.state.registry);
                    if let Ok(mut map) = app.state.last_health.write() {
                        for (id, status) in health_map {
                            map.insert(id, status);
                        }
                    }
                }
            }
        }
    }))
}

/// Spawn the headless PoC reporting loop (R6 UTC + 2xx-ack gated, respecting
/// `dry_run_poc` so QA/test instances NEVER touch live payout pipelines).
pub fn spawn_poc_loop(app: DaemonApp) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut shutdown_rx = app.subscribe_shutdown();
        let mut interval = tokio::time::interval(Duration::from_secs(60));
        let mut retry_queue = PocRetryQueue::new();

        loop {
            tokio::select! {
                res = shutdown_rx.changed() => {
                    if res.is_err() || *shutdown_rx.borrow() {
                        break;
                    }
                }
                _ = interval.tick() => {}
            }

            let cfg = app.state.config.get();
            let tick_at = chrono::Utc::now();

            if app.dry_run_poc {
                let key_label = cfg
                    .miner_key
                    .as_deref()
                    .unwrap_or("FEM-DRY-RUN-UNREGISTERED");
                let health_map = compute_health_map(&app.state.registry);
                let (doc, available_count) = {
                    let reg = app.state.registry.lock().unwrap();
                    let avail = reg.available_count();
                    let d = build_poc_doc_at(key_label, &reg, &health_map, tick_at);
                    (d, avail)
                };
                // L1: Log actual available_count (not total_count).
                info!(
                    dry_run_poc = true,
                    utc_date = %utc_date_key(tick_at),
                    slot = doc.slots.first().map(|s| s.slot_number).unwrap_or(0),
                    available = available_count,
                    total = doc.total_count,
                    active = doc.active_count,
                    "Dry-run PoC tick evaluated (no live PUT sent)"
                );
                if let Ok(mut st) = app.state.reporting_status.write() {
                    st.last_tick_at = Some(tick_at.to_rfc3339());
                }
                let snapshot = app.state.reporting_status.read().unwrap().clone();
                crate::events::emit("reporting-status", snapshot);
                continue;
            }

            let Some(ref key) = cfg.miner_key else {
                continue;
            };

            let health_map = compute_health_map(&app.state.registry);
            let doc = {
                let reg = app.state.registry.lock().unwrap();
                build_poc_doc_at(key, &reg, &health_map, tick_at)
            };
            let wrapped = PocDocumentWrapper { document: doc };
            let poc_result = app
                .state
                .api_client
                .put_json_text(&format!("/PoC/{}/hardware", key), &wrapped)
                .await;
            let verdict = classify_poc_response(&poc_result);

            if let Ok(mut st) = app.state.reporting_status.write() {
                st.registered = true;
                st.last_tick_at = Some(tick_at.to_rfc3339());
                if verdict.accepted {
                    st.last_poc_ok_at = Some(tick_at.to_rfc3339());
                    st.last_poc_error = None;
                    st.consecutive_poc_failures = 0;
                    st.unregistered_key = false;
                    st.unregistered_key_reason = None;
                } else if verdict.unregistered_key {
                    st.unregistered_key = true;
                    st.unregistered_key_reason = verdict.unregistered_key_reason.clone();
                    st.last_poc_error = verdict.unregistered_key_reason.clone();
                    st.consecutive_poc_failures = st.consecutive_poc_failures.saturating_add(1);
                    warn!(reason = ?verdict.unregistered_key_reason, "PoC rejected: unregistered miner key");
                } else if let Err(ref e) = poc_result {
                    st.last_poc_error = Some(e.to_string());
                    st.consecutive_poc_failures = st.consecutive_poc_failures.saturating_add(1);
                    warn!(error = %e, failures = st.consecutive_poc_failures, "PoC submission failed");
                } else {
                    // H2: Record explicit 2xx rejection reason & failure counter.
                    let reason = verdict
                        .rejection_reason
                        .clone()
                        .unwrap_or_else(|| "PoC submission rejected by backend".to_string());
                    st.last_poc_error = Some(reason.clone());
                    st.consecutive_poc_failures = st.consecutive_poc_failures.saturating_add(1);
                    warn!(reason = %reason, failures = st.consecutive_poc_failures, "PoC submission rejected in 2xx response");
                }
            }

            if let Some(slot) = wrapped.document.slots.first() {
                if let Err(e) =
                    record_poc_slot_if_accepted_at(&app.state.poc_cache, tick_at, slot, &verdict)
                {
                    warn!(error = %e, "PoC slot cache append failed");
                }
            }

            let today = utc_date_key(tick_at);
            if !verdict.accepted {
                if !verdict.unregistered_key {
                    let slot_number = wrapped
                        .document
                        .slots
                        .first()
                        .map(|s| s.slot_number)
                        .unwrap_or_else(|| slot_number_for(tick_at));
                    retry_queue.push(&today, slot_number, wrapped.document.clone());
                }
            } else if !retry_queue.is_empty() {
                // M1: Preserve ALL remaining entries in the popped batch on first failure.
                let batch = retry_queue.take_batch(&today, 12);
                let mut batch_iter = batch.into_iter();
                while let Some(entry) = batch_iter.next() {
                    let rewrapped = PocDocumentWrapper {
                        document: entry.doc.clone(),
                    };
                    let retry_res = app
                        .state
                        .api_client
                        .put_json_text(&format!("/PoC/{}/hardware", key), &rewrapped)
                        .await;
                    let retry_verdict = if let Some(slot) = entry.doc.slots.first() {
                        record_backlog_slot_if_accepted(
                            &app.state.poc_cache,
                            &entry.utc_date,
                            slot,
                            &retry_res,
                        )
                        .unwrap_or_else(|_| classify_poc_response(&retry_res))
                    } else {
                        classify_poc_response(&retry_res)
                    };
                    if !retry_verdict.accepted {
                        if !retry_verdict.unregistered_key {
                            retry_queue.requeue(entry);
                        }
                        for remaining in batch_iter {
                            retry_queue.requeue(remaining);
                        }
                        break;
                    }
                }
            }

            // Refresh /versions/FEM?platform=linux
            if let Ok(info) = crate::api::versions::check_version(
                &app.state.api_client,
                "FEM",
                std::env::consts::OS,
            )
            .await
            {
                if let Some(br) = info
                    .base_reward
                    .map(crate::commands::rewards::sanitize_non_negative)
                    .filter(|v| *v > 0.0)
                {
                    app.state
                        .cached_base_reward
                        .store(br.to_bits(), Ordering::Relaxed);
                }
                if let Some(rc) = crate::commands::rewards::build_reward_config_from_version(&info)
                {
                    if let Ok(mut guard) = app.state.cached_reward_config.write() {
                        *guard = Some(rc);
                    }
                }
            }

            let snapshot = app.state.reporting_status.read().unwrap().clone();
            crate::events::emit("reporting-status", snapshot);
        }
    })
}

/// H1: Gracefully stop enabled integrations concurrently under a bounded total
/// timeout, then shut down managed supervisor processes.
pub async fn shutdown_daemon(app: &DaemonApp) {
    app.trigger_shutdown();
    let enabled: Vec<Arc<dyn Integration>> = match app.state.registry.lock() {
        Ok(reg) => reg
            .list()
            .into_iter()
            .filter(|i| reg.is_enabled(i.id()))
            .collect(),
        Err(_) => Vec::new(),
    };
    if !enabled.is_empty() {
        let mut set = tokio::task::JoinSet::new();
        for integration in enabled {
            set.spawn(async move {
                let id = integration.id().to_string();
                match integration.stop_for_exit().await {
                    Ok(()) => info!(integration = %id, "Stopped integration gracefully"),
                    Err(e) => warn!(integration = %id, error = %e, "Graceful stop error"),
                }
            });
        }
        let _ = tokio::time::timeout(Duration::from_secs(10), async move {
            while set.join_next().await.is_some() {}
        })
        .await;
    }
    if let Ok(mut sup) = app.state.supervisor.lock() {
        sup.shutdown();
    }
}
