pub mod migrate;
pub mod miner_key;
pub mod store;
pub mod wallet;

#[cfg(test)]
mod preservation_tests;
#[cfg(test)]
mod schema_migration_tests;
#[cfg(test)]
mod version_upgrade_tests;

use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FemConfig {
    pub miner_key: Option<String>,
    pub wallet_address: Option<String>,
    #[serde(default)]
    pub install_id: Option<String>,
    #[serde(default)]
    pub initial_setup_done: bool,
    /// B5: `#[serde(default)]` because a config that is merely MISSING this key
    /// must not fail the whole parse — a parse failure is quarantined and the
    /// device resets to `FemConfig::default()`, losing the miner key. That
    /// contradicts `ConfigStore`'s own stated design, which `storage_location.rs`
    /// spells out: "a load must never fail".
    ///
    /// `serialize_with` because this is a std `HashMap`, whose iteration order
    /// is seeded per instance — without it, two saves of the same logical
    /// config write different byte sequences, so "migrate twice -> identical"
    /// cannot hold and every write churns the file.
    #[serde(default, serialize_with = "ordered_map")]
    pub integrations_enabled: HashMap<String, bool>,
    #[serde(default, serialize_with = "ordered_map")]
    pub integration_versions: HashMap<String, String>,
    /// B5: same reason as `integrations_enabled` — an absent key must fill the
    /// default rather than reject the config. The literal lives in
    /// `default_api_base_url` so `Default` and serde cannot drift apart.
    #[serde(default = "default_api_base_url")]
    pub api_base_url: String,
    #[serde(skip_serializing, default = "default_api_token")]
    pub api_token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_name: Option<String>,
    #[serde(default = "default_true")]
    pub start_on_boot: bool,
    #[serde(default = "default_true")]
    pub minimize_to_tray: bool,
    #[serde(default = "default_true")]
    pub auto_update: bool,
    #[serde(default = "default_true")]
    pub notifications: bool,
    #[serde(default)]
    pub myst_lan_override: bool,
    /// BUG 11/12: the app version this device last reported to the server
    /// via `attempt_version_change_heartbeat`. `#[serde(default)]` so a
    /// config saved by an older build (which never had this field) loads as
    /// `None`, which itself forces one immediate report on the next launch
    /// rather than silently staying stale.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_reported_version: Option<String>,
    /// BUG 1/2 (part d): the app version for which the one-time elevated
    /// Defender-exclusion + frynode-firewall hardening setup last completed
    /// successfully. `None`/a stale version means it should run again — once
    /// per version, not once per launch, so a declined UAC prompt does not
    /// re-nag on every single startup.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hardening_applied_version: Option<String>,
    /// A2: hash of the hardening recipe that last completed (or was verified
    /// intact). A changed recipe re-prompts; an unchanged one does not, even on
    /// a new app version. `None` for a config saved before this field existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hardening_recipe_sha: Option<String>,
    /// BUG 1/4: root directory for partner binaries, installers and partner
    /// data (Space Acres plots, Iagon's node config). `None` — the only value
    /// any existing install has — means the historic
    /// `%APPDATA%\FryEdgeMiner\partners` location, so an upgrade is a
    /// byte-for-byte no-op: `skip_serializing_if` means the key is never even
    /// written until the user chooses a location.
    ///
    /// Stored as the RAW user-entered path; `storage_location::storage_root_for`
    /// appends the fixed `FryEdgeMiner\partners` leaf and
    /// `download::init_storage_root` validates it once at startup, falling back
    /// to the default on any problem.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage_dir: Option<String>,
    /// Commit 3: the `install_id` a half-registered device is currently trying
    /// to register under.
    ///
    /// `upsert_installation` on hardwareapi is keyed on `{miner_key, install_id}`,
    /// so a fresh id per retry creates a NEW document every time. Now that the
    /// reconciler runs on the 60s PoC tick rather than only at startup, a lost
    /// response would otherwise accrue one orphan installation row per retry,
    /// per device, indefinitely. Holding the id here makes every retry
    /// re-upsert the same row. Cleared once registration completes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_install_id: Option<String>,
    /// User-facing debug logging. OFF by default: no device changes behaviour
    /// until someone opts in from Settings.
    ///
    /// When on, FEM writes a scrubbed, DEBUG-and-above copy of its log stream
    /// to `<app_log_dir>/debug-logs/` for the user to hand to support.
    #[serde(default)]
    pub debug_logging_enabled: bool,
    /// R39: true when FryHub migration fell back to generating a fresh FEM- key
    /// without a verified legacy key file. Skipped when false so upgrades remain
    /// byte-identical for existing configs (`schema_migration_tests`).
    #[serde(default, skip_serializing_if = "is_false")]
    pub key_auto_generated_unregistered: bool,
    /// R40: all sibling legacy keys detected on this PC during migration (e.g.,
    /// RDN + AEM/Olostep + BM) so none are silently dropped.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub linked_legacy_keys: Vec<String>,
    /// R8: RFC3339 timestamp of the last automatic background lease renewal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_lease_renewed_at: Option<String>,
    /// R8: RFC3339 timestamp of the last automatic per-device token renewal/rotation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_token_renewed_at: Option<String>,
    /// B3: every key in fem_config.json this build does not recognise.
    ///
    /// `ConfigStore` saves by serializing this whole struct over the file, so
    /// without this catch-all anything serde skipped on load was destroyed the
    /// next time any setting changed. Named fields are matched first, so
    /// `api_token` (skip_serializing) is still consumed by its own field and
    /// can never be resurrected into the saved file through here.
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

impl FemConfig {
    pub fn effective_api_token(&self) -> String {
        self.device_token
            .clone()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| self.api_token.clone())
    }
}

