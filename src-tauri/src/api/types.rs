use serde::{Deserialize, Serialize};
use std::collections::HashMap;

// --- Reward Token (FRY 2.0 simultaneous multi-token mining) ---

#[derive(Deserialize)]
#[serde(untagged)]
enum AsaIdRepr {
    Str(String),
    U64(u64),
    I64(i64),
    F64(f64),
}

fn parse_asa_id_repr(repr: Option<AsaIdRepr>) -> Option<String> {
    match repr {
        Some(AsaIdRepr::Str(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        }
        Some(AsaIdRepr::U64(n)) => Some(n.to_string()),
        Some(AsaIdRepr::I64(n)) if n >= 0 => Some(n.to_string()),
        Some(AsaIdRepr::F64(f))
            if f.is_finite()
                && !f.is_sign_negative()
                && f <= ((1u64 << 53) - 1) as f64
                && f.fract() == 0.0 =>
        {
            Some((f as u64).to_string())
        }
        _ => None,
    }
}

fn deserialize_asa_id<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(parse_asa_id_repr(Option::<AsaIdRepr>::deserialize(deserializer)?).unwrap_or_default())
}

fn deserialize_opt_asa_id<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(parse_asa_id_repr(Option::<AsaIdRepr>::deserialize(
        deserializer,
    )?))
}

fn deserialize_null_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    T: Default + Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RewardToken {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub name: String,
    #[serde(default, deserialize_with = "deserialize_asa_id")]
    pub asa_id: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub amount: f64,
}

