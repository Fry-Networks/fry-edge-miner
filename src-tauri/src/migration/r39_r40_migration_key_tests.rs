use super::*;

struct TempDirGuard(PathBuf);
impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn fresh_temp_dir(tag: &str) -> TempDirGuard {
    let dir = std::env::temp_dir().join(format!(
        "fem_r39_r40_{}_{}_{}",
        tag,
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    TempDirGuard(dir)
}

const SYNTH_RDN_KEY: &str = "RDN-TESTFIXTURERDN000000000000000001";
const SYNTH_RDN_FEM: &str = "FEM-TESTFIXTURERDN000000000000000001";
const SYNTH_AEM_KEY: &str = "AEM-TESTFIXTUREAEM000000000000000002";
const SYNTH_BM_KEY: &str = "BM-TESTFIXTUREBM0000000000000000003";
const SYNTH_HWM_KEY: &str = "HWM-TESTFIXTUREHWM000000000000000004";

#[test]
fn r39_discovers_legacy_keys_from_sibling_json_and_env_files_not_just_miner_key_txt() {
    let dir = fresh_temp_dir("sibling_files");
    // RDN has config/config.json instead of config/miner_key.txt
    let rdn_cfg = dir.0.join("miner-RDN").join("config");
    std::fs::create_dir_all(&rdn_cfg).unwrap();
    std::fs::write(
        rdn_cfg.join("config.json"),
        format!(r#"{{"miner_key": "{}"}}"#, SYNTH_RDN_KEY),
    )
    .unwrap();

    // AEM has config/.env instead of config/miner_key.txt
    let aem_cfg = dir.0.join("miner-AEM").join("config");
    std::fs::create_dir_all(&aem_cfg).unwrap();
    std::fs::write(
        aem_cfg.join(".env"),
        format!("MINER_KEY={}\n", SYNTH_AEM_KEY),
    )
    .unwrap();

    // HWM has miner_key.txt directly in miner-HWM/
    let hwm_dir = dir.0.join("miner-HWM");
    std::fs::create_dir_all(hwm_dir.join("config")).unwrap();
    std::fs::write(hwm_dir.join("miner_key.txt"), SYNTH_HWM_KEY).unwrap();

    let inst = detect_fryhub_at(&dir.0.to_string_lossy()).expect("must detect FryHub install");
    let rdn = inst
        .found_keys
        .iter()
        .find(|k| k.miner_type == "RDN")
        .unwrap();
    assert_eq!(
        rdn.key, SYNTH_RDN_KEY,
        "must recover RDN key from config/config.json instead of RDN-DETECTED"
    );
    let aem = inst
        .found_keys
        .iter()
        .find(|k| k.miner_type == "AEM")
        .unwrap();
    assert_eq!(
        aem.key, SYNTH_AEM_KEY,
        "must recover AEM key from config/.env instead of AEM-DETECTED"
    );
    let hwm = inst
        .found_keys
        .iter()
        .find(|k| k.miner_type == "HWM")
        .unwrap();
    assert_eq!(
        hwm.key, SYNTH_HWM_KEY,
        "must recover HWM key from root miner_key.txt instead of HWM-DETECTED"
    );
}

#[test]
fn r39_placeholder_fallback_marks_key_auto_generated_unregistered() {
    let placeholder_inst = FryHubInstallation {
        found_keys: vec![DetectedMinerKey {
            key: "BM-DETECTED".to_string(),
            miner_type: "BM".to_string(),
            display_name: "Bandwidth Miner".to_string(),
        }],
        wallet: None,
        data_dir: String::new(),
    };
    let plan = plan_migration(&placeholder_inst, None);
    assert!(
        plan.key_auto_generated_unregistered,
        "fallback random key MUST be marked key_auto_generated_unregistered=true"
    );
    assert!(
        plan.linked_legacy_keys.is_empty(),
        "placeholder key is not a valid legacy key"
    );

    let real_inst = FryHubInstallation {
        found_keys: vec![DetectedMinerKey {
            key: SYNTH_RDN_KEY.to_string(),
            miner_type: "RDN".to_string(),
            display_name: "Compute Node".to_string(),
        }],
        wallet: None,
        data_dir: String::new(),
    };
    let adopted = plan_migration(&real_inst, None);
    assert!(
        !adopted.key_auto_generated_unregistered,
        "adopted legacy key twin must NOT be marked auto_generated_unregistered"
    );
    assert_eq!(adopted.fem_key, SYNTH_RDN_FEM);
}

#[test]
fn r40_preserves_all_same_pc_sibling_legacy_keys_and_enables_aem_and_diiisco() {
    let multi_inst = FryHubInstallation {
        found_keys: vec![
            DetectedMinerKey {
                key: SYNTH_RDN_KEY.to_string(),
                miner_type: "RDN".to_string(),
                display_name: "Compute Node".to_string(),
            },
            DetectedMinerKey {
                key: SYNTH_AEM_KEY.to_string(),
                miner_type: "AEM".to_string(),
                display_name: "AEM Miner".to_string(),
            },
            DetectedMinerKey {
                key: SYNTH_BM_KEY.to_string(),
                miner_type: "BM".to_string(),
                display_name: "Bandwidth Miner".to_string(),
            },
        ],
        wallet: None,
        data_dir: String::new(),
    };

    let plan = plan_migration(&multi_inst, None);
    assert!(!plan.key_auto_generated_unregistered);
    assert_eq!(plan.fem_key, SYNTH_RDN_FEM);
    assert_eq!(
        plan.linked_legacy_keys,
        vec![
            SYNTH_RDN_KEY.to_string(),
            SYNTH_AEM_KEY.to_string(),
            SYNTH_BM_KEY.to_string(),
        ],
        "ALL sibling legacy keys must be preserved for consolidation visibility"
    );
    assert!(plan.integrations.contains(&"diiisco".to_string()));
    assert!(plan.integrations.contains(&"aem".to_string()));
    assert!(plan.integrations.contains(&"mysterium".to_string()));
}