fn default_true() -> bool {
    true
}

fn is_false(v: &bool) -> bool {
    !*v
}

fn default_api_base_url() -> String {
    "https://hardwareapi.frynetworks.com".to_string()
}

/// B5: serialise a `HashMap` in key order.
///
/// std's `RandomState` seeds every `HashMap` instance differently, so two
/// independently-deserialised copies of the same config serialise their entries
/// in different orders. `save_to_disk` re-serialises the WHOLE struct on every
/// `update()`, so that nondeterminism reaches the file: gratuitous churn, noisy
/// device-to-device diffs, and an idempotency requirement that cannot hold.
/// Collecting into a `BTreeMap` for serialisation only — the field type, the
/// in-memory value and every call site are unchanged, so the IPC surface in
/// `commands::settings` does not move.
fn ordered_map<S, V>(map: &HashMap<String, V>, serializer: S) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
    V: Serialize,
{
    map.iter()
        .collect::<std::collections::BTreeMap<_, _>>()
        .serialize(serializer)
}

/// No shared token is baked in or read from the environment: the client
/// authenticates with its own per-device token only.
fn default_api_token() -> String {
    String::new()
}

impl Default for FemConfig {
    fn default() -> Self {
        Self {
            miner_key: None,
            wallet_address: None,
            install_id: None,
            initial_setup_done: false,
            integrations_enabled: HashMap::new(),
            integration_versions: HashMap::new(),
            api_base_url: default_api_base_url(),
            api_token: default_api_token(),
            device_token: None,
            device_name: None,
            start_on_boot: true,
            minimize_to_tray: true,
            auto_update: true,
            notifications: true,
            myst_lan_override: false,
            last_reported_version: None,
            hardening_applied_version: None,
            hardening_recipe_sha: None,
            storage_dir: None,
            pending_install_id: None,
            debug_logging_enabled: false,
            key_auto_generated_unregistered: false,
            linked_legacy_keys: Vec::new(),
            last_lease_renewed_at: None,
            last_token_renewed_at: None,
            extra: serde_json::Map::new(),
        }
    }
}
