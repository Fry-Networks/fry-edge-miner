//! `fem_core`: Headless core library shared by the Tauri desktop binary
//! (`fry-edge-miner`) and the cross-platform Linux/Docker daemon (`fem-daemon`).

pub mod api;
pub mod commands;
pub mod config;
#[cfg(feature = "daemon")]
pub mod daemon;
pub mod docker_watcher;
pub mod elevation_gate;
pub mod events;
pub mod instance;
pub mod integrations;
pub mod logging;
pub mod migration;
pub mod poc;
pub mod security_setup;
pub mod storage_location;
pub mod supervisor;
pub mod system_info;
pub mod updater_auto;

use std::collections::{HashMap, HashSet};
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex, RwLock};

use api::client::ApiClient;
use config::store::ConfigStore;
use integrations::{HealthStatus, IntegrationRegistry};
use poc::cache::PocCache;
use supervisor::Supervisor;

/// Shared application state used by both desktop (`fry-edge-miner`) and
/// headless daemon (`fem-daemon`). Zero Tauri types.
pub struct AppState {
    pub config: Arc<ConfigStore>,
    pub registry: Arc<Mutex<IntegrationRegistry>>,
    pub supervisor: Arc<Mutex<Supervisor>>,
    pub api_client: Arc<ApiClient>,
    pub cached_base_reward: Arc<AtomicU64>,
    pub last_health: Arc<RwLock<HashMap<String, HealthStatus>>>,
    pub last_integration_error: Arc<RwLock<HashMap<String, Option<String>>>>,
    pub poc_cache: Arc<PocCache>,
    pub cached_reward_config: Arc<RwLock<Option<api::types::RewardConfig>>>,
    pub cached_stake_tiers: Arc<RwLock<Option<HashMap<String, api::types::StakeTier>>>>,
    pub cached_verified_status: Arc<RwLock<Option<api::types::VerifiedStatus>>>,
    pub reporting_status: Arc<RwLock<api::types::ReportingStatus>>,
    pub last_token_recovery: Arc<RwLock<Option<std::time::Instant>>>,
    pub pending_enable: Arc<RwLock<HashSet<String>>>,
}
