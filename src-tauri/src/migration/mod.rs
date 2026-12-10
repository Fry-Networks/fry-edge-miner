use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tracing::info;

use crate::config::miner_key;

#[cfg(windows)]
const FRYHUB_DATA_DIR: &str = "C:/ProgramData/FryNetworks";

#[cfg_attr(not(windows), allow(dead_code))]
const MINER_PREFIXES: &[(&str, &str)] = &[
    ("AEM", "AEM Miner"),
    ("BM", "Bandwidth Miner"),
    ("RDN", "Compute Node"),
    ("SDN", "Storage Decentralization Node"),
    ("SVN", "Storage Validator Node"),
    ("HWM", "Hardware Weather Miner"),
    ("IDM", "Indoor Decibel Miner"),
    ("ODM", "Outdoor Decibel Miner"),
    ("ISM", "Indoor Satellite Miner"),
    ("OSM", "Outdoor Satellite Miner"),
];

/// Map from old FryHub miner type to FEM integration IDs
fn map_type_to_integrations(miner_type: &str) -> Vec<&'static str> {
    match miner_type {
        "AEM" => vec!["aem"],
        "BM" => vec!["mysterium"],
        // Presearch removed 2026-07 (project shut down) — RDN now maps to diiisco only.
        "RDN" => vec!["diiisco"],
        "SDN" | "SVN" => vec!["space_acres"],
        _ => vec![],
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DetectedMinerKey {
    pub key: String,
    pub miner_type: String,
    pub display_name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FryHubInstallation {
    pub found_keys: Vec<DetectedMinerKey>,
    pub wallet: Option<String>,
    pub data_dir: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MigrationPlan {
    pub fem_key: String,
    pub integrations: Vec<String>,
    pub wallet: Option<String>,
    pub source_keys: Vec<String>,
    /// R39: true when no valid registered legacy key could be adopted and a
    /// fresh random FEM- key was generated as fallback. The UI must warn the
    /// user that this key is unregistered until entered/verified on dashboard.
    pub key_auto_generated_unregistered: bool,
    /// R40: all valid sibling legacy keys detected on this PC so none are
    /// silently dropped during consolidation under 1 active FEM- key.
    pub linked_legacy_keys: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MigrationResult {
    pub fem_key: String,
    pub enabled_integrations: Vec<String>,
    pub migrated_keys: Vec<String>,
    pub key_auto_generated_unregistered: bool,
    pub linked_legacy_keys: Vec<String>,
}

/// Detect FryHub installation by scanning a given data directory
#[cfg_attr(not(windows), allow(dead_code))]
pub fn detect_fryhub_at(data_dir_path: &str) -> Option<FryHubInstallation> {
    let data_dir = PathBuf::from(data_dir_path);
    if !data_dir.exists() {
        info!("No FryHub data directory found at {}", data_dir_path);
        return None;
    }

    let mut found_keys = Vec::new();

    // Scan for miner-{CODE} subdirectories
    if let Ok(entries) = std::fs::read_dir(&data_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with("miner-") {
                let code = name.strip_prefix("miner-").unwrap_or("");
                // Look for miner key files inside the directory
                if let Some(key) = find_miner_key_in_dir(&entry.path(), code) {
                    found_keys.push(key);
                }
            }
        }
    }

    if found_keys.is_empty() {
        info!("FryHub directory exists but no active miner keys found");
        return None;
    }

    info!(
        count = found_keys.len(),
        "Detected FryHub installation with active miners"
    );

    Some(FryHubInstallation {
        found_keys,
        wallet: None, // Wallet detection from FryHub config is complex — user provides during migration
        data_dir: data_dir_path.to_string(),
    })
}

/// Detect FryHub installation at the default data directory
#[cfg(windows)]
pub fn detect_fryhub() -> Option<FryHubInstallation> {
    detect_fryhub_at(FRYHUB_DATA_DIR)
}

#[cfg(not(windows))]
pub fn detect_fryhub() -> Option<FryHubInstallation> {
    None // FryHub legacy data only existed on Windows
}

/// Extract a valid legacy/FEM miner key (`PREFIX-<32 alnum chars>`) from text, JSON, or `.env` content.
fn extract_legacy_key_from_text(content: &str) -> Option<String> {
    const KNOWN_PREFIXES: &[&str] = &[
        "RDN-", "BM-", "AEM-", "SDN-", "SVN-", "HWM-", "IDM-", "ODM-", "ISM-", "OSM-", "FEM-",
    ];
    for prefix in KNOWN_PREFIXES {
        let mut search_from = 0;
        while let Some(rel) = content[search_from..].find(prefix) {
            let start = search_from + rel;
            let body_start = start + prefix.len();
            let rest = &content[body_start..];
            let body: String = rest
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric())
                .collect();
            if body.len() == 32 {
                let candidate = format!("{}{}", prefix, body);
                if fem_twin(&candidate).is_some() {
                    return Some(candidate);
                }
            }
            search_from = body_start;
        }
    }
    None
}

/// Search a miner directory for key files (`config/miner_key.txt` plus sibling JSON/env/txt files).
#[cfg_attr(not(windows), allow(dead_code))]
fn find_miner_key_in_dir(dir: &Path, code: &str) -> Option<DetectedMinerKey> {
    let display = MINER_PREFIXES
        .iter()
        .find(|(p, _)| *p == code)
        .map(|(_, n)| n.to_string())
        .unwrap_or_else(|| format!("Unknown ({})", code));

    // Primary location: config/miner_key.txt (keeps test fixtures & simple key files exact)
    let key_file = dir.join("config").join("miner_key.txt");
    if key_file.exists() {
        if let Ok(content) = std::fs::read_to_string(&key_file) {
            let key = content.trim().to_string();
            if !key.is_empty() {
                return Some(DetectedMinerKey {
                    key,
                    miner_type: code.to_string(),
                    display_name: display,
                });
            }
        }
    }

    // R39: Check sibling config / JSON / env key files before falling back to *-DETECTED
    let sibling_candidates = [
        dir.join("miner_key.txt"),
        dir.join("config").join("key.txt"),
        dir.join("config").join("config.json"),
        dir.join("config").join("settings.json"),
        dir.join("config.json"),
        dir.join("config").join(".env"),
        dir.join(".env"),
    ];
    for path in sibling_candidates {
        if path.exists() {
            if let Ok(content) = std::fs::read_to_string(&path) {
                if let Some(key) = extract_legacy_key_from_text(&content) {
                    return Some(DetectedMinerKey {
                        key,
                        miner_type: code.to_string(),
                        display_name: display,
                    });
                }
            }
        }
    }

    // Also check directory name pattern for active installs
    if dir.join("config").exists() {
        return Some(DetectedMinerKey {
            key: format!("{}-DETECTED", code),
            miner_type: code.to_string(),
            display_name: display,
        });
    }

    None
}

/// The FEM- twin the server already holds for a legacy key: the 2026-06-18 rename mapped every
/// legacy key to "FEM-" + the same 32 characters (main.migration.fem_key_map). Placeholder or
/// malformed keys have no twin.
fn fem_twin(legacy_key: &str) -> Option<String> {
    let (_, body) = legacy_key.trim().split_once('-')?;
    miner_key::validate_fem_key_preserve_case(&format!("FEM-{}", body)).ok()
}

/// Plan a migration from FryHub miner keys to FEM
pub fn plan_migration(installation: &FryHubInstallation, wallet: Option<String>) -> MigrationPlan {
    // Keep the registered identity: a freshly generated key is an unregistered stub, so the
    // migrated client would heartbeat while the user's registered device stayed dark (OOS-C8-11 / R39).
    let adopted_fem_key = installation
        .found_keys
        .iter()
        .find_map(|k| fem_twin(&k.key));
    let key_auto_generated_unregistered = adopted_fem_key.is_none();
    let fem_key = adopted_fem_key.unwrap_or_else(miner_key::generate);

    let mut integrations: Vec<String> = Vec::new();
    let source_keys: Vec<String> = installation
        .found_keys
        .iter()
        .map(|k| k.key.clone())
        .collect();

    // R40: Record every valid detected sibling legacy key so none are silently dropped.
    let mut linked_legacy_keys: Vec<String> = Vec::new();
    for k in &installation.found_keys {
        let trimmed = k.key.trim();
        if fem_twin(trimmed).is_some() && !linked_legacy_keys.iter().any(|x| x == trimmed) {
            linked_legacy_keys.push(trimmed.to_string());
        }
    }

    for key in &installation.found_keys {
        for integration in map_type_to_integrations(&key.miner_type) {
            if !integrations.contains(&integration.to_string()) {
                integrations.push(integration.to_string());
            }
        }
    }

    info!(
        fem_key = fem_key,
        integrations = ?integrations,
        source_count = source_keys.len(),
        linked_legacy_count = linked_legacy_keys.len(),
        key_auto_generated_unregistered = key_auto_generated_unregistered,
        "Migration plan created"
    );

    MigrationPlan {
        fem_key,
        integrations,
        wallet: wallet.or(installation.wallet.clone()),
        source_keys,
        key_auto_generated_unregistered,
        linked_legacy_keys,
    }
}

/// Execute the migration plan
pub fn execute_migration(plan: &MigrationPlan) -> MigrationResult {
    info!(fem_key = plan.fem_key, "Executing migration");

    MigrationResult {
        fem_key: plan.fem_key.clone(),
        enabled_integrations: plan.integrations.clone(),
        migrated_keys: plan.source_keys.clone(),
        key_auto_generated_unregistered: plan.key_auto_generated_unregistered,
        linked_legacy_keys: plan.linked_legacy_keys.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Temp fixture with Drop cleanup so a failing assertion still removes it.
    struct TempFixture(PathBuf);
    impl Drop for TempFixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn build_fixture() -> TempFixture {
        let root =
            std::env::temp_dir().join(format!("fem_migration_fixture_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        // RDN: real key file
        let rdn_cfg = root.join("miner-RDN").join("config");
        std::fs::create_dir_all(&rdn_cfg).unwrap();
        std::fs::write(
            rdn_cfg.join("miner_key.txt"),
            "RDN-TESTFIXTURE00000000000000000000",
        )
        .unwrap();
        // BM: config dir exists but no key file — exercises the fallback path
        std::fs::create_dir_all(root.join("miner-BM").join("config")).unwrap();
        // SDN: real key file
        let sdn_cfg = root.join("miner-SDN").join("config");
        std::fs::create_dir_all(&sdn_cfg).unwrap();
        std::fs::write(
            sdn_cfg.join("miner_key.txt"),
            "SDN-TESTFIXTURE00000000000000000000",
        )
        .unwrap();
        TempFixture(root)
    }

    #[test]
    fn test_detection_and_mapping() {
        // An externally provided fixture (CI) wins; otherwise the test builds
        // its own temp fixture so `cargo test` passes on any machine.
        let (_guard, fixture) = match std::env::var("FEM_TEST_FIXTURE_DIR") {
            Ok(dir) => (None, dir),
            Err(_) => {
                let g = build_fixture();
                let p = g.0.to_string_lossy().to_string();
                (Some(g), p)
            }
        };

        // FAIL CLOSED: detection MUST return Some
        let inst = detect_fryhub_at(&fixture)
            .expect("detect_fryhub_at must find installations in fixture dir");

        // FAIL CLOSED: must find expected keys
        assert!(
            !inst.found_keys.is_empty(),
            "Must detect at least one miner key"
        );

        let plan = plan_migration(&inst, Some("TESTADDR".to_string()));

        // BM fallback detection (config dir exists, no miner_key.txt)
        let bm_found = inst.found_keys.iter().any(|k| k.miner_type == "BM");
        assert!(bm_found, "BM miner must be detected (fallback path)");

        // RDN maps to diiisco (presearch removed — project shut down)
        let rdn_found = inst.found_keys.iter().any(|k| k.miner_type == "RDN");
        assert!(rdn_found, "RDN miner must be detected");
        assert!(
            plan.integrations.contains(&"diiisco".to_string()),
            "RDN must map to diiisco"
        );
        assert!(
            !plan.integrations.contains(&"presearch".to_string()),
            "Removed presearch must never appear in a migration plan"
        );

        // SDN maps to space_acres
        let sdn_found = inst.found_keys.iter().any(|k| k.miner_type == "SDN");
        assert!(sdn_found, "SDN miner must be detected");
        assert!(
            plan.integrations.contains(&"space_acres".to_string()),
            "SDN must map to space_acres"
        );

        // Verify RDN has the fake test key (not production)
        let rdn_key = inst
            .found_keys
            .iter()
            .find(|k| k.miner_type == "RDN")
            .unwrap();
        assert!(
            rdn_key.key.contains("TESTFIXTURE"),
            "RDN key must be test fixture key, not production"
        );

        // No production API calls: this test only calls detect + plan,
        // never execute_migration or notify_migration
    }

    fn inst_with(keys: &[(&str, &str)]) -> FryHubInstallation {
        FryHubInstallation {
            found_keys: keys
                .iter()
                .map(|(code, key)| DetectedMinerKey {
                    key: key.to_string(),
                    miner_type: code.to_string(),
                    display_name: code.to_string(),
                })
                .collect(),
            wallet: None,
            data_dir: String::new(),
        }
    }

    // OOS-C8-11: the server renamed every legacy key to FEM- + the same 32 characters
    // (main.migration.fem_key_map, 11,186 of 11,186 entries). Minting a fresh key made the
    // migrated client heartbeat under an unregistered stub while the registered twin stayed dark.
    #[test]
    fn test_migration_keeps_the_registered_identity() {
        let body = "K1PqZ7x0aB3cD4eF5gH6iJ7kL8mN9oP0";
        let plan = plan_migration(&inst_with(&[("BM", &format!("BM-{}", body))]), None);
        assert_eq!(
            plan.fem_key,
            format!("FEM-{}", body),
            "FEM key must be FEM- + the legacy body, case preserved"
        );

        let aem = "EWqA1b2C3d4E5f6G7h8I9j0K1l2M3n4O";
        let plan = plan_migration(&inst_with(&[("AEM", &format!("AEM-{}", aem))]), None);
        assert_eq!(
            plan.fem_key,
            format!("FEM-{}", aem),
            "AEM keys migrate to their FEM- twin too"
        );
    }

    #[test]
    fn test_aem_is_a_known_miner_type() {
        assert!(
            MINER_PREFIXES.iter().any(|(p, _)| *p == "AEM"),
            "AEM must be a recognised FryHub miner type"
        );
    }

    #[test]
    fn test_placeholder_or_malformed_keys_still_get_a_fresh_key() {
        for k in [
            "BM-DETECTED",
            "RDN-TESTFIXTURE00000000000000000000",
            "BM-has-dash-0000000000000000000000",
        ] {
            let plan = plan_migration(&inst_with(&[("BM", k)]), None);
            assert!(
                crate::config::miner_key::is_valid(&plan.fem_key),
                "fallback key must be a valid FEM key"
            );
            assert!(
                !plan.fem_key.ends_with(k.split_once('-').unwrap().1),
                "no FEM key from a non-32-char body"
            );
        }
    }

    #[test]
    fn test_first_valid_legacy_key_in_detection_order_wins() {
        let a = "AAAAbbbbCCCCddddEEEEffffGGGGhhhh";
        let b = "11112222333344445555666677778888";
        let plan = plan_migration(
            &inst_with(&[
                ("BM", "BM-DETECTED"),
                ("RDN", &format!("RDN-{}", a)),
                ("SDN", &format!("SDN-{}", b)),
            ]),
            None,
        );
        assert_eq!(plan.fem_key, format!("FEM-{}", a));
    }
}

#[cfg(test)]
#[path = "r39_r40_migration_key_tests.rs"]
mod r39_r40_migration_key_tests;