// --- Version ---

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VersionInfo {
    pub software_version_needed: Option<String>,
    pub poc_version_needed: Option<String>,
    pub limit: Option<u32>,
    pub multiplier_base: Option<f64>,
    pub multiplier_per_tool: Option<f64>,
    pub base_reward: Option<f64>,
    // Reward config from PoC.versions (single source of truth)
    #[serde(default)]
    pub reward_amount: Option<f64>,
    #[serde(default, deserialize_with = "deserialize_opt_asa_id")]
    pub reward_token_asa_id: Option<String>,
    #[serde(default)]
    pub reward_token_name: Option<String>,
    /// Optional multi-token reward list for FRY 2.0 simultaneous mining (fNODE, fVPN, tFRY).
    #[serde(default)]
    pub reward_tokens: Option<Vec<RewardToken>>,
    #[serde(default)]
    pub stake_tiers: Option<HashMap<String, StakeTier>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StakeTier {
    pub multiplier: f64,
    pub label: String,
}

// --- Verified status (matches hardwareapi GET /credentials/{key}/verified) ---

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VerifiedStatus {
    pub miner_key: String,
    pub verified: bool,
    #[serde(default)]
    pub staked: Option<StakedInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StakedInfo {
    #[serde(rename = "type")]
    pub stake_type: Option<String>,
    pub amount: Option<f64>,
}

// --- Installation (matches server InstallationHeartbeat, models.py) ---

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstallationHeartbeat {
    pub miner_key: String,
    pub install_id: String,
    #[serde(rename = "minerCode", skip_serializing_if = "Option::is_none")]
    pub miner_code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub software_version_installed: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub poc_version_installed: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hostname: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub os: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_installed: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device_name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MultiInstanceHeartbeat {
    #[serde(flatten)]
    pub heartbeat: InstallationHeartbeat,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hardware_uuid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mac_address: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub serial_number: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub telemetry_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bind_ip: Option<String>,
}

impl MultiInstanceHeartbeat {
    pub fn from_heartbeat(
        heartbeat: &InstallationHeartbeat,
        instance: Option<&crate::instance::InstanceRuntime>,
    ) -> Self {
        match instance {
            Some(rt) => Self {
                heartbeat: heartbeat.clone(),
                instance_id: Some(rt.id.clone()),
                machine_id: Some(rt.identity.machine_id.clone()),
                hardware_uuid: Some(rt.identity.hardware_uuid.clone()),
                mac_address: Some(rt.identity.mac_address.clone()),
                serial_number: Some(rt.identity.serial_number.clone()),
                telemetry_id: Some(rt.identity.telemetry_id.clone()),
                bind_ip: rt.network.bind_ip.map(|ip| ip.to_string()),
            },
            None => Self {
                heartbeat: heartbeat.clone(),
                instance_id: None,
                machine_id: None,
                hardware_uuid: None,
                mac_address: None,
                serial_number: None,
                telemetry_id: None,
                bind_ip: None,
            },
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegistrationResponse {
    pub status: String,
    #[serde(default)]
    pub device_token: Option<String>,
}

// --- Lease (matches server LeaseAction + LeaseResponse, models.py) ---

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LeaseAction {
    pub lease_seconds: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub external_ip: Option<String>,
}

impl Default for LeaseAction {
    fn default() -> Self {
        Self {
            lease_seconds: 900,
            external_ip: crate::instance::effective_external_ip(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LeaseResponse {
    pub granted: bool,
    #[serde(default)]
    pub expires_at: Option<String>,
    #[serde(default)]
    pub holder_install_id: Option<String>,
    #[serde(default)]
    pub ttl_seconds: Option<i64>,
    #[serde(default)]
    pub error_code: Option<String>,
}

// --- PoC Document Wrapper (matches server HardwareDocument, models.py:341) ---

#[derive(Debug, Serialize)]
pub struct PocDocumentWrapper {
    pub document: ApiPocHardwareDoc,
}

// --- Credentials ---

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CredentialInfo {
    pub miner_key: String,
    #[serde(default)]
    pub credentials: Option<HashMap<String, serde_json::Value>>,
    #[serde(default)]
    pub algo_address: Option<String>,
    #[serde(default)]
    pub algo_mnemonic: Option<String>,
    #[serde(default)]
    pub mystnodes_user_token: Option<String>,
    /// Fry Networks' own Pawns.app account, shared by every device and
    /// released only to a caller holding this device's own token. Device
    /// owners never hold or enter Pawns credentials.
    #[serde(default)]
    pub pawns_account_email: Option<String>,
    #[serde(default)]
    pub pawns_account_password: Option<String>,
    #[serde(default)]
    pub diiisco_bearer_token: Option<String>,
}

// --- IP Status ---

#[allow(dead_code)] // Pre-built: used by future API endpoints
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IpStatus {
    pub external_ip: String,
    pub installations_by_type: HashMap<String, u32>,
}

// --- Supported Miners ---

#[allow(dead_code)] // Pre-built: used by future API endpoints
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SupportedMiner {
    pub code: String,
    pub name: String,
    pub category: String,
}

// --- PoC Hardware (API-facing) ---

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiPocSlot {
    pub slot_number: u32,
    pub data: bool,
    pub online: bool,
    pub mac_match: bool,
    pub pol: bool,
    pub poi: bool,
    pub poa: bool,
    pub tools_active: Vec<String>,
    pub tools_count: u32,
    pub multiplier: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiIntegrationStatus {
    pub enabled: bool,
    pub healthy: bool,
    pub version: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiPocHardwareDoc {
    pub miner_key: String,
    pub miner_type: String,
    pub integrations: HashMap<String, ApiIntegrationStatus>,
    pub active_count: u32,
    pub total_count: u32,
    pub proportion: f64,
    pub slots: Vec<ApiPocSlot>,
    // hardwareapi's eligibility gate fail-closes without software.poc_version_installed;
    // Option + default keeps old persisted retry-queue entries deserializable.
    #[serde(default)]
    pub software: Option<ApiSoftwareInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiSoftwareInfo {
    pub os: String,
    pub poc_version_installed: String,
    pub software_version_installed: String,
}

// --- Miner Profile ---

#[allow(dead_code)] // Pre-built: used by future API endpoints
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MinerProfile {
    pub miner_key: String,
    #[serde(default)]
    pub installations: Vec<serde_json::Value>,
}

// --- Reward product config (matches hardwareapi GET /products/{key}) ---

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RewardConfig {
    pub key: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub reward_amount: f64,
    #[serde(default, deserialize_with = "deserialize_asa_id")]
    pub reward_token_asa_id: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub reward_token_name: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub reward_tokens: Vec<RewardToken>,
    #[serde(default, deserialize_with = "deserialize_asa_id")]
    pub stake_token_asa_id: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub stake_token_name: String,
}

/// Live PoC/lease reporting health, surfaced to the UI (B2 + R39).
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct ReportingStatus {
    pub registered: bool,
    pub last_tick_at: Option<String>,
    pub last_poc_ok_at: Option<String>,
    pub last_poc_error: Option<String>,
    pub consecutive_poc_failures: u32,
    pub lease_active: bool,
    pub lease_error: Option<String>,
    /// R39: true when backend rejected this key as unregistered (403/404 or
    /// JSON `{"registered": false}` / `"UNREGISTERED_KEY"`), or when migration
    /// auto-generated a temporary unregistered FEM key.
    #[serde(default)]
    pub unregistered_key: bool,
    #[serde(default)]
    pub unregistered_key_reason: Option<String>,
    #[serde(default)]
    pub key_auto_generated_unregistered: bool,
}
